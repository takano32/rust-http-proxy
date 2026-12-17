//! オリジンとのやり取りの部品: 接続の取得 (プールか新規)、要求の先頭の組み立て、
//! 要求本文の転送、失敗の見分け (接続を掴むまでの内訳は T34.21 で
//! `metrics::Detail::of_connect` へ移した)。

use std::io::{self, BufRead, BufReader, Read, Write};
use std::time::Duration;

use super::buffers::{CopyBuf, ORIGIN_READ_BUF};
use crate::Upstream;
use crate::body::{self, BodyReader, CHUNK_HEAD_MAX, Framing};
use crate::dns;
use crate::headers;
use crate::log_debug;
use crate::origin::{self, OriginStream};
use crate::request::Origin;
use proxy_base::minrate::Side;

/// オリジンとの接続 (バッファ付き)。
pub(super) type OriginConn = BufReader<OriginStream>;

/// クライアントから受けたヘッダーをそのまま使って、オリジンへの要求の先頭を組み立てる。
/// [`request_head`] と同じ形だが、中間の `Vec<String>` を作らない。
pub(super) fn build_request_head(
    method: &str,
    origin: &Origin,
    raw_headers: &[String],
    client_ip: Option<&str>,
    conditional: &[String],
    max_forwards: Option<(usize, u64)>,
) -> Vec<u8> {
    let mut head = Vec::with_capacity(256 + raw_headers.iter().map(|h| h.len()).sum::<usize>());
    head.extend_from_slice(method.as_bytes());
    head.extend_from_slice(b" ");
    head.extend_from_slice(origin.path.as_bytes());
    head.extend_from_slice(b" HTTP/1.1\r\nHost: ");
    head.extend_from_slice(origin.host_port.as_bytes());
    head.extend_from_slice(b"\r\n");
    headers::write_request_headers_with_max_forwards(
        &mut head,
        raw_headers,
        client_ip,
        max_forwards,
    );
    for line in conditional {
        head.extend_from_slice(line.as_bytes());
        head.extend_from_slice(b"\r\n");
    }
    head.extend_from_slice(b"\r\n");
    head
}

/// オリジンへの要求の先頭 (要求行 + Host + 転送するヘッダー + 条件付きヘッダー + 空行)。
/// Host はオリジンのものに差し替える (マッピング形式ではプロキシ宛ての Host が来る)。
/// 裏の再検証 (`refresh`) のように、転送するヘッダーを自前で作る経路で使う。
pub(super) fn request_head(
    method: &str,
    origin: &Origin,
    forwarded: &[&str],
    conditional: &[String],
) -> Vec<u8> {
    // 中間の `format!` 確保を避け、全要素の長さ合計から 1 回で確保する (T45.29, T46.40)
    let cap = method.len()
        + 1
        + origin.path.len()
        + " HTTP/1.1\r\nHost: ".len()
        + origin.host_port.len()
        + 2
        + forwarded.iter().map(|s| s.len()).sum::<usize>()
        + conditional.iter().map(|l| l.len() + 2).sum::<usize>()
        + 2;
    let mut head = Vec::with_capacity(cap);
    head.extend_from_slice(method.as_bytes());
    head.extend_from_slice(b" ");
    head.extend_from_slice(origin.path.as_bytes());
    head.extend_from_slice(b" HTTP/1.1\r\nHost: ");
    head.extend_from_slice(origin.host_port.as_bytes());
    head.extend_from_slice(b"\r\n");
    for h in forwarded {
        head.extend_from_slice(h.as_bytes());
    }
    for line in conditional {
        head.extend_from_slice(line.as_bytes());
        head.extend_from_slice(b"\r\n");
    }
    head.extend_from_slice(b"\r\n");
    head
}

