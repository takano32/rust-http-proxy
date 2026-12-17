//! `minrate` の単体テスト (T46.71 で `minrate.rs` から分離)。

use super::*;

const W: Duration = Duration::from_secs(30);

fn rate(bps: u64) -> MinRate {
    MinRate { bps, window: W }
}

#[test]
fn slower_than_the_rate_is_cut_once_the_window_is_full() {
    // 切ると WARN をログの環に 1 行書くので、環を数える試験と並ばない (T18.4 と同じ鍵)
    let _ring = crate::sync::LockExt::locked(&crate::log::tests::RING_TEST_LOCK);
    let mut g = rate(1024).guard(Side::Response, 1);
    let before = closed_counts()[0];
    // 29 秒待って 10 B: まだ窓に満たない
    g.note(Duration::from_secs(29), 10).unwrap();
    // 合わせて 30 秒・20 B < 30 KiB → 切る
    let e = g.note(Duration::from_secs(1), 10).unwrap_err();
    assert!(is_slow(&e), "{e}");
    assert_eq!(e.kind(), io::ErrorKind::TimedOut);
    assert!(closed_counts()[0] > before);
}

#[test]
fn faster_than_the_rate_passes_and_the_window_starts_over() {
    let mut g = rate(1024).guard(Side::Tunnel, 1);
    // 30 秒待って 31 KiB: 1 KiB/s を少し上回る → 通して数え直す
    g.note(Duration::from_secs(15), 15 * 1024).unwrap();
    g.note(Duration::from_secs(15), 16 * 1024).unwrap();
    assert_eq!(g.left(), Some(W));
    // 待たずに運んだぶんは時間に入らない (速い相手は窓に届かない)
    g.note(Duration::ZERO, 1 << 30).unwrap();
    assert_eq!(g.left(), Some(W));
}

/// 待つ前に運んだバイト (空いていた送信バッファに入った分) は窓に入れない。
#[test]
fn bytes_before_the_first_wait_do_not_count() {
    // 切ると WARN をログの環に 1 行書くので、環を数える試験と並ばない (T18.4 と同じ鍵)
    let _ring = crate::sync::LockExt::locked(&crate::log::tests::RING_TEST_LOCK);
    let mut g = rate(1024).guard(Side::Response, 1);
    g.note(Duration::ZERO, 4 << 20).unwrap();
    g.note(Duration::from_secs(15), 100).unwrap();
    // 待ち始めてからの分は数える
    g.note(Duration::ZERO, 100).unwrap();
    let e = g.note(Duration::from_secs(15), 100).unwrap_err();
    assert!(e.to_string().contains("300 B"), "{e}");
}

#[test]
fn zero_never_cuts_and_never_reads_the_clock() {
    let mut g = rate(0).guard(Side::RequestBody, 1);
    assert!(!g.is_on());
    g.note(Duration::from_secs(3600), 0).unwrap();
    assert_eq!(g.left(), None);
    assert_eq!(g.time(|| Ok(7)).unwrap(), 7);
    let off = MinRate {
        bps: 1024,
        window: Duration::ZERO,
    };
    assert!(!off.is_on());
}

#[test]
fn time_passes_errors_through_and_counts_the_wait() {
    // 切ると WARN をログの環に 1 行書くので、環を数える試験と並ばない (T18.4 と同じ鍵)
    let _ring = crate::sync::LockExt::locked(&crate::log::tests::RING_TEST_LOCK);
    let rate = MinRate {
        bps: 1 << 20,
        window: Duration::from_millis(20),
    };
    let mut g = rate.guard(Side::RequestBody, 1);
    let e = g
        .time(|| {
            std::thread::sleep(Duration::from_millis(25));
            Ok(1)
        })
        .unwrap_err();
    assert!(is_slow(&e));
    // 切った見張りは次の 1 回を呼ばない (T36.33) ので、素通しは新しい見張りで見る
    let mut g = rate.guard(Side::RequestBody, 1);
    let e = g
        .time(|| Err(io::Error::from(io::ErrorKind::BrokenPipe)))
        .unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::BrokenPipe);
    assert!(!is_slow(&e));
}

/// 送信キューが詰まった接続 (書き手, 読み手) と、詰まったときのキューの量。
#[cfg(target_os = "linux")]
fn clogged() -> (std::net::TcpStream, std::net::TcpStream, u64) {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let w = std::net::TcpStream::connect(l.local_addr().unwrap()).unwrap();
    let (r, _) = l.accept().unwrap();
    refill(&w);
    w.set_nonblocking(true).unwrap();
    use std::os::fd::AsRawFd as _;
    let q = unsent(w.as_raw_fd());
    assert!(q > 0, "キューが詰まらない");
    (w, r, q)
}

/// 送信キューをもう書けなくなるまで詰める (記述子は待つ形に戻す)。
#[cfg(target_os = "linux")]
fn refill(mut w: &std::net::TcpStream) {
    use std::io::Write as _;
    w.set_nonblocking(true).unwrap();
    let chunk = [0u8; 64 * 1024];
    while w.write(&chunk).is_ok() {}
    w.set_nonblocking(false).unwrap();
}

/// 送信キューが `below` を下回るまで、読み手から読む (= 待ちのあいだに相手へ届く)。
#[cfg(target_os = "linux")]
fn drain_until(w: &std::net::TcpStream, r: &mut std::net::TcpStream, below: u64) {
    use std::io::Read as _;
    use std::os::fd::AsRawFd as _;
    let mut buf = vec![0u8; 256 * 1024];
    let t0 = Instant::now();
    while unsent(w.as_raw_fd()) >= below {
        assert!(t0.elapsed() < Duration::from_secs(10), "キューが減らない");
        let _ = r.read(&mut buf).unwrap();
    }
}

