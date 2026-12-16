//! `net` の、IPv6 の全体の勝敗 (`Ipv6Policy` のプロセスに 1 つの状態) を動かす試験。
//! 全体の状態を共有するので `IPV6_TEST_LOCK` を握って直列に回す。時計を引数で受ける判断そのものの
//! 試験は `ipv6` に、ソケットを使うそれ以外の試験は `tests` にある。

use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use super::ipv6::{LOSS_LIMIT, POLICY, PROBE_SECS, ipv6_first_for_new_host};
use super::*;

/// 起動直後の状態に戻す (テスト同士が互いの連敗を見ないように)。ホストごとの記憶は
/// 消さない (テストごとに違うホスト名を使っている。`dns::clear()` は同じ表を使う
/// `dns` のテストと衝突する)。
pub(super) fn reset_ipv6_state() {
    POLICY.reset();
    set_stagger(DEFAULT_STAGGER);
}

/// `[::1]` の黒穴 (backlog 0 の待ち受けを 1 本で埋める) と、生きている `127.0.0.1` の 2 候補。
///
/// `listen(fd, 0)` にすると受け入れ待ち行列が 1 本で埋まり、以後の SYN は黙って捨てられる
/// (`tcp_abort_on_overflow = 0` の既定)。次の `connect` は 1.5 秒以上返らないので、
/// デプロイ先の「IPv6 は経路があるのに繋がらない」を手元で再現できる (2026-09-10 に確認)。
#[cfg(target_os = "linux")]
pub(super) fn blackhole_v6_and_live_v4()
-> Option<(TcpListener, TcpStream, TcpListener, Vec<SocketAddr>)> {
    use std::os::fd::AsRawFd;
    // `libc` は使わない (仕様 S25)。`listen(2)` だけ直接宣言する
    unsafe extern "C" {
        fn listen(fd: i32, backlog: i32) -> i32;
    }
    let hole = TcpListener::bind("[::1]:0").ok()?;
    if unsafe { listen(hole.as_raw_fd(), 0) } != 0 {
        return None;
    }
    let hole_addr = hole.local_addr().ok()?;
    // 1 本つないで待ち行列を埋める (accept しない)
    let filler = TcpStream::connect_timeout(&hole_addr, Duration::from_secs(1)).ok()?;
    let live = TcpListener::bind("127.0.0.1:0").ok()?;
    let live_addr = live.local_addr().ok()?;
    Some((hole, filler, live, vec![hole_addr, live_addr]))
}

/// T12.1 の受け入れ基準 (手元): 黒穴 `[::1]` + 生きている `127.0.0.1` で
/// **1 回目 ≥ 250 ms (設計どおり `STAGGER` を待つ)、同じホストの 2 回目は待たない**。
///
/// 2 回目は**時間ではなく試行の順で見る** (T18.1): 覚えた族 (IPv4) が先頭なら IPv6 の
/// 候補は起動されないので、`attempts` が 1 回目の 1 のまま動かない。前は「2 回目 < 50 ms」
/// で見ていて、混んだ機械 (2 コアで全体テスト) ではスレッドを起こすだけで 50 ms を超えて
/// 稀に落ちた。IPv6 が先頭に来ていれば `attempts` は 2 になるので、守っているものは同じ。
#[cfg(target_os = "linux")]
#[test]
fn happy_eyeballs_skips_unreachable_first_candidate() {
    let _guard = IPV6_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    reset_ipv6_state();
    let Some((_hole, _filler, live, addrs)) = blackhole_v6_and_live_v4() else {
        eprintln!("no IPv6 loopback; skipping");
        return;
    };
    let port = live.local_addr().unwrap().port();
    let host = "t121-learn.invalid";

    let started = Instant::now();
    let stream =
        connect_resolved(host, addrs.clone(), Duration::from_secs(5)).expect("v4 should win");
    let first = started.elapsed();
    assert_eq!(stream.peer_addr().unwrap().port(), port);
    assert!(
        first >= DEFAULT_STAGGER && first < Duration::from_secs(3),
        "1 回目は STAGGER を待って IPv4 で確立するはず: {:?}",
        first
    );
    assert_eq!(crate::dns::preferred_family(host), Some(false));
    assert_eq!(ipv6_counters(), [1, 0, 1], "{}", ipv6_status_json());

    // 2 回目の間だけ間隔を上限 (2 秒) まで延ばす: IPv4 が先頭なら、loopback の接続が
    // 2 秒かからない限り IPv6 の候補は起動されない (既定の 250 ms のままだと、
    // 混んだ機械で IPv4 の 1 本が 250 ms を超えたときに追い掛けの 1 本が出て数が動く)
    set_stagger(Duration::from_millis(*STAGGER_RANGE_MS.end()));
    let started = Instant::now();
    let stream = connect_resolved(host, addrs, Duration::from_secs(5)).expect("v4 should win");
    let second = started.elapsed();
    // 後のテストのために既定へ戻す (失敗しても `reset_ipv6_state` が戻す)
    set_stagger(DEFAULT_STAGGER);
    assert_eq!(stream.peer_addr().unwrap().port(), port);
    assert_eq!(
        ipv6_counters(),
        [1, 0, 1],
        "2 回目は覚えた族 (IPv4) を先頭にするので IPv6 の候補を起動しないはず ({:?}): {}",
        second,
        ipv6_status_json()
    );
}

