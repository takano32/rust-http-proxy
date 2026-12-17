//! `/status` 用の JSON フラグメント生成。

use std::fmt::{self, Display, Write as _};
use std::path::Path;
use std::sync::atomic::Ordering;

use super::Cache;
use super::config::{DiskQuota, Limit};

/// 値があればその表記、無ければ `null` をゼロ確保で書き出すラッパ (T46.55)。
struct Opt<T>(Option<T>);

impl<T: Display> Display for Opt<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Some(v) => Display::fmt(v, f),
            None => f.write_str("null"),
        }
    }
}

/// 小数 1 桁の `Option<f64>` (`None` なら `null`) をゼロ確保で書き出すラッパ (T46.55)。
struct OptDec(Option<f64>);

impl Display for OptDec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Some(v) => write!(f, "{:.1}", v),
            None => f.write_str("null"),
        }
    }
}

/// パスの `\` を `/` に、`"` を `'` に置換しつつゼロ確保で書き出すラッパ (T46.55)。
struct JsonDir<'a>(&'a Path);

impl Display for JsonDir<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        struct Esc<'a, 'b>(&'a mut fmt::Formatter<'b>);
        impl fmt::Write for Esc<'_, '_> {
            fn write_str(&mut self, s: &str) -> fmt::Result {
                for ch in s.chars() {
                    match ch {
                        '\\' => self.0.write_str("/")?,
                        '"' => self.0.write_str("'")?,
                        c => self.0.write_char(c)?,
                    }
                }
                Ok(())
            }
        }
        write!(Esc(f), "{}", self.0.display())
    }
}

/// プローブが予算で追い出した 1 回の様子 (T32.7。`/status` の `cache.last_budget_eviction`)。
///
/// 10-31 02:34 の tokyo で、大きな転送 (32.6・375.5・253.8 MB) の間にメモリのキャッシュが
/// `evictions` 20 で 13.87 MB → 0 になり、1 分ごとの `mem_limit` は 189 → 126 → 53 → 164 MB と
/// 動いていたが、どの 5 秒で何が上限を下げたかは残っていなかった。追い出したその 5 秒の
/// 上限と、上限を決めた材料 (余白・cgroup の使用量・空き・活性なファイルの頁) を残す。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BudgetEviction {
    /// いつ (epoch 秒)
    pub at: u64,
    /// 追い出した件数 (メモリの層)
    pub entries: u64,
    /// 追い出す前と後のメモリの層の使用量 (バイト)
    pub bytes_before: u64,
    pub bytes_after: u64,
    /// そのときの上限 (バイト)
    pub limit_bytes: u64,
    /// 上限を決めた材料 (プローブのその回の値。読めなければ `None`)
    pub keep_free_bytes: u64,
    pub cgroup_keep_free_bytes: u64,
    pub mem_available_bytes: Option<u64>,
    pub mem_active_file_bytes: Option<u64>,
    pub cgroup_usage_bytes: Option<u64>,
    pub cgroup_limit_bytes: Option<u64>,
    /// 予算が使った cgroup の使用量 (取り返せるファイルの頁を除いた分。T43.0。**末尾に足した**)
    pub cgroup_unreclaimable_bytes: Option<u64>,
}

struct BudgetEvictionJson(BudgetEviction);

impl Display for BudgetEvictionJson {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let e = self.0;
        write!(
            f,
            concat!(
                "{{\"at\":{},\"entries\":{},\"bytes_before\":{},\"bytes_after\":{},",
                "\"limit_bytes\":{},\"keep_free_bytes\":{},\"cgroup_keep_free_bytes\":{},",
                "\"mem_available_bytes\":{},\"mem_active_file_bytes\":{},",
                "\"cgroup_usage_bytes\":{},\"cgroup_limit_bytes\":{},",
                "\"cgroup_unreclaimable_bytes\":{}}}"
            ),
            e.at,
            e.entries,
            e.bytes_before,
            e.bytes_after,
            e.limit_bytes,
            e.keep_free_bytes,
            e.cgroup_keep_free_bytes,
            Opt(e.mem_available_bytes),
            Opt(e.mem_active_file_bytes),
            Opt(e.cgroup_usage_bytes),
            Opt(e.cgroup_limit_bytes),
            Opt(e.cgroup_unreclaimable_bytes),
        )
    }
}

