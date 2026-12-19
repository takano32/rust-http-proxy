//! HTTP 転送時の拒否応答生成ヘルパ (T49.35)。

use super::*;

/// 受け入れの判定で断った要求に、理由を数えて (WARN は理由ごとに 1 分に 1 行。T28.9) 400 / 417 を書く。
///
/// 理由別に 1 件数えて個票にも残す (T14.28)。**個票に要求行そのものは入れない**。
pub(super) fn refuse(
    client: &mut ClientWriter<'_>,
    metrics: &Metrics,
    client_ip: Option<&str>,
    conn_id: usize,
    request_line: &str,
    rej: &Rejection<'_>,
) -> Done {
    let (status, reason) = rej.status();
    let more = match rej.reason(request_line) {
        Some(why) => metrics.record_bad_request(why, client_ip.unwrap_or("-"), status),
        None => {
            // `rejected_requests` の理由には無いが、これも本数は相手が決めるので 1 分に 1 行 (T28.9)
            static EXPECT_WARN: crate::log::Throttle = crate::log::Throttle::new();
            EXPECT_WARN.pass(crate::log::WARN_EVERY_SECS)
        }
    };
    if let Some(more) = more {
        match rej {
            Rejection::ObsFold => log_warn!(
                Some(conn_id),
                "400 Bad Request: obsolete line folding in request headers{}",
                more
            ),
            Rejection::BadHeader => log_warn!(
                Some(conn_id),
                "400 Bad Request: malformed request header (name not a token, no colon, or CR/LF/NUL in the value){}",
                more
            ),
            Rejection::RequestLine => log_warn!(
                Some(conn_id),
                "malformed request line: {}{}",
                crate::log::Clip(request_line.trim()),
                more
            ),
            Rejection::ContentLength => log_warn!(
                Some(conn_id),
                "400 Bad Request: invalid or conflicting Content-Length{}",
                more
            ),
            Rejection::TransferEncoding {
                te_invalid,
                version,
            } => log_warn!(
                Some(conn_id),
                "400 Bad Request: Transfer-Encoding {} ({}){}",
                if *te_invalid {
                    "does not end in a single chunked"
                } else {
                    "in an HTTP/1.0 request"
                },
                version,
                more
            ),
            Rejection::DupHost => log_warn!(
                Some(conn_id),
                "400 Bad Request: duplicate Host header{}",
                more
            ),
            Rejection::ExpectUnknown => log_warn!(
                Some(conn_id),
                "417 Expectation Failed: unsupported Expect in the request{}",
                more
            ),
            Rejection::ChunkedAndLength => log_warn!(
                Some(conn_id),
                "400 Bad Request: both Content-Length and Transfer-Encoding: chunked{}",
                more
            ),
            // server の要求行の判定 (T34.142) と同じ文面 (T36.15)
            Rejection::Method(method) => log_warn!(
                Some(conn_id),
                "400 Bad Request: method is not a token: {}{}",
                crate::log::Clip(method),
                more
            ),
        }
    }
    let _ = write_error(client, status, reason);
    Done::Close
}
