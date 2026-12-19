//! `health` モジュールの単体試験 (T49.30)。

use super::*;

fn detail() -> Detail {
    Detail::Raw("\"n\":1")
}

/// **`fatal` な検査**が偽のときだけ 503 (T15.0)。
///
/// この 2 行 (`ok` と `serving`) はこの単位でいちばん効く振舞いで、取り違えても
/// 口を叩くテストでは (`cpu` が読める機械でしか偽にならないので) 気づけない。
#[test]
fn a_soft_check_turns_ok_false_but_keeps_serving() {
    let all_true = [
        Check::new("listening", true, detail()),
        Check::soft("cpu", true, detail()),
        Check::skipped("fds"),
    ];
    assert_eq!(verdict(&all_true), (true, true), "全部真");

    let soft_false = [
        Check::new("listening", true, detail()),
        // 絞られている = 遅いが動いている。**状態は 200 のまま**
        Check::soft("cpu", false, detail()),
    ];
    assert_eq!(verdict(&soft_false), (false, true), "soft な偽は 200");

    let fatal_false = [
        Check::new("listening", false, detail()),
        Check::soft("cpu", true, detail()),
    ];
    assert_eq!(verdict(&fatal_false), (false, false), "fatal な偽は 503");

    // 調べられないもの (`null`) はどちらにも入れない
    let skipped = [Check::skipped("cpu"), Check::skipped("fds")];
    assert_eq!(verdict(&skipped), (true, true), "`null` では落とさない");
}

/// `"fatal":false` は **soft な検査のときだけ**出る (無い = `fatal`)。
#[test]
fn only_a_soft_check_prints_the_fatal_key() {
    let mut out = String::new();
    write_checks(
        &mut out,
        &[
            Check::new("listening", true, Detail::Port(8080)),
            Check::soft("cpu", false, Detail::Raw("\"percent\":98")),
            Check::skipped("fds"),
        ],
    );
    assert_eq!(
        out,
        "\"listening\":{\"ok\":true,\"port\":8080},\
         \"cpu\":{\"ok\":false,\"fatal\":false,\"percent\":98},\
         \"fds\":null"
    );
}

/// 名前で検査を引く。
fn check<'c>(checks: &'c [Check; 7], name: &str) -> &'c Check {
    checks.iter().find(|c| c.name == name).expect(name)
}

/// 全部が健康な測り (どれも境目より 1 つ手前)。
fn healthy() -> Readings {
    Readings {
        port: 8080,
        others: 0,
        max_conns: 0,
        fds: 0,
        max_fds: 0,
        kernel: kernel::Health::default(),
    }
}

/// 7 つの名前と並びは JSON の鍵の順そのもの (T34.83)。
#[test]
fn the_checks_keep_their_order() {
    let names: Vec<&str> = checks_for(&healthy()).iter().map(|c| c.name).collect();
    assert_eq!(
        names,
        [
            "listening",
            "fds",
            "connections",
            "state_file",
            "listen_overflows",
            "resolver",
            "cpu"
        ]
    );
    // 何も読めなければ listening と connections (上限 0 = 無制限) だけが答える
    let c = checks_for(&healthy());
    assert_eq!(verdict(&c), (true, true));
    for name in ["fds", "state_file", "listen_overflows", "resolver", "cpu"] {
        assert_eq!(check(&c, name).ok, None, "{}", name);
    }
}

/// 記述子は上限の 90% に**届いたら**偽 (T34.83)。
#[test]
fn descriptors_fail_at_ninety_percent() {
    let at = |fds| {
        let r = Readings {
            fds,
            max_fds: 100,
            ..healthy()
        };
        check(&checks_for(&r), "fds").ok
    };
    assert_eq!(at(89), Some(true));
    assert_eq!(at(90), Some(false));
    let c = checks_for(&Readings {
        fds: 89,
        max_fds: 100,
        ..healthy()
    });
    assert_eq!(check(&c, "fds").detail.render(), "\"open\":89,\"max\":100");
}

