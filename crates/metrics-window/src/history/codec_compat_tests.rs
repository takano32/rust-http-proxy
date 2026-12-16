//! 標本 1 本の `.rrd` レコードのうち、T28.45 以降に追加した拡張列の余白互換・版 3 / 版 4 互換の試験
//! (T45.75 で `codec_tests.rs` から分けた)。

use super::tests::sample;
use super::*;

/// T28.45 の 2 つ (`excess` = 接続ごとの「確立 − カーネルの RTT」の窓と
/// `dns_fail_misses` = 名前解決に失敗した試みのミス) も**レコードの余白に足した**ので
/// `.rrd` の版は上がらない。
///
/// 見るのは 4 つ: (a) 103 項目が 1 レコードに収まり予備が残る、(b) T28.45 より前の
/// 86 項目のレコード (末尾はゼロ埋め) を読むと 2 つが 0 (= 空の窓) で、手前は 1 つもずれない、
/// (c) 値を入れた標本も往復する、(d) 粗い解像度へは `connect` と同じく足し合わせ、
/// `/history` の列は**末尾**に 5 つ (`excesses` `excess_ms_sum` `excess_ms_max`
/// `excess_buckets` `dns_fail_misses`)。
#[test]
fn the_rtt_excess_window_fits_in_the_slack_and_older_records_read_it_as_empty() {
    let mut s = sample(1_700_000_000);
    s.connect.observe(30);
    s.excess.observe(3);
    s.excess.observe(70);
    s.dns_misses = 4;
    s.dns_fail_misses = 3;
    s.gauge_n = 1;
    let enc = s.encode();
    // (a)
    const {
        assert!(
            SAMPLE_ITEMS >= 103,
            "86 + `excess` の窓 16 + `dns_fail_misses` 1 (T29.12 でさらに 16)"
        )
    };
    assert_eq!(enc.len(), SAMPLE_ITEMS * 8);
    assert!(
        enc.len() <= crate::rrd::SAMPLE_RECORD - 4 && SAMPLE_SPARE_ITEMS >= 1,
        "{} B、予備 {} 項目",
        enc.len(),
        SAMPLE_SPARE_ITEMS
    );
    // (c)
    assert_eq!(Sample::decode(&enc), Some(s));
    // (b) T28.45 より前の 86 項目
    let mut old = enc[..86 * 8].to_vec();
    old.resize(crate::rrd::SAMPLE_RECORD - 4, 0);
    let back = Sample::decode(&old).expect("T28.45 より前のレコードも読める");
    assert_eq!((back.excess, back.dns_fail_misses), (Window::default(), 0));
    assert_eq!(
        Sample {
            excess: Window::default(),
            dns_fail_misses: 0,
            ..s
        },
        back,
        "手前の項目は 1 つもずれない"
    );
    // (d) 畳むと足し合わせ
    let mut t = sample(1_700_000_005);
    t.excess.observe(1);
    t.dns_fail_misses = 2;
    let agg = Sample::downsample(&[s, t], 1_700_000_000);
    assert_eq!(agg.excess.count, 3);
    assert_eq!(agg.excess.ms_max, 70);
    assert_eq!(agg.excess.ms_sum, 74);
    assert_eq!(agg.dns_fail_misses, 5);
    let n = KEYS.iter().position(|k| *k == "excesses").unwrap();
    assert_eq!(
        &KEYS[n..n + 5],
        &[
            "excesses",
            "excess_ms_sum",
            "excess_ms_max",
            "excess_buckets",
            "dns_fail_misses"
        ]
    );
    assert_eq!(
        &KEY_KINDS[n..n + 5],
        &["delta", "delta", "peak", "buckets", "delta"]
    );
    // 行にその 5 列が並ぶ (後ろは T29.12 の空の窓)
    let h = History::default();
    h.push(s);
    let json = h.to_json();
    assert!(
        json.contains(",2,73,70,[0,0,1,0,0,0,1,0,0,0,0,0,0],3,0,0,0,"),
        "{}",
        json
    );
}

