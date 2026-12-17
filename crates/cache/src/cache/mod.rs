//! 2 段キャッシュ (メモリ + ディスク) の実装。
//!
//! - L1: メモリ LRU キャッシュ ([`memory`])
//! - L2: ディスク LRU キャッシュ ([`disk`])。本文はストリーミングで読み書きし、再起動後も
//!   インデックスを復元する
//!
//! 上限は固定値 (MiB) か、動的な安全マージン ([`margin`]) だけ残して限界まで確保する
//! `auto` モード ([`config::Limit`]) を選べる。`auto` ではバックグラウンドのプローブ
//! ([`probe`]) が使用量を測り直して予算 ([`budget`]) を更新し、他プロセスが資源を
//! 必要とすれば縮退 (LRU 追い出し) する。`reserve` が有効なら予算の未使用分を
//! バラストとして先に確保しておき、キャッシュが育つにつれて置き換える。
//!
//! HTTP レスポンスはワイヤ上のバイト列そのまま (ステータス行 + ヘッダー + ボディ) 保存し、
//! ヒット時はそれをそのままクライアントへ再生する。期限切れでもバリデータを持つ
//! エントリは残し、呼び出し側が再検証 (304) して延命する。

mod counters;
mod ops;
pub mod probe;
pub mod sink;
pub mod status;
#[cfg(test)]
mod tests;

// メモリ側とディスク側は別クレート。move 前と同じ `cache::memory` のような書き方を通す
pub use proxy_cachedisk::disk;
pub use proxy_cachemem::{admission, entry, inflight, lru, memory, notstored};

pub use config::{CacheConfig, DiskQuota, Limit, MIB, Reserve};
pub use counters::Counters;
pub use entry::{Body, CachedResponse, Head};
pub use format::Meta;
pub use inflight::{FetchOutcome, FetchTicket};
pub use key::{CacheKey, cache_key, cache_key_variant};
pub use ops::PeekInfo;
pub use sink::{StoreOutcome, StoreSink};

use crate::sync::LockExt;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use budget::Snapshot;
use disk::DiskTier;
use diskprobe::DiskProbe;
use margin::Margin;
use memory::MemTier;
use quota::resolve_quota;

use crate::sysinfo;
use crate::{log_info, log_warn};

pub use crate::clock::now_epoch;
use crate::clock::{self, SharedClock};
// 土台は別クレート。move 前と同じ `cache::config` のような書き方をそのまま通す
pub use proxy_cachecfg::config;
pub use proxy_cachekey::{format, key};
pub use proxy_capacity::{budget, margin, quota};
pub use proxy_diskprobe::diskprobe;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheSource {
    Memory,
    Disk,
}

impl CacheSource {
    pub fn as_str(self) -> &'static str {
        match self {
            CacheSource::Memory => "memory",
            CacheSource::Disk => "disk",
        }
    }
}

/// 動的マージンのコントローラ (層ごと)。
pub(crate) struct Margins {
    pub host: Margin,
    pub cgroup: Margin,
    pub disk: Margin,
}

/// [`Cache::begin_revalidation`] の答え (T38.10)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BeginRevalidation {
    /// 印を付けた。呼び出し元が裏の再検証を走らせ、終わったら [`Cache::end_revalidation`] を呼ぶ
    Started,
    /// 同じキーが裏で再検証中 (印は付けていない)
    InProgress,
    /// 裏の再検証が上限 ([`MAX_BACKGROUND_REVALIDATIONS`]) に達している (印は付けていない)
    Full,
}

