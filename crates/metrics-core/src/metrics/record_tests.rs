//! 1 件の分類 (`Shape::of`) と区間への加算 (`Interval::observe`) の単体試験 (T34.30)。

use super::record::Shape;
use super::*;

fn detail() -> Detail {
    Detail::default()
}

/// 10 形の分類 (T34.30)。`counted`・`ms`・`other_port`・`web_error` の組み合わせを表で縛る。
#[test]
fn the_shape_of_one_request_is_a_pure_table() {
    let ms = |v| Some(Duration::from_millis(v));
    let rtt = Detail {
        origin_rtt_us: 4_500,
        dns_ms: 3,
        connect_ms: 10,
        ..detail()
    };
    let fb = Detail {
        first_byte_ms: Some(7),
        ..detail()
    };
    let dns = Detail {
        cause: Some(ErrCause::Dns),
        ..detail()
    };
    let timeout = Detail {
        cause: Some(ErrCause::Timeout),
        ..detail()
    };
    // (鍵, 結果, 時間, 内訳) → (connect, counted, ms, failed, excess, dns_failed, other_port, web_error)
    #[allow(clippy::type_complexity)]
    let table: [(&str, HostOutcome, Option<Duration>, &Detail, Shape); 10] = [
        // 1. CONNECT 443 の成功、RTT あり: excess は (13 − 4.5 → 9、10 − 4.5 → 6)
        (
            "connect://a:443",
            HostOutcome::Bypass,
            ms(12),
            &rtt,
            Shape {
                connect: true,
                counted: true,
                ms: Some(12),
                failed: false,
                excess: Some((9, 6)),
                dns_failed: false,
                other_port: false,
                web_error: false,
            },
        ),
        // 2. CONNECT 993 の成功: 443・80 以外の試み
        (
            "connect://m:993",
            HostOutcome::Bypass,
            ms(5),
            &detail(),
            Shape {
                connect: true,
                counted: true,
                ms: Some(5),
                failed: false,
                excess: None,
                dns_failed: false,
                other_port: true,
                web_error: false,
            },
        ),
        // 3. forward 80 の成功: 初バイトが窓の値になる
        (
            "http://a:80",
            HostOutcome::Miss,
            ms(40),
            &fb,
            Shape {
                connect: false,
                counted: true,
                ms: Some(7),
                failed: false,
                excess: None,
                dns_failed: false,
                other_port: false,
                web_error: false,
            },
        ),
        // 4. forward 8080 の成功 (`:8080` は `:80` で終わらない)
        (
            "http://a:8080",
            HostOutcome::Miss,
            ms(3),
            &detail(),
            Shape {
                connect: false,
                counted: true,
                ms: Some(3),
                failed: false,
                excess: None,
                dns_failed: false,
                other_port: true,
                web_error: false,
            },
        ),
        // 5. 時間の無い forward: 窓に入らないので試みでもない
        (
            "http://a:8080",
            HostOutcome::Hit,
            None,
            &detail(),
            Shape {
                connect: false,
                counted: true,
                ms: None,
                failed: false,
                excess: None,
                dns_failed: false,
                other_port: false,
                web_error: false,
            },
        ),
        // 6. `blocked://` は窓に入れない
        (
            "blocked://a:8443",
            HostOutcome::Blocked,
            ms(1),
            &detail(),
            Shape {
                connect: false,
                counted: false,
                ms: Some(1),
                failed: false,
                excess: None,
                dns_failed: false,
                other_port: false,
                web_error: false,
            },
        ),
        // 7. `loop://` も窓に入れない
        (
            "loop://self:8080",
            HostOutcome::Miss,
            ms(2),
            &detail(),
            Shape {
                connect: false,
                counted: false,
                ms: Some(2),
                failed: false,
                excess: None,
                dns_failed: false,
                other_port: false,
                web_error: false,
            },
        ),
        // 8. 443 の時間切れ: 名前解決に成功した 443・80 宛てのエラー
        (
            "connect://a:443",
            HostOutcome::Error,
            ms(3_000),
            &timeout,
            Shape {
                connect: true,
                counted: true,
                ms: Some(3_000),
                failed: true,
                excess: None,
                dns_failed: false,
                other_port: false,
                web_error: true,
            },
        ),
        // 9. 993 の時間切れ: 443・80 以外の試みのエラー
        (
            "connect://m:993",
            HostOutcome::Error,
            None,
            &timeout,
            Shape {
                connect: true,
                counted: true,
                ms: None,
                failed: true,
                excess: None,
                dns_failed: false,
                other_port: true,
                web_error: false,
            },
        ),
        // 10. 名前解決の失敗: 試みにも 443・80 のエラーにも数えない
        (
            "connect://nx:443",
            HostOutcome::Error,
            ms(20),
            &dns,
            Shape {
                connect: true,
                counted: true,
                ms: Some(20),
                failed: true,
                excess: None,
                dns_failed: true,
                other_port: false,
                web_error: false,
            },
        ),
    ];
    for (i, (host, outcome, took, d, want)) in table.iter().enumerate() {
        assert_eq!(
            Shape::of(host, *outcome, *took, d),
            *want,
            "{}: {}",
            i + 1,
            host
        );
    }
}

