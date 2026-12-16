//! 標本 1 本の `.rrd` のレコード (`Sample::encode` / `decode`) と予備の試験
//! (T34.28 で `tests.rs` から移した。T28.45 以降の拡張列の互換試験は T45.75 で `codec_compat_tests.rs` へ分けた)。

use super::codec::V3_FIXED_ITEMS;
use super::tests::sample;
use super::*;

/// 全部の欄に**違う値**を入れて `.rrd` のレコードへ往復させる。
///
/// 縛っているのは値の保存だけでなく **[`Sample::encode`] と [`Sample::decode`] の
/// 並びが同じこと**。`/history` の列数を見る検査 (`the_history_json_is_compact`) は
/// 順番の食い違いを通してしまい、統計が別の意味で読み戻る (T15.0)。
/// 同じ値を 2 つ置くとその 2 つの入れ替えが見えなくなるので、**値は全部違える**こと。
#[test]
fn sample_encoding_round_trips() {
    let mut connect = Window::default();
    connect.observe(257);
    connect.observe(3);
    let mut forward = Window::default();
    forward.observe(9999);
    // `connect` / `forward` のどちらとも件数・合計・最大・段が違う窓 (T15.0)
    let mut wait = Window::default();
    wait.observe(1);
    wait.observe(40);
    wait.observe(4000);
    // T28.45 の「確立 − RTT」の窓も、ほかの 3 つと全部違える
    let mut excess = Window::default();
    excess.observe(2);
    excess.observe(60);
    excess.observe(61);
    excess.observe(700);
    // T29.12 の名前解決を除いた窓も、ほかの 4 つと全部違える
    let mut conn_excess = Window::default();
    conn_excess.observe(4);
    conn_excess.observe(30);
    let s = Sample {
        t: 5,
        requests: 6,
        bytes: 7,
        active: 8,
        hits: 9,
        misses: 10,
        stores: 11,
        evictions: 12,
        mem_used: 13,
        mem_limit: 14,
        disk_used: 15,
        disk_limit: 16,
        rss: 17,
        connect,
        forward,
        errors: 18,
        errors_by_cause: [1, 2, 3, 4, 5, 6, 7, 8],
        dns_misses: 19,
        dns_ms_sum: 20,
        threads: 21,
        fds: 22,
        max_fds: 23,
        active_max: 24,
        threads_max: 25,
        fds_max: 26,
        evicted_idle: 27,
        wait,
        dns_warm: 28,
        requests_delta: 29,
        bytes_delta: 30,
        active_peak: 31,
        dns_warm_max: 32,
        dns_warm_sum: 33,
        gauge_n: 34,
        excess,
        dns_fail_misses: 35,
        conn_excess,
        other_port_attempts: 36,
        other_port_errors: 37,
        dns_fail_ms_sum: 38,
        web_dns_misses: 39,
        web_dns_ms_sum: 40,
        known_peer_web_errors: 41,
        web_dns_slow_misses: 42,
    };
    let enc = s.encode();
    assert!(
        enc.len() <= crate::rrd::SAMPLE_RECORD - 4,
        "{} > {}",
        enc.len(),
        crate::rrd::SAMPLE_RECORD - 4
    );
    assert_eq!(Sample::decode(&enc), Some(s));
    assert_eq!(Sample::decode(&[0u8; 104]), None);

    // T15.0 で足した 20 項目が**レコードの末尾**に並んでいること (手前の欄は
    // 1 つも動いていない = 版 3 のレコードがそのまま読み継げる)
    let mut d = crate::rrd::Dec(&enc[V3_FIXED_ITEMS * 8..]);
    assert_eq!(
        Window::decode(&mut d),
        wait,
        "予備の先頭は `wait` の窓 16 項目"
    );
    assert_eq!(
        [d.u64(), d.u64(), d.u64(), d.u64()],
        [28, 29, 30, 31],
        "`dns_warm` `requests_delta` `bytes_delta` `active_peak` の順"
    );
    // T16.0 の 3 項目はそのうしろ
    assert_eq!(
        [d.u64(), d.u64(), d.u64()],
        [32, 33, 34],
        "`dns_warm_max` `dns_warm_sum` `gauge_n` の順"
    );
    // T28.45 の 17 項目はさらにそのうしろ
    assert_eq!(Window::decode(&mut d), excess, "`excess` の窓 16 項目");
    assert_eq!(d.u64(), 35, "`dns_fail_misses`");
    // T29.12 の窓 16 項目、T30.3 の 2 項目はさらにそのうしろ
    assert_eq!(
        Window::decode(&mut d),
        conn_excess,
        "`conn_excess` の窓 16 項目"
    );
    assert_eq!(
        [d.u64(), d.u64()],
        [36, 37],
        "`other_port_attempts` `other_port_errors` の順"
    );
    // T32.16 の 1 項目、T33.3 の 2 項目はさらにそのうしろ
    assert_eq!(d.u64(), 38, "`dns_fail_ms_sum`");
    assert_eq!(
        [d.u64(), d.u64()],
        [39, 40],
        "`web_dns_misses` `web_dns_ms_sum` の順"
    );
    // T41.1 の 1 項目はさらにそのうしろ
    assert_eq!(d.u64(), 41, "`known_peer_web_errors`");
    assert_eq!(d.u64(), 42, "`web_dns_slow_misses`");
}