pub struct Cache {
    cfg: CacheConfig,
    /// 起動時の確認を経た、実際に使う割当の扱い (`Auto` はホストディスクだと分かれば `Unknown` に落とす)
    quota: DiskQuota,
    mem: MemTier,
    disk: DiskTier,
    /// LRU の採番用カウンタ (両層で共有)
    clock: AtomicU64,
    /// 「いま」(epoch 秒) を読む時計のポート (T35.1)。鮮度・`Age`・掃除・延命はここだけから読む。
    /// 本番は `SystemClock`、試験は `ManualClock` (組み立ての根で 1 回だけ決める)
    time: SharedClock,
    /// 最後に期限切れ掃除を実行した時刻 (epoch 秒。T45.46)
    last_sweep_at: AtomicU64,
    /// 最後に `disk.enforce()` を実行した時点の `stores` と `entry_capacity` (T45.13)
    last_disk_enforce_stores: AtomicU64,
    last_disk_enforce_cap: AtomicU64,
    snapshot: Mutex<Snapshot>,
    margins: Mutex<Margins>,
    /// 割当が分からないときの探索 (Pterodactyl のみ)
    disk_probe: Mutex<Option<DiskProbe>>,
    /// URL (バリアント無しのキー) → 保存したバリアントのキー。無効化 (POST 等) 用
    variants: Mutex<key::KeyMap<Vec<CacheKey>>>,
    /// 裏で再検証中のキー (同じキーは 1 本だけ)
    revalidating: Mutex<HashSet<CacheKey>>,
    /// 進行中の取得 (同時ミスの合流用)
    inflight: inflight::InFlightTable,
    /// 保存されないと分かっている鍵 (この鍵では合流を通さない。T11.9)
    not_stored: notstored::NotStored,
    /// quota モードでの、割当ディレクトリ内の自分以外の使用量
    other_disk_usage: AtomicU64,
    /// 自分以外の使用量を最後に測った時刻 (epoch 秒。T32.20・T45.46)
    others_walked_at: AtomicU64,
    /// 自分以外の使用量を最後に測った時点の `stores` カウンタ (T46.14)
    others_walked_stores: AtomicU64,
    /// そのときからファイルシステムの使用量が**増えた**ぶんの和 (プローブごとの増えだけ足す。T32.20)
    fs_grown: AtomicU64,
    /// 直近のプローブで見たファイルシステムの使用量 (0 = 分からない。T32.20)
    fs_used: AtomicU64,
    /// この時刻 (epoch 秒) までは自分以外の使用量を短い間隔で測り直す (ENOSPC の後。T32.20・T45.46)
    others_hurry_until: AtomicU64,
    /// この時刻 (epoch 秒) まではバラストの再確保を控える (メモリ圧迫・ENOSPC の後。T45.46)
    backoff_until: AtomicU64,
    /// 直近のプローブで ENOSPC を観測した (バラストの再確保を控える合図)
    disk_enospc_seen: AtomicBool,
    pressure_logged: AtomicBool,
    mem_fallback_warned: AtomicBool,
    disk_fallback_warned: AtomicBool,
    /// 通算のカウンタ (12 個。書くのはこのクレートと `note_*` だけ。T34.88)
    counters: Counters,
    doorkeeper: admission::Doorkeeper,
    /// プローブが予算 (動く上限) で追い出した回数と、最後の 1 回の様子 (T32.7)
    budget_evictions: AtomicU64,
    last_budget_eviction: Mutex<Option<status::BudgetEviction>>,
}

/// 同時に走らせる裏側の再検証の上限。
const MAX_BACKGROUND_REVALIDATIONS: usize = 32;

impl Cache {
    /// OS の壁時計で動くキャッシュ ([`Cache::with_clock`] に `clock::system()` を渡すのと同じ)。
    pub fn new(cfg: CacheConfig) -> Self {
        Self::with_clock(cfg, clock::system())
    }

    /// 時計を注入して作る (T35.1)。キャッシュが読む「いま」はすべて `time` から来る
    /// (起動時の索引の掃除・鮮度・延命・定期の掃除)。
    pub fn with_clock(cfg: CacheConfig, time: SharedClock) -> Self {
        let quota = if cfg.enabled {
            resolve_quota(&cfg)
        } else {
            cfg.disk_quota
        };
        let mut cache = Self::blank(cfg, quota, time);
        if !cache.cfg.enabled {
            return cache;
        }
        cache.init_disk();
        cache.init_disk_probe();

        cache.refresh_other_disk_usage();
        cache.refresh_budget();
        let evicted = cache.mem.enforce() + cache.disk.enforce();
        cache.count_evictions(evicted);
        cache
    }

