//! `/proc/<pid>/stat` の読みと解析。

use std::sync::atomic::{AtomicU64, Ordering};

/// `/proc/self/stat` をスタック上で読むための既定バッファ長 (通常 200〜350 B)。
const SELF_STAT_STACK: usize = 512;

/// `/proc/self/stat` を読み、スタック収容できればヒープ確保なしで `f` に渡す (T45.4)。
fn with_self_stat<T>(f: impl FnOnce(&str) -> Option<T>) -> Option<T> {
    use std::io::Read;
    let mut file = std::fs::File::open("/proc/self/stat").ok()?;
    let mut buf = [0u8; SELF_STAT_STACK];
    let n = file.read(&mut buf).ok()?;
    if n < buf.len() {
        return std::str::from_utf8(&buf[..n]).ok().and_then(f);
    }
    let text = crate::sysinfo::proc::read_small(std::path::Path::new("/proc/self/stat"))?;
    f(&text)
}

/// `/proc/self/stat` の utime + stime (us)。読めなければ `None`。
pub fn process_cpu_us() -> Option<u64> {
    with_self_stat(parse_stat_cpu_us)
}

/// `/proc/<pid>/stat` の utime (14) + stime (15) を us で返す。
///
/// **comm は括弧で囲まれていて空白も括弧も含みうる**ので、最後の `)` から後ろを数える。
/// (異常の見張りと `tunnel_spin_test` が使うので残す。`/profile` は [`parse_stat_cpu_split_us`])
pub(crate) fn parse_stat_cpu_us(text: &str) -> Option<u64> {
    parse_stat_cpu_split_us(text).map(|(total, _)| total)
}

/// `/proc/self/stat` の (utime + stime, utime) (us)。読めなければ `None` (T16.0)。
pub(crate) fn process_cpu_split_us() -> Option<(u64, u64)> {
    with_self_stat(parse_stat_cpu_split_us)
}

/// `/proc/<pid>/stat` の (スレッド数 (項目 20), utime + stime (tick)) (T32.37)。
pub(crate) fn parse_stat_threads_ticks(text: &str) -> Option<(u64, u64)> {
    let rest = &text[text.rfind(')')? + 1..];
    let mut it = rest.split_whitespace();
    // 最後の ')' の次は state (項目 3)。utime は項目 14、stime 15、num_threads 20
    let utime: u64 = it.nth(11)?.parse().ok()?;
    let stime: u64 = it.next()?.parse().ok()?;
    let threads: u64 = it.nth(4)?.parse().ok()?;
    Some((threads, utime + stime))
}

/// `/proc/<pid>/stat` の (utime + stime, utime) を us で返す (T16.0)。
///
/// **持つのはユーザー空間だけ** (カーネル側は合計から引けば出る)。
pub(crate) fn parse_stat_cpu_split_us(text: &str) -> Option<(u64, u64)> {
    let rest = &text[text.rfind(')')? + 1..];
    let mut it = rest.split_whitespace();
    // 最後の ')' の次は state (3 番目の項目) なので、utime は 11 個先
    let utime: u64 = it.nth(11)?.parse().ok()?;
    let stime: u64 = it.next()?.parse().ok()?;
    let tick_us = 1_000_000 / clock_tick();
    Some(((utime + stime) * tick_us, utime * tick_us))
}

/// `sysconf(_SC_CLK_TCK)` をキャッシュして返す (T45.4)。Linux では実質いつも 100。
pub(super) fn clock_tick() -> u64 {
    static CACHED: AtomicU64 = AtomicU64::new(0);
    let v = CACHED.load(Ordering::Relaxed);
    if v != 0 {
        return v;
    }
    let resolved = query_clock_tick();
    CACHED.store(resolved, Ordering::Relaxed);
    resolved
}

fn query_clock_tick() -> u64 {
    #[cfg(target_os = "linux")]
    {
        const SC_CLK_TCK: i32 = 2;
        unsafe extern "C" {
            fn sysconf(name: i32) -> i64;
        }
        // SAFETY: 引数も戻り値も整数だけの読み取り専用の問い合わせ
        let v = unsafe { sysconf(SC_CLK_TCK) };
        if v > 0 {
            return v as u64;
        }
    }
    100
}
