//! `header_read` モジュールの単体試験 (T49.14)。

use super::*;

/// 置き場を借りたスレッドが終わっても落ちないこと。
///
/// スレッドローカルの破棄中にその置き場自身を触ると、std は
/// 「thread local panicked on drop」で**プロセスごと abort** する。
/// 回帰するとこのテストはテスト失敗ではなくテストバイナリの異常終了になる。
#[test]
fn scratch_survives_the_thread_that_borrowed_it() {
    let h = std::thread::spawn(|| {
        let mut scratch = Scratch::take();
        scratch.request_line.push_str("GET / HTTP/1.1\r\n");
        scratch.next().push_str("Host: example.com\r\n");
        scratch.commit();
        assert_eq!(scratch.headers().len(), 1);
        // ここで置き場はスレッドへ戻る。このあとスレッドが終わり、置き場が破棄される
    });
    h.join().expect("the worker thread must exit cleanly");
}

/// 断ったあとの読み捨ては、少しずつ送り続ける相手にも全体で [`LINGER_TOTAL`] までしか
/// ワーカーを渡さない (T34.141)。直す前は締め切りが読み 1 回ごとの 200 ms だけで、
/// 150 ms おきに 1 バイト送る相手には 64 KiB ぶん (約 2.7 時間) 握られていた。
#[test]
fn linger_gives_up_after_the_total_deadline_even_on_a_slow_drip() {
    use std::io::Write;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let sender = std::thread::spawn(move || {
        let mut s = TcpStream::connect(addr).unwrap();
        // 150 ms おきに 1 バイト、最長 4.5 秒 (読み 1 回の締め切り 200 ms には必ず間に合う)
        for _ in 0..30 {
            if s.write_all(b"x").is_err() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
    });
    let (server, _) = listener.accept().unwrap();
    let started = Instant::now();
    linger(&server);
    let took = started.elapsed();
    drop(server);
    sender.join().unwrap();
    assert!(
        took >= LINGER_TOTAL - std::time::Duration::from_millis(50),
        "送り続けている間は締め切りまで読み捨てる: {took:?}"
    );
    assert!(
        took < LINGER_TOTAL + std::time::Duration::from_millis(500),
        "全体の締め切りで諦める: {took:?}"
    );
}

/// 借りて返すと、行の容量は使い回されるが中身は残らない。
#[test]
fn scratch_is_recycled_but_cleared() {
    let mut first = Scratch::take();
    first.next().push_str("X-A: 1");
    first.commit();
    drop(first);
    let second = Scratch::take();
    assert_eq!(second.headers().len(), 0, "前の要求の行は見えない");
    assert!(!second.lines.is_empty(), "容量は使い回す");
    assert!(second.lines[0].is_empty());
}
