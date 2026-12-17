//! 自動モードの予算計算とシステム使用量のスナップショット。
//!
//! ```text
//! 予算 = 自分が保持しているバイト数 + (目標使用量 − 現在の使用量)
//! ```
//!
//! 「現在の使用量」には自分の保持分 (エントリ + バラスト) も含まれるので、
//! 他プロセスの増減がそのまま予算の伸縮になる。cgroup 制限がある場合は
//! その階層ごとに同じ計算をして最小を取る。PSI でメモリ圧迫が観測されたら
//! さらに全体の 5% を返して「固まらない」側に倒す。
//!
//! cgroup の「現在の使用量」は、カーネルが OOM の前に取り返せるファイルの頁を除いた
//! [`CgroupMem::unreclaimable`] を使う (T43.0。ディスクのキャッシュのページキャッシュで予算が潰れないように)。
//!
//! 目標使用量は「全体 − 安全マージン (keep_free)」。マージンは [`super::margin`] が
//! 観測から動的に決める。`percent` はその上に掛ける任意のキャップ (100 = 無し)。

use std::path::Path;

use crate::sysinfo::{self, CgroupMem, FsInfo, MemPressure};

/// この値以上の PSI avg10 (%) を圧迫とみなす。
pub(crate) const PRESSURE_SOME_AVG10: f64 = 20.0;
pub(crate) const PRESSURE_FULL_AVG10: f64 = 5.0;

#[derive(Debug, Clone, PartialEq)]
pub struct MemSnapshot {
    pub total: u64,
    pub available: u64,
    /// 他者が実際に使っている (活性な) ページキャッシュ。奪うと性能が落ちる
    pub active_file: u64,
    /// カーネルが確保しておきたい最低限の空き (`vm.min_free_kbytes`)
    pub min_free: u64,
    pub cgroups: Vec<CgroupMem>,
    pub pressure: Option<MemPressure>,
}

impl MemSnapshot {
    pub fn used(&self) -> u64 {
        self.total.saturating_sub(self.available)
    }

    pub fn used_percent(&self) -> f64 {
        if self.total == 0 {
            0.0
        } else {
            self.used() as f64 * 100.0 / self.total as f64
        }
    }

    /// ホスト全体の PSI が閾値を超えているか。
    pub fn host_pressure(&self) -> bool {
        self.pressure.as_ref().is_some_and(is_hot)
    }

    /// 最も厳しい cgroup の PSI (無ければ `None`)。
    pub fn cgroup_pressure(&self) -> Option<bool> {
        self.cgroups
            .iter()
            .min_by_key(|c| c.limit)
            .and_then(|c| c.pressure.as_ref())
            .map(is_hot)
    }

    /// 実際に効く圧迫。cgroup 制限が効いているコンテナでは、ホスト全体の PSI は隣のコンテナの
    /// 影響を受けるので、自分の cgroup の PSI があればそれだけを見る。
    pub fn under_pressure(&self) -> bool {
        if self.cgroups.is_empty() {
            return self.host_pressure();
        }
        self.cgroup_pressure()
            .unwrap_or_else(|| self.host_pressure())
    }

    /// 最も強い圧迫値 (ログ用)。`is_hot` (閾値超過) を優先し、次に閾値比で比較する (T46.58)。
    pub fn max_pressure(&self) -> Option<MemPressure> {
        let ratio = |p: &MemPressure| {
            (p.some_avg10 / PRESSURE_SOME_AVG10).max(p.full_avg10 / PRESSURE_FULL_AVG10)
        };
        std::iter::once(self.pressure)
            .chain(self.cgroups.iter().map(|c| c.pressure))
            .flatten()
            .max_by(|a, b| {
                is_hot(a)
                    .cmp(&is_hot(b))
                    .then_with(|| ratio(a).total_cmp(&ratio(b)))
                    .then_with(|| a.full_avg10.total_cmp(&b.full_avg10))
                    .then_with(|| a.some_avg10.total_cmp(&b.some_avg10))
            })
    }

    /// 最も厳しい cgroup 制限 (あれば)。
    pub fn cgroup_limit(&self) -> Option<u64> {
        self.cgroups.iter().map(|c| c.limit).min()
    }

