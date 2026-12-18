//! (1) `connect_p95` の試験 (確立の「確立 − RTT」の p95)。

use super::*;

/// (1) 確立の p95 が基準値の 3 倍以上かつ 50 ms 以上。
#[test]
fn a_slow_connect_p95_fires_once_and_clears() {
    let h = History::default();
    let mut d = Detector::new();
    // 1 時間の平常時 (基準値 = 10 ms)
    let (mut t, quiet) = calm(&h, &mut d, 0, BASE_SECS);
    assert!(quiet.is_empty(), "平常時に立ってはいけない: {:?}", quiet);
    // 10 分のバースト (250 ms)
    let mut fired = Vec::new();
    while t < BASE_SECS + 600 {
        fired.extend(feed(&h, &mut d, connects(t, 2, 250)));
        t += 5;
    }
    assert_eq!(fired.len(), 1, "立つのは 1 回だけ: {:?}", fired);
    assert!(!fired[0].cleared);
    assert_eq!(fired[0].kind, Kind::ConnectP95);
    assert_eq!(
        fired[0].text,
        // 基準値の窓 (1 時間) に入る本数は、5 秒のリングが 6 時間になった T14.32 以降 1,442
        "connect_p95: connect-rtt p95 136 ms over 5m is 13.9x the 1h baseline 9.8 ms (122 of 1442 connects)"
    );
    // 平常時に戻して 15 分 (窓から抜けるのに 5 分 + 外れたまま 5 分)
    let (_, back) = calm(&h, &mut d, t, 900);
    assert_eq!(back.len(), 1, "解除も 1 回だけ: {:?}", back);
    assert!(back[0].cleared);
    assert!(
        back[0].text.starts_with("cleared: connect_p95 after "),
        "{}",
        back[0].text
    );
    assert!(d.firing().is_empty());
}

/// (9) 確立が 20 本に満たない 5 分の窓では `connect_p95` を立てない。
///
/// p95 は 250 ms 超が 1〜2 本しかない窓では**窓の最大値に潰れる**
/// (仕様なので触らない)。257 / 265 / 275 ms で立った件はどれもこれだった。
#[test]
fn connect_p95_needs_twenty_samples_in_the_window() {
    let h = History::default();
    let mut d = Detector::new();
    // 基準値 (1 時間で 10 ms) を作る
    let (mut t, quiet) = calm(&h, &mut d, 0, BASE_SECS);
    assert!(quiet.is_empty(), "{:?}", quiet);
    // 5 分ぶん静かにして、直近の窓から確立を抜く
    while t < BASE_SECS + WINDOW_SECS + 5 {
        assert!(feed(&h, &mut d, point(t)).is_empty());
        t += 5;
    }
    // 19 本の 250 ms では立たない (窓の最大値に潰れた p95 で立てない)
    let mut p = connects(t, 19, 250);
    p.t = t;
    assert!(feed(&h, &mut d, p).is_empty(), "19 本では立ってはいけない");
    t += 5;
    // 20 本目で立つ
    let fired = feed(&h, &mut d, connects(t, 1, 250));
    assert_eq!(fired.len(), 1, "{:?}", fired);
    assert_eq!(fired[0].kind, Kind::ConnectP95);
    assert_eq!(CONNECT_MIN_SAMPLES, 20);
}

/// **T29.11**: `connect_p95` は「確立 − RTT」(名前解決を除く) で読む。遠い宛先の割合が動いて確立そのものの
/// p95 が上がっても (0.28.48 の 00:25 の窓: 確立 p95 122 ms・`connect − RTT` の p95 1 ms) 立たず、
/// RTT を引いても遅い確立が 20 本あれば立つ。基準値の p95 が 0 ms (全部 RTT ちょうど) でも立てる。
/// 基準値が底 (1 ms 以下) なので、上回った ms で見る (T39.3。100 ms 遅いだけでは立たず、600 ms で立つ)。
#[test]
fn connect_p95_reads_the_excess_over_rtt() {
    // (a) 遠い宛先 (RTT 250 ms) の確立が増えただけ = 確立は 252 ms でも RTT を引けば 2 ms
    let h = History::default();
    let mut d = Detector::new();
    let mut t = 0;
    while t < BASE_SECS {
        assert!(feed(&h, &mut d, connects_far(t, 2, 12, 10)).is_empty());
        t += 5;
    }
    let mut fired = Vec::new();
    while t < BASE_SECS + 600 {
        fired.extend(feed(&h, &mut d, connects_far(t, 2, 252, 250)));
        t += 5;
    }
    assert!(fired.is_empty(), "距離で立ってはいけない: {:?}", fired);
    // (b) RTT を引いても 100 ms 遅い確立が 5 分に 20 本 → 立つ (基準値の p95 は 0〜1 ms)
    let h = History::default();
    let mut d = Detector::new();
    let mut t = 0;
    while t < BASE_SECS {
        assert!(feed(&h, &mut d, connects_far(t, 2, 10, 10)).is_empty());
        t += 5;
    }
    // 5 分ぶん静かにして、直近の窓から確立を抜く
    while t < BASE_SECS + WINDOW_SECS + 5 {
        assert!(feed(&h, &mut d, point(t)).is_empty());
        t += 5;
    }
    let mut slow = connects_far(t, 20, 110, 10);
    slow.t = t;
    assert!(
        feed(&h, &mut d, slow).is_empty(),
        "底の基準値を 100 ms 上回っても立たない (T39.3)"
    );
    t += 5;
    // 5 分ぶん静かにして、直近の窓から 100 ms の確立を抜く
    let quiet_until = t + WINDOW_SECS + 5;
    while t < quiet_until {
        assert!(feed(&h, &mut d, point(t)).is_empty());
        t += 5;
    }
    let mut p = connects_far(t, 19, 610, 10);
    p.t = t;
    assert!(feed(&h, &mut d, p).is_empty(), "19 本では立たない");
    t += 5;
    let fired = feed(&h, &mut d, connects_far(t, 1, 610, 10));
    assert_eq!(fired.len(), 1, "{:?}", fired);
    assert_eq!(fired[0].kind, Kind::ConnectP95);
    assert!(
        fired[0].text.starts_with(
            "connect_p95: connect-rtt p95 600 ms over 5m is 599 ms above the 1h baseline 1.0 ms ("
        ),
        "{}",
        fired[0].text
    );
}