/// `PROXY_HE_STAGGER_MS` (T17.6): 間隔を縮めると、黒穴の IPv6 を先頭にした 1 回目が
/// **縮めた間隔だけ**待って IPv4 で確立する (既定の 250 ms は待たない)。
#[cfg(target_os = "linux")]
#[test]
fn ipv6_blackhole_waits_only_the_configured_stagger() {
    let _guard = IPV6_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    reset_ipv6_state();
    let Some((_hole, _filler, live, addrs)) = blackhole_v6_and_live_v4() else {
        eprintln!("no IPv6 loopback; skipping");
        return;
    };
    let port = live.local_addr().unwrap().port();
    let short = Duration::from_millis(20);
    set_stagger(short);
    assert_eq!(stagger(), short);

    let started = Instant::now();
    let stream = connect_resolved("t176-stagger.invalid", addrs, Duration::from_secs(5))
        .expect("v4 should win");
    let took = started.elapsed();
    // 後のテストのために既定へ戻す (失敗しても `reset_ipv6_state` が戻す)
    set_stagger(DEFAULT_STAGGER);
    assert_eq!(stream.peer_addr().unwrap().port(), port);
    assert!(
        took >= short && took < DEFAULT_STAGGER,
        "縮めた間隔だけ待って IPv4 で確立するはず: {:?}",
        took
    );
}

/// 全体の記憶: 連続 3 回負けたら**初めて見るホストも** IPv4 を先頭にする (T12.1 の 2)。
#[cfg(target_os = "linux")]
#[test]
fn unseen_hosts_try_ipv4_first_after_three_losses() {
    let _guard = IPV6_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    reset_ipv6_state();
    let Some((_hole, _filler, live, addrs)) = blackhole_v6_and_live_v4() else {
        eprintln!("no IPv6 loopback; skipping");
        return;
    };
    let port = live.local_addr().unwrap().port();
    for i in 0..LOSS_LIMIT {
        let host = format!("t121-loser-{}.invalid", i);
        let started = Instant::now();
        connect_resolved(&host, addrs.clone(), Duration::from_secs(5)).expect("v4 should win");
        assert!(started.elapsed() >= DEFAULT_STAGGER, "{} 回目: 待つはず", i);
    }
    assert!(ipv6_v4_first(), "{}", ipv6_status_json());

    // 初めて見るホスト (記憶なし) でも待たない。**時間ではなく試行の順で見る** (T20.2。
    // `happy_eyeballs_skips_unreachable_first_candidate` と同じ形): IPv4 が先頭なら IPv6 の
    // 候補は起動されないので、`attempts` が 3 連敗の 3 のまま動かない。前は「< 50 ms」で
    // 見ていて、混んだ機械ではスレッドを起こすだけで超えうる。IPv6 が先頭に来ていれば
    // `attempts` は 4 になるので、守っているものは同じ。
    // 4 本目の間だけ間隔を上限 (2 秒) まで延ばす (既定の 250 ms のままだと、混んだ機械で
    // IPv4 の 1 本が 250 ms を超えたときに追い掛けの 1 本が出て数が動く)
    set_stagger(Duration::from_millis(*STAGGER_RANGE_MS.end()));
    let started = Instant::now();
    let stream = connect_resolved("t121-fresh.invalid", addrs, Duration::from_secs(5))
        .expect("v4 should win");
    let elapsed = started.elapsed();
    // 後の部分とほかのテストのために既定へ戻す (失敗しても `reset_ipv6_state` が戻す)
    set_stagger(DEFAULT_STAGGER);
    assert_eq!(stream.peer_addr().unwrap().port(), port);
    let [attempts, wins, losses] = ipv6_counters();
    assert_eq!(
        (attempts, wins, losses),
        (LOSS_LIMIT, 0, LOSS_LIMIT),
        "3 回負けたあとは初めて見るホストも IPv4 が先頭で、IPv6 の候補を起動しないはず ({:?}): {}",
        elapsed,
        ipv6_status_json()
    );
    // 4 本目で attempts が増えていないのは、IPv4 が先頭で勝ったから
    // (IPv6 の候補は残っているが起動されない = 負けた試行のスレッドと fd も残らない。T12.2)

    // IPv6 をやめたわけではない: IPv4 が死んでいれば IPv6 で拾い、勝った時点で IPv4 優先は解ける
    // 束縛したまま `listen` しない番号 (T38.3)
    let dead = super::tests::RefusedPort::reserve();
    let dead_addr = dead.addr();
    let v6 = TcpListener::bind("[::1]:0").unwrap();
    let stream = connect_resolved(
        "t121-v4dead.invalid",
        vec![dead_addr, v6.local_addr().unwrap()],
        Duration::from_secs(5),
    )
    .expect("IPv6 should pick it up");
    assert!(stream.peer_addr().unwrap().is_ipv6());
    assert!(!ipv6_v4_first(), "1 度勝ったら解除: {}", ipv6_status_json());
}