/// 版 3 の予備は **60 項目ぶんで始まり、まだ残っている** (T14.14 の受け入れ基準)。
///
/// 「これから足される欄」を今のコードで真似る: 固定の欄のうしろに残っている予備
/// ([`SAMPLE_SPARE_ITEMS`]) ぶんの `u64` を書いて `.rrd` に往復させ、
/// (a) 1 レコード (1,024 B) に収まる、(b) 全部そのまま読み戻る、
/// (c) **その欄を知らない今の `decode` は固定の欄だけを読んで 1 つもずれない**、の 3 つを見る。
///
/// **T14.14 の 60 は「版 3 を始めた時点の予備」** ([`V3_SPARE_ITEMS`] = 64) の話で、
/// 欄を足すたびに減る今の予備の話ではない。T14.14 はそれを
/// `SAMPLE_SPARE_ITEMS >= 60` と書き損ねていて、**4 項目を超えて足すと組み立てで
/// 落ちた** (T15.0 で式を直した。60 項目は T14.6 の閉じた理由 8 + 寿命とバイトの 24・
/// T14.10 の canary 2・T14.12 のカーネルと cgroup 23 を全部載せてもまだ入る量)。
#[test]
fn the_version3_slack_started_at_sixty_and_what_is_left_survives_a_round_trip() {
    use crate::rrd::ring::Ring;
    use crate::rrd::{Dec, Enc, Rrd};

    assert_eq!(crate::rrd::SAMPLE_RECORD, 2048, "版 4 の標本のレコード");
    assert_eq!(
        V3_SPARE_ITEMS, 64,
        "版 3 を始めた時点の予備 516 B = 64 項目"
    );
    assert_eq!(
        V4_SPARE_ITEMS, 129,
        "版 4 を始めた時点の予備 1,036 B = 129 項目"
    );
    // 「版 3 の予備は 60 項目ぶん」と「今の予備が 1 項目以上」は上の `const _: ()` が
    // 組み立てのときに見ている (ここで書くと `clippy::assertions_on_constants`)
    let n = SAMPLE_SPARE_ITEMS as u64;
    let mut s = sample(1_700_000_000);
    s.requests = 12_345;
    s.evicted_idle = 7;
    s.active_peak = 9;
    let mut rec = s.encode();
    let mut e = Enc::new();
    for i in 1..=n {
        e.u64(i * 11);
    }
    rec.extend_from_slice(&e.0);
    assert_eq!(rec.len(), (SAMPLE_ITEMS + SAMPLE_SPARE_ITEMS) * 8);
    assert!(
        rec.len() <= crate::rrd::SAMPLE_RECORD - 4,
        "予備を使い切ると {} B で 1 レコードに入らない",
        rec.len()
    );

    let path = std::env::temp_dir().join(format!("shp-spare-{}", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let (rrd, _) = Rrd::open(&path).unwrap();
    let (mut ring, _) = Ring::load(&rrd, rrd.layout.history_fine).unwrap();
    ring.push(&rrd, &rec).unwrap();
    let (_, got) = Ring::load(&rrd, rrd.layout.history_fine).unwrap();
    assert_eq!(got.len(), 1);
    // (c) 足した欄を知らない今のコードでも、固定の欄は 1 つもずれない
    assert_eq!(Sample::decode(&got[0]), Some(s));
    // (b) 足した項目もそのまま残っている
    let mut d = Dec(&got[0]);
    for _ in 0..SAMPLE_ITEMS {
        d.u64();
    }
    for i in 1..=n {
        assert_eq!(d.u64(), i * 11, "予備の {} 項目目", i);
    }
    let _ = std::fs::remove_file(&path);
}

/// `evicted_idle` は**レコードの余白に足した**ので `.rrd` の版は上がらない (T14.2)。
///
/// 見るのは 2 つ: (a) 63 項目が領域 (508 B) に収まっていて、まだ余白があること、
/// (b) 版 2 で書かれた 62 項目のレコード (末尾はゼロ埋め) を読むと
/// `evicted_idle` が 0 になり、**手前の項目は 1 つもずれない**こと。
/// ずれるような足し方をすると、統計を捨てずに済まなくなる。
#[test]
fn evicted_idle_fits_in_the_record_slack_and_old_records_still_decode() {
    let mut s = sample(1_700_000_000);
    s.active_max = 240;
    s.threads_max = 128;
    s.fds_max = 1010;
    s.max_fds = 1024;
    s.evicted_idle = 7;
    let enc = s.encode();
    assert_eq!(
        enc.len(),
        SAMPLE_ITEMS * 8,
        "固定の欄だけで {} 項目 × 8 B",
        SAMPLE_ITEMS
    );
    assert!(
        enc.len() <= crate::rrd::SAMPLE_RECORD - 4,
        "{} > {} (版を上げずには入らない)",
        enc.len(),
        crate::rrd::SAMPLE_RECORD - 4
    );
    assert_eq!(Sample::decode(&enc), Some(s));

    // 版 2 のレコード = 最後の 1 項目が無く、領域の残りはゼロ埋め
    let mut old = enc[..62 * 8].to_vec();
    old.resize(crate::rrd::SAMPLE_RECORD - 4, 0);
    let back = Sample::decode(&old).expect("版 2 のレコードも読める");
    assert_eq!(back.evicted_idle, 0, "無い項目は 0");
    assert_eq!(
        Sample {
            evicted_idle: 0,
            ..s
        },
        back,
        "手前の項目は 1 つもずれない"
    );
}

/// T15.0 の 20 列も**レコードの余白に足した**ので `.rrd` の版は上がらない。
///
/// 見るのは 3 つ: (a) 83 項目が 1 レコード (1,020 B) に収まっていて予備が残っている、
/// (b) **版 3 の 63 項目のレコード** (末尾はゼロ埋め) を読むと新しい 20 列が 0 になり、
/// **手前の項目は 1 つもずれない**、(c) その 20 列の値を入れた標本も往復する。
#[test]
fn the_new_columns_fit_in_the_record_slack_and_version3_records_still_decode() {
    let mut s = sample(1_700_000_000);
    s.active_max = 240;
    s.evicted_idle = 7;
    s.wait.observe(12);
    s.wait.observe(3400);
    s.dns_warm = 5;
    s.requests_delta = 1234;
    s.bytes_delta = 987_654;
    s.active_peak = 251;
    let enc = s.encode();
    // (a)
    assert_eq!(
        SAMPLE_ITEMS - 17 - 16 - 2 - 1 - 2 - 1 - 1,
        86,
        "63 + `wait` の窓 16 + 4 列 + T16.0 の 3 列 (+ T28.45 の 17 + T29.12 の 16 + T30.3 の 2 + T32.16 の 1 + T33.3 の 2 + T41.1 の 1)"
    );
    assert_eq!(enc.len(), SAMPLE_ITEMS * 8);
    assert!(
        enc.len() <= crate::rrd::SAMPLE_RECORD - 4 && SAMPLE_SPARE_ITEMS >= 1,
        "{} B、予備 {} 項目",
        enc.len(),
        SAMPLE_SPARE_ITEMS
    );
    // (c)
    assert_eq!(Sample::decode(&enc), Some(s));

    // (b) 版 3 のレコード = 手前の 63 項目だけ書かれていて、残りはゼロ埋め
    let mut v3 = enc[..V3_FIXED_ITEMS * 8].to_vec();
    v3.resize(crate::rrd::SAMPLE_RECORD - 4, 0);
    let back = Sample::decode(&v3).expect("版 3 のレコードも読める");
    assert_eq!(
        (
            back.wait,
            back.dns_warm,
            back.requests_delta,
            back.bytes_delta,
            back.active_peak
        ),
        (Window::default(), 0, 0, 0, 0),
        "無い項目は 0"
    );
    assert_eq!(
        Sample {
            wait: Window::default(),
            dns_warm: 0,
            requests_delta: 0,
            bytes_delta: 0,
            active_peak: 0,
            ..s
        },
        back,
        "手前の項目は 1 つもずれない"
    );
}
