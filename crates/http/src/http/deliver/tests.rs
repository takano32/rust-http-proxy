use super::*;
use std::io::BufRead;

/// クライアント向けの枠組み: 長さが分かればそのまま、分からなければ 1.1 には再 chunk、1.0 には閉じるまで。
/// 最後が chunked でない TE の応答は版に関わらず閉じるまで (TE の行は残す。T28.35)。
#[test]
fn client_framing_follows_the_version() {
    for f in [Framing::None, Framing::Length(5)] {
        assert_eq!(client_framing(f, false, true), f);
        assert_eq!(client_framing(f, false, false), f);
    }
    assert_eq!(
        client_framing(Framing::Chunked, false, true),
        Framing::Chunked
    );
    assert_eq!(
        client_framing(Framing::Chunked, false, false),
        Framing::Close
    );
    assert_eq!(
        client_framing(Framing::Close, false, true),
        Framing::Chunked
    );
    assert_eq!(client_framing(Framing::Close, false, false), Framing::Close);
    assert_eq!(client_framing(Framing::Close, true, true), Framing::Close);
    assert_eq!(client_framing(Framing::Close, true, false), Framing::Close);
}

/// クライアント向けの先頭: 枠組みの行 → (`Date`) → (`Age`) → `Via` → `Connection` の順に足し、
/// オリジンの枠組みと hop-by-hop の名前は落ちる。HEAD は TE か `Content-Length` をそのまま伝える。
#[test]
fn client_head_adds_the_framing_date_age_via_and_connection() {
    let head = b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 5\r\nKeep-Alive: timeout=5\r\n\r\n";
    let out = build_client_head(
        head,
        None,
        Framing::Length(5),
        None,
        false,
        true,
        false,
        Some(3),
        "Connection: keep-alive",
    );
    let text = String::from_utf8(out).unwrap();
    assert!(
        text.starts_with(
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 5\r\nDate: "
        ),
        "{}",
        text
    );
    assert!(
        text.ends_with(&format!(
            "\r\nAge: 3\r\nVia: {}\r\nConnection: keep-alive\r\n\r\n",
            crate::via::token()
        )),
        "{}",
        text
    );
    assert!(!text.contains("Keep-Alive"), "{}", text);
    // `Date` があれば足さない。chunked は `Transfer-Encoding: chunked`、TE の並びはそのまま
    let dated = b"HTTP/1.1 200 OK\r\nDate: Mon, 01 Jan 2024 00:00:00 GMT\r\n\r\n";
    let out = build_client_head(
        dated,
        None,
        Framing::Chunked,
        None,
        false,
        true,
        true,
        None,
        "Connection: close",
    );
    assert_eq!(
        String::from_utf8(out).unwrap(),
        format!(
            "HTTP/1.1 200 OK\r\nDate: Mon, 01 Jan 2024 00:00:00 GMT\r\nTransfer-Encoding: chunked\r\nVia: {}\r\nConnection: close\r\n\r\n",
            crate::via::token()
        )
    );
    let out = build_client_head(
        dated,
        None,
        Framing::Close,
        Some("Transfer-Encoding: gzip"),
        false,
        true,
        true,
        None,
        "Connection: close",
    );
    assert!(
        String::from_utf8(out)
            .unwrap()
            .contains("\r\nTransfer-Encoding: gzip\r\nVia: "),
        "TE の並びをそのまま"
    );
    // HEAD: TE があれば (1.1 だけ) それを、無ければ `Content-Length` をオリジンの値のまま
    let head_te = b"HTTP/1.1 200 OK\r\nDate: x\r\nTransfer-Encoding: gzip, chunked\r\n\r\n";
    let out = build_client_head(
        head_te,
        None,
        Framing::None,
        None,
        true,
        true,
        true,
        None,
        "Connection: close",
    );
    assert!(
        String::from_utf8(out)
            .unwrap()
            .contains("\r\nTransfer-Encoding: chunked\r\n")
    );
    let out = build_client_head(
        head_te,
        None,
        Framing::None,
        None,
        true,
        false,
        true,
        None,
        "Connection: close",
    );
    assert!(
        !String::from_utf8(out)
            .unwrap()
            .contains("Transfer-Encoding"),
        "1.0 には TE を伝えない"
    );
    let head_cl = b"HTTP/1.1 200 OK\r\nDate: x\r\nContent-Length: 0012\r\n\r\n";
    let out = build_client_head(
        head_cl,
        None,
        Framing::None,
        None,
        true,
        true,
        true,
        None,
        "Connection: close",
    );
    assert!(
        String::from_utf8(out)
            .unwrap()
            .contains("\r\nContent-Length: 0012\r\n"),
        "値はそのまま"
    );
}

/// T45.20: 先読みバッファ内の本文先頭を複製なしで書き出し、`total` を超えるぶんは消費しない。
#[test]
fn flush_buffered_prefix_writes_and_consumes_without_overconsuming() {
    let mut server = io::BufReader::new(&b"hello world"[..]);
    server.fill_buf().unwrap();
    let mut client = Vec::new();
    let n = flush_buffered_prefix(&mut client, &mut server, 5).unwrap();
    assert_eq!(n, 5);
    assert_eq!(client, b"hello");
    assert_eq!(server.buffer(), b" world");
}
