//! メモリ・ディスク予算と安全床の純粋計算 (T46.72 で `probe.rs` から分離)。

use std::sync::atomic::Ordering;

use super::super::budget::{self, MemSnapshot, Snapshot, percent_of};
use super::super::config::{
    DiskQuota, FALLBACK_DISK, FALLBACK_MEM, Limit, MIB, PTERODACTYL_UNKNOWN_QUOTA_DISK,
};
use super::super::margin::Margin;
use super::super::{Cache, Margins};
use super::OTHERS_SLOW_SECS;
use crate::sync::LockExt;
use crate::sysinfo::{self, FsInfo};
use crate::{log_debug, log_info, log_warn};

/// カーネル床: `vm.min_free_kbytes` のこの倍を空けておく。
pub(super) const MIN_FREE_MULTIPLIER: u64 = 4;
/// 床の絶対量 (ただし全体の 1/10 を超えない)。
pub(super) const MEM_FLOOR: u64 = 64 * MIB;
pub(super) const DISK_FLOOR: u64 = 256 * MIB;
/// 圧迫時の最初のバックオフ (全体に対する %)。
pub(super) const BACKOFF_PERCENT: u8 = 5;

/// 「全体の 1%」と「絶対量 (ただし全体の 1/10 まで)」の大きい方。小さな資源で床が全部を食わないようにする。
pub(super) fn floor_for(total: u64, absolute: u64) -> u64 {
    (total / 100).max(absolute.min(total / 10))
}

/// メモリ層の予算の決め ([`mem_budget_for`] の戻り値。T34.81)。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct MemBudget {
    /// 上限 (バイト)
    pub(super) cap: u64,
    /// ホスト全体に対して空けておく量 (`/status` の `mem_keep_free`)
    pub(super) keep_free: u64,
    /// 最も厳しい cgroup に対して空けておく量 (無ければ 0)
    pub(super) cgroup_keep_free: u64,
    /// 起動ログに添える (何の使用率か, %)
    pub(super) detail: (&'static str, f64),
}

/// `auto` のメモリ層の予算を、測った値とマージンから決める (I/O もログも無い。T34.81)。
///
/// マージンは観測で動くので `&mut` で受ける: ホストの PSI はホスト側のマージンにだけ、
/// cgroup の PSI は cgroup 側にだけ効かせる (cgroup に PSI が無ければホストの PSI を見る)。
pub(super) fn mem_budget_for(
    m: &MemSnapshot,
    owned: u64,
    percent: u8,
    margins: &mut Margins,
    now: u64,
) -> MemBudget {
    // 最も厳しい cgroup (コンテナならこれが効く)
    let cg = m.cgroups.iter().min_by_key(|c| c.limit).copied();
    margins.host.observe(m.used().saturating_sub(owned), now);
    if let Some(cg) = cg {
        // 取り返せるファイルの頁は使用に数えない (T43.0。予算の式と同じ量を見る)
        margins
            .cgroup
            .observe(cg.unreclaimable.saturating_sub(owned), now);
    }
    // ホストの PSI はホスト側のマージンにだけ、cgroup の PSI は cgroup 側にだけ効かせる
    if m.host_pressure() {
        margins
            .host
            .on_pressure(percent_of(m.total, BACKOFF_PERCENT), m.total, now);
    } else {
        margins.host.on_calm(now);
    }
    if let Some(cg) = cg {
        if m.cgroup_pressure().unwrap_or_else(|| m.host_pressure()) {
            margins
                .cgroup
                .on_pressure(percent_of(cg.limit, BACKOFF_PERCENT), cg.limit, now);
        } else {
            margins.cgroup.on_calm(now);
        }
    }
    let host_floor =
        (m.min_free.saturating_mul(MIN_FREE_MULTIPLIER)).max(floor_for(m.total, MEM_FLOOR));
    let host_keep = margins.host.keep_free(host_floor, m.active_file);
    let cg_keep = cg.map_or(0, |cg| {
        margins.cgroup.keep_free(floor_for(cg.limit, MEM_FLOOR), 0)
    });
    let detail = match cg {
        Some(cg) => (
            "container memory",
            cg.unreclaimable as f64 * 100.0 / cg.limit.max(1) as f64,
        ),
        None => ("system memory", m.used_percent()),
    };
    MemBudget {
        cap: budget::mem_budget(owned, m, percent, host_keep, cg_keep),
        keep_free: host_keep,
        cgroup_keep_free: cg_keep,
        detail,
    }
}