/// T29.12 の `conn_excess` (名前解決を除いた「確立 − カーネルの RTT」) も**レコードの余白に足した**ので
/// `.rrd` の版は上がらない。(a) 119 項目が 1 レコードに収まり予備が残る、(b) T29.12 より前の 103 項目の
/// レコードは空の窓で読み戻り手前は 1 つもずれない、(c) 畳むと足し合わせ、(d) `/history` の列は**末尾**に 4 つ。
#[test]
fn the_connect_minus_rtt_window_fits_in_the_slack_and_older_records_read_it_as_empty() {
    let mut s = sample(1_700_000_000);
    s.connect.observe(30);
    s.excess.observe(300);
    s.conn_excess.observe(3);
    s.conn_excess.observe(70);
    s.gauge_n = 1;
    let enc = s.encode();
    // (a)
    const {
        assert!(
            SAMPLE_ITEMS >= 119,
            "103 + `conn_excess` の窓 16 (T30.3 でさらに 2)"
        )
    };
    assert_eq!(enc.len(), SAMPLE_ITEMS * 8);
    const { assert!(SAMPLE_SPARE_ITEMS >= 1, "予備が残る") };
    assert_eq!(Sample::decode(&enc), Some(s));
    // (b)
    let mut old = enc[..103 * 8].to_vec();
    old.resize(crate::rrd::SAMPLE_RECORD - 4, 0);
    let back = Sample::decode(&old).expect("T29.12 より前のレコードも読める");
    assert_eq!(
        Sample {
            conn_excess: Window::default(),
            ..s
        },
        back,
        "手前の項目は 1 つもずれない"
    );
    // (c)
    let mut t = sample(1_700_000_005);
    t.conn_excess.observe(1);
    let agg = Sample::downsample(&[s, t], 1_700_000_000);
    assert_eq!(
        (
            agg.conn_excess.count,
            agg.conn_excess.ms_sum,
            agg.conn_excess.ms_max
        ),
        (3, 74, 70)
    );
    // (d)
    let n = KEYS.len();
    assert_eq!(
        &KEYS[n - 11..n - 7],
        &[
            "conn_excesses",
            "conn_excess_ms_sum",
            "conn_excess_ms_max",
            "conn_excess_buckets"
        ]
    );
    assert_eq!(
        &KEY_KINDS[n - 11..n - 7],
        &["delta", "delta", "peak", "buckets"]
    );
    let h = History::default();
    h.push(s);
    let json = h.to_json();
    assert!(
        json.contains(",2,73,70,[0,0,1,0,0,0,1,0,0,0,0,0,0],0,0,0,0,0,0,0]"),
        "{}",
        json
    );
}

