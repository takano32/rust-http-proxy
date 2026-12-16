use super::*;

/// 同時接続数の持ち分は、`Conn::new` が途中で失敗しても戻ること (T9.6)。
///
/// 以前は `serve` が `open` を直接 `fetch_add` し、返すのは `Conn` の
/// `_open: OpenGuard` の `Drop` だった。`Conn::new` は番人を作る**前**に
/// `set_write_timeout(...)?` を通るので、ここで失敗すると持ち分が誰にも
/// 戻されず、積もると `PROXY_MAX_CONNS` に達して恒久的に 503 になる。
///
/// **失敗のさせ方は T10.6 で変えた**。以前は `PROXY_TIMEOUT_SECS=0` が
/// `set_write_timeout(Some(ZERO))` を必ず失敗させたのでそれを使っていたが、
/// 0 は「無期限」(= `None`) になったので成功する。代わりにソケットでない
/// 記述子 (パイプ) を渡して `setsockopt` を `ENOTSOCK` で失敗させる。
#[cfg(unix)]
#[test]
fn open_slot_comes_back_when_conn_setup_fails() {
    use std::os::fd::OwnedFd;

    let limiter = Limiter::new();
    // ソケットでない記述子。`set_write_timeout` が ENOTSOCK で失敗する
    let (reader, _writer) = std::io::pipe().unwrap();
    let stream = TcpStream::from(OwnedFd::from(reader));

    let config = Arc::new(
        config::Config::new("8080", None, None, std::time::Duration::from_secs(5)).unwrap(),
    );
    let metrics = Arc::new(metrics::Metrics::new());
    let cache = Arc::new(Cache::new(config.cache.clone()));
    let upstream = Arc::new(Upstream {
        pool: pool::Pool::new(8, std::time::Duration::from_secs(60)),
        tls: None,
    });

    let (open, now_open) = OpenGuard::acquire(Arc::clone(&limiter));
    assert_eq!(now_open, 1, "取ったあとの本数が返る");
    assert_eq!(limiter.open(), 1, "持ち分を取ったら 1");
    let err = Conn::new(
        stream,
        Accepted {
            peer: "127.0.0.1:1".parse().unwrap(),
            local_port: 8080,
        },
        open,
        None,
        config,
        metrics,
        cache,
        upstream,
        None,
        Arc::new(workers::Workers::new(0)),
        None,
        1,
        None,
        false,
    );
    assert!(err.is_err(), "ソケットでなければ Conn::new は失敗する");
    drop(err);
    assert_eq!(limiter.open(), 0, "失敗しても持ち分は戻る");
}

/// `PROXY_TIMEOUT_SECS=0` は「無期限」なので `Conn::new` は成功すること (T10.6)。
///
/// 以前はここで `set_write_timeout(Some(Duration::ZERO))` が必ず失敗し、
/// **この設定では 1 本も代理できなかった**。
#[test]
fn zero_timeout_sets_no_timeout_instead_of_failing() {
    let limiter = Limiter::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let _client = TcpStream::connect(addr).unwrap();
    let (stream, peer) = listener.accept().unwrap();

    let config =
        Arc::new(config::Config::new("8080", None, None, std::time::Duration::ZERO).unwrap());
    let metrics = Arc::new(metrics::Metrics::new());
    let cache = Arc::new(Cache::new(config.cache.clone()));
    let upstream = Arc::new(Upstream {
        pool: pool::Pool::new(8, std::time::Duration::from_secs(60)),
        tls: None,
    });

    let (open, _) = OpenGuard::acquire(Arc::clone(&limiter));
    let conn = Conn::new(
        stream,
        Accepted {
            peer,
            local_port: addr.port(),
        },
        open,
        None,
        config,
        metrics,
        cache,
        upstream,
        None,
        Arc::new(workers::Workers::new(0)),
        // 継承していない経路 (Linux 以外・継承に失敗した環境) をわざと通す
        None,
        1,
        None,
        false,
    )
    .expect("timeout 0 は無期限なので Conn::new は成功する");
    assert_eq!(
        conn.client.write_timeout().unwrap(),
        None,
        "0 は無期限として設定される"
    );
    assert_eq!(limiter.open(), 1);
    drop(conn);
    assert_eq!(limiter.open(), 0);
}

/// ワーカーに渡せなかった仕事が落ちるときも持ち分が戻ること (T9.6)。
///
/// `Workers::run` は失敗すると仕事 (`Box<dyn FnOnce>`) を呼び出し元へ返す。
/// `serve` はそれを落とすだけなので、番人が仕事の中に入っていることが返却の条件。
#[test]
fn open_slot_comes_back_when_the_job_is_dropped() {
    let limiter = Limiter::new();
    let (open, _) = OpenGuard::acquire(Arc::clone(&limiter));
    // `let _ = open;` だと RFC 2229 の分離キャプチャで閉包が捕まえないので `drop` で使う
    let job: Box<dyn FnOnce() + Send> = Box::new(move || drop(open));
    assert_eq!(limiter.open(), 1, "仕事が持ち分を抱えている");
    drop(job);
    assert_eq!(limiter.open(), 0, "呼ばれずに落ちても戻る");
}