/// ディスク層の予算の決め ([`disk_budget_for`] の戻り値。T34.81)。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct DiskBudget {
    /// 上限 (バイト)
    pub(super) cap: u64,
    /// 空けておく量 (`/status` の `disk_keep_free`)
    pub(super) keep_free: u64,
    /// 起動ログに添える「何の使用率か」
    pub(super) what: &'static str,
}

/// `auto` のディスク層の予算を、測った値とマージンから決める (I/O もログも無い。T34.81)。
///
/// `f` は分母にするファイルシステム (割当があれば割当で計算した値)、`real` は割当で
/// 計算しているときの実際のファイルシステム (その空きは超えられない)。`enospc` は
/// 前回からキャッシュの書き込みが ENOSPC に当たったか。
#[allow(clippy::too_many_arguments)]
pub(super) fn disk_budget_for(
    f: &FsInfo,
    real: Option<&FsInfo>,
    owned: u64,
    percent: u8,
    enospc: bool,
    quota: DiskQuota,
    margin: &mut Margin,
    now: u64,
) -> DiskBudget {
    margin.observe(f.used.saturating_sub(owned), now);
    let floor = floor_for(f.total, DISK_FLOOR);
    if enospc {
        margin.on_pressure(
            percent_of(f.total, BACKOFF_PERCENT).max(floor),
            f.total,
            now,
        );
    } else {
        margin.on_calm(now);
    }
    let keep = margin.keep_free(floor, 0);
    let what = match quota {
        DiskQuota::Fixed(_) | DiskQuota::Auto => "disk quota",
        _ => "filesystem",
    };
    let mut cap = budget::disk_budget(owned, f, percent, keep);
    // 割当で計算していても、実際のファイルシステムの空きは超えられない。
    // 実 FS 側はクォータ由来の変動幅・バックオフを混ぜず安全床のみで判定する (T45.55)
    if let Some(real) = real {
        let real_keep = floor_for(real.total, DISK_FLOOR);
        cap = cap.min(budget::disk_budget(owned, real, percent, real_keep));
    }
    DiskBudget {
        cap,
        keep_free: keep,
        what,
    }
}

