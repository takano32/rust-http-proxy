//! メモリ関連のシステム情報を `/proc` と cgroup から読む (std のみ)。

use super::proc::read_small;
use std::path::Path;

// 自プロセスの常駐の内訳とスレッドのスタックの常駐 (T32.4) は T34.76 で `mem/rss.rs` に分けた
mod rss;
pub use rss::{ProcessRss, process_rss_detail, stacks_resident};

/// システム全体のメモリ量 (バイト)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemInfo {
    pub total: u64,
    /// カーネルの `MemAvailable` (回収可能なページキャッシュを含む見積もり)。
    pub available: u64,
    /// 最近使われた (活性な) ファイルページ。他者のホットなページキャッシュ。
    pub active_file: u64,
}

/// cgroup によるメモリ制限 (バイト)。
///
/// `usage` は Docker / Pterodactyl (Wings) がパネルに表示するのと同じ
/// 「usage − inactive_file」で、回収可能な非アクティブなページキャッシュを除いた値。
/// `unreclaimable` はそこから活性なファイルの頁も除いた「usage − (active_file + inactive_file)」で、
/// カーネルが OOM の前に取り返せない分 (T43.0。予算はこちらで決める)。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CgroupMem {
    pub limit: u64,
    pub usage: u64,
    pub unreclaimable: u64,
    /// cgroup v2 の `memory.pressure` (あれば)。
    pub pressure: Option<MemPressure>,
}

/// `/proc/pressure/memory` の `avg10` (直近 10 秒でメモリ待ちが発生した時間の割合, %)。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MemPressure {
    pub some_avg10: f64,
    pub full_avg10: f64,
}

pub fn mem_info() -> Option<MemInfo> {
    parse_meminfo(&read_small(Path::new("/proc/meminfo"))?)
}

pub(crate) fn parse_meminfo(text: &str) -> Option<MemInfo> {
    let mut total = None;
    let mut available = None;
    let mut free = None;
    let mut active_file = 0u64;
    let mut reclaimable = 0u64;
    for line in text.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let Some(bytes) = sized_field(rest) else {
            continue;
        };
        match key.trim() {
            "MemTotal" => total = Some(bytes),
            "MemAvailable" => available = Some(bytes),
            "MemFree" => free = Some(bytes),
            "Active(file)" => active_file = bytes,
            "Buffers" | "Cached" | "SReclaimable" => reclaimable += bytes,
            _ => {}
        }
    }
    let total = total?;
    // MemAvailable が無い古いカーネル向けの近似
    let available = available.or_else(|| free.map(|f| f + reclaimable))?;
    Some(MemInfo {
        total,
        available: available.min(total),
        active_file,
    })
}

/// カーネルが常に空けておこうとする量 (`vm.min_free_kbytes`, バイト)。
pub fn min_free_bytes() -> Option<u64> {
    read_small(Path::new("/proc/sys/vm/min_free_kbytes"))?
        .trim()
        .parse::<u64>()
        .ok()
        .map(|kb| kb * 1024)
}

/// `"   123456 kB"` / `"123456"` 形式の値をバイトに変換する。
fn sized_field(s: &str) -> Option<u64> {
    let mut it = s.split_whitespace();
    let n: u64 = it.next()?.parse().ok()?;
    Some(match it.next() {
        Some("kB") | Some("KB") | Some("kb") => n.saturating_mul(1024),
        _ => n,
    })
}

/// 自プロセスの常駐セットサイズ (バイト)。
pub fn process_rss() -> Option<u64> {
    parse_status_rss(&read_small(Path::new("/proc/self/status"))?)
}

pub(crate) fn parse_status_rss(text: &str) -> Option<u64> {
    text.lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))
        .and_then(sized_field)
}

pub fn mem_pressure() -> Option<MemPressure> {
    parse_pressure(&read_small(Path::new("/proc/pressure/memory"))?)
}

pub(crate) fn parse_pressure(text: &str) -> Option<MemPressure> {
    let mut some = None;
    let mut full = None;
    for line in text.lines() {
        let mut it = line.split_whitespace();
        let Some(kind) = it.next() else {
            continue;
        };
        let avg10 = it
            .find_map(|f| f.strip_prefix("avg10="))
            .and_then(|v| v.parse::<f64>().ok());
        match kind {
            "some" => some = avg10,
            "full" => full = avg10,
            _ => {}
        }
    }
    Some(MemPressure {
        some_avg10: some?,
        full_avg10: full.unwrap_or(0.0),
    })
}