    /// 骨組み (どの層もまだ空で、ディスクも開いていない。T34.84)。
    fn blank(cfg: CacheConfig, quota: DiskQuota, time: SharedClock) -> Self {
        // 入れ替えの周期は既定の TTL に合わせる (`cfg` はこのあと構造体に移すのでここで作る)
        let not_stored = notstored::NotStored::new(cfg.default_ttl.as_secs());
        let start_epoch = time.epoch();
        Self {
            quota,
            mem: MemTier::new(cfg.reserve.is_on()),
            disk: DiskTier::new(cfg.dir.clone(), cfg.reserve.is_on(), cfg.disk_max_entries),
            // 窓・減衰・エスカレーションは実経過秒数で保つ (T45.46)
            margins: Mutex::new(Margins {
                host: Margin::with_interval(cfg.mem_keep_free, cfg.probe_interval.as_secs()),
                cgroup: Margin::with_interval(cfg.mem_keep_free, cfg.probe_interval.as_secs()),
                disk: Margin::with_interval(cfg.disk_keep_free, cfg.probe_interval.as_secs()),
            }),
            cfg,
            clock: AtomicU64::new(0),
            time,
            last_sweep_at: AtomicU64::new(start_epoch),
            last_disk_enforce_stores: AtomicU64::new(0),
            last_disk_enforce_cap: AtomicU64::new(u64::MAX),
            snapshot: Mutex::new(Snapshot::default()),
            disk_probe: Mutex::new(None),
            variants: Mutex::new(key::KeyMap::default()),
            revalidating: Mutex::new(HashSet::new()),
            inflight: inflight::InFlightTable::default(),
            not_stored,
            other_disk_usage: AtomicU64::new(0),
            others_walked_at: AtomicU64::new(0),
            others_walked_stores: AtomicU64::new(0),
            fs_grown: AtomicU64::new(0),
            fs_used: AtomicU64::new(0),
            others_hurry_until: AtomicU64::new(0),
            backoff_until: AtomicU64::new(0),
            disk_enospc_seen: AtomicBool::new(false),
            pressure_logged: AtomicBool::new(false),
            mem_fallback_warned: AtomicBool::new(false),
            disk_fallback_warned: AtomicBool::new(false),
            counters: Counters::default(),
            doorkeeper: admission::Doorkeeper::default(),
            budget_evictions: AtomicU64::new(0),
            last_budget_eviction: Mutex::new(None),
        }
    }

    /// ディスク層を開いて索引を戻し、RAM 上の FS ならディスクのバラストを止める
    /// (起動ログの 1〜2 行目。T34.84)。
    ///
    /// 開けなければ、既定の候補の残り (`dir_fallbacks`) を順に試し、開けた所を
    /// `cfg.dir` にする (T36.10。T35.8 で候補を「書けそうか」だけで 1 つに決める形にしてから、
    /// 作るのに失敗するとディスクのキャッシュが切れたままになっていた)。
    fn init_disk(&mut self) {
        let mut result = self
            .disk
            .init(&self.clock, self.now(), self.cfg.max_stale.as_secs());
        let fallbacks = self.cfg.dir_fallbacks.clone();
        for next in fallbacks {
            let Err(e) = &result else { break };
            log_warn!(
                None,
                "disk cache dir {} unusable: {}; trying {}",
                self.cfg.dir.display(),
                e,
                next.display()
            );
            self.disk = DiskTier::new(
                next.clone(),
                self.cfg.reserve.is_on(),
                self.cfg.disk_max_entries,
            );
            self.cfg.dir = next;
            result = self
                .disk
                .init(&self.clock, self.now(), self.cfg.max_stale.as_secs());
        }
        match result {
            Ok(r) => log_info!(
                None,
                "disk cache ready at {} ({} entries restored, {} expired removed, {} migrated, {} stray files removed)",
                self.cfg.dir.display(),
                r.restored,
                r.expired,
                r.migrated,
                r.removed
            ),
            Err(e) => log_warn!(
                None,
                "disk cache disabled for dir {}: {}",
                self.cfg.dir.display(),
                e
            ),
        }
        if let Some(fstype) = sysinfo::fs_type(self.disk.dir()).filter(|_| self.disk.is_ready())
            && sysinfo::is_ram_backed(&fstype)
        {
            log_warn!(
                None,
                "cache dir {} is on {} (RAM-backed): disk reservation disabled; set PROXY_CACHE_DIR to a real disk",
                self.cfg.dir.display(),
                fstype
            );
            self.disk.disable_reserve();
        }
    }

    /// Pterodactyl で割当が分からなければ、割当の探索を用意する (できなければ警告して
    /// ディスクのバラストを止める。T34.84)。
    fn init_disk_probe(&self) {
        if self.quota_unknown_on_pterodactyl() {
            if self.cfg.disk_probe && self.disk.reserve_active() {
                let state = self.quota_root().join(".rust-http-proxy.state");
                *self.disk_probe.locked() = Some(DiskProbe::load(&state, self.now()));
            } else {
                log_warn!(
                    None,
                    "Pterodactyl detected but the disk allocation is unknown and probing is unavailable (needs reservation): disk cache capped at {} MiB; put SERVER_DISK=<allocation MB> (0 = unlimited, auto = trust df) in $HOME/.env to use more",
                    config::PTERODACTYL_UNKNOWN_QUOTA_DISK / MIB
                );
                self.disk.disable_reserve();
            }
        }
    }