    /// 最も厳しい cgroup の使用量 (あれば。Docker / Wings の表示と同じ「usage − inactive_file」)。
    pub fn cgroup_usage(&self) -> Option<u64> {
        self.strictest_cgroup().map(|c| c.usage)
    }

    /// 最も厳しい cgroup の、取り返せない使用量 (あれば。予算はこれで決める。T43.0)。
    pub fn cgroup_unreclaimable(&self) -> Option<u64> {
        self.strictest_cgroup().map(|c| c.unreclaimable)
    }

    fn strictest_cgroup(&self) -> Option<&CgroupMem> {
        self.cgroups.iter().min_by_key(|c| c.limit)
    }
}

fn is_hot(p: &MemPressure) -> bool {
    p.some_avg10 >= PRESSURE_SOME_AVG10 || p.full_avg10 >= PRESSURE_FULL_AVG10
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub taken_at: u64,
    pub mem: Option<MemSnapshot>,
    pub fs: Option<FsInfo>,
    pub rss: Option<u64>,
    /// プローブが決めた安全マージン (バイト)
    pub mem_keep_free: u64,
    pub cgroup_keep_free: u64,
    pub disk_keep_free: u64,
}

/// 測定に必要な入力。
pub struct Probe<'a> {
    pub dir: &'a Path,
    pub want_mem: bool,
    pub want_fs: bool,
    /// コンテナのメモリ割当 (`SERVER_MEMORY`)。cgroup と同じ扱いで上限に加える。
    pub mem_alloc: Option<u64>,
    /// (ディスク割当, 割当ディレクトリ内の自分以外の使用量)。指定時は statvfs を使わない。
    pub quota: Option<(u64, u64)>,
    /// 自分が現在ディスクに保持しているバイト数 (エントリ + バラスト)。
    pub owned_disk: u64,
}

/// 現在のシステム使用量を測る。不要な層の情報は読まない。
pub fn take(p: &Probe<'_>) -> Snapshot {
    let rss = sysinfo::process_rss();
    let mem = if p.want_mem {
        sysinfo::mem_info().map(|m| {
            let mut cgroups = sysinfo::cgroup_mem_limits();
            if let Some(limit) = p.mem_alloc {
                push_mem_alloc(&mut cgroups, limit, rss);
            }
            MemSnapshot {
                total: m.total,
                available: m.available,
                active_file: m.active_file,
                min_free: sysinfo::min_free_bytes().unwrap_or(0),
                cgroups,
                pressure: sysinfo::mem_pressure(),
            }
        })
    } else {
        None
    };
    let fs = if !p.want_fs {
        None
    } else if let Some((quota, others)) = p.quota {
        let used = others.saturating_add(p.owned_disk);
        Some(FsInfo {
            total: quota,
            used,
            available: quota.saturating_sub(used),
        })
    } else {
        sysinfo::fs_info(p.dir)
    };
    Snapshot {
        taken_at: crate::clock::now_epoch(),
        mem,
        fs,
        rss,
        mem_keep_free: 0,
        cgroup_keep_free: 0,
        disk_keep_free: 0,
    }
}

/// `SERVER_MEMORY` の合成エントリを加える。cgroup が読めていれば使用量と PSI を引き継ぎ、
/// 読めなければ自プロセスの RSS を使う (T44.3)。
fn push_mem_alloc(cgroups: &mut Vec<CgroupMem>, limit: u64, rss: Option<u64>) {
    let first = cgroups.first();
    let usage = first.map(|c| c.usage).or(rss).unwrap_or(0);
    let unreclaimable = first.map(|c| c.unreclaimable).or(rss).unwrap_or(0);
    let pressure = first.and_then(|c| c.pressure);
    cgroups.push(CgroupMem {
        limit,
        usage,
        unreclaimable,
        pressure,
    });
}

pub fn percent_of(total: u64, percent: u8) -> u64 {
    (total as u128 * percent as u128 / 100) as u64
}

