//! `dns` の単体テストのうち、表の上限・永続負キャッシュの掃除・小文字高速経路・single-flight・
//! 解決プール (`busy` / `store_late`) の試験 (T45.75 で `tests.rs` から分けた)。

use super::tests::*;
use super::*;
use std::borrow::Cow;
use std::sync::atomic::AtomicUsize;

/// T32.2: **引けない名前**でも表の上限 ([`MAX_ENTRIES`] = 4,096) を守る。前は失敗の経路が
/// 無条件に `entry().or_insert_with` で行を足していたので、相異なる引けない名前の数だけ
/// 表が伸びた (tokyo の 48 時間で 7,511 行、うち古い側の 4,146 行が答えの無い失敗の行)。
#[test]
fn failed_names_do_not_grow_the_table_past_the_cap() {
    let _guard = RESOLVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    set_ttl(Duration::from_secs(60));
    set_negative_ttl(NEGATIVE);
    clear();
    fn nxdomain(_: &str, _: u16) -> io::Result<Vec<IpAddr>> {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "Could not resolve host",
        ))
    }
    fn answer(_: &str, _: u16) -> io::Result<Vec<IpAddr>> {
        Ok(vec![IpAddr::from([192, 0, 2, 7])])
    }
    // 答えのある名前を先に 100 個置く (失敗の行より先に捨てられてはいけない)
    set_resolver_for_test(Some(answer));
    for i in 0..100 {
        resolve(&format!("t322-ok-{i}.example:443")).unwrap();
    }
    set_resolver_for_test(Some(nxdomain));
    for i in 0..10_000 {
        assert!(resolve(&format!("t322-nx-{i}.invalid:443")).is_err());
    }
    set_resolver_for_test(None);
    let n = entries();
    let kept_ok = (0..100)
        .filter(|i| cached(&format!("t322-ok-{i}.example")).is_some_and(|(a, _)| a == 1))
        .count();
    // 直近の失敗は負のキャッシュとして残っている (上限の内側で古い失敗から捨てる)
    let last = cached("t322-nx-9999.invalid");
    clear();
    assert!(
        n <= MAX_ENTRIES,
        "引けない名前 10,000 個のあとに表が {n} 行"
    );
    assert_eq!(kept_ok, 100, "答えのある行は失敗の行より後に捨てる");
    assert_eq!(last, Some((0, true)), "直近の失敗は覚えている");
}

/// T44.6: 永続失敗 (300 秒) と一時失敗 (60 秒) の TTL 分離と、定期掃除が `misses_by_kind` を動かさないこと。
#[test]
fn permanent_negative_ttl_and_sweep_preserve_miss_kinds() {
    let _guard = RESOLVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    set_ttl(Duration::from_secs(60));
    set_negative_ttl(NEGATIVE);
    clear();

    fn mixed_failures(host: &str, _: u16) -> io::Result<Vec<IpAddr>> {
        if host.contains("nx") {
            Err(io::Error::other(
                "failed to lookup address information: Name or service not known",
            ))
        } else {
            Err(io::Error::other(
                "failed to lookup address information: Temporary failure in name resolution",
            ))
        }
    }
    set_resolver_for_test(Some(mixed_failures));
    assert!(resolve_host("t446-nx.invalid", 443).is_err());
    assert!(resolve_host("t446-temp.invalid", 443).is_err());

    // 61 秒後: 一時失敗は期限切れ、永続失敗は 300 秒なのでまだ負のキャッシュに当たる
    age_failure("t446-nx.invalid", Duration::from_secs(61));
    age_failure("t446-temp.invalid", Duration::from_secs(61));
    let (_, m0, n0, _) = tally();
    assert!(resolve_host("t446-nx.invalid", 443).is_err());
    let (_, m1, n1, _) = tally();
    assert_eq!(m1, m0, "永続失敗は 61 秒後も再解決しない");
    assert_eq!(n1 - n0, 1);

    // 掃除で期限切れの一時失敗だけ消え、永続失敗は残る。`misses_by_kind` は動かない
    let kinds_before = miss_kinds();
    let swept = warm::sweep_expired_negatives(Instant::now());
    assert_eq!(swept, 1);
    assert!(cached("t446-temp.invalid").is_none());
    assert!(cached("t446-nx.invalid").is_some());
    assert_eq!(miss_kinds(), kinds_before);

    // 301 秒後には永続失敗も掃除される
    age_failure("t446-nx.invalid", Duration::from_secs(301));
    assert_eq!(warm::sweep_expired_negatives(Instant::now()), 1);
    assert!(cached("t446-nx.invalid").is_none());
    assert_eq!(miss_kinds(), kinds_before);

    set_resolver_for_test(None);
    clear();
}

