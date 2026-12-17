//! バックグラウンドのプローブ。
//!
//! 一定間隔でシステム使用量を測り直し、動的マージン ([`super::margin`]) を更新して予算を
//! 決め、超過分の追い出し・期限切れの掃除・バラストの伸長を行う。スレッドは
//! `Weak<Cache>` しか持たないので、`Cache` が破棄されれば自然に終了する。

mod budget_calc;

use crate::sync::LockExt;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use super::Cache;
use super::budget::{self, Probe};
use super::config::{DiskQuota, MIB, Reserve};
use crate::sysinfo;
use crate::{log_debug, log_info};

/// 期限切れ掃除の間隔 (秒)。
const SWEEP_INTERVAL_SECS: u64 = 30;
/// quota モードで割当ディレクトリ内の他者使用量を測り直す、短いほうの間隔 (秒)。
///
/// 測り直しは割当の下のファイルを全部 stat する (tokyo で 1 回およそ 10 ms、
/// 手元の 5,000 ファイルで 10.7 ms)。毎分たどると cache-probe の CPU の 7 割がこれになる
/// (T32.20) ので、ふだんは [`OTHERS_SLOW_SECS`] (低利用・書込増分 0 の間は [`OTHERS_IDLE_SECS`])
/// ごとにし、**割当に近い ([`OTHERS_NEAR_PERCENT`] 以上) か ENOSPC の後だけ**この間隔に戻す。
const OTHERS_INTERVAL_SECS: u64 = 60;
/// 割当から遠いときの測り直しの間隔 (秒。T32.20)。
const OTHERS_SLOW_SECS: u64 = 600;
/// 低利用 (`disk_used_percent < 60%` かつ `stores` 増分 0) 時の他者走査間隔 (秒。T46.14)。
const OTHERS_IDLE_SECS: u64 = 1_800;
/// [`OTHERS_IDLE_SECS`] を適用する割当使用率の上限 (%。T46.14)。
const OTHERS_LOW_PERCENT: u64 = 60;
/// 「割当に近い」とみなす使用率 (%)。自分以外 + 前回から増えたファイルシステムの使用量 + 自分 (T32.20)。
const OTHERS_NEAR_PERCENT: u64 = 80;
/// 圧迫を検知したあと、バラストの再確保を控える時間 (秒)。
const PRESSURE_BACKOFF_SECS: u64 = 60;
/// これ以上まとめて確保したときは info ログに出す。
const ANNOUNCE_RESERVE_BYTES: u64 = 256 * MIB;
/// 段階化した先行確保が「実使用量の何倍まで」抱えてよいか (T12.5)。
const STAGED_MULTIPLIER: u64 = 2;
/// ディスク層が冷えている (実データ 1 MiB 未満かつ `hits_disk == 0`) 間の段階化バラスト抑制閾値 (T46.14)。
const STAGED_COLD_DISK_MIN_BYTES: u64 = MIB;
/// メモリ層が低使用率でメモリ圧迫も無いときのプローブ間隔 (T44.7・T45.0)。
const IDLE_PROBE_INTERVAL: Duration = Duration::from_secs(30);
/// 圧迫が無いときに [`IDLE_PROBE_INTERVAL`] へ緩めるメモリキャッシュ使用率の上限 (%。T45.0)。
const IDLE_MEM_UTIL_PERCENT: u64 = 10;
/// 固定裏スレッドのスタックサイズ (T46.16)。
const PROBE_STACK_SIZE: usize = 512 * 1024;

pub fn spawn(cache: &Arc<Cache>) -> Option<JoinHandle<()>> {
    let interval = cache.config().probe_interval;
    if !cache.enabled() || interval.is_zero() {
        return None;
    }
    let weak: Weak<Cache> = Arc::downgrade(cache);
    thread::Builder::new()
        .name("cache-probe".into())
        .stack_size(PROBE_STACK_SIZE)
        .spawn(move || {
            loop {
                let wait = match weak.upgrade() {
                    Some(c) => c.probe_tick_inner(),
                    None => break,
                };
                thread::sleep(wait);
            }
        })
        .ok()
}

/// 次のプローブまでの待ち時間を決める (T44.7・T45.0)。
///
/// メモリ層が低使用率 (`mem_used == 0` または予算の [`IDLE_MEM_UTIL_PERCENT`]% 以下、かつバラスト 0)
/// で、メモリ圧迫もディスクの割当探索も無いときは [`IDLE_PROBE_INTERVAL`] (30 秒、設定がそれより
/// 長ければ設定値) まで緩め、使用率が閾値を超えるか圧迫を検知したら `base` (既定 5 秒) へ即座に戻す。
fn next_probe_interval(
    base: Duration,
    mem_used: u64,
    mem_limit: u64,
    mem_ballast: u64,
    under_pressure: bool,
    disk_probing: bool,
) -> Duration {
    let low_usage = mem_used == 0
        || (mem_limit > 0
            && mem_used.saturating_mul(100) <= mem_limit.saturating_mul(IDLE_MEM_UTIL_PERCENT));
    if low_usage && mem_ballast == 0 && !under_pressure && !disk_probing {
        base.max(IDLE_PROBE_INTERVAL)
    } else {
        base
    }
}