impl Cache {
    /// メモリ層の上限を決める (`auto` で測れなければ固定の上限と 1 回だけの警告)。
    pub(super) fn decide_mem(
        &self,
        snap: &mut Snapshot,
        margins: &mut Margins,
        now: u64,
    ) -> (u64, Option<(&'static str, f64)>) {
        match self.cfg.mem_limit {
            Limit::Fixed(b) => (b, None),
            Limit::Auto { percent } => match &snap.mem {
                Some(m) => {
                    let b = mem_budget_for(m, self.mem.owned(), percent, margins, now);
                    snap.mem_keep_free = b.keep_free;
                    snap.cgroup_keep_free = b.cgroup_keep_free;
                    (b.cap, Some(b.detail))
                }
                None => {
                    if !self.mem_fallback_warned.swap(true, Ordering::Relaxed) {
                        log_warn!(
                            None,
                            "memory usage is not measurable here; memory cache fixed at {} MiB",
                            FALLBACK_MEM / MIB
                        );
                    }
                    (FALLBACK_MEM, None)
                }
            },
        }
    }

    /// ディスク層の上限 (と、割当の探索中なら実データの上限) を決める。
    pub(super) fn decide_disk(
        &self,
        snap: &mut Snapshot,
        margins: &mut Margins,
        unknown_quota: bool,
        has_quota: bool,
        enospc: u64,
        now: u64,
    ) -> (u64, Option<u64>, Option<(&'static str, f64)>) {
        if !self.disk.is_ready() {
            return (0, None, None);
        }
        if unknown_quota {
            return self.decide_probed_disk();
        }
        let percent = match self.cfg.disk_limit {
            Limit::Fixed(b) => return (b, None, None),
            Limit::Auto { percent } => percent,
        };
        let Some(f) = &snap.fs else {
            if !self.disk_fallback_warned.swap(true, Ordering::Relaxed) {
                log_warn!(
                    None,
                    "filesystem usage is not measurable here; disk cache fixed at {} MiB",
                    FALLBACK_DISK / MIB
                );
            }
            return (FALLBACK_DISK, None, None);
        };
        let real = if has_quota {
            sysinfo::fs_info(self.disk.dir())
        } else {
            None
        };
        if let Some(real) = &real {
            let prev = self.fs_used.swap(real.used.max(1), Ordering::Relaxed);
            if prev != 0 && real.used > prev {
                self.fs_grown.fetch_add(real.used - prev, Ordering::Relaxed);
            }
        }
        let b = disk_budget_for(
            f,
            real.as_ref(),
            self.disk.owned(),
            percent,
            enospc > 0,
            self.quota,
            &mut margins.disk,
            now,
        );
        if enospc > 0 {
            self.disk_enospc_seen.store(true, Ordering::Relaxed);
            self.others_hurry_until
                .store(now.saturating_add(OTHERS_SLOW_SECS), Ordering::Relaxed);
            log_info!(
                None,
                "disk is full ({} ENOSPC on cache writes): backing off",
                enospc
            );
        }
        snap.disk_keep_free = b.keep_free;
        (b.cap, None, Some((b.what, f.used_percent())))
    }

    /// 割当が分からない Pterodactyl での上限 (探索中ならその結果、無ければ固定の小さな上限)。
    pub(super) fn decide_probed_disk(&self) -> (u64, Option<u64>, Option<(&'static str, f64)>) {
        let mut probe = self.disk_probe.locked();
        let Some(pr) = probe.as_mut() else {
            return (PTERODACTYL_UNKNOWN_QUOTA_DISK, None, None);
        };
        let (confirmed, mut cap) =
            pr.tick(self.now(), self.disk.owned(), self.disk.take_fill_failed());
        if let Some(real) = sysinfo::fs_info(self.disk.dir()) {
            let real_keep = floor_for(real.total, DISK_FLOOR);
            cap = cap.min(budget::disk_budget(
                self.disk.owned(),
                &real,
                100,
                real_keep,
            ));
        }
        (cap, Some(confirmed), Some(("probed allocation", 0.0)))
    }

    /// メモリ圧迫の有無を返し、圧迫に入ったときだけ 1 回ログに出す。
    pub(super) fn note_pressure(&self, snap: &Snapshot) -> bool {
        let pressure = snap.mem.as_ref().is_some_and(|m| m.under_pressure());
        if pressure {
            if !self.pressure_logged.swap(true, Ordering::Relaxed) {
                let p = snap.mem.as_ref().and_then(|m| m.max_pressure());
                log_info!(
                    None,
                    "memory pressure detected (PSI some={:.1}% full={:.1}%): releasing reservations",
                    p.map_or(0.0, |p| p.some_avg10),
                    p.map_or(0.0, |p| p.full_avg10)
                );
            }
        } else {
            self.pressure_logged.store(false, Ordering::Relaxed);
        }
        pressure
    }

    pub(super) fn announce(&self, tier: &str, old: u64, new: u64, usage: Option<(&str, f64)>) {
        if old == new {
            return;
        }
        let diff = old.abs_diff(new);
        let significant = old == 0 || (diff * 20 > old && diff >= 64 * MIB);
        let detail = usage
            .map(|(what, pct)| {
                if pct > 0.0 {
                    format!(" ({} {:.1}% used)", what, pct)
                } else {
                    format!(" ({})", what)
                }
            })
            .unwrap_or_default();
        let msg = format!(
            "{} cache budget: {} MiB -> {} MiB{}",
            tier,
            old / MIB,
            new / MIB,
            detail
        );
        if significant {
            log_info!(None, "{}", msg);
        } else {
            log_debug!(None, "{}", msg);
        }
    }
}
