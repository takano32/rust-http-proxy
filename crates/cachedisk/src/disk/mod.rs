//! L2 ディスク層。
//!
//! - 1 エントリ 1 ファイル (`<dir>/<上位 8bit の 16 進>/<キー 32 桁>.cache`) を 256 分割で保存。
//!   再検証できる (ETag / Last-Modified 付き) エントリは拡張子を `.vcache` にする
//! - ファイルの mtime に有効期限を書いておき、起動時の走査 ([`scan`]) ではヘッダーを読まない
//! - 本文はストリーミングで書く ([`writer`])。読むときもファイルからそのまま流す
//! - メモリ上の LRU インデックスで合計バイト数を管理する
//! - `reserve` 有効時は予算の未使用分を `ballast.reserve` に fallocate して先行確保する
//! - 書き込み・読み出し後はページキャッシュを手放し、L1 との二重キャッシュを避ける

mod ballast;
mod scan;
pub mod writer;

pub use scan::ScanReport;
pub use writer::DiskWriter;

use crate::sync::LockExt;
use ballast::Ballast;
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::format::{self, Meta};
use crate::key::CacheKey;
use crate::lru::{LruEntry, Store};
use crate::{log_debug, log_warn};

pub const SHARDS: usize = 256;
const BALLAST_FILE: &str = "ballast.reserve";
const ENOSPC: i32 = 28;
const EDQUOT: i32 = 122;

pub(crate) struct DiskEntry {
    pub(crate) size: u64,
    /// 起動走査で復元したエントリは `stored_at` が 0 (ヒット時にヘッダーから読み直す)。
    pub(crate) meta: Meta,
    last_used: u64,
}

impl DiskEntry {
    fn new(size: u64, meta: Meta) -> Self {
        Self {
            size,
            meta,
            last_used: 0,
        }
    }
}

impl LruEntry for DiskEntry {
    fn size(&self) -> u64 {
        self.size
    }
    fn last_used(&self) -> u64 {
        self.last_used
    }
    fn set_last_used(&mut self, seq: u64) {
        self.last_used = seq;
    }
}

/// ヒットしたエントリ。`file` はワイヤバイト列 (ステータス行) の先頭に位置している。
pub struct DiskHit {
    pub meta: Meta,
    pub file: File,
    pub size: u64,
}

pub struct DiskTier {
    dir: PathBuf,
    ready: AtomicBool,
    index: Mutex<Store<DiskEntry>>,
    /// エントリ + バラストの上限
    capacity: AtomicU64,
    /// エントリだけの上限 (割当の探索中は capacity より小さい)
    entry_capacity: AtomicU64,
    ballast: Mutex<Ballast>,
    ballast_bytes: AtomicU64,
    reserve: bool,
    /// 直近のプローブ以降に自分の書き込みが ENOSPC になった回数
    enospc: AtomicU64,
    /// 直近のバラスト伸長が (ENOSPC / EDQUOT で) 失敗した
    fill_failed: AtomicBool,
    /// 書き込み中の一時ファイルのために確保している容量 (確定・中止で戻す)。
    /// 増減は [`DiskWriter`] が [`Self::try_reserve_room`] / [`Self::release_in_flight`] で行う
    in_flight: AtomicU64,
    /// 索引に保持するエントリ数の上限 (メモリを食い潰さないため)
    max_entries: usize,
    /// 次に期限切れ掃除が必要になる最短 epoch 秒 (`u64::MAX` = 掃除対象なし。T45.13)
    next_sweep_at: AtomicU64,
    /// `next_sweep_at` を計算したときの `max_stale` 秒 (より小さい値で呼ばれたら再計算する)
    next_sweep_max_stale: AtomicU64,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct WriteOutcome {
    pub stored: bool,
    pub size: u64,
    pub evicted: usize,
}

impl DiskTier {
    pub fn new(dir: PathBuf, reserve: bool, max_entries: usize) -> Self {
        Self {
            dir,
            ready: AtomicBool::new(false),
            index: Mutex::new(Store::default()),
            capacity: AtomicU64::new(0),
            entry_capacity: AtomicU64::new(0),
            ballast: Mutex::new(Ballast::new(reserve)),
            ballast_bytes: AtomicU64::new(0),
            reserve,
            enospc: AtomicU64::new(0),
            fill_failed: AtomicBool::new(false),
            in_flight: AtomicU64::new(0),
            max_entries: max_entries.max(1),
            next_sweep_at: AtomicU64::new(u64::MAX),
            next_sweep_max_stale: AtomicU64::new(0),
        }
    }