/// 自プロセスが属する cgroup (v2 / v1) を根まで辿り、メモリ制限が掛かっている階層をすべて返す。
/// コンテナ内で「ホストの 90%」を取りにいって OOM で殺されるのを防ぐための情報。
pub fn cgroup_mem_limits() -> Vec<CgroupMem> {
    match read_small(Path::new("/proc/self/cgroup")) {
        Some(text) => cgroup_limits_from(&text, Path::new("/sys/fs/cgroup")),
        None => Vec::new(),
    }
}

struct CgroupFiles {
    limit: &'static str,
    /// cgroup v2 の `memory.high` (スロットリング開始上限。T44.3)
    high: Option<&'static str>,
    usage: &'static str,
    stat: &'static str,
    /// `memory.stat` の鍵 (非活性・活性なファイルの頁)。
    /// v1 は階層の合計の `total_*` を読む (`memory.usage_in_bytes` が子を含むので)
    keys: StatKeys,
    pressure: Option<&'static str>,
}

struct StatKeys {
    inactive_file: &'static str,
    active_file: &'static str,
}

const V2: CgroupFiles = CgroupFiles {
    limit: "memory.max",
    high: Some("memory.high"),
    usage: "memory.current",
    stat: "memory.stat",
    keys: StatKeys {
        inactive_file: "inactive_file",
        active_file: "active_file",
    },
    pressure: Some("memory.pressure"),
};

const V1: CgroupFiles = CgroupFiles {
    limit: "memory.limit_in_bytes",
    high: None,
    usage: "memory.usage_in_bytes",
    stat: "memory.stat",
    keys: StatKeys {
        inactive_file: "total_inactive_file",
        active_file: "total_active_file",
    },
    pressure: None,
};

/// `memory.stat` から読んだファイルの頁 (バイト。T43.0)。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct FilePages {
    inactive: u64,
    active: u64,
}

impl FilePages {
    /// カーネルが OOM の前に取り返せる分: 活性・非活性のファイルの頁の和。
    ///
    /// 活性な頁も、cgroup が上限に当たればカーネルが非活性へ落としてから取り返す (回収は OOM の前に
    /// 優先度を 0 まで下げて両方の並びをなめる)。汚れた頁と書き戻し中の頁も引かない: 書き終えれば取り返せ、
    /// v1 の回収はその書き戻しを待ち、v2 は cgroup ごとに汚れた頁を絞る。引くと、ディスクのキャッシュに
    /// 大きな本文を書くたびに取り返せない量が書いた分だけ跳ね、変動幅 (60 秒の窓の最大の差 × 2) が
    /// メモリのキャッシュの予算を潰す (手元で 150 MiB の書き込みが 300 MiB の余白になった)。
    /// 共有メモリ (`shmem`) は anon の並びに入るのでここには入らない。
    fn reclaimable(&self) -> u64 {
        self.active.saturating_add(self.inactive)
    }
}

/// `memory.stat` を 1 回なめて、ファイルの頁の 2 つを取る (無い鍵は 0)。
fn parse_file_pages(text: &str, keys: &StatKeys) -> FilePages {
    let mut f = FilePages::default();
    for line in text.lines() {
        let Some((k, v)) = line.split_once(' ') else {
            continue;
        };
        let slot = if k == keys.inactive_file {
            &mut f.inactive
        } else if k == keys.active_file {
            &mut f.active
        } else {
            continue;
        };
        *slot = v.trim().parse().unwrap_or(0);
    }
    f
}

/// v1 は無制限だと巨大な値 (2^63 付近) を返すので、それ未満だけを制限とみなす。
const UNLIMITED: u64 = 1 << 62;