/// IPv4 優先に落ちた状態を作る (3 連敗、探りの時刻はもう来ている)。
fn force_v4_first() {
    POLICY.loss_streak.store(LOSS_LIMIT, Ordering::Relaxed);
    POLICY.probe_at.store(0, Ordering::Relaxed);
    assert!(ipv6_v4_first());
}

/// T17.7: canary が IPv6 を探っている間は、探りの時刻が来ても**利用者の経路では探らない**
/// (IPv6 を先頭に戻さない = `stagger()` を払わない、`attempts` も増えない)。
#[test]
fn ipv6_probe_is_left_to_the_canary_while_it_probes() {
    let _guard = IPV6_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    reset_ipv6_state();
    force_v4_first();
    assert!(
        ipv6_status_json().contains(",\"probe_by\":\"request\","),
        "{}",
        ipv6_status_json()
    );
    // canary の IPv6 側が 1 本試して繋がらなかった (黒穴の網)
    note_canary_ipv6(false);
    assert!(ipv6_v4_first(), "繋がらなければ解かない");
    assert!(
        ipv6_status_json().contains(",\"v4_first\":true,\"probe_by\":\"canary\","),
        "{}",
        ipv6_status_json()
    );
    for _ in 0..3 {
        assert!(
            !ipv6_first_for_new_host(),
            "canary が探っている間は探らない"
        );
    }
    assert_eq!(
        POLICY.probe_at.load(Ordering::Relaxed),
        0,
        "探りの予約も動かさない"
    );

    // 実際に繋いでも IPv6 の候補は起動されない (IPv4 が先頭で即勝つ)
    let Ok(closed_v6) = TcpListener::bind("[::1]:0") else {
        eprintln!("no IPv6 loopback; skipping the connect half");
        return;
    };
    let v6_addr = closed_v6.local_addr().unwrap();
    drop(closed_v6);
    let live = TcpListener::bind("127.0.0.1:0").unwrap();
    let stream = connect_resolved(
        "t177-canary-probes.invalid",
        vec![v6_addr, live.local_addr().unwrap()],
        Duration::from_secs(5),
    )
    .expect("v4 should win");
    assert!(stream.peer_addr().unwrap().is_ipv4());
    assert_eq!(ipv6_counters(), [0, 0, 0], "{}", ipv6_status_json());
}

/// T17.7: canary の IPv6 側が繋がったら `v4_first` が解ける (勝敗の数には足さない)。
#[test]
fn ipv6_canary_success_lifts_v4_first() {
    let _guard = IPV6_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    reset_ipv6_state();
    force_v4_first();
    note_canary_ipv6(true);
    assert!(!ipv6_v4_first(), "{}", ipv6_status_json());
    assert!(ipv6_first_for_new_host(), "解けたら IPv6 が先頭");
    assert_eq!(ipv6_counters(), [0, 0, 0]);
    assert!(
        ipv6_status_json().contains(",\"v4_first\":false,\"probe_by\":\"canary\","),
        "{}",
        ipv6_status_json()
    );
}