    /// バラストファイルのパス (シグナル時の切り詰め用)。
    pub fn ballast_path(&self) -> PathBuf {
        self.dir.join(BALLAST_FILE)
    }

    pub fn in_flight_bytes(&self) -> u64 {
        self.in_flight.load(Ordering::Relaxed)
    }

    /// 確保していた `bytes` を戻す (確定・中止。T34.89)。
    #[inline]
    pub(crate) fn release_in_flight(&self, bytes: u64) {
        self.in_flight.fetch_sub(bytes, Ordering::AcqRel);
    }

    /// `extra` バイト分の空きを単一のクリティカルセクションで検証・確保する (T44.3)。
    ///
    /// 並行な大きな書き込みが `entry_capacity` を超えて `in_flight` を二重計上しないよう、
    /// 追い出し・空き判定・`in_flight` 加算 (余剰があれば最大 `slack_max` の先読みも含む) を
    /// `index` ロックの下で一括で行う。収まらなければ `None`。
    pub(crate) fn try_reserve_room(&self, extra: u64, slack_max: u64) -> Option<(u64, usize)> {
        if !self.is_ready() {
            return None;
        }
        let mut evicted_logs = Vec::new();
        // T45.57: index ロックを 1 回に統合し、バラスト超過量もロック中の index.bytes() から算出する
        let (reserved, evicted, owned_after) = {
            let mut index = self.index.locked();
            let entry_capacity = self.entry_capacity();
            let in_flight = self.in_flight.load(Ordering::Acquire);
            // 既存の書き込み中だけで枠が足りないなら、LRU を追い出しても入らないのでそのまま諦める
            if in_flight.saturating_add(extra) > entry_capacity {
                return None;
            }
            let mut evicted = 0usize;
            while index
                .bytes()
                .saturating_add(in_flight)
                .saturating_add(extra)
                > entry_capacity
            {
                let Some((key, e)) = index.pop_lru() else {
                    break;
                };
                // ファイル削除も索引ロックの下で (確定中の rename と競合させない)
                let _ = fs::remove_file(self.path_for(key, e.meta.validators));
                evicted += 1;
                evicted_logs.push((key, e.size));
            }
            let used = index.bytes().saturating_add(in_flight);
            if used.saturating_add(extra) > entry_capacity {
                return None;
            }
            let slack = entry_capacity
                .saturating_sub(used.saturating_add(extra))
                .min(slack_max);
            let total = extra.saturating_add(slack);
            let prev_in_flight = self.in_flight.fetch_add(total, Ordering::AcqRel);
            let owned_after = index
                .bytes()
                .saturating_add(prev_in_flight.saturating_add(total))
                .saturating_add(self.ballast_bytes());
            (total, evicted, owned_after)
        };
        for (key, size) in evicted_logs {
            log_debug!(None, "cache L2 EVICT key={} freed={}B", key, size);
        }
        let over_after = owned_after.saturating_sub(self.capacity());
        if over_after > 0 {
            self.shrink_ballast(over_after);
        }
        Some((reserved, evicted))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Relaxed)
    }

    pub fn capacity(&self) -> u64 {
        self.capacity.load(Ordering::Relaxed)
    }

    /// 全体 (エントリ + バラスト) の上限。エントリの上限も同じ値にする。
    pub fn set_capacity(&self, bytes: u64) {
        self.capacity.store(bytes, Ordering::Relaxed);
        self.entry_capacity.store(bytes, Ordering::Relaxed);
    }

    /// エントリだけの上限を全体より小さくする (増えた分はバラストだけで埋める)。
    pub fn set_entry_capacity(&self, bytes: u64) {
        self.entry_capacity
            .store(bytes.min(self.capacity()), Ordering::Relaxed);
    }

    pub fn entry_capacity(&self) -> u64 {
        self.entry_capacity.load(Ordering::Relaxed)
    }

    /// (エントリ合計バイト, 件数)
    pub fn usage(&self) -> (u64, usize) {
        let index = self.index.locked();
        (index.bytes(), index.len())
    }

    pub fn ballast_bytes(&self) -> u64 {
        self.ballast_bytes.load(Ordering::Relaxed)
    }