/// T44.6: 既に小文字のホスト名は確保せず `Cow::Borrowed` で引く。
#[test]
fn lowercase_host_fast_path_avoids_allocation_on_lowercase() {
    assert!(matches!(
        lowercase_host("api.example.com"),
        Cow::Borrowed("api.example.com")
    ));
    assert!(matches!(
        lowercase_host("Api.Example.COM"),
        Cow::Owned(ref s) if s == "api.example.com"
    ));
}

/// T44.6: 同じホストへの同時 cold ミスは single-flight で 1 本に束ねる。
#[test]
fn single_flight_coalesces_concurrent_cold_misses() {
    let _guard = RESOLVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    set_ttl(Duration::from_secs(60));
    set_timeout(TIMEOUT_DEFAULT);
    clear();

    static CALLS: AtomicUsize = AtomicUsize::new(0);
    CALLS.store(0, Ordering::SeqCst);

    fn slow_resolve(_: &str, _: u16) -> io::Result<Vec<IpAddr>> {
        CALLS.fetch_add(1, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(80));
        Ok(vec![IpAddr::from([198, 51, 100, 42])])
    }
    set_resolver_for_test(Some(slow_resolve));

    let (h0, m0, _, _) = tally();
    let k0 = miss_kinds();
    let threads: Vec<_> = (0..8)
        .map(|_| thread::spawn(|| resolve_host_marked("t446-sf.example", 443).unwrap()))
        .collect();
    for t in threads {
        let (addrs, pref, stale) = t.join().unwrap();
        assert_eq!(addrs, vec![IpAddr::from([198, 51, 100, 42])]);
        assert_eq!(pref, None);
        assert!(!stale);
    }
    set_resolver_for_test(None);
    assert_eq!(
        CALLS.load(Ordering::SeqCst),
        1,
        "同時ミス 8 本でも解決は 1 回"
    );
    let (h1, m1, _, _) = tally();
    assert_eq!(m1 - m0, 1, "ミスはリーダーの 1 回だけ");
    assert_eq!(h1 - h0, 7, "待機側 7 本は当たりとして返す");
    assert_eq!(kinds_delta(k0, miss_kinds()), [1, 0, 0, 0]);
    clear();
}

/// T44.6: single-flight の待機側は `PROXY_DNS_TIMEOUT_SECS` で打ち切られ、
/// リーダーがパニックしても RAII 番兵が待機側を全員起こす。
#[test]
fn single_flight_waiter_times_out_and_wakes_on_leader_panic() {
    let _guard = RESOLVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    set_ttl(Duration::from_secs(60));
    clear();

    // (1) 待機側のタイムアウト: 1 秒で `dns_timeout` を返す
    set_timeout(Duration::from_secs(1));
    fn very_slow(_: &str, _: u16) -> io::Result<Vec<IpAddr>> {
        thread::sleep(Duration::from_millis(2200));
        Ok(vec![IpAddr::from([198, 51, 100, 99])])
    }
    set_resolver_for_test(Some(very_slow));

    let leader = thread::spawn(|| resolve_host_marked("t446-sf-timeout.example", 443));
    thread::sleep(Duration::from_millis(50));
    let t0 = Instant::now();
    let waiter_err = resolve_host_marked("t446-sf-timeout.example", 443).unwrap_err();
    let elapsed = t0.elapsed();
    assert!(
        is_timeout(&waiter_err),
        "待機側も dns_timeout: {waiter_err}"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "1 秒の締め切りで戻る ({elapsed:?})"
    );
    let _ = leader.join();

    // (2) リーダーがパニックしても RAII 番兵が待機側を起こし、表にも残骸を残さない
    clear();
    set_timeout(Duration::ZERO);
    fn panicking_resolve(_: &str, _: u16) -> io::Result<Vec<IpAddr>> {
        thread::sleep(Duration::from_millis(80));
        panic!("simulated leader panic");
    }
    set_resolver_for_test(Some(panicking_resolve));
    let panic_leader = thread::spawn(|| resolve_host_marked("t446-sf-panic.example", 443));
    thread::sleep(Duration::from_millis(20));
    let waiter_res = resolve_host_marked("t446-sf-panic.example", 443);
    assert!(waiter_res.is_err(), "パニック時は待機側がエラーで起きる");
    assert!(panic_leader.join().is_err(), "リーダーはパニック終了");

    // パニック後は同じホストを普通に解決できる (`IN_FLIGHT` が掃除されている)
    fn ok_resolve(_: &str, _: u16) -> io::Result<Vec<IpAddr>> {
        Ok(vec![IpAddr::from([198, 51, 100, 77])])
    }
    set_resolver_for_test(Some(ok_resolve));
    let (addrs, _, _) = resolve_host_marked("t446-sf-panic.example", 443).unwrap();
    assert_eq!(addrs, vec![IpAddr::from([198, 51, 100, 77])]);

    set_resolver_for_test(None);
    set_timeout(TIMEOUT_DEFAULT);
    clear();
}