/// プールにあれば再利用し、無ければ接続する (HTTPS なら TLS まで)。戻り値の bool は再利用したか。
/// `timeout` は接続と最初の応答を待つ時間 (stale があるときは短くする)。
///
/// プールから取り出すときは**どの要求でも**生存確認 (`recv(MSG_PEEK|MSG_DONTWAIT)` 1 回) をする
/// (T29.2)。T26.0 で GET / HEAD (やり直せる要求) だけ省いていたが、省くと「前の応答を読み切った
/// あとにオリジンが遅れて送ったバイト」を次の要求の応答として読んでしまう (手元で: `GET /a` の
/// `CL: 2` の 0.3 秒後に届いた `HTTP/1.1 200 … X-Injected: yes … EVIL` が次の `GET /b` の応答になり、
/// その次は `HIT`)。覗けば読み残しがある接続は捨てる。覗いてから読むまでの窓は塞げない (README)。
pub(super) fn acquire_origin(
    upstream: &Upstream,
    timeout: Duration,
    connect_timeout: Duration,
    conn_id: usize,
    origin: &Origin,
    pool_key: &str,
    resolved: Option<&dns::Resolved<'_>>,
) -> io::Result<(OriginConn, bool)> {
    if let Some(server) = upstream.pool.get(pool_key, timeout) {
        log_debug!(Some(conn_id), "reusing pooled connection to {}", pool_key);
        return Ok((server, true));
    }
    log_debug!(Some(conn_id), "connecting to origin {}", pool_key);
    // TCP の確立だけは短い締め切り (`PROXY_CONNECT_TIMEOUT_SECS`)。`timeout` の方が短ければ
    // (stale を持っていて待たない回) そちらに合わせる。0 (無期限) は必ず負ける (T28.8)
    let stream = origin::connect_within(
        origin.scheme,
        &origin.server_addr(),
        &origin.host(),
        proxy_base::timeout::shorter(connect_timeout, timeout),
        timeout,
        upstream.tls.as_ref(),
        resolved,
    )?;
    Ok((BufReader::with_capacity(ORIGIN_READ_BUF, stream), false))
}

/// クライアントのリクエスト本文をオリジンへ同じ枠組みで転送する。戻り値は本文のバイト数。
///
/// `total` には送れたぶんを積む (途中で失敗しても、そこまでのバイト数が残る。T29.7)。
/// 読む 1 回ごとに見張り (`rate`) で待ちを測る (本文を送ってこない相手を切る。T29.34)。
/// 呼ぶのは `fetch` の 1 か所だけで、本文の無い要求では分岐 1 つで返るので、呼び出しにせず埋め込む
/// (別の CGU に落ちると要求ごとに呼び出しが 1 回増える。T34.8)
#[inline]
pub(super) fn forward_request_body(
    reader: &mut crate::clientio::ClientReader<'_>,
    server: &mut OriginStream,
    framing: Framing,
    total: &mut u64,
    rate: &proxy_base::minrate::MinRate,
    conn_id: usize,
) -> io::Result<u64> {
    match framing {
        Framing::None | Framing::Close => Ok(0),
        Framing::Length(_) => {
            // io::copy はスタックの 8 KiB で読むため、512 KiB の本文で recvfrom が 66 回出る。
            // chunked 側と同じ 32 KiB の使い回しバッファで読むと回数が減る
            let mut body = BodyReader::new(reader, framing);
            let mut buf = CopyBuf::take();
            let mut guard = rate.guard(Side::RequestBody, conn_id);
            loop {
                let n = guard
                    .time(|| body.read(&mut buf))
                    .map_err(client_body_error)?;
                if n == 0 {
                    break;
                }
                server.write_all(&buf[..n])?;
                *total += n as u64;
            }
            Ok(*total)
        }
        Framing::Chunked => forward_chunked_body(reader, server, total, rate, conn_id),
    }
}

/// chunked 要求本文を 1 チャンク 1 回の `write_all` にまとめて書き出す (T45.19)。
///
/// `CopyBuf` の先頭に [`CHUNK_HEAD_MAX`] バイト、末尾に 2 バイトの余白を残して本文を読み、
/// 前後にチャンクヘッダーと `\r\n` を書き込んで一括送信することで、バッファ無しの
/// `OriginStream` に対するシステムコール／TLS レコード分割を 3 回から 1 回へ減らす。
fn forward_chunked_body<R: BufRead, W: Write>(
    reader: &mut R,
    server: &mut W,
    total: &mut u64,
    rate: &proxy_base::minrate::MinRate,
    conn_id: usize,
) -> io::Result<u64> {
    let mut body = BodyReader::new(reader, Framing::Chunked);
    let mut buf = CopyBuf::take();
    let data_end = buf.len() - 2;
    let mut guard = rate.guard(Side::RequestBody, conn_id);
    loop {
        let n = guard
            .time(|| body.read(&mut buf[CHUNK_HEAD_MAX..data_end]))
            .map_err(client_body_error)?;
        if n == 0 {
            break;
        }
        let frame = body::frame_chunk_in_place(&mut buf, CHUNK_HEAD_MAX, n);
        server.write_all(frame)?;
        *total += n as u64;
    }
    body::write_last_chunk(server)?;
    Ok(*total)
}

/// クライアントの本文を読む側で起きた誤り (T27.8)。オリジンとの読み書きの失敗 (502) と分けて、
/// chunk の大きさが読めない (`0x5`・桁あふれ) などの**クライアントの誤り**を 400 で返すための印。
#[derive(Debug)]
struct ClientBodyError(io::Error);

impl std::fmt::Display for ClientBodyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "client request body: {}", self.0)
    }
}

impl std::error::Error for ClientBodyError {}

pub(super) fn client_body_error(e: io::Error) -> io::Error {
    io::Error::new(e.kind(), ClientBodyError(e))
}