/// 接続の上限 0 は無制限 (いつも真)、上限があれば `others < max` (T34.83)。
#[test]
fn connections_fail_only_at_a_real_limit() {
    let at = |others, max_conns| {
        let r = Readings {
            others,
            max_conns,
            ..healthy()
        };
        let c = checks_for(&r);
        (
            check(&c, "connections").ok,
            check(&c, "connections").detail.render(),
        )
    };
    assert_eq!(
        at(5_000, 0),
        (Some(true), "\"active\":5000,\"max\":0".to_string())
    );
    assert_eq!(at(9, 10).0, Some(true));
    assert_eq!(
        at(10, 10),
        (Some(false), "\"active\":10,\"max\":10".to_string())
    );
}

/// 接続の数は**いまの `/healthz` の 1 本を除いて**数える (T34.83)。
#[test]
fn the_health_check_does_not_count_itself() {
    let m = crate::metrics::Metrics::new();
    m.active_connections.store(10, Ordering::Relaxed);
    let cache = crate::cache::Cache::new(crate::cache::CacheConfig::disabled());
    let concurrency = || crate::metrics::Concurrency {
        max_conns: 10,
        max_threads: 0,
        live_threads: 0,
        idle_threads: 0,
        queued_jobs: 0,
    };
    let ep = Endpoint {
        metrics: &m,
        cache: &cache,
        conn_id: 1,
        port: 8080,
        host: None,
        client: None,
        pac_direct: &[],
        lite: false,
        readonly: false,
        version: "test",
        build: "test",
        concurrency: &concurrency,
    };
    let r = read(&ep);
    assert_eq!((r.others, r.max_conns, r.port), (9, 10, 8080));
    // 上限ちょうど 10 本 (うち 1 本は自分) は、まだ上限に当たっていない
    assert_eq!(check(&checks_for(&r), "connections").ok, Some(true));
    // 自分のほかに 10 本あれば偽
    m.active_connections.store(11, Ordering::Relaxed);
    assert_eq!(
        check(&checks_for(&read(&ep)), "connections").ok,
        Some(false)
    );
}

/// 状態ファイルの書込エラーと待ち行列の溢れは、5 分に 1 回でも偽 (T34.83)。
#[test]
fn one_state_file_error_or_listen_overflow_fails() {
    for (n, want) in [(0, true), (1, false)] {
        let r = Readings {
            kernel: kernel::Health {
                state_file_errors_5m: Some(n),
                listen_overflows_5m: Some(n),
                ..kernel::Health::default()
            },
            ..healthy()
        };
        let c = checks_for(&r);
        assert_eq!(check(&c, "state_file").ok, Some(want), "{}", n);
        assert_eq!(check(&c, "listen_overflows").ok, Some(want), "{}", n);
        assert_eq!(verdict(&c), (want, want), "どちらも fatal");
    }
}

/// 名前解決のミスが 2,000 ms に**届いたら**リゾルバが死んでいるとみなす (T34.83)。
#[test]
fn the_resolver_fails_at_two_seconds() {
    let at = |ms| {
        let r = Readings {
            kernel: kernel::Health {
                dns_miss_ms: Some(ms),
                ..kernel::Health::default()
            },
            ..healthy()
        };
        check(&checks_for(&r), "resolver").ok
    };
    assert_eq!(at(1_999), Some(true));
    assert_eq!(at(2_000), Some(false));
}

/// CPU の絞りは窓が 5 分ぶん満ちるまで `null`、満ちたら soft な検査 (T34.83)。
#[test]
fn cpu_throttling_waits_for_a_full_window_and_stays_soft() {
    let at = |sampled_secs, throttled| {
        let r = Readings {
            kernel: kernel::Health {
                cpu_throttled_5m: Some((throttled, 100)),
                sampled_secs: Some(sampled_secs),
                ..kernel::Health::default()
            },
            ..healthy()
        };
        let c = checks_for(&r);
        (check(&c, "cpu").ok, check(&c, "cpu").fatal, verdict(&c))
    };
    // 299 秒ではまだ答えない (どれだけ絞られていても)
    assert_eq!(at(299, 100).0, None);
    // 満ちたら割合で決め、偽でも 503 にはしない
    assert_eq!(at(300, 49), (Some(true), false, (true, true)));
    assert_eq!(at(300, 50), (Some(false), false, (false, true)));
    // 期間が 0 なら割合が出ないので `null`
    let r = Readings {
        kernel: kernel::Health {
            cpu_throttled_5m: Some((0, 0)),
            sampled_secs: Some(600),
            ..kernel::Health::default()
        },
        ..healthy()
    };
    assert_eq!(check(&checks_for(&r), "cpu").ok, None);
}