/// `Interval::observe` を `Metrics` なしで回す (T34.30)。成功は窓へ、失敗は件数と原因へ。
#[test]
fn the_interval_takes_one_shape_without_metrics() {
    let mut iv = Interval::default();
    let ok = Detail {
        origin_rtt_us: 2_000,
        connect_ms: 8,
        dns_ms: 2,
        dns_misses: 1,
        ..Detail::default()
    };
    let took = Some(Duration::from_millis(10));
    iv.observe(
        &Shape::of("connect://a:443", HostOutcome::Bypass, took, &ok),
        &ok,
    );
    let fail = Detail {
        cause: Some(ErrCause::Dns),
        dns_ms: 30,
        dns_misses: 2,
        ..Detail::default()
    };
    iv.observe(
        &Shape::of("connect://nx:993", HostOutcome::Error, took, &fail),
        &fail,
    );
    let fwd = Detail::default();
    iv.observe(
        &Shape::of("http://a:8080", HostOutcome::Miss, took, &fwd),
        &fwd,
    );
    assert_eq!((iv.connect.count, iv.connect.ms_sum), (1, 10));
    assert_eq!((iv.excess.count, iv.excess.ms_sum), (1, 8));
    assert_eq!((iv.conn_excess.count, iv.conn_excess.ms_sum), (1, 6));
    assert_eq!((iv.forward.count, iv.forward.ms_sum), (1, 10));
    assert_eq!(iv.errors, 1);
    assert_eq!(iv.errors_by_cause[ErrCause::Dns as usize], 1);
    assert_eq!((iv.dns_misses, iv.dns_ms_sum), (3, 32));
    assert_eq!((iv.dns_fail_misses, iv.dns_fail_ms_sum), (2, 30));
    // 8080 の成功だけが 443・80 以外の試み (名前解決の失敗は試みに入れない)
    assert_eq!((iv.other_port_attempts, iv.other_port_errors), (1, 0));
    // 443・80 宛ての名前解決のミスは呼ぶ側が別に足す
    assert_eq!((iv.web_dns_misses, iv.web_dns_ms_sum), (0, 0));
    assert_eq!(iv.wait.count, 0);
}

/// 窓に入る鍵の判定は 1 か所 (T34.40)。CONNECT はいつも、forward は `blocked://`・`loop://` 以外。
#[test]
fn the_counted_key_is_decided_by_the_prefix_only() {
    use super::host_table::counted_key;
    for (key, want) in [
        ("connect://a:443", true),
        ("connect://blocked://a:443", true),
        ("http://a:80", true),
        ("https://a:443", true),
        ("blocked://a:443", false),
        ("loop://self:8080", false),
        ("", true),
    ] {
        assert_eq!(counted_key(key), want, "{}", key);
    }
}