/// T30.3 の `other_port_attempts` / `other_port_errors` (443・80 以外の宛先への試みとそのエラー。`/slo` の
/// `error_rate` が引く) も**レコードの余白に足した**ので `.rrd` の版は上がらない。(a) 121 項目が 1 レコードに
/// 収まり予備が残る、(b) T30.3 より前の 119 項目のレコードは 0 (= 引くものが無い = 旧の数え方) で読み戻り
/// 手前は 1 つもずれない、(c) 畳むと足し合わせ、(d) `/history` の列は**末尾**に 2 つ (`delta`)。
#[test]
fn the_other_port_counts_fit_in_the_slack_and_older_records_read_them_as_zero() {
    let mut s = sample(1_700_000_000);
    s.connect.observe(30);
    s.conn_excess.observe(3);
    s.errors = 7;
    s.other_port_attempts = 9;
    s.other_port_errors = 6;
    s.gauge_n = 1;
    let enc = s.encode();
    // (a)
    const { assert!(SAMPLE_ITEMS >= 121, "119 + T30.3 の 2 (T32.16 でさらに 1)") };
    assert_eq!(enc.len(), SAMPLE_ITEMS * 8);
    const { assert!(SAMPLE_SPARE_ITEMS >= 1, "予備が残る") };
    assert_eq!(Sample::decode(&enc), Some(s));
    // (b)
    let mut old = enc[..119 * 8].to_vec();
    old.resize(crate::rrd::SAMPLE_RECORD - 4, 0);
    let back = Sample::decode(&old).expect("T30.3 より前のレコードも読める");
    assert_eq!(
        Sample {
            other_port_attempts: 0,
            other_port_errors: 0,
            ..s
        },
        back,
        "手前の項目は 1 つもずれない"
    );
    // (c)
    let mut t = sample(1_700_000_005);
    t.other_port_attempts = 1;
    t.other_port_errors = 1;
    let agg = Sample::downsample(&[s, t], 1_700_000_000);
    assert_eq!((agg.other_port_attempts, agg.other_port_errors), (10, 7));
    // (d)
    let i = KEYS
        .iter()
        .position(|k| *k == "other_port_attempts")
        .unwrap();
    assert_eq!(
        &KEYS[i..i + 2],
        &["other_port_attempts", "other_port_errors"]
    );
    assert_eq!(&KEY_KINDS[i..i + 2], &["delta", "delta"]);
    let h = History::default();
    h.push(s);
    let json = h.to_json();
    assert!(
        json.contains(",1,3,3,[0,0,1,0,0,0,0,0,0,0,0,0,0],9,6,0,0,0,0,0]"),
        "{}",
        json
    );
}

/// T32.16 の `dns_fail_ms_sum` (名前解決に失敗した試みが払った ms。`dns_slow` が引く) も**レコードの余白に
/// 足した**ので `.rrd` の版は上がらない。(a) 122 項目が 1 レコードに収まり予備が 5 項目残る、(b) T32.16 より前の
/// 121 項目のレコードは 0 (= 引くものが無い) で読み戻り手前は 1 つもずれない、(c) 畳むと足し合わせ、
/// (d) `/history` の列は**末尾**に 1 つ (`delta`)。
#[test]
fn the_failed_dns_ms_fit_in_the_slack_and_older_records_read_them_as_zero() {
    let mut s = sample(1_700_000_000);
    s.dns_misses = 5;
    s.dns_ms_sum = 2_400;
    s.dns_fail_misses = 2;
    s.dns_fail_ms_sum = 2_100;
    s.other_port_errors = 4;
    s.gauge_n = 1;
    let enc = s.encode();
    // (a)
    const { assert!(SAMPLE_ITEMS >= 122, "121 + T32.16 の 1 (T33.3 でさらに 2)") };
    assert_eq!(enc.len(), SAMPLE_ITEMS * 8);
    const { assert!(SAMPLE_SPARE_ITEMS >= 1, "予備が残る") };
    assert_eq!(Sample::decode(&enc), Some(s));
    // (b)
    let mut old = enc[..121 * 8].to_vec();
    old.resize(crate::rrd::SAMPLE_RECORD - 4, 0);
    let back = Sample::decode(&old).expect("T32.16 より前のレコードも読める");
    assert_eq!(
        Sample {
            dns_fail_ms_sum: 0,
            web_dns_misses: 0,
            web_dns_ms_sum: 0,
            ..s
        },
        back,
        "手前の項目は 1 つもずれない"
    );
    // (c)
    let mut t = sample(1_700_000_005);
    t.dns_fail_ms_sum = 7;
    let agg = Sample::downsample(&[s, t], 1_700_000_000);
    assert_eq!(agg.dns_fail_ms_sum, 2_107);
    // (d)
    let n = KEYS.len();
    assert_eq!(KEYS[n - 5], "dns_fail_ms_sum");
    assert_eq!(KEY_KINDS[n - 5], "delta");
    let h = History::default();
    h.push(s);
    let json = h.to_json();
    assert!(json.contains(",0,4,2100,0,0,0,0]"), "{}", json);
}