/// T17.7: canary が探っていない (`off`・`--lite`・`PROXY_CANARY_IPV6=off`・AAAA の無い宛先)
/// か、最後に試してから 600 秒を過ぎたら、**今までどおり**利用者の経路で 600 秒に 1 回探る。
#[test]
fn ipv6_probe_stays_on_requests_without_the_canary() {
    let _guard = IPV6_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    reset_ipv6_state();
    force_v4_first();
    // canary が 1 度も試していない: 1 回だけ探り、次は 600 秒後
    assert!(
        ipv6_first_for_new_host(),
        "探りの時刻が来ていれば 1 回だけ探る"
    );
    assert!(!ipv6_first_for_new_host(), "2 回目は探らない");
    let now = crate::clock::now_epoch();
    let at = POLICY.probe_at.load(Ordering::Relaxed);
    assert!(
        at >= now + PROBE_SECS - 1,
        "次の探りは 600 秒後: {} / {}",
        at,
        now
    );
    assert!(ipv6_status_json().contains(",\"probe_by\":\"request\","));

    // canary が最後に試したのが 600 秒より前 (止まった): 利用者の経路に戻る
    POLICY.probe_at.store(0, Ordering::Relaxed);
    POLICY.canary_at.store(now - PROBE_SECS, Ordering::Relaxed);
    assert!(ipv6_status_json().contains(",\"probe_by\":\"request\","));
    assert!(
        ipv6_first_for_new_host(),
        "古い canary の印では探りを止めない"
    );
}

/// T18.1: `request_probes` は **`v4_first` の間に利用者の経路で探った回だけ**を数える。
///
/// - `v4_first` でないとき (IPv6 が先頭なのは探りではない) は増えない
/// - canary が見ていないときは 600 秒に 1 回だけ増え、`request_probe_at` に時刻が残る
/// - canary が探っている間は増えない
#[test]
fn ipv6_request_probes_count_only_the_probes_on_the_request_path() {
    let _guard = IPV6_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    reset_ipv6_state();
    let tail = |probes: u64, at: u64| {
        format!(
            ",\"request_probes\":{},\"request_probe_at\":{}}}",
            probes, at
        )
    };
    // 起動直後 (`v4_first` でない): IPv6 が先頭だが探りではない。欄は末尾に 0 で出る
    assert!(ipv6_first_for_new_host());
    assert_eq!(
        ipv6_status_json(),
        "{\"attempts\":0,\"wins\":0,\"losses\":0,\"v4_first\":false,\"probe_by\":\"request\",\"request_probes\":0,\"request_probe_at\":0}",
        "鍵の順は今までのまま、新しい 2 つは末尾"
    );

    // `v4_first` で canary が見ていない: 探りの時刻が来た 1 回だけ数える
    force_v4_first();
    let before = crate::clock::now_epoch();
    assert!(ipv6_first_for_new_host(), "1 回目は探る");
    let at = POLICY.request_probe_at.load(Ordering::Relaxed);
    assert!(
        at >= before && at <= crate::clock::now_epoch(),
        "最後に探った時刻 (epoch 秒): {}",
        at
    );
    assert!(
        ipv6_status_json().ends_with(&tail(1, at)),
        "{}",
        ipv6_status_json()
    );
    for _ in 0..3 {
        assert!(!ipv6_first_for_new_host(), "600 秒が来るまで探らない");
    }
    assert_eq!(
        POLICY.request_probes.load(Ordering::Relaxed),
        1,
        "探らない回は数えない"
    );
    // 600 秒たった (時刻は進められないので予約を今に戻す): もう 1 回だけ
    POLICY.probe_at.store(0, Ordering::Relaxed);
    assert!(ipv6_first_for_new_host());
    assert!(!ipv6_first_for_new_host());
    assert_eq!(
        POLICY.request_probes.load(Ordering::Relaxed),
        2,
        "600 秒に 1 回"
    );

    // canary が IPv6 を試した: 予約の時刻が来ていても利用者の経路では探らず、数も動かない
    POLICY.probe_at.store(0, Ordering::Relaxed);
    note_canary_ipv6(false);
    for _ in 0..3 {
        assert!(!ipv6_first_for_new_host());
    }
    let at = POLICY.request_probe_at.load(Ordering::Relaxed);
    assert_eq!(
        ipv6_status_json(),
        format!(
            "{{\"attempts\":0,\"wins\":0,\"losses\":0,\"v4_first\":true,\"probe_by\":\"canary\"{}",
            tail(2, at)
        )
    );
    // 勝敗の数とは別物 (探りを数えても `attempts` は動かない。あちらは候補を起動した回数)
    assert_eq!(ipv6_counters(), [0, 0, 0]);
}