/// 低利用 (`< 60%` かつ `stores` 増分 0) 時は 1,800 秒へ延長し、通常時は 600 秒にする (T46.14)。
fn others_slow_secs(estimate: u64, quota: u64, stores_delta: u64) -> u64 {
    if stores_delta == 0
        && quota > 0
        && estimate.saturating_mul(100) < quota.saturating_mul(OTHERS_LOW_PERCENT)
    {
        OTHERS_IDLE_SECS
    } else {
        OTHERS_SLOW_SECS
    }
}

/// 自分以外の使用量を測り直す時期か (T32.20・T45.46・T46.14)。`since` は前回から経った秒数、
/// `fast` / `slow` は短い / 長い間隔 (秒)、`hurry` は ENOSPC の後、
/// `estimate` は悲観的に見積もった割当の使用量。
fn others_due_at(since: u64, fast: u64, slow: u64, hurry: bool, estimate: u64, quota: u64) -> bool {
    if since >= slow {
        return true;
    }
    if since < fast {
        return false;
    }
    hurry || estimate.saturating_mul(100) >= quota.saturating_mul(OTHERS_NEAR_PERCENT)
}

/// ディスク層が抱えてよい合計 (エントリ + バラスト) の上限 (T12.5・T46.14)。
///
/// 実データが 1 MiB 未満かつ `hits_disk == 0` の冷えた状態では余分なバラストを抱えず `used` に抑える。
fn disk_reserve_ceiling(
    reserve: Reserve,
    used: u64,
    stores: u64,
    hits_disk: u64,
    probing: bool,
) -> u64 {
    match reserve {
        Reserve::Off => 0,
        Reserve::Eager => u64::MAX,
        Reserve::Staged if probing => u64::MAX,
        Reserve::Staged => {
            if stores == 0 {
                0
            } else if used < STAGED_COLD_DISK_MIN_BYTES && hits_disk == 0 {
                used
            } else {
                used.saturating_mul(STAGED_MULTIPLIER)
            }
        }
    }
}

impl Cache {
    /// 1 回分のプローブ処理。`new()` の直後とバックグラウンドスレッドから呼ばれる。
    pub fn probe_tick(&self) {
        let _ = self.probe_tick_inner();
    }

    /// 1 回分のプローブ処理を行い、次回までの適応的な待ち時間を返す (T44.7・T45.46)。
    fn probe_tick_inner(&self) -> Duration {
        if !self.cfg.enabled {
            return self.cfg.probe_interval;
        }
        let now = self.now();
        if self.others_due(now) {
            self.refresh_other_disk_usage();
        }

        let pressure = self.refresh_budget();
        // 段階化 (既定) では上限が実使用量から決まるので、使用量が減れば先にバラストを返す
        let mem_ceiling = self.reserve_ceiling(self.mem.usage().0, false);
        let disk_ceiling = disk_reserve_ceiling(
            self.cfg.reserve,
            self.disk.usage().0,
            self.counters.stores.load(Ordering::Relaxed),
            self.counters.hits_disk.load(Ordering::Relaxed),
            self.disk_probing(),
        );
        self.mem
            .release_ballast(self.mem.held(), self.mem.capacity().min(mem_ceiling));
        self.disk.release_ballast_to(disk_ceiling);
        // 予算で追い出したら理由を残す (T32.7。中身は `ops.rs`)
        let evicted = self.enforce_budget();
        self.count_evictions(evicted);

        let last_sweep = self.last_sweep_at.load(Ordering::Relaxed);
        if now.saturating_sub(last_sweep) >= SWEEP_INTERVAL_SECS {
            self.last_sweep_at.store(now, Ordering::Relaxed);
            let max_stale = self.cfg.max_stale.as_secs();
            let n = self.mem.sweep(now, max_stale) + self.disk.sweep(now, max_stale);
            if n > 0 {
                log_debug!(None, "cache sweep: removed {} expired entries", n);
            }
        }

        let enospc = self.disk_enospc_seen.swap(false, Ordering::Relaxed);
        if pressure || enospc {
            self.backoff_until
                .store(now.saturating_add(PRESSURE_BACKOFF_SECS), Ordering::Relaxed);
        }
        if self.cfg.reserve.is_on() && now >= self.backoff_until.load(Ordering::Relaxed) {
            let m = self.mem.fill_ballast(mem_ceiling);
            let d = self.disk.fill_ballast(disk_ceiling);
            if m + d > 0 {
                let msg = format!(
                    "reserved +{} MiB memory / +{} MiB disk (ballast now {} MiB / {} MiB)",
                    m / MIB,
                    d / MIB,
                    self.mem.ballast_bytes() / MIB,
                    self.disk.ballast_bytes() / MIB
                );
                if m + d >= ANNOUNCE_RESERVE_BYTES {
                    log_info!(None, "{}", msg);
                } else {
                    log_debug!(None, "{}", msg);
                }
            }
        }
        next_probe_interval(
            self.cfg.probe_interval,
            self.mem.usage().0,
            self.mem.capacity(),
            self.mem.ballast_bytes(),
            pressure || enospc,
            self.disk_probing(),
        )
    }