    /// エントリ + 書き込み中 + バラスト (自分がファイルシステムから取っている分)。
    pub fn owned(&self) -> u64 {
        self.usage()
            .0
            .saturating_add(self.in_flight_bytes())
            .saturating_add(self.ballast_bytes())
    }

    /// エントリの上限までの空き (エントリと書き込み中の分を除く)。
    pub fn free_room(&self) -> u64 {
        self.entry_capacity()
            .saturating_sub(self.usage().0)
            .saturating_sub(self.in_flight_bytes())
    }

    /// 直近のプローブ以降の ENOSPC 回数を取り出してリセットする。
    pub fn take_enospc(&self) -> u64 {
        self.enospc.swap(0, Ordering::Relaxed)
    }

    /// 直近のバラスト伸長が失敗したかを取り出してリセットする。
    pub fn take_fill_failed(&self) -> bool {
        self.fill_failed.swap(false, Ordering::Relaxed)
    }

    /// I/O 結果を通過させつつ、ENOSPC を数える。
    pub(crate) fn note_io<T>(&self, r: io::Result<T>) -> io::Result<T> {
        if let Err(e) = &r
            && e.raw_os_error() == Some(ENOSPC)
        {
            self.enospc.fetch_add(1, Ordering::Relaxed);
        }
        r
    }

    pub(crate) fn shard_dir(&self, key: CacheKey) -> PathBuf {
        self.dir.join(format!("{:02x}", key.shard()))
    }

    pub fn path_for(&self, key: CacheKey, validators: bool) -> PathBuf {
        // xx/<32hex>.(v)cache をスタック配列に整形し 1 回の join で済ませる (T46.56)
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut buf = [0u8; 48];
        let shard = key.shard();
        buf[0] = HEX[(shard >> 4) as usize];
        buf[1] = HEX[(shard & 0x0f) as usize];
        buf[2] = std::path::MAIN_SEPARATOR as u8;
        let v = key.0;
        for i in 0..32 {
            buf[3 + i] = HEX[((v >> (124 - i * 4)) & 0x0f) as usize];
        }
        let ext: &[u8] = if validators { b".vcache" } else { b".cache" };
        let len = 35 + ext.len();
        buf[35..len].copy_from_slice(ext);
        let rel = std::str::from_utf8(&buf[..len]).expect("ASCII cache path");
        self.dir.join(rel)
    }

    /// ディレクトリを準備し、既存ファイルからインデックスを復元する。
    /// 失敗したら索引を空にして返す (中途半端な索引で追い出しが走らないように)。
    pub fn init(&self, clock: &AtomicU64, now: u64, max_stale: u64) -> io::Result<ScanReport> {
        let result = self.init_inner(clock, now, max_stale);
        if result.is_err() {
            let mut index = self.index.locked();
            *index = Store::default();
        }
        result
    }

    fn init_inner(&self, clock: &AtomicU64, now: u64, max_stale: u64) -> io::Result<ScanReport> {
        fs::create_dir_all(&self.dir)?;
        for shard in 0..SHARDS {
            fs::create_dir_all(self.dir.join(format!("{:02x}", shard)))?;
        }
        let mut report = ScanReport::default();
        self.scan_root(now, max_stale, &mut report)?;
        {
            let mut index = self.index.locked();
            let mut expiry_order: Option<BTreeSet<(u64, CacheKey)>> = None;
            for shard in 0..SHARDS {
                let dir = self.dir.join(format!("{:02x}", shard));
                self.scan_shard(
                    &dir,
                    &mut index,
                    &mut expiry_order,
                    clock,
                    now,
                    max_stale,
                    &mut report,
                );
            }
            let mut next = u64::MAX;
            for (_, e) in index.iter() {
                next = next.min(e.meta.expires_at);
            }
            self.next_sweep_at.store(next, Ordering::Relaxed);
            self.next_sweep_max_stale.store(0, Ordering::Relaxed);
        }
        self.prepare_ballast();
        self.ready.store(true, Ordering::Relaxed);
        Ok(report)
    }

    /// インデックス上のメタ情報 (`stored_at` は当てにしないこと)。
    pub fn lookup(&self, key: CacheKey) -> Option<Meta> {
        let index = self.index.locked();
        index.get(key).map(|e| e.meta)
    }

    /// インデックス上の (サイズ, メタ情報)。
    pub fn lookup_entry(&self, key: CacheKey) -> Option<(u64, Meta)> {
        let index = self.index.locked();
        index.get(key).map(|e| (e.size, e.meta))
    }