/// IPv6 が生きている条件では今までどおり IPv6 が勝ち、IPv4 優先には落ちない。
#[cfg(target_os = "linux")]
#[test]
fn ipv6_still_wins_when_it_works() {
    let _guard = IPV6_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    reset_ipv6_state();
    let Ok(v6) = TcpListener::bind("[::1]:0") else {
        eprintln!("no IPv6 loopback; skipping");
        return;
    };
    let v4 = TcpListener::bind("127.0.0.1:0").unwrap();
    let addrs = vec![v6.local_addr().unwrap(), v4.local_addr().unwrap()];
    let host = "t121-v6ok.invalid";
    let stream = connect_resolved(host, addrs.clone(), Duration::from_secs(5)).unwrap();
    assert!(stream.peer_addr().unwrap().is_ipv6(), "IPv6 が勝つはず");
    assert_eq!(crate::dns::preferred_family(host), Some(true));
    let stream = connect_resolved(host, addrs, Duration::from_secs(5)).unwrap();
    assert!(stream.peer_addr().unwrap().is_ipv6(), "2 回目も IPv6");
    assert!(!ipv6_v4_first());
    assert_eq!(ipv6_counters(), [2, 2, 0]);
}

/// T44.5: `v4_first` かつ canary 監視中 (`probe_by == "canary"`) にデュアルスタックの候補を
/// 渡したときは、IPv4 が失敗・遅延しても IPv6 候補を起動しない。
#[cfg(target_os = "linux")]
#[test]
fn v4_first_with_canary_skips_ipv6_candidates_for_dual_stack() {
    let _guard = IPV6_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    reset_ipv6_state();
    let Ok(live_v6) = TcpListener::bind("[::1]:0") else {
        eprintln!("no IPv6 loopback; skipping");
        return;
    };
    let live_v6_addr = live_v6.local_addr().unwrap();
    let live_v4 = TcpListener::bind("127.0.0.1:0").unwrap();
    let live_v4_addr = live_v4.local_addr().unwrap();
    let dead_v4 = super::tests::RefusedPort::reserve();
    let dead_v4_addr = dead_v4.addr();

    force_v4_first();
    note_canary_ipv6(false);
    assert!(
        ipv6_status_json().contains(",\"v4_first\":true,\"probe_by\":\"canary\","),
        "{}",
        ipv6_status_json()
    );

    // 1 本目の IPv4 が即失敗しても、生きている IPv6 ではなく 2 本目の IPv4 に繋ぐ
    let stream = connect_resolved(
        "t445-dual-two-v4.invalid",
        vec![dead_v4_addr, live_v6_addr, live_v4_addr],
        Duration::from_secs(5),
    )
    .expect("2nd IPv4 should win without launching IPv6");
    assert_eq!(stream.peer_addr().unwrap(), live_v4_addr);
    assert_eq!(
        ipv6_counters(),
        [0, 0, 0],
        "IPv6 候補を起動していないはず: {}",
        ipv6_status_json()
    );

    // IPv4 が 1 件しか無く失敗しても、canary 監視中は IPv6 候補を起動しない
    let err = connect_resolved(
        "t445-dual-one-dead-v4.invalid",
        vec![dead_v4_addr, live_v6_addr],
        Duration::from_secs(5),
    )
    .expect_err("IPv6 candidate must not be launched");
    assert_eq!(err.kind(), std::io::ErrorKind::ConnectionRefused);
    assert_eq!(
        ipv6_counters(),
        [0, 0, 0],
        "IPv6 候補を起動していないはず: {}",
        ipv6_status_json()
    );
}