/// 要求行の前の空行は 8 行まで読み飛ばし、非空の要求行で数え直し、9 行目で 400 で閉じる (T44.2)。
#[test]
fn leading_empty_lines_are_capped_at_eight_and_reset_on_request() {
    use std::io::{Read, Write};
    use std::net::Shutdown;

    fn make_conn() -> (TcpStream, Conn, u16) {
        let limiter = Limiter::new();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = TcpStream::connect(addr).unwrap();
        let (server, peer) = listener.accept().unwrap();
        let config = Arc::new(
            config::Config::new(
                &addr.port().to_string(),
                None,
                None,
                std::time::Duration::from_secs(5),
            )
            .unwrap(),
        );
        let metrics = Arc::new(metrics::Metrics::new());
        let cache = Arc::new(Cache::new(config.cache.clone()));
        let upstream = Arc::new(Upstream {
            pool: pool::Pool::new(8, std::time::Duration::from_secs(60)),
            tls: None,
        });
        let (open, _) = OpenGuard::acquire(limiter);
        let conn = Conn::new(
            server,
            Accepted {
                peer,
                local_port: addr.port(),
            },
            open,
            None,
            config,
            metrics,
            cache,
            upstream,
            None,
            Arc::new(workers::Workers::new(0)),
            None,
            1,
            None,
            false,
        )
        .unwrap();
        (client, conn, addr.port())
    }

    // 8 行の空行のあとに正当な要求: 8 回は Step::Next、9 回目で空行数が 0 に戻り 200 OK
    let (mut client, mut conn, port) = make_conn();
    let req = format!(
        "{}GET /status HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
        "\r\n".repeat(8),
        port
    );
    client.write_all(req.as_bytes()).unwrap();
    client.shutdown(Shutdown::Write).unwrap();
    for i in 1..=8 {
        assert!(
            matches!(serve_one(&mut conn).unwrap(), Step::Next),
            "{i} 行目の空行は読み飛ばす"
        );
        assert_eq!(conn.empty_lines, i as u8);
    }
    assert!(matches!(serve_one(&mut conn).unwrap(), Step::Close(_)));
    assert_eq!(conn.empty_lines, 0, "非空の要求行で空行数は 0 に戻る");
    drop(conn);
    let mut resp = String::new();
    client.read_to_string(&mut resp).unwrap();
    assert!(
        resp.starts_with("HTTP/1.1 200 OK\r\n"),
        "8 行までは正当な要求を通す: {resp:?}"
    );

    // 9 行連続の空行: 9 行目で 400 Bad Request を返して閉じる
    let (mut client, mut conn, _) = make_conn();
    client.write_all("\r\n".repeat(9).as_bytes()).unwrap();
    client.shutdown(Shutdown::Write).unwrap();
    for _ in 0..8 {
        assert!(matches!(serve_one(&mut conn).unwrap(), Step::Next));
    }
    assert!(matches!(serve_one(&mut conn).unwrap(), Step::Close(_)));
    drop(conn);
    let mut resp = String::new();
    client.read_to_string(&mut resp).unwrap();
    assert!(
        resp.starts_with("HTTP/1.1 400 Bad Request\r\n"),
        "9 行目の空行は 400 で閉じる: {resp:?}"
    );
}

/// 要求行・ヘッダーに非 UTF-8 バイト列が来ても Err (ERROR ログ) にせず 400 で閉じる (T45.1)。
#[test]
fn non_utf8_request_line_and_header_return_400_without_io_error() {
    use std::io::{Read, Write};
    use std::net::{Shutdown, TcpListener};

    fn send_and_check(payload: &[u8]) -> (String, Arc<metrics::Metrics>) {
        let limiter = Limiter::new();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let mut client = TcpStream::connect(addr).unwrap();
        let (server, peer) = listener.accept().unwrap();
        let config = Arc::new(
            config::Config::new(
                &addr.port().to_string(),
                None,
                None,
                std::time::Duration::from_secs(5),
            )
            .unwrap(),
        );
        let metrics = Arc::new(metrics::Metrics::new());
        let cache = Arc::new(Cache::new(config.cache.clone()));
        let upstream = Arc::new(Upstream {
            pool: pool::Pool::new(8, std::time::Duration::from_secs(60)),
            tls: None,
        });
        let (open, _) = OpenGuard::acquire(limiter);
        let mut conn = Conn::new(
            server,
            Accepted {
                peer,
                local_port: addr.port(),
            },
            open,
            None,
            config,
            Arc::clone(&metrics),
            cache,
            upstream,
            None,
            Arc::new(workers::Workers::new(0)),
            None,
            1,
            None,
            false,
        )
        .unwrap();
        client.write_all(payload).unwrap();
        client.shutdown(Shutdown::Write).unwrap();
        let step = serve_one(&mut conn).expect("非 UTF-8 は io::Error を返さず 400 で処理する");
        assert!(matches!(step, Step::Close(_)));
        drop(conn);
        let mut resp = String::new();
        client.read_to_string(&mut resp).unwrap();
        (resp, metrics)
    }

    // 1. 要求行が非 UTF-8 (TLS ClientHello 相当のバイナリ列)
    let (resp1, m1) = send_and_check(b"\x16\x03\x01\xff\xfe\r\n");
    assert!(
        resp1.starts_with("HTTP/1.1 400 Bad Request\r\n"),
        "非 UTF-8 要求行は 400 を返す: {resp1:?}"
    );
    assert_eq!(
        m1.rejected_requests[metrics::BadRequestReason::RequestLine as usize]
            .load(Ordering::Relaxed),
        1
    );

    // 2. ヘッダーが非 UTF-8
    let (resp2, m2) = send_and_check(b"GET /status HTTP/1.1\r\nX-Bad: \xff\xfe\r\n\r\n");
    assert!(
        resp2.starts_with("HTTP/1.1 400 Bad Request\r\n"),
        "非 UTF-8 ヘッダーは 400 を返す: {resp2:?}"
    );
    assert_eq!(
        m2.rejected_requests[metrics::BadRequestReason::BadHeader as usize].load(Ordering::Relaxed),
        1
    );
}