/// 起動から 10 分は `connect_p95` を立てない (T39.3)。
///
/// `/history` のリングは状態ファイルから読み戻すので、起動直後でも基準値の窓には前のプロセスの
/// 標本が入っている。そこへ繋ぎ直しの一山が来ると、0.38.10 のどちらの起動でも 1 分後に立っていた。
#[test]
fn connect_p95_waits_for_the_warmup_after_a_start() {
    let h = History::default();
    let mut d = Detector::new();
    // 前のプロセスの 1 時間 (読み戻した基準値 = 10 ms)
    let (mut t, quiet) = calm(&h, &mut d, 0, BASE_SECS);
    assert!(quiet.is_empty(), "{:?}", quiet);
    // ここで起動し直した。最初の 10 分は、繋ぎ直しの一山 (250 ms が 20 本) があっても立たない
    let started = t;
    let mut fired = Vec::new();
    while t < started + CONNECT_WARMUP_SECS {
        let up = t - started;
        let p = if up < 100 {
            with_one_slow(t)
        } else {
            connects(t, 2, 10)
        };
        fired.extend(feed_uptime(&h, &mut d, p, up));
        t += 5;
    }
    assert!(fired.is_empty(), "暖機中に立った: {:?}", fired);
    // 暖機を抜けたあとの同じ一山は立つ
    let mut fired = Vec::new();
    for _ in 0..20 {
        fired.extend(feed_uptime(&h, &mut d, with_one_slow(t), t - started));
        t += 5;
    }
    assert_eq!(fired.len(), 1, "{:?}", fired);
    assert_eq!(fired[0].kind, Kind::ConnectP95);
}

/// T47.3: 基準値が底 (<= 1 ms) で 5 分窓の 93% 以上が <= 1 ms のまま少数の 1 秒 SYN 再送だけが
/// 混入しても `connect_p95` は誤発火せず、上位 10% 以上に波及した遅延では発火すること。
#[test]
fn t47_3_connect_p95_ignores_isolated_syn_retransmits_when_p90_is_fast() {
    let h = History::default();
    let mut d = Detector::new();
    // 1 時間ぶん 1 ms (底の基準値)
    let mut t = 0;
    for _ in 0..(BASE_SECS / 5) {
        let _ = feed(&h, &mut d, connects(t, 2, 1));
        t += 5;
    }
    // 5 分窓: 56 本が 1 ms、4 本だけ 1,000 ms (p95 は 1,000+ ms だが p90 <= 1 ms)
    let mut fired = Vec::new();
    for i in 0..30 {
        let mut p = connects(t, if i < 26 { 2 } else { 1 }, 1);
        if i >= 26 {
            p.connect.observe(1_000);
            p.excess.observe(1_000);
            p.conn_excess.observe(1_000);
        }
        fired.extend(feed(&h, &mut d, p));
        t += 5;
    }
    assert!(
        !fired.iter().any(|e| e.kind == Kind::ConnectP95),
        "少数の SYN 再送だけで connect_p95 が誤発火した: {fired:?}"
    );
    // 上位 10% 以上 (各標本 2 本中 1 本) が 1,000 ms なら p90 >= 25 ms で確実に発火する
    let mut fired2 = Vec::new();
    for _ in 0..10 {
        let mut p = connects(t, 1, 1);
        p.connect.observe(1_000);
        p.excess.observe(1_000);
        p.conn_excess.observe(1_000);
        fired2.extend(feed(&h, &mut d, p));
        t += 5;
    }
    assert!(
        fired2.iter().any(|e| e.kind == Kind::ConnectP95),
        "上位 10% 以上に波及した遅延で connect_p95 が発火しなかった"
    );
}

/// 10 ms の確立 2 本と、250 ms の確立 1 本の標本。
fn with_one_slow(t: u64) -> Sample {
    let mut p = connects(t, 2, 10);
    p.connect.observe(250);
    p.excess.observe(250);
    p.conn_excess.observe(250);
    p
}