/// T44.5: `v4_first` かつ canary 監視中でも、IPv6 のみのホストはそのまま IPv6 を試す。
#[cfg(target_os = "linux")]
#[test]
fn v4_first_with_canary_still_connects_ipv6_only_hosts() {
    let _guard = IPV6_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    reset_ipv6_state();
    let Ok(live_v6) = TcpListener::bind("[::1]:0") else {
        eprintln!("no IPv6 loopback; skipping");
        return;
    };
    let live_v6_addr = live_v6.local_addr().unwrap();
    let closed_v6 = TcpListener::bind("[::1]:0").unwrap();
    let closed_v6_addr = closed_v6.local_addr().unwrap();
    drop(closed_v6);

    force_v4_first();
    note_canary_ipv6(false);

    // 複数 IPv6 候補 (IPv4 なし): 除外せず Happy Eyeballs で 2 本目の IPv6 に繋ぐ
    let stream = connect_resolved(
        "t445-v6-only.invalid",
        vec![closed_v6_addr, live_v6_addr],
        Duration::from_secs(5),
    )
    .expect("IPv6-only host should still connect");
    assert_eq!(stream.peer_addr().unwrap(), live_v6_addr);
    assert!(stream.peer_addr().unwrap().is_ipv6());
}

/// T44.5: canary 監視が外れているとき、または `note_canary_ipv6(true)` で `v4_first` が解けたときは
/// 通常の交互配置に戻る。
#[cfg(target_os = "linux")]
#[test]
fn normal_interleaving_resumes_when_v4_first_lifted_or_canary_inactive() {
    let _guard = IPV6_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    reset_ipv6_state();
    let Ok(live_v6) = TcpListener::bind("[::1]:0") else {
        eprintln!("no IPv6 loopback; skipping");
        return;
    };
    let live_v6_addr = live_v6.local_addr().unwrap();
    let live_v4 = TcpListener::bind("127.0.0.1:0").unwrap();
    let live_v4_addr = live_v4.local_addr().unwrap();
    let dead_v4 = super::tests::RefusedPort::reserve();
    let dead_v4_addr = dead_v4.addr();

    // (1) `v4_first` でも canary が動いていない (`probe_by == "request"`):
    //     探りの時刻前でなくても交互配置が残るので、IPv4 失敗後に IPv6 で拾える
    force_v4_first();
    let now = crate::clock::now_epoch();
    POLICY.probe_at.store(now + PROBE_SECS, Ordering::Relaxed);
    assert!(ipv6_status_json().contains(",\"probe_by\":\"request\","));
    let stream = connect_resolved(
        "t445-no-canary.invalid",
        vec![dead_v4_addr, live_v6_addr],
        Duration::from_secs(5),
    )
    .expect("without canary, interleaving falls back to IPv6");
    assert_eq!(stream.peer_addr().unwrap(), live_v6_addr);
    assert!(!ipv6_v4_first(), "IPv6 が勝ったので v4_first は解ける");

    // (2) `v4_first` + canary 監視中から `note_canary_ipv6(true)` で解けた直後:
    //     即座に IPv6 先頭の交互配置に戻る
    reset_ipv6_state();
    force_v4_first();
    note_canary_ipv6(false);
    note_canary_ipv6(true);
    assert!(!ipv6_v4_first());
    let stream = connect_resolved(
        "t445-lifted.invalid",
        vec![live_v4_addr, live_v6_addr],
        Duration::from_secs(5),
    )
    .expect("IPv6 should win once v4_first is lifted");
    assert_eq!(stream.peer_addr().unwrap(), live_v6_addr);
    assert_eq!(ipv6_counters(), [1, 1, 0], "{}", ipv6_status_json());
}

/// Linux 以外は黒穴 (`listen(fd, 0)`) を作れないので、到達不能アドレスで従来どおり見る。
#[cfg(not(target_os = "linux"))]
#[test]
fn happy_eyeballs_skips_unreachable_first_candidate() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    // 到達不能 (TEST-NET-1) → ループバックの順で試させる
    let addrs = vec![
        SocketAddr::new("192.0.2.1".parse().unwrap(), 9),
        SocketAddr::new(std::net::Ipv4Addr::LOCALHOST.into(), port),
    ];
    let started = Instant::now();
    let stream = connect_resolved("t121-unreachable.invalid", addrs, Duration::from_secs(5))
        .expect("loopback should win");
    assert_eq!(stream.peer_addr().unwrap().port(), port);
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "did not wait for the dead address"
    );
}