/// T45.31: `pool::is_busy` で `getaddrinfo` を実行しなかった回は、
/// `MISSES`・`miss_kind`・`RESOLVE_US_SUM`・`RESOLVE_COST` を増やさない。
#[test]
fn busy_does_not_inflate_misses_or_resolve_time() {
    let _guard = RESOLVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let prev_limit = resolver_limit();
    set_resolver_limit(1);
    set_timeout(Duration::from_secs(2));
    set_ttl(Duration::from_secs(60));
    clear();

    fn slow_resolve(_: &str, _: u16) -> io::Result<Vec<IpAddr>> {
        thread::sleep(Duration::from_millis(350));
        Ok(vec![IpAddr::from([198, 51, 100, 10])])
    }
    set_resolver_for_test(Some(slow_resolve));

    // 1 本目で解決プールの上限 (1) を埋める
    let holder = thread::spawn(|| resolve_host_marked("t4531-holder.example", 443));
    thread::sleep(Duration::from_millis(50));

    let _ = take_resolve_cost();
    let (_, m0, _, _) = tally();
    let k0 = miss_kinds();
    let us0 = RESOLVE_US_SUM.load(Ordering::Relaxed);

    let err = resolve_host_marked("t4531-busy-target.example", 443).unwrap_err();
    assert!(pool::is_busy(&err), "busy エラーになる: {err}");
    assert_eq!(tally().1, m0, "busy で MISSES は増えない");
    assert_eq!(
        kinds_delta(k0, miss_kinds()),
        [0, 0, 0, 0],
        "miss_kind も増えない"
    );
    assert_eq!(
        RESOLVE_US_SUM.load(Ordering::Relaxed),
        us0,
        "RESOLVE_US_SUM も増えない"
    );
    assert_eq!(take_resolve_cost(), (0, 0), "RESOLVE_COST も増えない");

    // TTL=0 経路でも busy は MISSES / MISS_COLD を増やさない
    set_ttl(Duration::ZERO);
    let err0 = resolve_host_marked("t4531-busy-ttl0.example", 443).unwrap_err();
    assert!(pool::is_busy(&err0), "TTL=0 でも busy エラー: {err0}");
    assert_eq!(tally().1, m0, "TTL=0 の busy でも MISSES は増えない");
    assert_eq!(kinds_delta(k0, miss_kinds()), [0, 0, 0, 0]);

    let _ = holder.join();
    set_resolver_for_test(None);
    set_resolver_limit(prev_limit);
    set_timeout(TIMEOUT_DEFAULT);
    set_ttl(Duration::from_secs(60));
    clear();
}

/// T45.31: `store_late` は `addrs_changed` に応じて `CHANGES` / `slot.changes`・
/// `unchanged_streak`・`refreshing = false` を通常経路と整合させて更新する。
#[test]
fn store_late_updates_changes_unchanged_streak_and_clears_refreshing() {
    let _guard = RESOLVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    set_ttl(Duration::from_secs(60));
    clear();

    let host = "t4531-late.example";
    let ip1 = IpAddr::from([198, 51, 100, 1]);
    let ip2 = IpAddr::from([198, 51, 100, 2]);
    let ip3 = IpAddr::from([198, 51, 100, 3]);
    let ip9 = IpAddr::from([198, 51, 100, 9]);

    put_answer_for_test(host, &[ip1, ip2], Duration::from_secs(120));
    {
        let mut g = TABLE.locked();
        let e = g.as_mut().unwrap().get_mut(host).unwrap();
        e.refreshing = true;
    }

    let c0 = CHANGES.load(Ordering::Relaxed);
    // 1. 同じ集合 (順序違い・大文字混在ホスト) -> changes 増えず、unchanged_streak = 1、refreshing = false
    pool::store_late("T4531-LATE.example", vec![ip2, ip1]);
    {
        let g = TABLE.locked();
        let e = g.as_ref().unwrap().get(host).unwrap();
        assert_eq!(e.changes, 0);
        assert_eq!(e.unchanged_streak, 1);
        assert!(!e.refreshing);
    }
    assert_eq!(CHANGES.load(Ordering::Relaxed), c0);

    // 2. 部分重複する回転 CDN 集合 -> changes += 1、unchanged_streak は OVERLAP_BACKOFF_CAP (=2) まで
    {
        let mut g = TABLE.locked();
        g.as_mut().unwrap().get_mut(host).unwrap().refreshing = true;
    }
    pool::store_late(host, vec![ip2, ip3]);
    {
        let g = TABLE.locked();
        let e = g.as_ref().unwrap().get(host).unwrap();
        assert_eq!(e.changes, 1);
        assert_eq!(e.unchanged_streak, 2);
        assert!(!e.refreshing);
    }
    assert_eq!(CHANGES.load(Ordering::Relaxed), c0 + 1);

    // 3. 完全切替 (重なり 0) -> changes += 1、unchanged_streak = 0、refreshing = false
    {
        let mut g = TABLE.locked();
        g.as_mut().unwrap().get_mut(host).unwrap().refreshing = true;
    }
    pool::store_late(host, vec![ip9]);
    {
        let g = TABLE.locked();
        let e = g.as_ref().unwrap().get(host).unwrap();
        assert_eq!(e.changes, 2);
        assert_eq!(e.unchanged_streak, 0);
        assert!(!e.refreshing);
    }
    assert_eq!(CHANGES.load(Ordering::Relaxed), c0 + 2);
    clear();
}