/// T33.3 の `web_dns_misses`・`web_dns_ms_sum` (443・80 宛ての、名前解決に成功したミスの回数と ms。`dns_slow` が
/// 読む) も**レコードの余白に足した**ので `.rrd` の版は上がらない。(a) 124 項目が 1 レコードに収まり予備が 3 項目
/// 残る、(b) T33.3 より前の 122 項目のレコードは 0 で読み戻り手前は 1 つもずれない、(c) 畳むと足し合わせ、
/// (d) `/history` の列は**末尾**に 2 つ (`delta`)。
#[test]
fn the_web_dns_misses_fit_in_the_slack_and_older_records_read_them_as_zero() {
    let mut s = sample(1_700_000_000);
    s.dns_misses = 15;
    s.dns_ms_sum = 5_500;
    s.dns_fail_ms_sum = 100;
    s.dns_fail_misses = 1;
    s.web_dns_misses = 5;
    s.web_dns_ms_sum = 1_500;
    s.gauge_n = 1;
    let enc = s.encode();
    // (a)
    const { assert!(SAMPLE_ITEMS >= 124, "122 + T33.3 の 2 (T41.1 でさらに 1)") };
    assert_eq!(enc.len(), SAMPLE_ITEMS * 8);
    const { assert!(SAMPLE_SPARE_ITEMS >= 1, "予備が残る") };
    assert_eq!(Sample::decode(&enc), Some(s));
    // (b)
    let mut old = enc[..122 * 8].to_vec();
    old.resize(crate::rrd::SAMPLE_RECORD - 4, 0);
    let back = Sample::decode(&old).expect("T33.3 より前のレコードも読める");
    assert_eq!(
        Sample {
            web_dns_misses: 0,
            web_dns_ms_sum: 0,
            ..s
        },
        back,
        "手前の項目は 1 つもずれない"
    );
    // (c)
    let mut t = sample(1_700_000_005);
    t.web_dns_misses = 2;
    t.web_dns_ms_sum = 7;
    let agg = Sample::downsample(&[s, t], 1_700_000_000);
    assert_eq!((agg.web_dns_misses, agg.web_dns_ms_sum), (7, 1_507));
    // (d)
    let n = KEYS.len();
    assert_eq!(&KEYS[n - 4..n - 2], &["web_dns_misses", "web_dns_ms_sum"]);
    assert_eq!(&KEY_KINDS[n - 4..n - 2], &["delta", "delta"]);
    let h = History::default();
    h.push(s);
    let json = h.to_json();
    assert!(json.contains(",100,5,1500,0,0]"), "{}", json);
}

/// T41.1 の `known_peer_web_errors` (前に一度でもつながった相手への 443・80 宛ての、名前解決に成功したエラー。
/// 判定表 `T41` が読む) も**レコードの余白に足した**ので `.rrd` の版は上がらない。(a) 125 項目が 1 レコードに
/// 収まり予備が 2 項目残る、(b) T41.1 より前の 124 項目のレコードは 0 で読み戻り手前は 1 つもずれない、
/// (c) 畳むと足し合わせ、(d) `/history` の列は**末尾**に 1 つ (`delta`)。
#[test]
fn the_known_peer_web_errors_fit_in_the_slack_and_older_records_read_them_as_zero() {
    let mut s = sample(1_700_000_000);
    s.errors = 9;
    s.known_peer_web_errors = 4;
    s.web_dns_misses = 2;
    s.gauge_n = 1;
    let enc = s.encode();
    // (a)
    const { assert!(SAMPLE_ITEMS >= 125, "124 + T41.1 の 1 (T44.8 でさらに 1)") };
    assert_eq!(enc.len(), SAMPLE_ITEMS * 8);
    const { assert!(SAMPLE_SPARE_ITEMS >= 1, "予備が残る") };
    assert_eq!(Sample::decode(&enc), Some(s));
    // (b)
    let mut old = enc[..124 * 8].to_vec();
    old.resize(crate::rrd::SAMPLE_RECORD - 4, 0);
    let back = Sample::decode(&old).expect("T41.1 より前のレコードも読める");
    assert_eq!(
        Sample {
            known_peer_web_errors: 0,
            ..s
        },
        back,
        "手前の項目は 1 つもずれない"
    );
    // (c)
    let mut t = sample(1_700_000_005);
    t.known_peer_web_errors = 3;
    let agg = Sample::downsample(&[s, t], 1_700_000_000);
    assert_eq!(agg.known_peer_web_errors, 7);
    // (d)
    let n = KEYS.len();
    assert_eq!(KEYS[n - 2], "known_peer_web_errors");
    assert_eq!(KEY_KINDS[n - 2], "delta");
    let h = History::default();
    h.push(s);
    let json = h.to_json();
    assert!(json.contains(",0,2,0,4,0]"), "{}", json);
}

