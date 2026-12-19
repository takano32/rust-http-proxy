//! `malloc` モジュールの単体試験 (T49.23)。

use super::*;

/// 天辺に使用中の塊を 1 つ残して下の 64 MiB を解放すると、`free` だけでは RSS が減らず、
/// `trim` で減る (T29.25)。`malloc_trim` が無い環境は `None` が正しい。
#[cfg(target_os = "linux")]
#[test]
fn trim_returns_free_pages_below_a_live_block() {
    // mmap の閾値 (既定 128 KiB) より小さい塊で 64 MiB を**触って**確保する
    let mut blocks: Vec<Vec<u8>> = (0..4096)
        .map(|i| vec![(i % 251) as u8 + 1; 16 << 10])
        .collect();
    let keep = vec![7u8; 16 << 10];
    let peak = super::super::mem::process_rss().unwrap();
    blocks.clear();
    blocks.shrink_to_fit();
    let Some(t) = trim() else {
        return;
    };
    assert!(
        t.released() >= 32 << 20,
        "trim で RSS が減らない: 山 {} MiB、前 {} → 後 {} MiB",
        peak >> 20,
        t.rss_before >> 20,
        t.rss_after >> 20
    );
    assert_eq!(keep[0], 7);
}

/// 1 時間に 1 回だけ見る (最初は時刻を覚えるだけ)。
#[test]
fn trim_if_due_waits_for_the_interval() {
    LAST_TRIM_CHECK.store(0, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(trim_if_due(1_000), None, "最初は覚えるだけ");
    assert_eq!(trim_if_due(1_000 + TRIM_EVERY_SECS - 1), None);
    let _ = trim_if_due(1_000 + TRIM_EVERY_SECS);
    assert_eq!(
        LAST_TRIM_CHECK.load(std::sync::atomic::Ordering::Relaxed),
        1_000 + TRIM_EVERY_SECS,
        "間隔が来たら見た時刻を進める"
    );
    assert_eq!(trim_if_due(1_000 + TRIM_EVERY_SECS + 5), None);
}

/// この機械 (glibc) では読めて、辻褄が合っていること。
///
/// 読めない環境 (musl / 古い glibc / Linux 以外) では `None` が正しいので、
/// **`None` を失敗にはしない** (この関数の仕事は「無ければ `null`」)。
#[test]
fn mallinfo2_is_consistent_when_it_is_there() {
    let Some(m) = malloc_info() else {
        return;
    };
    // 1 バイトも確保していないプロセスは無い
    assert!(m.used > 0, "{:?}", m);
    // 使用中 + 空きはアリーナの中に収まる (mmap のぶんは別勘定)
    assert!(m.used + m.free <= m.arena + m.mmap, "{:?}", m);
    // 64 MiB は必ず mmap で取られる (glibc の閾値の上限は 32 MiB) ので、
    // 他の試験が並行して解放していても増分は消えない。
    // **触らない** (calloc の 0 ページなので RSS は増えない)
    let big = vec![0u8; 64 << 20];
    let after = malloc_info().unwrap();
    assert!(
        after.used + after.mmap >= m.used + m.mmap + (32 << 20),
        "{:?} -> {:?}",
        m,
        after
    );
    drop(big);
}

#[test]
fn arena_max_is_what_we_set() {
    assert_eq!(arena_max(), 0);
    set_arena_max(8);
    assert_eq!(arena_max(), 8);
    set_arena_max(0);
}

/// `fordblks` が不変のまま停滞していても `rss_anon` が 2 MiB 以上増えれば前倒しトリムが発火し、
/// 2 MiB 未満の増分では連打しないこと (T46.2)。
#[test]
fn adaptive_trim_triggers_on_rss_anon_growth_even_with_flat_fordblks() {
    let low = MallocInfo {
        arena: 8 << 20,
        used: 6 << 20,
        free: 2 << 20,
        mmap: 0,
        mmap_blocks: 0,
    };
    assert!(!should_trim_early(low, 30 << 20, 20 << 20));

    // fordblks が 11.4 MiB で不変のまま停滞している状況を再現
    let stalled_free = MallocInfo {
        arena: 24 << 20,
        used: 12 << 20,
        free: 11_400_000,
        mmap: 0,
        mmap_blocks: 0,
    };
    // 初回 (last_trimmed_rss_anon == 0) は即発火
    assert!(should_trim_early(stalled_free, 20 << 20, 0));
    // 直近トリム後から rss_anon 増分が 2 MiB 未満なら連打しない
    assert!(!should_trim_early(stalled_free, 21 << 20, 20 << 20));
    // fordblks 不変でも rss_anon が 2 MiB 以上増えたら発火
    assert!(should_trim_early(stalled_free, 22 << 20, 20 << 20));

    // 4 MiB 未満でも free > used (断片化率 > 50%) なら rss_anon 増分で発火
    let fragmented = MallocInfo {
        arena: 5 << 20,
        used: 2 << 20,
        free: 3 << 20,
        mmap: 0,
        mmap_blocks: 0,
    };
    assert!(should_trim_early(fragmented, 12 << 20, 10 << 20));

    // TrimStats::to_json() に adaptive_count が含まれること
    let s = TrimStats {
        count: 3,
        skipped: 1,
        last_at: Some(100),
        last_returned_bytes: Some(2 << 20),
        total_returned_bytes: 4 << 20,
        last_us: Some(500),
        adaptive_count: 2,
    };
    assert!(
        s.to_json().ends_with(",\"adaptive_count\":2}"),
        "{}",
        s.to_json()
    );
}