/// **T41.1**: 前に一度でもつながった相手 (行の `misses + bypass` が 1 以上) への失敗だけを原因別に数え、
/// そのうち 443・80 宛ての名前解決に成功したものを `known_web_errors` に数える。初めての相手・`HIT` だけの相手・
/// 表から追い出された相手は数えない。名前解決の失敗は原因別には入るが `known_web_errors` には入らない。
#[test]
fn only_failures_to_peers_reached_before_are_counted_as_known() {
    let m = Metrics::new();
    let d = Duration::from_millis(5);
    let took = Some(d);
    let fail = |cause| Detail {
        cause: Some(cause),
        ..Detail::default()
    };
    // 初めての相手: 数えない (行はこの失敗で作られる)
    m.record_host_detail(
        "connect://new:443",
        HostOutcome::Error,
        0,
        took,
        fail(ErrCause::Timeout),
    );
    // その行に成功が無いまま、もう一度失敗しても数えない
    m.record_host_detail(
        "connect://new:443",
        HostOutcome::Error,
        0,
        took,
        fail(ErrCause::Timeout),
    );
    // つながったことのある相手 (CONNECT の確立 = `BYPASS`) への失敗: 数える
    m.record_host_timed("connect://ok:443", HostOutcome::Bypass, 10, d);
    m.record_host_detail(
        "connect://ok:443",
        HostOutcome::Error,
        0,
        took,
        fail(ErrCause::Unreachable),
    );
    // 名前解決の失敗は原因別の `dns` に入るが、443・80 の数には入らない
    m.record_host_detail(
        "connect://ok:443",
        HostOutcome::Error,
        0,
        took,
        fail(ErrCause::Dns),
    );
    // 443・80 以外: 原因別には入るが、443・80 の数には入らない
    m.record_host_timed("connect://mail:993", HostOutcome::Bypass, 10, d);
    m.record_host_detail(
        "connect://mail:993",
        HostOutcome::Error,
        0,
        took,
        fail(ErrCause::Timeout),
    );
    // forward の `MISS` もつながったうちに入る。`HIT` だけの相手はつながったとは数えない
    m.record_host_timed("http://web:80", HostOutcome::Miss, 10, d);
    m.record_host_detail(
        "http://web:80",
        HostOutcome::Error,
        0,
        took,
        fail(ErrCause::Refused),
    );
    m.record_host_timed("http://cached:80", HostOutcome::Hit, 10, d);
    m.record_host_detail(
        "http://cached:80",
        HostOutcome::Error,
        0,
        took,
        fail(ErrCause::Refused),
    );
    let t = m.totals();
    assert_eq!(t.errors, 7, "全部の失敗");
    let mut want = [0u64; ERR_CAUSES];
    want[ErrCause::Unreachable as usize] = 1;
    want[ErrCause::Dns as usize] = 1;
    want[ErrCause::Timeout as usize] = 1;
    want[ErrCause::Refused as usize] = 1;
    assert_eq!(t.known_errors_by_cause, want);
    assert_eq!(
        t.known_web_errors, 2,
        "ok:443 の unreachable と web:80 の refused"
    );
    // 区間も同じ数 (5 秒の標本の元)
    let iv = m.take_interval();
    assert_eq!(iv.known_errors_by_cause, want);
    assert_eq!(iv.known_web_errors, 2);
    assert_eq!(m.take_interval().known_web_errors, 0, "読んだら 0 に戻る");
}

/// **T45.74** (T41.1 改善): 満杯の表から追い出された既知宛先でも再接続失敗を `known_peer_errors` に数える。
/// 一度も成功していない宛先は追い出されたあとも既知として数えない。
#[test]
fn a_peer_evicted_from_the_full_table_is_still_counted_as_known() {
    let m = Metrics::new();
    let now = crate::cache::now_epoch();
    let rows = (0..MAX_HOSTS)
        .map(|i| {
            let s = HostStats {
                requests: 1,
                bypass: 1,
                last_seen: now - if i == 0 { 20 } else { 14 } * 86_400,
                ..HostStats::default()
            };
            (format!("connect://h{i}.example:443"), s)
        })
        .collect();
    m.restore(rows, Vec::new());
    let took = Some(Duration::from_millis(5));
    let fail = Detail {
        cause: Some(ErrCause::Timeout),
        ..Detail::default()
    };
    // 行が残っている相手 (h1) は数える
    m.record_host_detail(
        "connect://h1.example:443",
        HostOutcome::Error,
        0,
        took,
        fail,
    );
    assert_eq!(m.totals().known_web_errors, 1);
    // 新しい鍵で h0 (いちばん古い) を追い出してから、h0 に失敗しても既知宛先として数える
    m.record_host("connect://new.example:443", HostOutcome::Bypass, 0);
    assert!(m.hosts_evicted() >= 1);
    m.record_host_detail(
        "connect://h0.example:443",
        HostOutcome::Error,
        0,
        took,
        fail,
    );
    assert_eq!(
        m.totals().known_web_errors,
        2,
        "追い出された既知宛先も known_peer_errors に計上される"
    );
    assert_eq!(
        m.totals().known_errors_by_cause[ErrCause::Timeout as usize],
        2
    );
}