    /// 割当の探索中か (ディスクのバラストで Wings の上限を探っている最中は段階化しない)。
    fn disk_probing(&self) -> bool {
        self.disk_probe.locked().is_some()
    }

    /// この層が抱えてよい合計 (エントリ + バラスト) の上限。
    ///
    /// **使われるまで確保しない** (T12.5): 1 件も保存していない間は 0 で、保存が始まったら
    /// 実使用量の [`STAGED_MULTIPLIER`] 倍まで。
    fn reserve_ceiling(&self, used: u64, probing: bool) -> u64 {
        match self.cfg.reserve {
            Reserve::Off => 0,
            Reserve::Eager => u64::MAX,
            Reserve::Staged if probing => u64::MAX,
            Reserve::Staged => {
                if self.counters.stores.load(Ordering::Relaxed) == 0 {
                    0
                } else {
                    used.saturating_mul(STAGED_MULTIPLIER)
                }
            }
        }
    }

    /// このティックで自分以外の使用量を測り直すか (T32.20・T46.14)。
    fn others_due(&self, now: u64) -> bool {
        let DiskQuota::Fixed(quota) = self.quota else {
            return false;
        };
        let since = now.saturating_sub(self.others_walked_at.load(Ordering::Relaxed));
        let grown = self.fs_grown.load(Ordering::Relaxed);
        let estimate = self
            .other_disk_usage
            .load(Ordering::Relaxed)
            .saturating_add(grown)
            .saturating_add(self.disk.owned());
        let stores_delta = self
            .counters
            .stores
            .load(Ordering::Relaxed)
            .saturating_sub(self.others_walked_stores.load(Ordering::Relaxed));
        let slow = others_slow_secs(estimate, quota, stores_delta);
        others_due_at(
            since,
            OTHERS_INTERVAL_SECS,
            slow,
            now < self.others_hurry_until.load(Ordering::Relaxed),
            estimate,
            quota,
        )
    }

    /// quota モードで、割当ディレクトリ内の自分以外の使用量を測り直す。
    pub(super) fn refresh_other_disk_usage(&self) {
        if !matches!(self.quota, DiskQuota::Fixed(_)) {
            return;
        }
        let others = sysinfo::dir_size_excluding(self.quota_root(), self.disk.dir());
        self.other_disk_usage.store(others, Ordering::Relaxed);
        // 次の見積もりの起点 (T32.20)。測れなければ 0 (= 増えたぶんを足さない)
        let fs_used = sysinfo::fs_info(self.disk.dir()).map_or(0, |f| f.used);
        self.fs_used.store(fs_used, Ordering::Relaxed);
        self.fs_grown.store(0, Ordering::Relaxed);
        self.others_walked_stores.store(
            self.counters.stores.load(Ordering::Relaxed),
            Ordering::Relaxed,
        );
        self.others_walked_at.store(self.now(), Ordering::Relaxed);
    }

    /// Pterodactyl の上で、ディスクの割当が分からないまま `auto` で動いているか。
    pub(super) fn quota_unknown_on_pterodactyl(&self) -> bool {
        self.cfg.pterodactyl && self.cfg.disk_limit.is_auto() && !self.quota.is_known()
    }

    /// システム使用量を測り直し、マージンと両層の上限を更新する。戻り値はメモリ圧迫の有無。
    pub fn refresh_budget(&self) -> bool {
        let quota = match self.quota {
            DiskQuota::Fixed(q) => Some((q, self.other_disk_usage.load(Ordering::Relaxed))),
            _ => None,
        };
        let unknown_quota = self.quota_unknown_on_pterodactyl();
        let want_fs = self.cfg.disk_limit.is_auto() && self.disk.is_ready() && !unknown_quota;
        let probe_dir = if self.quota == DiskQuota::Auto {
            self.quota_root()
        } else {
            self.disk.dir()
        };
        let mut snap = budget::take(&Probe {
            dir: probe_dir,
            want_mem: self.cfg.mem_limit.is_auto(),
            want_fs,
            mem_alloc: self.cfg.mem_alloc,
            quota,
            owned_disk: self.disk.owned(),
        });
        let enospc = self.disk.take_enospc();

        let now = self.now();
        let mut margins = self.margins.locked();
        let (mem_cap, mem_detail) = self.decide_mem(&mut snap, &mut margins, now);
        let (disk_cap, entry_cap, disk_detail) = self.decide_disk(
            &mut snap,
            &mut margins,
            unknown_quota,
            quota.is_some(),
            enospc,
            now,
        );
        drop(margins);

        self.announce("memory", self.mem.capacity(), mem_cap, mem_detail);
        self.announce("disk", self.disk.capacity(), disk_cap, disk_detail);
        self.mem.set_capacity(mem_cap);
        self.disk.set_capacity(disk_cap);
        if let Some(e) = entry_cap {
            self.disk.set_entry_capacity(e);
        }
        let pressure = self.note_pressure(&snap);
        *self.snapshot.locked() = snap;
        pressure
    }
}

#[cfg(test)]
mod tests;