/// 目標使用量 (バイト): 空きを `keep_free` だけ残した量。`percent` % を超えない。
pub(crate) fn target_bytes(total: u64, percent: u8, keep_free: u64) -> u64 {
    percent_of(total, percent).min(total.saturating_sub(keep_free))
}

fn apply(owned: u64, headroom: i128) -> u64 {
    (owned as i128 + headroom).clamp(0, u64::MAX as i128) as u64
}

/// メモリ層の予算 (バイト)。`owned` は現在保持しているエントリ + バラストの合計。
/// `host_keep_free` はホスト全体に、`cg_keep_free` は各 cgroup 制限に対するマージン。
pub fn mem_budget(
    owned: u64,
    m: &MemSnapshot,
    percent: u8,
    host_keep_free: u64,
    cg_keep_free: u64,
) -> u64 {
    let mut headroom = target_bytes(m.total, percent, host_keep_free) as i128 - m.used() as i128;
    for cg in &m.cgroups {
        // 取り返せるファイルの頁は使用に数えない (T43.0)
        let h = target_bytes(cg.limit, percent, cg_keep_free) as i128 - cg.unreclaimable as i128;
        headroom = headroom.min(h);
    }
    apply(owned, headroom)
}

/// ディスク層の予算 (バイト)。`owned` は現在のエントリ + バラストの合計。
pub fn disk_budget(owned: u64, f: &FsInfo, percent: u8, keep_free: u64) -> u64 {
    apply(
        owned,
        target_bytes(f.total, percent, keep_free) as i128 - f.used as i128,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;

    fn snap(total: u64, available: u64) -> MemSnapshot {
        MemSnapshot {
            total,
            available,
            active_file: 0,
            min_free: 0,
            cgroups: Vec::new(),
            pressure: None,
        }
    }

    #[test]
    fn budget_grows_into_headroom_and_shrinks_under_others() {
        // 10 GiB 中 4 GiB 使用 (うち 1 GiB は自分) → 目標 9 GiB まで残り 5 GiB + 自分の 1 GiB
        let b = mem_budget(GIB, &snap(10 * GIB, 6 * GIB), 90, 0, 0);
        assert_eq!(b, 6 * GIB);
        // 他プロセスが増えて使用 9.5 GiB → 予算は自分の保持分より小さくなる (縮退)
        let b = mem_budget(GIB, &snap(10 * GIB, GIB / 2), 90, 0, 0);
        assert_eq!(b, GIB / 2);
        // さらに悪化しても 0 で止まる
        assert_eq!(mem_budget(GIB, &snap(10 * GIB, 0), 90, 0, 0), 0);
        assert_eq!(percent_of(u64::MAX, 100), u64::MAX);
    }

    #[test]
    fn dynamic_margin_replaces_percent_when_cap_is_off() {
        // キャップ無し (100%): 全体 − マージン
        assert_eq!(target_bytes(64 * GIB, 100, 2 * GIB), 62 * GIB);
        // キャップ 90% はマージンより厳しければ効く
        assert_eq!(
            target_bytes(64 * GIB, 90, 2 * GIB),
            percent_of(64 * GIB, 90)
        );
        assert_eq!(target_bytes(GIB, 100, 2 * GIB), 0);
        let b = mem_budget(0, &snap(64 * GIB, 40 * GIB), 100, 2 * GIB, 0);
        assert_eq!(b, 62 * GIB - 24 * GIB);
    }

    #[test]
    fn cgroup_limit_caps_budget() {
        let mut m = snap(64 * GIB, 60 * GIB);
        m.cgroups.push(CgroupMem {
            limit: 2 * GIB,
            usage: GIB,
            unreclaimable: GIB,
            pressure: None,
        });
        // ホストは余裕でも cgroup 2 GiB の 90% − 1 GiB = 0.8 GiB しか伸びない
        let b = mem_budget(0, &m, 90, 0, 0);
        assert_eq!(b, percent_of(2 * GIB, 90) - GIB);
        // cgroup 側のマージン 256 MiB はキャップ無しでも効く
        let b = mem_budget(0, &m, 100, 0, 256 * (1 << 20));
        assert_eq!(b, 2 * GIB - 256 * (1 << 20) - GIB);
        assert_eq!(m.cgroup_limit(), Some(2 * GIB));
    }

    /// 取り返せるページキャッシュは予算を潰さない (T43.0)。0.42.0 の tokyo の形: 上限 256 MiB・
    /// 床 25.6 MiB で、表示の使用量 (usage − inactive_file) 217 MiB のうち RSS 32 MiB のほかは活性な
    /// ファイルの頁。以前の式では予算が 13.2 MiB まで潰れた。
    #[test]
    fn reclaimable_page_cache_does_not_crush_the_budget() {
        const MIB: u64 = 1 << 20;
        let mut m = snap(64 * GIB, 40 * GIB);
        m.cgroups.push(CgroupMem {
            limit: 256 * MIB,
            usage: 217 * MIB,
            unreclaimable: 32 * MIB,
            pressure: None,
        });
        let keep = 25 * MIB;
        assert_eq!(mem_budget(0, &m, 100, 0, keep), (256 - 25 - 32) * MIB);
        assert_eq!(m.cgroup_usage(), Some(217 * MIB));
        assert_eq!(m.cgroup_unreclaimable(), Some(32 * MIB));
        // 取り返せない分が増えれば (メモリのキャッシュのエントリ・保存中の本文)、今まで通り縮む
        m.cgroups[0].unreclaimable = 220 * MIB;
        assert_eq!(mem_budget(0, &m, 100, 0, keep), 11 * MIB);
    }

    #[test]
    fn pressure_is_detected_from_host_or_cgroup() {
        let mut m = snap(10 * GIB, 5 * GIB);
        assert!(!m.under_pressure());
        m.pressure = Some(MemPressure {
            some_avg10: 30.0,
            full_avg10: 0.0,
        });
        assert!(m.under_pressure());
        assert!((m.used_percent() - 50.0).abs() < 1e-9);

        // cgroup 側の圧迫だけでも検知する
        let mut c = snap(10 * GIB, 5 * GIB);
        c.cgroups.push(CgroupMem {
            limit: GIB,
            usage: 0,
            unreclaimable: 0,
            pressure: Some(MemPressure {
                some_avg10: 0.0,
                full_avg10: 9.0,
            }),
        });
        assert!(c.under_pressure());
        assert_eq!(c.max_pressure().unwrap().full_avg10, 9.0);
        // cgroup の PSI が読めるなら、ホスト全体の圧迫 (隣のコンテナ) は無視する
        let mut h = snap(10 * GIB, 5 * GIB);
        h.pressure = Some(MemPressure {
            some_avg10: 90.0,
            full_avg10: 50.0,
        });
        h.cgroups.push(CgroupMem {
            limit: GIB,
            usage: 0,
            unreclaimable: 0,
            pressure: Some(MemPressure {
                some_avg10: 0.0,
                full_avg10: 0.0,
            }),
        });
        assert!(h.host_pressure() && !h.under_pressure());
        // cgroup v1 (PSI 無し) ならホストの PSI にフォールバック
        h.cgroups[0].pressure = None;
        assert!(h.under_pressure());
    }

    #[test]
    fn quota_mode_synthesizes_fs_info() {
        let dir = std::env::temp_dir();
        let snap = take(&Probe {
            dir: &dir,
            want_mem: false,
            want_fs: true,
            mem_alloc: None,
            quota: Some((100 * GIB, 30 * GIB)),
            owned_disk: 10 * GIB,
        });
        let f = snap.fs.unwrap();
        assert_eq!(f.total, 100 * GIB);
        assert_eq!(f.used, 40 * GIB);
        assert_eq!(f.available, 60 * GIB);
        assert!(snap.mem.is_none());
        // 予算 = 90 GiB − 他者の 30 GiB = 60 GiB
        assert_eq!(disk_budget(10 * GIB, &f, 90, 0), 60 * GIB);
    }

    #[test]
    fn disk_budget_follows_df_style_usage() {
        let f = FsInfo {
            total: 100 * GIB,
            used: 30 * GIB,
            available: 70 * GIB,
        };
        assert_eq!(disk_budget(10 * GIB, &f, 90, 0), 70 * GIB);
        // キャップ無しで keep_free 4 GiB なら 96 GiB まで使える
        assert_eq!(disk_budget(10 * GIB, &f, 100, 4 * GIB), 76 * GIB);
        // キャップ 90% はそれより厳しいので効く
        assert_eq!(disk_budget(10 * GIB, &f, 90, 4 * GIB), 70 * GIB);
        let full = FsInfo {
            total: 100 * GIB,
            used: 95 * GIB,
            available: 5 * GIB,
        };
        assert_eq!(disk_budget(10 * GIB, &full, 90, 0), 5 * GIB);
    }

    /// `SERVER_MEMORY` の合成エントリは既存 cgroup の PSI を引き継ぎ、cgroup PSI を覆い隠さない (T44.3)。
    #[test]
    fn synthetic_mem_alloc_inherits_cgroup_pressure() {
        let mut m = snap(10 * GIB, 5 * GIB);
        // ホスト全体は高圧迫だが、自分の cgroup は平穏
        m.pressure = Some(MemPressure {
            some_avg10: 80.0,
            full_avg10: 40.0,
        });
        let cg_pressure = MemPressure {
            some_avg10: 1.0,
            full_avg10: 0.0,
        };
        m.cgroups.push(CgroupMem {
            limit: 2 * GIB,
            usage: 500 * (1 << 20),
            unreclaimable: 400 * (1 << 20),
            pressure: Some(cg_pressure),
        });
        // より厳しい SERVER_MEMORY を合成しても cgroup の PSI が引き継がれる
        push_mem_alloc(&mut m.cgroups, GIB, Some(300 * (1 << 20)));
        assert_eq!(m.cgroup_limit(), Some(GIB));
        assert_eq!(m.cgroups.last().unwrap().pressure, Some(cg_pressure));
        assert_eq!(m.cgroup_pressure(), Some(false));
        assert!(!m.under_pressure());

        // cgroup 側が高圧迫なら合成エントリが最厳格でも検知できる
        let mut hot = snap(10 * GIB, 5 * GIB);
        let hot_p = MemPressure {
            some_avg10: 35.0,
            full_avg10: 10.0,
        };
        hot.cgroups.push(CgroupMem {
            limit: 2 * GIB,
            usage: GIB,
            unreclaimable: GIB,
            pressure: Some(hot_p),
        });
        push_mem_alloc(&mut hot.cgroups, GIB, None);
        assert_eq!(hot.cgroup_pressure(), Some(true));
        assert!(hot.under_pressure());
    }

    /// `full_avg10 >= 5.0` 単独超過の cgroup が非圧迫ホストより優先返却される (T46.58)。
    #[test]
    fn max_pressure_prioritizes_hot_full_avg10_over_calm_host() {
        let mut m = snap(10 * GIB, 5 * GIB);
        // ホストは some_avg10=15.0 (非圧迫: < 20.0)
        m.pressure = Some(MemPressure {
            some_avg10: 15.0,
            full_avg10: 0.0,
        });
        // cgroup は some_avg10=2.0 だが full_avg10=6.0 (圧迫: >= 5.0)
        let cg_hot = MemPressure {
            some_avg10: 2.0,
            full_avg10: 6.0,
        };
        m.cgroups.push(CgroupMem {
            limit: GIB,
            usage: 0,
            unreclaimable: 0,
            pressure: Some(cg_hot),
        });
        assert_eq!(m.max_pressure(), Some(cg_hot));
        // 両方非圧迫なら閾値比が高い方を選ぶ (full=4.0 -> 0.8 vs some=10.0 -> 0.5)
        let mut calm = snap(10 * GIB, 5 * GIB);
        calm.pressure = Some(MemPressure {
            some_avg10: 10.0,
            full_avg10: 0.0,
        });
        let cg_ratio = MemPressure {
            some_avg10: 1.0,
            full_avg10: 4.0,
        };
        calm.cgroups.push(CgroupMem {
            limit: GIB,
            usage: 0,
            unreclaimable: 0,
            pressure: Some(cg_ratio),
        });
        assert_eq!(calm.max_pressure(), Some(cg_ratio));
    }
}