/// `e` がクライアントの本文を読む側の誤りか ([`client_body_error`] で包んだもの)。
pub(super) fn is_client_body_error(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|i| i.is::<ClientBodyError>())
}

/// 再利用した接続が死んでいた (要求が届いていない) と判断してよいエラーか。
/// タイムアウトは「届いたが処理が遅い」場合があるので含めない (含めると二重送信になる)。
pub(super) fn is_stale_conn_error(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::UnexpectedEof
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::BrokenPipe
            // 状態行が壊れている = 前のやり取りの読み残しを読んだ
            | io::ErrorKind::InvalidData
    )
}

pub(super) fn is_eof_like(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::UnexpectedEof
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::WouldBlock
            | io::ErrorKind::TimedOut
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::origin::Scheme;

    fn origin() -> Origin {
        Origin {
            scheme: Scheme::Http,
            host_port: "h.example:8080".to_string(),
            path: "/p?q=1".to_string(),
            mapped: false,
        }
    }

    /// 要求の先頭: 要求行は `HTTP/1.1`、`Host` はオリジンのもの、転送するヘッダーの後ろに条件付きの行。
    /// `Vec<String>` を経由する版 ([`request_head`]) と同じ骨格。
    #[test]
    fn request_head_is_built_from_the_origin_and_the_forwarded_lines() {
        let raw = vec![
            "Host: proxy.example\r\n".to_string(),
            "A: b\r\n".to_string(),
        ];
        let cond = vec!["If-None-Match: \"e\"".to_string()];
        let head = build_request_head("GET", &origin(), &raw, Some("203.0.113.7"), &cond, None);
        let text = String::from_utf8(head).unwrap();
        assert!(
            text.starts_with("GET /p?q=1 HTTP/1.1\r\nHost: h.example:8080\r\nA: b\r\n"),
            "{}",
            text
        );
        assert!(
            text.contains("X-Forwarded-For: 203.0.113.7\r\n"),
            "{}",
            text
        );
        assert!(text.ends_with("If-None-Match: \"e\"\r\n\r\n"), "{}", text);
        assert!(
            !text.contains("proxy.example"),
            "Host は差し替える: {}",
            text
        );
        let plain = request_head("GET", &origin(), &["A: b\r\n"], &cond);
        // T45.29: 事前容量確保で長さと容量が一致する
        assert_eq!(plain.capacity(), plain.len());
        assert_eq!(
            String::from_utf8(plain).unwrap(),
            "GET /p?q=1 HTTP/1.1\r\nHost: h.example:8080\r\nA: b\r\nIf-None-Match: \"e\"\r\n\r\n"
        );
    }

    /// T45.19: `forward_chunked_body` は 1 チャンクを 1 回の `write` で書き出す。
    #[test]
    fn forward_chunked_body_writes_one_call_per_chunk() {
        struct CountingSink {
            buf: Vec<u8>,
            writes: usize,
        }
        impl Write for CountingSink {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.writes += 1;
                self.buf.extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let raw = b"4\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\n";
        let mut reader = BufReader::new(&raw[..]);
        let mut sink = CountingSink {
            buf: Vec::new(),
            writes: 0,
        };
        let mut total = 0u64;
        let rate = proxy_base::minrate::MinRate::default();
        let n = forward_chunked_body(&mut reader, &mut sink, &mut total, &rate, 1).unwrap();
        assert_eq!(n, 9);
        assert_eq!(total, 9);
        assert_eq!(sink.buf, b"4\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\n");
        // 2 チャンク (各 1 回) + 終端チャンク 1 回 = 計 3 回 (従来は 2*3 + 1 = 7 回)
        assert_eq!(sink.writes, 3);
    }

    /// クライアントの本文の誤りの印は種類を保ち、ほかの誤りと見分けられる。
    #[test]
    fn client_body_errors_keep_their_kind() {
        let e = client_body_error(io::Error::new(io::ErrorKind::InvalidData, "bad chunk size"));
        assert!(is_client_body_error(&e));
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert_eq!(e.to_string(), "client request body: bad chunk size");
        assert!(!is_client_body_error(&io::Error::other("plain")));
        // 死んだ接続の見分け: タイムアウトは含めない (二重送信になる)
        assert!(is_stale_conn_error(&io::Error::from(
            io::ErrorKind::UnexpectedEof
        )));
        assert!(is_stale_conn_error(&io::Error::from(
            io::ErrorKind::InvalidData
        )));
        assert!(!is_stale_conn_error(&io::Error::from(
            io::ErrorKind::TimedOut
        )));
        assert!(is_eof_like(&io::Error::from(io::ErrorKind::TimedOut)));
        assert!(!is_eof_like(&io::Error::from(io::ErrorKind::InvalidData)));
    }
}
