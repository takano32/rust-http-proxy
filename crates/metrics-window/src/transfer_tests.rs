//! `transfer` モジュールの単体試験 (T49.35)。

use super::*;
use crate::window::RESOLUTIONS;

/// 詰まらなかったトンネル (T14.42)。
const NO_STALL: [u32; SIDES] = [0; SIDES];

/// 速さの段は「バイト ÷ 中継の時間」で決まること (1 MiB を 1 秒 = 1 MiB/s)。
#[test]
fn the_speed_bucket_comes_from_bytes_over_relay_time() {
    let mut c = TransferCounts::default();
    c.observe(1 << 20, Duration::from_secs(1), None, NO_STALL);
    // 1 MiB/s はちょうど境目 (`v <= b` なので 1 MiB の段に入る)
    let at = bucket_of(&SPEED_BOUNDS_BPS, 1 << 20);
    assert_eq!(SPEED_BOUNDS_BPS[at], 1 << 20);
    assert_eq!(c.speed[at], 1);
    assert_eq!(c.speed_n, 1);
    assert_eq!(c.tunnels, 1);
    assert_eq!(c.bytes_sum, 1 << 20);
    assert_eq!(c.relay_ms_sum, 1000);
    // 同じバイトを 4 倍の時間で運ぶと 1 段下がる
    c.observe(1 << 20, Duration::from_secs(4), None, NO_STALL);
    assert_eq!(c.speed[at - 1], 1);
    assert_eq!(c.speed_n, 2);
}

/// 1 KiB 未満のトンネルは速さを数えない (本数だけ数える)。
#[test]
fn tunnels_under_a_kibibyte_are_counted_but_not_measured() {
    let mut c = TransferCounts::default();
    c.observe(MIN_BYTES - 1, Duration::from_micros(10), None, NO_STALL);
    assert_eq!(c.tunnels, 1);
    assert_eq!(c.speed_n, 0);
    assert_eq!(c.speed.iter().sum::<u32>(), 0);
    assert_eq!(c.bytes_sum, 0);
    // ちょうど 1 KiB は数える
    c.observe(MIN_BYTES, Duration::from_secs(1), None, NO_STALL);
    assert_eq!(c.speed_n, 1);
    assert_eq!(c.speed[bucket_of(&SPEED_BOUNDS_BPS, 1024)], 1);
}

/// 中継の時間が 0 でも壊れない (上限なしの段に落ちるだけ)。
#[test]
fn a_zero_length_relay_does_not_divide_by_zero() {
    let mut c = TransferCounts::default();
    c.observe(1 << 30, Duration::ZERO, None, NO_STALL);
    assert_eq!(c.speed_n, 1);
    assert_eq!(c.speed[SPEED_BUCKETS - 1], 1, "上限なしの段");
}

/// 半閉じは半閉じで終わったトンネルだけ数える。
#[test]
fn only_half_closed_tunnels_land_in_the_half_close_buckets() {
    let mut c = TransferCounts::default();
    c.observe(4096, Duration::from_millis(10), None, NO_STALL);
    assert_eq!(c.half_close_n, 0);
    c.observe(
        4096,
        Duration::from_millis(10),
        Some(Duration::from_millis(120)),
        NO_STALL,
    );
    assert_eq!(c.half_close_n, 1);
    // 120 ms は 64 ms 〜 256 ms の段
    let at = bucket_of(&HALF_CLOSE_BOUNDS_MS, 120);
    assert_eq!(HALF_CLOSE_BOUNDS_MS[at], 256);
    assert_eq!(c.half_close[at], 1);
    assert_eq!(c.half_close_ms_sum, 120);
    // 相手がすぐ閉じた (0 ms) は 1 段目
    c.observe(
        4096,
        Duration::from_millis(10),
        Some(Duration::ZERO),
        NO_STALL,
    );
    assert_eq!(c.half_close[0], 1);
    assert_eq!(c.tunnels, 3);
}

/// 畳むと区間も合計も足し合わさる。
#[test]
fn merging_two_windows_adds_every_column() {
    let mut a = TransferCounts::default();
    a.observe(
        1 << 20,
        Duration::from_secs(1),
        Some(Duration::from_millis(8)),
        [20, 5],
    );
    let mut b = TransferCounts::default();
    b.observe(1 << 20, Duration::from_secs(1), None, [3, 4]);
    a.merge(&b);
    assert_eq!(a.tunnels, 2);
    assert_eq!(a.speed_n, 2);
    assert_eq!(a.speed.iter().sum::<u32>(), 2);
    assert_eq!(a.half_close_n, 1);
    assert_eq!(a.bytes_sum, 2 << 20);
    assert_eq!(a.relay_ms_sum, 2000);
    // 詰まりの向きも足し合わさる (T14.42)
    assert_eq!(a.stall_client_ms_sum, 23);
    assert_eq!(a.stall_origin_ms_sum, 9);
}