impl BudgetEviction {
    /// `/status` の 1 要素 (鍵の並びは固定。T34.98・T46.55)。
    pub fn to_json(self) -> String {
        let mut out = String::with_capacity(256);
        let _ = write!(&mut out, "{}", BudgetEvictionJson(self));
        out
    }
}

fn mode(limit: Limit) -> (&'static str, Opt<u8>) {
    match limit {
        Limit::Auto { percent } => ("auto", Opt(Some(percent))),
        Limit::Fixed(_) => ("fixed", Opt(None)),
    }
}

impl Cache {
    pub fn to_json(&self) -> String {
        let (mem_bytes, mem_entries) = self.mem_usage();
        let (disk_bytes, disk_entries) = self.disk_usage();
        let hits_mem = self.counters.hits_mem.load(Ordering::Relaxed);
        let hits_disk = self.counters.hits_disk.load(Ordering::Relaxed);
        let misses = self.counters.misses.load(Ordering::Relaxed);
        let lookups = hits_mem + hits_disk + misses;
        let hit_ratio = if lookups == 0 {
            0.0
        } else {
            (hits_mem + hits_disk) as f64 / lookups as f64
        };
        let (mem_mode, mem_pct) = mode(self.cfg.mem_limit);
        let (disk_mode, disk_pct) = mode(self.cfg.disk_limit);
        let snap = self.snapshot();
        let mem = snap.mem.as_ref();
        let fs = snap.fs;

        let mut out = String::with_capacity(1024);
        let _ = write!(
            &mut out,
            concat!(
                "{{\"enabled\":{},\"hits\":{},\"hits_memory\":{},\"hits_disk\":{},",
                "\"misses\":{},\"hit_ratio\":{:.4},\"stores\":{},\"evictions\":{},",
                "\"revalidations\":{},\"background_revalidations\":{},",
                "\"revalidations_dropped\":{},\"revalidating\":{},",
                "\"stale_served\":{},\"stale_during_revalidation\":{},",
                "\"coalesced\":{},\"not_stored_rotations\":{},",
                "\"inflight\":{},\"admission_rejected\":{},\"bytes_served\":{},\"reserve\":\"{}\",",
                "\"memory\":{{\"used_bytes\":{},\"limit_bytes\":{},\"entries\":{},",
                "\"mode\":\"{}\",\"target_percent\":{},\"reserved_bytes\":{},",
                "\"keep_free_bytes\":{},\"cgroup_keep_free_bytes\":{},\"alloc_bytes\":{}}},",
                "\"disk\":{{\"used_bytes\":{},\"limit_bytes\":{},\"entries\":{},\"dir\":\"{}\",",
                "\"mode\":\"{}\",\"target_percent\":{},\"reserved_bytes\":{},\"quota_bytes\":{},",
                "\"quota_mode\":\"{}\",\"keep_free_bytes\":{},\"entry_limit_bytes\":{}}},",
                "\"system\":{{\"probed_at\":{},\"process_rss_bytes\":{},",
                "\"mem_total_bytes\":{},\"mem_available_bytes\":{},\"mem_used_percent\":{},",
                "\"mem_active_file_bytes\":{},",
                "\"cgroup_limit_bytes\":{},\"cgroup_usage_bytes\":{},\"mem_pressure\":{},",
                "\"disk_total_bytes\":{},\"disk_available_bytes\":{},\"disk_used_percent\":{},",
                "\"cgroup_unreclaimable_bytes\":{}}},",
                "\"budget_evictions\":{},\"last_budget_eviction\":{}}}"
            ),
            self.cfg.enabled,
            hits_mem + hits_disk,
            hits_mem,
            hits_disk,
            misses,
            hit_ratio,
            self.counters.stores.load(Ordering::Relaxed),
            self.counters.evictions.load(Ordering::Relaxed),
            self.counters.revalidations.load(Ordering::Relaxed),
            self.counters
                .background_revalidations
                .load(Ordering::Relaxed),
            self.counters.revalidations_dropped.load(Ordering::Relaxed),
            self.revalidating_count(),
            self.counters.stale_served(),
            self.counters.stale_during_revalidation(),
            self.counters.coalesced.load(Ordering::Relaxed),
            self.not_stored_rotations(),
            self.inflight_count(),
            self.counters.admission_rejected.load(Ordering::Relaxed),
            self.counters.bytes_served.load(Ordering::Relaxed),
            self.cfg.reserve,
            mem_bytes,
            self.mem_capacity(),
            mem_entries,
            mem_mode,
            mem_pct,
            self.mem_reserved(),
            snap.mem_keep_free,
            snap.cgroup_keep_free,
            // 本文の確保の大きさの合計 (T35.11。判定表 T35 の heap の行が読む。**部の末尾に足した**)
            self.mem_alloc_bytes(),
            disk_bytes,
            self.disk_capacity(),
            disk_entries,
            JsonDir(&self.cfg.dir),
            disk_mode,
            disk_pct,
            self.disk_reserved(),
            Opt(match self.disk_quota() {
                DiskQuota::Fixed(q) => Some(q),
                DiskQuota::Auto => snap.fs.map(|f| f.total),
                _ => None,
            }),
            self.disk_quota().as_str(),
            snap.disk_keep_free,
            self.disk.entry_capacity(),
            snap.taken_at,
            Opt(snap.rss),
            Opt(mem.map(|m| m.total)),
            Opt(mem.map(|m| m.available)),
            OptDec(mem.map(|m| m.used_percent())),
            Opt(mem.map(|m| m.active_file)),
            Opt(mem.and_then(|m| m.cgroup_limit())),
            Opt(mem.and_then(|m| m.cgroup_usage())),
            mem.is_some_and(|m| m.under_pressure()),
            Opt(fs.map(|f| f.total)),
            Opt(fs.map(|f| f.available)),
            OptDec(fs.map(|f| f.used_percent())),
            // 予算が使う cgroup の使用量 (取り返せるファイルの頁を除いた分。T43.0。**部の末尾に足した**)
            Opt(mem.and_then(|m| m.cgroup_unreclaimable())),
            // 予算で追い出した回数と最後の 1 回 (T32.7)。**末尾に足した**
            self.budget_evictions(),
            Opt(self.last_budget_eviction().map(BudgetEvictionJson)),
        );
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_eviction_and_wrappers_format_exact_json() {
        let ev = BudgetEviction {
            at: 1_700_000_000,
            entries: 3,
            bytes_before: 1000,
            bytes_after: 400,
            limit_bytes: 500,
            keep_free_bytes: 100,
            cgroup_keep_free_bytes: 50,
            mem_available_bytes: Some(2000),
            mem_active_file_bytes: None,
            cgroup_usage_bytes: Some(800),
            cgroup_limit_bytes: Some(1024),
            cgroup_unreclaimable_bytes: None,
        };
        assert_eq!(
            ev.to_json(),
            concat!(
                "{\"at\":1700000000,\"entries\":3,\"bytes_before\":1000,\"bytes_after\":400,",
                "\"limit_bytes\":500,\"keep_free_bytes\":100,\"cgroup_keep_free_bytes\":50,",
                "\"mem_available_bytes\":2000,\"mem_active_file_bytes\":null,",
                "\"cgroup_usage_bytes\":800,\"cgroup_limit_bytes\":1024,",
                "\"cgroup_unreclaimable_bytes\":null}"
            )
        );
        assert_eq!(format!("{}", OptDec(Some(12.34))), "12.3");
        assert_eq!(format!("{}", OptDec(None)), "null");
        assert_eq!(format!("{}", JsonDir(Path::new(r#"a\b"c"#))), "a/b'c");
    }
}