/// T46.39: 待機者 0 件の `FlightGuard::finish_with` は結果複製クロージャを呼ばず、
/// 待機者 1 件以上なら 1 回だけ呼んで結果を届ける。
#[test]
fn flight_guard_only_clones_when_waiters_exist() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let calls = AtomicUsize::new(0);
    let g = match lookup::join_flight("t46-39-solo.example".to_string()) {
        lookup::Join::Leader(g) => g,
        lookup::Join::Waiter(_) => panic!("expected leader"),
    };
    g.finish_with(|| {
        calls.fetch_add(1, Ordering::Relaxed);
        Ok((vec!["127.0.0.1".parse().unwrap()], None))
    });
    assert_eq!(
        calls.load(Ordering::Relaxed),
        0,
        "待機者 0 件なら複製しない"
    );

    let g = match lookup::join_flight("t46-39-shared.example".to_string()) {
        lookup::Join::Leader(g) => g,
        lookup::Join::Waiter(_) => panic!("expected leader"),
    };
    let waiter = match lookup::join_flight("t46-39-shared.example".to_string()) {
        lookup::Join::Waiter(f) => f,
        lookup::Join::Leader(_) => panic!("expected waiter"),
    };
    let t = thread::spawn(move || lookup::wait_flight(&waiter));
    g.finish_with(|| {
        calls.fetch_add(1, Ordering::Relaxed);
        Ok((vec!["127.0.0.1".parse().unwrap()], Some(false)))
    });
    let (addrs, pref, stale) = t.join().unwrap().unwrap();
    assert_eq!(
        calls.load(Ordering::Relaxed),
        1,
        "待機者ありなら 1 回複製する"
    );
    assert_eq!(addrs, vec!["127.0.0.1".parse::<IpAddr>().unwrap()]);
    assert_eq!(pref, Some(false));
    assert!(!stale);
}

/// T46.39: 遅延解決のあと、`store_answer` には解決完了後の `Instant::now()` が記録される。
#[test]
fn resolve_host_marked_records_post_resolution_timestamp() {
    let _g = RESOLVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear();
    let prev_ttl = ttl();
    set_ttl(Duration::from_secs(60));
    set_resolver_for_test(Some(|_, _| {
        thread::sleep(Duration::from_millis(120));
        Ok(vec!["127.0.0.1".parse().unwrap()])
    }));

    let started = Instant::now();
    let (addrs, _, stale) = resolve_host_marked("t46-39-slow.example", 80).unwrap();
    let finished = Instant::now();
    assert_eq!(addrs, vec!["127.0.0.1".parse::<IpAddr>().unwrap()]);
    assert!(!stale);

    let resolved_at = TABLE
        .locked()
        .as_ref()
        .and_then(|t| t.get("t46-39-slow.example"))
        .map(|e| e.resolved_at)
        .expect("entry stored");
    // 解決前 (`started`) より 100ms 以上新しく、解決直後 (`finished`) に近いこと
    assert!(
        resolved_at.saturating_duration_since(started) >= Duration::from_millis(100),
        "resolved_at must be post-resolution"
    );
    assert!(
        finished.saturating_duration_since(resolved_at) < Duration::from_millis(50),
        "resolved_at must be near completion"
    );

    set_resolver_for_test(None);
    set_ttl(prev_ttl);
    clear();
}
