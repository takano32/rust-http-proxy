//! cgroup メモリ・PSI 危険判定とメモリ内訳フォーマット (`persist.rs` から T48.25 で分離)。

use super::{Cache, EMERGENCY_MEM_PCT, EMERGENCY_PSI_FULL, EMERGENCY_PSI_SOME, Metrics, Ordering};

/// cgroup メモリ使用率または PSI 圧力が危険域に達していれば理由文字列を返す (T45.73)。
pub fn memory_danger_reason(cache: &Cache) -> Option<String> {
    let snap = cache.snapshot();
    let mem = snap.mem.as_ref()?;
    let psi = mem.max_pressure();
    memory_danger_from(
        mem.cgroup_unreclaimable().or_else(|| mem.cgroup_usage()),
        mem.cgroup_limit(),
        psi.map_or(0.0, |p| p.some_avg10),
        psi.map_or(0.0, |p| p.full_avg10),
    )
}

/// 純粋な閾値判定 (試験用にも公開。T45.73)。
pub(crate) fn memory_danger_from(
    cgroup_used: Option<u64>,
    cgroup_limit: Option<u64>,
    psi_some: f64,
    psi_full: f64,
) -> Option<String> {
    if let (Some(used), Some(limit)) = (cgroup_used, cgroup_limit)
        && limit > 0
    {
        let pct = used.saturating_mul(100) / limit;
        if pct >= EMERGENCY_MEM_PCT {
            return Some(format!(
                "cgroup {}% ({}/{} MiB)",
                pct,
                used >> 20,
                limit >> 20
            ));
        }
    }
    if psi_full >= EMERGENCY_PSI_FULL {
        return Some(format!("psi full {:.1}%", psi_full));
    }
    if psi_some >= EMERGENCY_PSI_SOME {
        return Some(format!("psi some {:.1}%", psi_some));
    }
    None
}

/// 緊急退避用の詳細メモリ内訳と直近ログ件数を 1 行にまとめる (T45.73)。
/// `crates/base/src/log.rs` の既存読み出し API (`crate::log::recent`) をそのまま使う。
pub fn format_memory_breakdown(cache: &Cache, metrics: &Metrics) -> String {
    let snap = cache.snapshot();
    let rss_mib = snap.rss.or_else(crate::sysinfo::process_rss).unwrap_or(0) >> 20;
    let (cache_mem, _) = cache.mem_usage();
    let (heap_used, heap_free, heap_mmap) = match crate::sysinfo::malloc_info() {
        Some(h) => (h.used >> 20, h.free >> 20, h.mmap >> 20),
        None => (0, 0, 0),
    };
    let active = metrics.active_connections.load(Ordering::Relaxed);
    let threads = crate::sysinfo::process_threads().unwrap_or(0);
    let (fds, _) = crate::sysinfo::process_fds().unwrap_or((0, 0));
    let (recent_lines, _) = crate::log::recent(16);
    format!(
        "rss={}MiB heap_u={}MiB heap_f={}MiB mmap={}MiB cache={}MiB active={} thr={} fds={} log_tail={}",
        rss_mib,
        heap_used,
        heap_free,
        heap_mmap,
        cache_mem >> 20,
        active,
        threads,
        fds,
        recent_lines.len()
    )
}