/// T44.8 の `web_dns_slow_misses` (443・80 宛ての成功した DNS ミスのうち 100 ms 以上の回数) も
/// レコードの余白に足したので `.rrd` の版は上がらない。
#[test]
fn the_web_dns_slow_misses_fit_in_the_slack_and_older_records_read_them_as_zero() {
    let mut s = sample(1_700_000_000);
    s.web_dns_misses = 3;
    s.web_dns_ms_sum = 1_377;
    s.web_dns_slow_misses = 1;
    s.gauge_n = 1;
    let enc = s.encode();
    assert_eq!(SAMPLE_ITEMS, 126, "125 + T44.8 の 1");
    assert_eq!(enc.len(), SAMPLE_ITEMS * 8);
    assert_eq!(SAMPLE_SPARE_ITEMS, 129);
    assert_eq!(Sample::decode(&enc), Some(s));

    // T44.8 より前の 125 項目のレコードは 0 で読み戻り手前は 1 つもずれない
    let mut old = enc[..125 * 8].to_vec();
    old.resize(crate::rrd::SAMPLE_RECORD - 4, 0);
    let back = Sample::decode(&old).expect("T44.8 より前のレコードも読める");
    assert_eq!(
        Sample {
            web_dns_slow_misses: 0,
            ..s
        },
        back,
        "手前の項目は 1 つもずれない"
    );

    // 畳むと足し合わせ
    let mut t = sample(1_700_000_005);
    t.web_dns_slow_misses = 2;
    let agg = Sample::downsample(&[s, t], 1_700_000_000);
    assert_eq!(agg.web_dns_slow_misses, 3);

    // `/history` の列は末尾に 1 つ (`delta`)
    let n = KEYS.len();
    assert_eq!(KEYS[n - 1], "web_dns_slow_misses");
    assert_eq!(KEY_KINDS[n - 1], "delta");
    let h = History::default();
    h.push(s);
    let json = h.to_json();
    assert!(json.contains(",3,1377,0,1]"), "{}", json);
}

/// 版 3 のペイロード長 (1,020 B) と版 4 のペイロード長 (2,044 B) が同一の `Sample` に復号される (T45.72)。
#[test]
fn a_version_three_payload_decodes_identically_to_version_four() {
    let mut s = sample(1_700_000_000);
    s.requests = 42_000;
    s.web_dns_slow_misses = 7;
    s.known_peer_web_errors = 3;
    s.gauge_n = 1;
    let enc = s.encode();
    let mut v3 = enc.clone();
    v3.resize(crate::rrd::V3_SAMPLE_RECORD - 4, 0);
    let mut v4 = enc;
    v4.resize(crate::rrd::SAMPLE_RECORD - 4, 0);
    assert_eq!(Sample::decode(&v3), Some(s));
    assert_eq!(Sample::decode(&v4), Some(s));
}