    /// バックグラウンドのプローブスレッドを起動する (`probe_interval` が 0 なら起動しない)。
    pub fn spawn_probe(cache: &Arc<Cache>) -> Option<JoinHandle<()>> {
        probe::spawn(cache)
    }

    pub fn config(&self) -> &CacheConfig {
        &self.cfg
    }

    /// 注入された時計の「いま」(epoch 秒。T35.1)。キャッシュの鮮度・`Age`・延命を決める側
    /// (このクレートと `http` の参照・再検証・配信、`/lookup`) は、自由関数の `now_epoch()` ではなく
    /// これを読む (試験が `ManualClock` で時間を進めたとき、全部が同じ「いま」を見るように)。
    #[inline]
    pub fn now(&self) -> u64 {
        self.time.epoch()
    }

    /// 実際に使っているディスク割当の扱い。
    pub fn disk_quota(&self) -> DiskQuota {
        self.quota
    }

    /// 割当ディレクトリ (無ければキャッシュディレクトリ)。
    pub fn quota_root(&self) -> &Path {
        self.cfg.quota_root.as_deref().unwrap_or(&self.cfg.dir)
    }

    pub fn enabled(&self) -> bool {
        self.cfg.enabled
    }

    pub fn mem_capacity(&self) -> u64 {
        self.mem.capacity()
    }

    pub fn disk_capacity(&self) -> u64 {
        self.disk.capacity()
    }

    /// (エントリ合計バイト, 件数)
    pub fn mem_usage(&self) -> (u64, usize) {
        self.mem.usage()
    }

    /// メモリの層の本文の確保の大きさ (`Vec::capacity`) の合計 (`/status` の `cache.memory.alloc_bytes`。T35.11)。
    pub fn mem_alloc_bytes(&self) -> u64 {
        self.mem.alloc_bytes()
    }

    pub fn disk_usage(&self) -> (u64, usize) {
        self.disk.usage()
    }

    /// 先行確保しているバラストのバイト数。
    pub fn mem_reserved(&self) -> u64 {
        self.mem.ballast_bytes()
    }

    pub fn disk_reserved(&self) -> u64 {
        self.disk.ballast_bytes()
    }

    /// ディスク上のパス (インデックスに無ければ `None`)。
    pub fn disk_path(&self, key: CacheKey) -> Option<PathBuf> {
        self.disk
            .lookup(key)
            .map(|m| self.disk.path_for(key, m.validators))
    }

    /// バラストファイルのパス (シグナル時の切り詰め用)。
    pub fn ballast_path(&self) -> PathBuf {
        self.disk.ballast_path()
    }

    /// このキーの応答を保存してよいか (入場制御)。層に余裕があるうちは何でも保存し、
    /// 最後の層が 90% 埋まったら「2 回目以降に見たキー」だけ通す。
    pub fn admit(&self, key: CacheKey) -> bool {
        if !self.cfg.admission {
            return true;
        }
        let seen = self.doorkeeper.seen(key);
        if seen || !self.under_pressure() {
            return true;
        }
        self.counters
            .admission_rejected
            .fetch_add(1, Ordering::Relaxed);
        false
    }

    /// 最後の層 (ディスクがあればディスク、無ければメモリ) が 90% 以上埋まっているか。
    fn under_pressure(&self) -> bool {
        let (used, cap) = if self.disk.capacity() > 0 {
            (self.disk.usage().0, self.disk.capacity())
        } else {
            (self.mem.usage().0, self.mem.capacity())
        };
        cap > 0 && used.saturating_mul(10) >= cap.saturating_mul(9)
    }