/// `poll` で待つ呼ぶ側 (splice・トンネル): 最初の待ちのあいだに相手へ届いた分も数える
/// (T36.29)。前は待ち終わってからキューを読んだので、届いた分が 0 に見えて切った。
#[test]
#[cfg(target_os = "linux")]
fn what_drains_during_the_first_poll_wait_counts() {
    use std::os::fd::AsRawFd as _;
    let _ring = crate::sync::LockExt::locked(&crate::log::tests::RING_TEST_LOCK);
    let (w, mut r, q) = clogged();
    let mut g = MinRate {
        bps: 100_000,
        window: Duration::from_millis(10),
    }
    .guard(Side::Response, 1);
    g.watch_queue(w.as_raw_fd());
    // 待つ直前に窓の残りを聞き、待つあいだに半分が届く
    assert_eq!(g.left(), Some(Duration::from_millis(10)));
    drain_until(&w, &mut r, q / 2);
    // 窓いっぱい待って、書けたのは 0 B。届いたのは q/2 以上 → 10 ms で 1000 B を上回る
    g.note(Duration::from_millis(10), 0).unwrap();
    assert_eq!(g.left(), Some(Duration::from_millis(10)), "通して数え直す");
}

/// 自分で待つ書き ([`RateGuard::time`]) も、待つ前のキューから数える (T36.29)。
#[test]
#[cfg(target_os = "linux")]
fn what_drains_during_the_first_timed_write_counts() {
    use std::os::fd::AsRawFd as _;
    let _ring = crate::sync::LockExt::locked(&crate::log::tests::RING_TEST_LOCK);
    let (w, mut r, q) = clogged();
    let mut g = MinRate {
        bps: 100_000,
        window: Duration::from_millis(10),
    }
    .guard(Side::Response, 1);
    g.watch_queue(w.as_raw_fd());
    let n = g
        .time(|| {
            drain_until(&w, &mut r, q / 2);
            std::thread::sleep(Duration::from_millis(10));
            Ok(0)
        })
        .unwrap();
    assert_eq!(n, 0);
    assert_eq!(g.left(), Some(Duration::from_millis(10)), "通して数え直す");
}

/// 待つ前に読んでいなければ、前と同じく待ち終わりのキューから数える (届いた分は見えない)。
#[test]
#[cfg(target_os = "linux")]
fn without_asking_before_the_wait_the_queue_is_read_after_it() {
    use std::os::fd::AsRawFd as _;
    let _ring = crate::sync::LockExt::locked(&crate::log::tests::RING_TEST_LOCK);
    let (w, mut r, q) = clogged();
    let mut g = MinRate {
        bps: 100_000,
        window: Duration::from_millis(10),
    }
    .guard(Side::Response, 1);
    g.watch_queue(w.as_raw_fd());
    drain_until(&w, &mut r, q / 2);
    let e = g.note(Duration::from_millis(10), 0).unwrap_err();
    assert!(is_slow(&e), "{e}");
}

/// 一度切った見張りは、次の書き (`BufWriter` の flush・Drop の flush) を待たずにエラーで返し、
/// 2 回目を数えない (T36.33)。前は切ると窓を数え直すだけだったので、残りの書きがもう一度
/// 無通信の締め切りまで待ち、大きければもう一度判定して数えた。
#[test]
#[cfg(target_os = "linux")]
fn after_cutting_the_next_write_returns_without_waiting() {
    use std::io::Write as _;
    let _ring = crate::sync::LockExt::locked(&crate::log::tests::RING_TEST_LOCK);
    let (w, _r, _) = clogged();
    w.set_nonblocking(false).unwrap();
    let timeout = Duration::from_millis(300);
    w.set_write_timeout(Some(timeout)).unwrap();
    let rate = MinRate {
        bps: 1 << 30,
        window: Duration::from_millis(50),
    };
    let before = closed_counts()[0];
    let mut out = io::BufWriter::with_capacity(64 * 1024, GuardedWrite::new(&w, &rate, 1));
    // 1 回目: 容量ちょうどの書きは素通しで測られ、締め切りまで待って切られる
    let e = out.write_all(&[0u8; 64 * 1024]).unwrap_err();
    assert!(is_slow(&e), "{e}");
    assert_eq!(closed_counts()[0], before + 1);
    // 2 回目: 送信キューを詰め直しても、小さな書きの flush も大きな書きの Drop も待たない
    // (前は flush が締め切りまで待ち、Drop の 20 KiB はもう一度判定されて数えられた)
    out.write_all(&[0u8; 100]).unwrap();
    refill(&w);
    let t0 = Instant::now();
    let e = out.flush().unwrap_err();
    assert!(is_slow(&e), "{e}");
    out.write_all(&[0u8; 20 * 1024]).unwrap();
    refill(&w);
    drop(out);
    assert!(
        t0.elapsed() < timeout / 2,
        "切ったあとに待った: {:?}",
        t0.elapsed()
    );
    assert_eq!(closed_counts()[0], before + 1, "1 本を 2 回数えた");
    // 見張りそのものも、切ったあとは待ちうる 1 回を呼ばずに返す
    let mut g = rate.guard(Side::Response, 1);
    let _ = g.note(Duration::from_millis(50), 0).unwrap_err();
    let e = g.time(|| unreachable!("切ったあとに待った")).unwrap_err();
    assert!(is_slow(&e), "{e}");
    let e = g.note(Duration::from_millis(50), 0).unwrap_err();
    assert!(is_slow(&e), "{e}");
    assert_eq!(closed_counts()[0], before + 2);
}