/// 窓は `/history` と同じ境目で閉じ、件数 0 の窓は残さない。
#[test]
fn windows_close_on_the_same_boundaries_as_history() {
    let w = TransferWindows::new();
    w.roll(1_700_000_000);
    w.observe(1 << 20, Duration::from_secs(1), None, NO_STALL);
    w.roll(1_700_000_005);
    // 何も終わらなかった 5 秒は窓を作らない
    w.roll(1_700_000_010);
    let (fine, _, total) = w.counts();
    assert_eq!(fine, 1, "件数 0 の窓は残さない");
    assert_eq!(total, 1);
    let json = w.to_json_res(0);
    assert!(json.contains("\"interval_secs\":5"), "{}", json);
    assert!(
        json.contains("\"keys\":[\"t\",\"tunnels\",\"speed_n\",\"speed\",\"half_close_n\""),
        "{}",
        json
    );
    assert!(json.contains("\"min_bytes\":1024"), "{}", json);
    assert!(json.contains("[1700000000,1,1,["), "{}", json);
    assert!(json.contains("\"windows\":1"), "{}", json);
    assert!(json.contains("\"recorded\":1"), "{}", json);
    // 1 時間の解像度は残していない
    assert_eq!(w.to_json_res(2), "null");
}

/// 5 秒の窓は 60 秒の窓にも足し込まれる (畳んだ本数は 1 本のまま)。
#[test]
fn the_minute_window_gets_the_closed_five_second_windows() {
    let w = TransferWindows::new();
    w.roll(1_700_000_000);
    for _ in 0..3 {
        w.observe(
            1 << 20,
            Duration::from_secs(1),
            Some(Duration::from_millis(4)),
            NO_STALL,
        );
    }
    w.roll(1_700_000_005);
    w.roll(1_700_000_065);
    let (fine, minute, total) = w.counts();
    assert_eq!((fine, minute, total), (1, 1, 3));
    let json = w.to_json_res(1);
    assert!(json.contains("\"interval_secs\":60"), "{}", json);
    // 60 秒の窓の始まりは 60 で丸めた時刻 (1,700,000,000 は 60 の倍数ではない)
    assert!(json.contains("[1699999980,3,3,["), "{}", json);
    assert!(json.contains("\"capacity\":1440"), "{}", json);
}

/// 窓が埋まったときの大きさ (1 窓 ≈ 120 B)。`/history` が太る分をここで押さえる。
#[test]
fn a_full_ring_stays_small_enough_for_history() {
    let w = TransferWindows::new();
    for i in 0..(RESOLUTIONS[0].1 as u64 + 5) {
        for _ in 0..200 {
            w.observe(
                987_654_321,
                Duration::from_secs(30),
                Some(Duration::from_millis(1234)),
                [4_294_967_295, 4_294_967_295],
            );
        }
        w.roll(1_700_000_000 + (i + 1) * 5);
    }
    let json = w.to_json_res(0);
    let windows = json.matches("[1700").count();
    assert_eq!(windows, RESOLUTIONS[0].1, "{} 窓", windows);
    assert!(json.len() <= 256 * 1024, "res=5 が {} B", json.len());
    println!(
        "transfer res=5 が満杯のとき: {} B ({} 窓 = 1 窓 {} B)",
        json.len(),
        windows,
        json.len() / windows
    );
}

/// `TransferCounts` が `u32` 化で 160 B に縮んでいること (T44.4)。
#[test]
fn transfer_counts_size_is_narrowed() {
    assert_eq!(std::mem::size_of::<TransferCounts>(), 160);
}

/// `TransferCounts` の件数と区間が `u32::MAX` で飽和すること (T44.4)。
#[test]
fn transfer_counts_saturates_on_u32_overflow() {
    let mut c = TransferCounts {
        tunnels: u32::MAX,
        speed_n: u32::MAX,
        speed: [u32::MAX; SPEED_BUCKETS],
        half_close_n: u32::MAX,
        half_close: [u32::MAX; HALF_CLOSE_BUCKETS],
        bytes_sum: u64::MAX - 10,
        relay_ms_sum: u64::MAX - 10,
        half_close_ms_sum: u64::MAX - 10,
        stall_client_ms_sum: u64::MAX - 1,
        stall_origin_ms_sum: u64::MAX - 1,
    };
    c.observe(
        1 << 20,
        Duration::from_secs(1),
        Some(Duration::from_millis(50)),
        [10, 20],
    );
    assert_eq!(c.tunnels, u32::MAX);
    assert_eq!(c.speed_n, u32::MAX);
    assert!(c.speed.iter().all(|&n| n == u32::MAX));
    assert_eq!(c.half_close_n, u32::MAX);
    assert!(c.half_close.iter().all(|&n| n == u32::MAX));
    assert_eq!(c.bytes_sum, u64::MAX);
    assert_eq!(c.relay_ms_sum, u64::MAX);
    assert_eq!(c.half_close_ms_sum, u64::MAX);
    assert_eq!(c.stall_client_ms_sum, u64::MAX);
    assert_eq!(c.stall_origin_ms_sum, u64::MAX);

    let mut a = TransferCounts {
        tunnels: u32::MAX - 1,
        speed_n: u32::MAX - 1,
        speed: [u32::MAX - 1; SPEED_BUCKETS],
        half_close_n: u32::MAX - 1,
        half_close: [u32::MAX - 1; HALF_CLOSE_BUCKETS],
        ..TransferCounts::default()
    };
    let b = TransferCounts {
        tunnels: 5,
        speed_n: 5,
        speed: [5; SPEED_BUCKETS],
        half_close_n: 5,
        half_close: [5; HALF_CLOSE_BUCKETS],
        ..TransferCounts::default()
    };
    a.merge(&b);
    assert_eq!(a.tunnels, u32::MAX);
    assert_eq!(a.speed_n, u32::MAX);
    assert!(a.speed.iter().all(|&n| n == u32::MAX));
    assert_eq!(a.half_close_n, u32::MAX);
    assert!(a.half_close.iter().all(|&n| n == u32::MAX));
}