/// **T46.9**: 大文字ホストは小文字に統合され、満杯時の単発非 443/80 nxdomain/timeout は
/// 既存ホストを追い出さず直接 `other` へ計上される。
#[test]
fn host_table_lowercases_keys_and_routes_nonweb_first_errors_to_other_when_full() {
    let m = Metrics::new();
    // 大文字・小文字が統合されること
    m.record_host("connect://imap.SINA.COM:993", HostOutcome::Bypass, 100);
    m.record_host("connect://imap.sina.com:993", HostOutcome::Bypass, 200);
    let rows = m.hosts_sorted();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, "connect://imap.sina.com:993");
    assert_eq!(rows[0].1.requests, 2);

    // 表を MAX_HOSTS 件の正常ホストで満杯にする
    for i in 1..MAX_HOSTS {
        m.record_host(
            &format!("connect://good-{i}.example:443"),
            HostOutcome::Bypass,
            50,
        );
    }
    assert_eq!(m.hosts_sorted().len(), MAX_HOSTS);
    assert_eq!(m.hosts_evicted(), 0);

    // 満杯時に非 443/80 ポートへの初回 nxdomain / timeout が来ても既存行を追い出さない
    for i in 0..20 {
        m.record_host_detail(
            &format!("connect://bad-{i}.mail.example:993"),
            HostOutcome::Error,
            0,
            None,
            Detail {
                cause: Some(ErrCause::Dns),
                dns_cause: Some(DnsCause::Nxdomain),
                ..Detail::default()
            },
        );
        m.record_host_detail(
            &format!("connect://timeout-{i}.mail.example:995"),
            HostOutcome::Error,
            0,
            None,
            Detail {
                cause: Some(ErrCause::Timeout),
                ..Detail::default()
            },
        );
    }
    assert_eq!(
        m.hosts_evicted(),
        0,
        "非 Web 初回 nxdomain/timeout で追い出しが発生しない"
    );
    let map: std::collections::HashMap<_, _> = m.hosts_sorted().into_iter().collect();
    assert_eq!(map.get("other").map(|s| s.errors), Some(40));
    assert!(map.contains_key("connect://good-1.example:443"));
}

/// **T46.22**: `detail.sni_ip_literal` が `sni_ip_literals` カウンタと `/status` 末尾へ反映される。
#[test]
fn sni_ip_literals_counter_is_recorded_and_exposed_in_status() {
    let m = Metrics::new();
    m.record_host_detail(
        "connect://93.184.216.34:443",
        HostOutcome::Bypass,
        10,
        None,
        Detail {
            sni_ip_literal: true,
            ..Detail::default()
        },
    );
    assert_eq!(
        m.sni_ip_literals.load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    let status = m.to_json();
    assert!(
        status.ends_with(r#","sni_ip_literals":1}"#.replace(r#"\""#, r#"""#).as_str())
            || status.ends_with(r#","sni_ip_literals":1}"#),
        "{}",
        &status[status.len().saturating_sub(80)..]
    );
    assert!(status.contains(r#""pool":{"hits":0,"misses":0,"hit_ratio":0.0000,"#));
}

/// **T47.1**: 外部の断続失敗ホスト (累計エラー >= 10 かつエラー > 成功) は
/// `known_web_errors` から外れ、通常健全ホストのエラー増加は引き続き全件計上されること。
#[test]
fn t47_1_intermittent_high_failure_host_is_excluded_from_known_web_errors() {
    let m = Metrics::new();
    let took = Some(Duration::from_millis(3_000));
    let timeout = Detail {
        cause: Some(ErrCause::Timeout),
        ..Detail::default()
    };
    // 外部断続失敗ホスト: 12 回成功した後に 100 回タイムアウトする
    for _ in 0..12 {
        m.record_host("connect://flaky.skifi-ns.ru:443", HostOutcome::Bypass, 100);
    }
    for _ in 0..100 {
        m.record_host_detail(
            "connect://flaky.skifi-ns.ru:443",
            HostOutcome::Error,
            0,
            took,
            timeout,
        );
    }
    // 最初の 12 件 (errors <= ok) のみ計上され、13 件目以降 (errors >= 10 && errors > ok) は
    // 既知健全ピアから降格されて known_web_errors に積まれない
    assert_eq!(m.totals().known_web_errors, 12);

    // 通常健全ホスト: 200 回成功した後に 5 回タイムアウトする → 5 件すべて known_web_errors に入る
    for _ in 0..200 {
        m.record_host("connect://healthy.example:443", HostOutcome::Bypass, 100);
    }
    for _ in 0..5 {
        m.record_host_detail(
            "connect://healthy.example:443",
            HostOutcome::Error,
            0,
            took,
            timeout,
        );
    }
    assert_eq!(m.totals().known_web_errors, 17);
}