    /// 複数キーの存在確認を 1 回のロックで行う (T45.54)。
    pub fn contains_batch(&self, keys: &[CacheKey]) -> Vec<bool> {
        if keys.is_empty() {
            return Vec::new();
        }
        let index = self.index.locked();
        keys.iter().map(|&k| index.get(k).is_some()).collect()
    }

    /// 最短の期限を記録し、不要な `sweep` スキャンを省く (T45.13)。
    #[inline]
    pub(crate) fn note_expiry(&self, expires_at: u64) {
        self.next_sweep_at.fetch_min(expires_at, Ordering::Relaxed);
    }

    /// 全エントリを消し (ファイルも)、件数を返す。バラストは残す。
    pub fn clear(&self) -> usize {
        let mut index = self.index.locked();
        let mut n = 0;
        while let Some((key, e)) = index.pop_lru() {
            let _ = fs::remove_file(self.path_for(key, e.meta.validators));
            n += 1;
        }
        self.next_sweep_at.store(u64::MAX, Ordering::Relaxed);
        self.next_sweep_max_stale.store(0, Ordering::Relaxed);
        n
    }

    pub fn touch(&self, key: CacheKey, seq: u64) {
        let mut index = self.index.locked();
        index.touch(key, seq);
    }

    /// 索引参照・期限切れ判定・LRU 更新を 1 回のロックで行ってからファイルを開く (T45.53)。
    /// 再検証できない期限切れや破損ファイルはここで削除して `Ok(None)` を返す。
    pub fn open_servable(&self, key: CacheKey, now: u64, seq: u64) -> io::Result<Option<DiskHit>> {
        let indexed = {
            let mut index = self.index.locked();
            let Some(entry) = index.get(key) else {
                return Ok(None);
            };
            if !entry.meta.is_servable(now) {
                let validators = entry.meta.validators;
                index.remove(key);
                let _ = fs::remove_file(self.path_for(key, validators));
                return Ok(None);
            }
            let meta = entry.meta;
            index.touch(key, seq);
            meta
        };
        match self.open_indexed(key, indexed)? {
            Some(hit) if hit.meta.is_servable(now) => Ok(Some(hit)),
            _ => {
                self.remove(key);
                Ok(None)
            }
        }
    }

    /// ファイルを開いてヘッダーを読み、ペイロードの先頭に位置づけて返す。
    /// 有効期限は (再検証で延びている可能性があるので) インデックス側を採用する。
    /// 記録されたペイロード長と実際のサイズが合わなければ壊れているとみなして `Ok(None)`。
    pub fn open(&self, key: CacheKey) -> io::Result<Option<DiskHit>> {
        let Some(indexed) = self.lookup(key) else {
            return Ok(None);
        };
        self.open_indexed(key, indexed)
    }

    fn open_indexed(&self, key: CacheKey, indexed: Meta) -> io::Result<Option<DiskHit>> {
        let path = self.path_for(key, indexed.validators);
        let mut file = File::open(&path)?;
        let Some(h) = format::read_header(&mut file)? else {
            return Ok(None);
        };
        let mut meta = h.meta;
        meta.expires_at = meta.expires_at.max(indexed.expires_at);
        if indexed.stored_at > 0 {
            meta.stored_at = indexed.stored_at;
        }
        let size = file.metadata()?.len().saturating_sub(h.offset as u64);
        if h.payload_len.is_some_and(|n| n != size) {
            log_warn!(
                None,
                "cache L2 entry {} is truncated ({}B of {}B)",
                path.display(),
                size,
                h.payload_len.unwrap_or(0)
            );
            return Ok(None);
        }
        Ok(Some(DiskHit { meta, file, size }))
    }

    /// エントリを消す。ファイルの削除は索引ロックの下で行い、確定直後のファイルを消さないようにする。
    pub fn remove(&self, key: CacheKey) {
        let mut index = self.index.locked();
        let removed = index.remove(key);
        // インデックスに無くても両方の名前を試して消す
        let validators = removed.as_ref().map(|e| e.meta.validators);
        for v in [true, false] {
            if validators.is_none_or(|x| x == v) {
                let _ = fs::remove_file(self.path_for(key, v));
            }
        }
    }