    /// 同じキーの取得が進行中かを見て、leader になるか待つ側になるかを決める。
    pub fn begin_fetch(&self, key: CacheKey) -> FetchTicket<'_> {
        self.inflight.begin(key)
    }

    /// この鍵で同時ミスの合流を通してよいか。**保存されないと分かっている鍵では合流しない**
    /// (待っても保存されないので、起きてから結局自分でオリジンへ行くことになる。T11.9)。
    /// `now` は要求の処理で既に読んである epoch 秒。
    pub fn may_coalesce(&self, key: CacheKey, now: u64) -> bool {
        if !self.cfg.enabled {
            return true;
        }
        !self.not_stored.contains(key, now)
    }

    /// leader が「保存しなかった」で終わった鍵を覚える (次の同時ミスでは合流しない)。
    /// 途中で切れた転送のような一時的な失敗では呼ばないこと。
    pub fn remember_not_stored(&self, key: CacheKey, now: u64) {
        if !self.cfg.enabled {
            return;
        }
        self.not_stored.remember(key, now);
    }

    /// 「保存されない鍵」の記憶を入れ替えた回数 (テストと状態表示用)。
    pub fn not_stored_rotations(&self) -> u64 {
        self.not_stored.rotations()
    }

    /// 通算のカウンタの読み口 (`/metrics`・5 秒の標本・試験が読む。T34.88)。
    #[inline]
    pub fn counters(&self) -> &Counters {
        &self.counters
    }

    /// 期限切れの表現をそのまま配信した (grace 内・オリジン障害・待ち切れ)。
    #[inline]
    pub fn note_stale_served(&self) {
        self.counters.stale_served.fetch_add(1, Ordering::Relaxed);
    }

    /// 同じ URL を裏で再検証している間に来た要求へ、古い表現を返した (T39.6)。
    /// `stale_served` の代わりに数える (読み口 [`Counters::stale_served`] が足す)。
    #[inline]
    pub fn note_stale_during_revalidation(&self) {
        self.counters
            .stale_during_revalidation
            .fetch_add(1, Ordering::Relaxed);
    }

    /// 同時ミスの合流で、オリジンへ行かずに済んだ。
    #[inline]
    pub fn note_coalesced(&self) {
        self.counters.coalesced.fetch_add(1, Ordering::Relaxed);
    }

    /// 接続スレッドの上限に当たって、裏側の再検証を捨てた (T11.3)。
    #[inline]
    pub fn note_revalidation_dropped(&self) {
        self.counters
            .revalidations_dropped
            .fetch_add(1, Ordering::Relaxed);
    }

    /// 裏側の再検証が終わった (304 での延命と差し替えの両方)。
    #[inline]
    pub fn note_background_revalidation(&self) {
        self.counters
            .background_revalidations
            .fetch_add(1, Ordering::Relaxed);
    }

    /// 進行中の取得の数。
    pub fn inflight_count(&self) -> usize {
        self.inflight.len()
    }

    /// 裏側の再検証を始めてよいか。始めてよければ印を付けて [`BeginRevalidation::Started`]、
    /// 同じキーが進行中なら [`BeginRevalidation::InProgress`]、上限なら [`BeginRevalidation::Full`]。
    ///
    /// **この上限 ([`MAX_BACKGROUND_REVALIDATIONS`]) はキーの数の上限**で、走らせる場所の
    /// 上限は接続スレッドの置き場 (`Workers`) 側にある (T11.3)。進行中と上限を分けて返すのは、
    /// 進行中なら呼び出し元が古い表現をそのまま返せるため (T38.10)。
    pub fn begin_revalidation(&self, key: CacheKey) -> BeginRevalidation {
        let mut set = self.revalidating.locked();
        if set.contains(&key) {
            return BeginRevalidation::InProgress;
        }
        if set.len() >= MAX_BACKGROUND_REVALIDATIONS {
            return BeginRevalidation::Full;
        }
        set.insert(key);
        BeginRevalidation::Started
    }

    pub fn end_revalidation(&self, key: CacheKey) {
        let mut set = self.revalidating.locked();
        set.remove(&key);
    }

    /// 進行中の裏側の再検証の数。
    pub fn revalidating_count(&self) -> usize {
        self.revalidating.locked().len()
    }

    /// 直近のプローブで観測したシステム使用量。
    pub fn snapshot(&self) -> Snapshot {
        self.snapshot.locked().clone()
    }

    fn tick(&self) -> u64 {
        self.clock.fetch_add(1, Ordering::Relaxed)
    }

    fn count_evictions(&self, n: usize) {
        if n > 0 {
            self.counters
                .evictions
                .fetch_add(n as u64, Ordering::Relaxed);
        }
    }
}

impl Drop for Cache {
    fn drop(&mut self) {
        if self.cfg.enabled {
            self.disk.shutdown();
        }
    }
}