pub(crate) fn cgroup_limits_from(proc_cgroup: &str, sysfs: &Path) -> Vec<CgroupMem> {
    let mut out = Vec::new();
    for line in proc_cgroup.lines() {
        let mut parts = line.splitn(3, ':');
        let (Some(_id), Some(controllers), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if controllers.is_empty() {
            walk_limits(sysfs, path, &V2, &mut out);
        } else if controllers.split(',').any(|c| c == "memory") {
            walk_limits(&sysfs.join("memory"), path, &V1, &mut out);
        }
    }
    out
}

fn walk_limits(root: &Path, cg_path: &str, files: &CgroupFiles, out: &mut Vec<CgroupMem>) {
    let dir = root.join(cg_path.trim_start_matches('/'));
    super::cgroup::walk_up(&dir, root, |dir| {
        let max = read_number(&dir.join(files.limit)).filter(|&l| l < UNLIMITED);
        let high = files
            .high
            .and_then(|f| read_number(&dir.join(f)))
            .filter(|&l| l < UNLIMITED);
        let limit = match (max, high) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        if let Some(limit) = limit {
            let usage = read_number(&dir.join(files.usage)).unwrap_or(0);
            let pages = read_small(&dir.join(files.stat))
                .map(|t| parse_file_pages(&t, &files.keys))
                .unwrap_or_default();
            let pressure = files
                .pressure
                .and_then(|f| read_small(&dir.join(f)))
                .and_then(|t| parse_pressure(&t));
            out.push(CgroupMem {
                limit,
                usage: usage.saturating_sub(pages.inactive),
                unreclaimable: usage.saturating_sub(pages.reclaimable()),
                pressure,
            });
        }
        std::ops::ControlFlow::<()>::Continue(())
    });
}

fn read_number(path: &Path) -> Option<u64> {
    read_small(path)?.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn parses_meminfo() {
        let text = "MemTotal:        6792156 kB\nMemFree:          791672 kB\nMemAvailable:    2393856 kB\nBuffers:              16 kB\nActive(file):     617388 kB\n";
        let m = parse_meminfo(text).unwrap();
        assert_eq!(m.total, 6_792_156 * 1024);
        assert_eq!(m.available, 2_393_856 * 1024);
        assert_eq!(m.active_file, 617_388 * 1024);
    }

    #[test]
    fn meminfo_without_available_falls_back_to_free_plus_cache() {
        let text = "MemTotal: 1000 kB\nMemFree: 100 kB\nBuffers: 50 kB\nCached: 200 kB\nSReclaimable: 10 kB\n";
        let m = parse_meminfo(text).unwrap();
        assert_eq!(m.available, 360 * 1024);
        assert!(parse_meminfo("MemFree: 1 kB\n").is_none());
    }

    #[test]
    fn parses_rss_and_pressure() {
        assert_eq!(
            parse_status_rss("Name:\tx\nVmRSS:\t  4096 kB\n"),
            Some(4096 * 1024)
        );
        let p = parse_pressure(
            "some avg10=12.50 avg60=3.00 avg300=1.00 total=1\nfull avg10=0.75 avg60=0.00 avg300=0.00 total=2\n",
        )
        .unwrap();
        assert_eq!(p.some_avg10, 12.5);
        assert_eq!(p.full_avg10, 0.75);
    }

    #[test]
    fn walks_cgroup_hierarchy_for_limits() {
        let root = std::env::temp_dir().join("shp-test-cgroup");
        let _ = fs::remove_dir_all(&root);
        let leaf = root.join("system.slice/proxy.service");
        fs::create_dir_all(&leaf).unwrap();
        fs::write(leaf.join("memory.max"), "max\n").unwrap();
        let parent = root.join("system.slice");
        fs::write(parent.join("memory.max"), "1073741824\n").unwrap();
        fs::write(parent.join("memory.current"), "536870912\n").unwrap();
        fs::write(
            parent.join("memory.stat"),
            "anon 100\nfile 300000000\ninactive_file_x 5\ninactive_file 268435456\nactive_file 134217728\nfile_dirty 1048576\nfile_writeback 4096\n",
        )
        .unwrap();
        fs::write(
            parent.join("memory.pressure"),
            "some avg10=1.00 avg60=0.00 avg300=0.00 total=0\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n",
        )
        .unwrap();

        let limits = cgroup_limits_from("0::/system.slice/proxy.service\n", &root);
        assert_eq!(limits.len(), 1);
        assert_eq!(limits[0].limit, 1 << 30);
        assert_eq!(limits[0].usage, 536_870_912 - 268_435_456);
        // 取り返せない分は活性なファイルの頁も引く。汚れた頁 (`file_dirty`) は戻さない (T43.0)
        assert_eq!(
            limits[0].unreclaimable,
            536_870_912 - (268_435_456 + 134_217_728)
        );
        assert_eq!(limits[0].pressure.unwrap().some_avg10, 1.0);

        // v1 の無制限値は無視される
        let v1 = root.join("memory/app");
        fs::create_dir_all(&v1).unwrap();
        fs::write(v1.join("memory.limit_in_bytes"), "9223372036854771712\n").unwrap();
        assert!(cgroup_limits_from("3:cpu,memory:/app\n", &root).is_empty());
        // v1 は階層の合計の `total_*` を読む (この機械の `memory.stat` の形。数値は架空。T43.0)
        fs::write(v1.join("memory.limit_in_bytes"), "268435456\n").unwrap();
        fs::write(v1.join("memory.usage_in_bytes"), "239075328\n").unwrap();
        fs::write(
            v1.join("memory.stat"),
            "cache 0\ndirty 0\ninactive_file 0\nactive_file 0\ntotal_cache 205520896\n\
             total_dirty 2097152\ntotal_writeback 0\ntotal_inactive_file 52428800\n\
             total_active_file 153092096\n",
        )
        .unwrap();
        let got = cgroup_limits_from("3:cpu,memory:/app\n", &root);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].usage, 239_075_328 - 52_428_800);
        assert_eq!(
            got[0].unreclaimable,
            239_075_328 - (52_428_800 + 153_092_096)
        );
        assert!(got[0].pressure.is_none());
        let _ = fs::remove_dir_all(&root);
    }

    /// cgroup v2 の `memory.high` が数値かつ `< UNLIMITED` なら `min(memory.max, memory.high)` を
    /// 実効上限にする (`memory.max` が `max` でも `memory.high` だけで効く。T44.3)。
    #[test]
    fn cgroup_v2_clamps_limit_with_memory_high() {
        let root = std::env::temp_dir().join("shp-test-cgroup-high");
        let _ = fs::remove_dir_all(&root);
        let leaf = root.join("app");
        fs::create_dir_all(&leaf).unwrap();
        fs::write(
            leaf.join("memory.current"),
            "104857600
",
        )
        .unwrap();

        // memory.high < memory.max → memory.high を採用
        fs::write(
            leaf.join("memory.max"),
            "536870912
",
        )
        .unwrap();
        fs::write(
            leaf.join("memory.high"),
            "268435456
",
        )
        .unwrap();
        let got = cgroup_limits_from(
            "0::/app
", &root,
        );
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].limit, 268_435_456);

        // memory.high > memory.max → memory.max のまま
        fs::write(
            leaf.join("memory.high"),
            "1073741824
",
        )
        .unwrap();
        let got = cgroup_limits_from(
            "0::/app
", &root,
        );
        assert_eq!(got[0].limit, 536_870_912);

        // memory.max が "max" でも memory.high が数値なら効く
        fs::write(
            leaf.join("memory.max"),
            "max
",
        )
        .unwrap();
        fs::write(
            leaf.join("memory.high"),
            "268435456
",
        )
        .unwrap();
        let got = cgroup_limits_from(
            "0::/app
", &root,
        );
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].limit, 268_435_456);

        // 両方 "max" なら制限なし
        fs::write(
            leaf.join("memory.high"),
            "max
",
        )
        .unwrap();
        assert!(
            cgroup_limits_from(
                "0::/app
", &root
            )
            .is_empty()
        );

        let _ = fs::remove_dir_all(&root);
    }

    /// 取り返せる分は活性と非活性の和で、似た名前の鍵 (`inactive_file_x`・v1 の自分の階層だけの
    /// `active_file`) は拾わず、鍵が無ければ 0 (T43.0)。
    #[test]
    fn reclaimable_file_pages_are_both_lists() {
        let v2 = parse_file_pages(
            "active_file 10\ninactive_file_x 5\ninactive_file 20\nfile_dirty 30\n",
            &V2.keys,
        );
        assert_eq!(v2.reclaimable(), 30);
        let v1 = parse_file_pages("active_file 7\ntotal_active_file 10\n", &V1.keys);
        assert_eq!(v1.reclaimable(), 10);
        assert_eq!(parse_file_pages("", &V1.keys), FilePages::default());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn reads_live_meminfo() {
        let m = mem_info().expect("/proc/meminfo should be readable");
        assert!(m.total > 0 && m.available <= m.total);
        assert!(process_rss().unwrap_or(0) > 0);
    }
}