    /// 再検証に成功したので有効期限を延ばす (インデックスと mtime)。
    pub fn refresh(&self, key: CacheKey, stored_at: u64, expires_at: u64, seq: u64) -> bool {
        let validators = {
            let mut index = self.index.locked();
            let Some(e) = index.get_mut(key) else {
                return false;
            };
            e.meta.stored_at = stored_at;
            e.meta.expires_at = expires_at;
            let validators = e.meta.validators;
            index.touch(key, seq);
            validators
        };
        self.note_expiry(expires_at);
        scan::set_expiry_mtime(&self.path_for(key, validators), expires_at);
        true
    }

    /// ストリーミング書き込みを開始する。収まらない・準備できていない場合は `Ok(None)`。
    pub fn begin(
        &self,
        key: CacheKey,
        url: &str,
        meta: Meta,
        seq: u64,
        expected: Option<u64>,
        max_object: u64,
    ) -> io::Result<Option<DiskWriter<'_>>> {
        if !self.is_ready() {
            return Ok(None);
        }
        match DiskWriter::open(self, key, url, meta, seq, expected, max_object) {
            Ok(w) => Ok(Some(w)),
            Err(e) if e.kind() == io::ErrorKind::FileTooLarge => Ok(None),
            Err(e) => self.note_io(Err(e)),
        }
    }

    /// `extra` バイトを (書き込み中の分に加えて) 追加しても上限に収まるよう、
    /// バラスト → LRU の順に空ける。追い出し件数を返す。
    pub(crate) fn make_room(&self, extra: u64) -> usize {
        if !self.is_ready() {
            return 0;
        }
        let capacity = self.capacity();
        if self.ballast_bytes() > 0 {
            let over = self.owned().saturating_add(extra).saturating_sub(capacity);
            if over > 0 {
                self.shrink_ballast(over);
            }
        }
        let entry_capacity = self.entry_capacity();
        let mut evicted = 0;
        loop {
            let mut index = self.index.locked();
            let used = index.bytes().saturating_add(self.in_flight_bytes());
            if used.saturating_add(extra) <= entry_capacity {
                break;
            }
            let Some((key, e)) = index.pop_lru() else {
                break;
            };
            // ファイル削除も索引ロックの下で (確定中の rename と競合させない)
            let _ = fs::remove_file(self.path_for(key, e.meta.validators));
            drop(index);
            evicted += 1;
            log_debug!(None, "cache L2 EVICT key={} freed={}B", key, e.size);
        }
        evicted
    }

    /// 索引の件数上限を超えた分を LRU で追い出す (索引ロックを持って呼ぶ)。
    pub(crate) fn enforce_entry_cap(&self, index: &mut Store<DiskEntry>) -> usize {
        let mut evicted = 0;
        while index.len() > self.max_entries {
            let Some((key, e)) = index.pop_lru() else {
                break;
            };
            let _ = fs::remove_file(self.path_for(key, e.meta.validators));
            evicted += 1;
        }
        evicted
    }

    pub(crate) fn max_entries(&self) -> usize {
        self.max_entries
    }

    pub fn enforce(&self) -> usize {
        self.make_room(0)
    }

    /// 期限切れで再検証できない、または期限から `max_stale` 秒以上経ったエントリを削除する。
    pub fn sweep(&self, now: u64, max_stale: u64) -> usize {
        // 最短の掃除対象時刻より前で、max_stale も短くなっていなければロックを取らずに抜ける (T45.13)
        if now < self.next_sweep_at.load(Ordering::Relaxed)
            && max_stale >= self.next_sweep_max_stale.load(Ordering::Relaxed)
        {
            return 0;
        }
        let mut index = self.index.locked();
        let mut garbage = Vec::new();
        let mut next_due = u64::MAX;
        for (&key, e) in index.iter() {
            if e.meta.is_garbage(now, max_stale) {
                garbage.push(key);
            } else {
                let due = if e.meta.validators {
                    e.meta.expires_at.saturating_add(max_stale)
                } else {
                    e.meta.expires_at
                };
                next_due = next_due.min(due);
            }
        }
        let mut removed = 0;
        for key in garbage {
            if let Some(e) = index.remove(key) {
                let _ = fs::remove_file(self.path_for(key, e.meta.validators));
                removed += 1;
            }
        }
        self.next_sweep_at.store(next_due, Ordering::Relaxed);
        self.next_sweep_max_stale
            .store(max_stale, Ordering::Relaxed);
        removed
    }
}

#[cfg(test)]
mod tests;
