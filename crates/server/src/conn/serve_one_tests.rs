//! `serve_one` モジュールの単体試験 (T49.15)。

use super::*;
use std::io::Read;
use std::time::Duration;

fn test_pair() -> (TcpStream, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let client = TcpStream::connect(addr).unwrap();
    let (server, _) = listener.accept().unwrap();
    let _ = client.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = server.set_read_timeout(Some(Duration::from_secs(2)));
    (client, server)
}

#[test]
fn too_many_leading_empty_lines_returns_400() {
    let (mut client, server) = test_pair();
    // MAX_EMPTY_LINES + 1 回分の空行を送り込む
    let payload = "\r\n".repeat((MAX_EMPTY_LINES as usize) + 1);
    client.write_all(payload.as_bytes()).unwrap();
    client.flush().unwrap();

    let cfg = Config::new("8080", None, None, Duration::from_secs(5)).unwrap();
    let metrics = Metrics::new();
    let mut buf = clientio::ClientBuf::new();
    let mut reader = buf.reader(&server);
    let mut scratch = Scratch::take();
    let mut read_timeout = None;
    let mut empty_lines = 0u8;
    let tally = std::cell::Cell::new(recent::ConnTally::default());
    let peer = Peer {
        client: &server,
        metrics: &metrics,
        ip: "127.0.0.1",
        conn_id: 1,
        served: 0,
        overflow: false,
        over_client: false,
        header_timeout: cfg.header_timeout,
    };
    for i in 0..=MAX_EMPTY_LINES {
        scratch.reset();
        let phase = read_request_head(
            &mut reader,
            &mut scratch,
            &cfg,
            &mut read_timeout,
            &mut empty_lines,
            &tally,
            None,
            peer,
        )
        .unwrap();
        if i < MAX_EMPTY_LINES {
            assert!(matches!(phase, HeadPhase::Done(Step::Next)));
        } else {
            assert!(matches!(phase, HeadPhase::Done(Step::Close(_))));
        }
    }
    let mut resp = [0u8; 64];
    let n = client.read(&mut resp).unwrap();
    assert!(
        std::str::from_utf8(&resp[..n])
            .unwrap()
            .starts_with("HTTP/1.1 400")
    );
}
