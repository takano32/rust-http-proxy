//! `refresh` モジュールの単体試験 (T49.18)。

use super::*;

/// T45.18: 不正・重複不一致の `Content-Length` と 101 応答を `InvalidData` で破棄する。
#[test]
fn validate_response_head_rejects_bad_cl_and_101() {
    // 正常系: 単一 CL / 重複一致 CL / chunked / Connection: close / HTTP/1.0
    assert_eq!(
        validate_response_head(200, b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n").unwrap(),
        (Framing::Length(5), true)
    );
    assert_eq!(
        validate_response_head(
            200,
            b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Length: 5\r\n\r\n"
        )
        .unwrap(),
        (Framing::Length(5), true)
    );
    assert_eq!(
        validate_response_head(
            200,
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
        )
        .unwrap(),
        (Framing::Chunked, false)
    );
    assert_eq!(
        validate_response_head(200, b"HTTP/1.0 200 OK\r\nContent-Length: 5\r\n\r\n").unwrap(),
        (Framing::Length(5), false)
    );

    // 異常系: 重複不一致 CL・非数値 CL・負の CL・101 応答
    for (status, head) in [
        (
            200u16,
            &b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Length: 10\r\n\r\n"[..],
        ),
        (200, b"HTTP/1.1 200 OK\r\nContent-Length: abc\r\n\r\n"),
        (200, b"HTTP/1.1 200 OK\r\nContent-Length: -1\r\n\r\n"),
        (
            101,
            b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\r\n",
        ),
    ] {
        assert_eq!(
            validate_response_head(status, head).unwrap_err().kind(),
            io::ErrorKind::InvalidData,
            "status={} head={:?}",
            status,
            String::from_utf8_lossy(head)
        );
    }
}

/// T45.18: 304 のゼロコピー方針判定が `response_pairs` を使う従来版と一致する。
#[test]
fn zero_copy_304_helpers_match_pairs_based_api() {
    let cached_head = b"HTTP/1.1 200 OK\r\nETag: \"v1\"\r\nCache-Control: max-age=60\r\n\r\n";
    let cached = freshness::parse_cached_head(cached_head);
    let cfg = crate::cache::CacheConfig::default();
    let now = 1_700_000_000;

    for rhead in [
        &b"HTTP/1.1 304 Not Modified\r\nETag: \"v1\"\r\nCache-Control: max-age=120\r\n\r\n"[..],
        b"HTTP/1.1 304 Not Modified\r\nETag: \"v1\"\r\nSet-Cookie: sid=1\r\n\r\n",
        b"HTTP/1.1 304 Not Modified\r\nCache-Control: no-store\r\n\r\n",
        b"HTTP/1.1 304 Not Modified\r\nVary: Cookie\r\n\r\n",
    ] {
        let pairs = headers::response_pairs(rhead);
        assert_eq!(
            not_modified_forbids_storing_head(rhead),
            freshness::not_modified_forbids_storing(&pairs)
        );
        assert_eq!(
            revalidated_policy_head(rhead, &cached, &cfg, now),
            freshness::revalidated_policy(&pairs, &cached, &cfg, now)
        );
    }
}
