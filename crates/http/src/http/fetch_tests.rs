//! `fetch` モジュールの単体試験 (T49.17)。

use super::*;
use crate::http::upstream::client_body_error;

fn got(status: u16) -> io::Result<((Vec<u8>, u16), u64)> {
    Ok((
        (format!("HTTP/1.1 {status} X\r\n\r\n").into_bytes(), status),
        7,
    ))
}

fn never(_: &[u8]) -> bool {
    panic!("304 でないのに保存済みと比べた")
}

/// 408 / 421 はやり直してよい試みのときだけやり直し、そうでなければそのまま渡す (T34.17)。
#[test]
fn judge_retries_408_and_421_only_when_the_attempt_may_be_repeated() {
    for status in [408, 421] {
        assert!(matches!(
            judge(got(status), true, never),
            Attempt::RetryStatus(s) if s == status
        ));
        assert!(matches!(
            judge(got(status), false, never),
            Attempt::Use { status: s, n: 7, .. } if s == status
        ));
    }
    assert!(matches!(
        judge(got(200), true, never),
        Attempt::Use { status: 200, .. }
    ));
}

/// 304 だけを保存済みと比べ、別の表現を指していれば取り直す。
#[test]
fn judge_refetches_only_a_304_that_names_another_representation() {
    assert!(matches!(judge(got(304), true, |_| true), Attempt::Refetch));
    assert!(matches!(judge(got(304), false, |_| true), Attempt::Refetch));
    assert!(matches!(
        judge(got(304), true, |_| false),
        Attempt::Use { status: 304, .. }
    ));
    let mut seen = Vec::new();
    judge(got(304), true, |h| {
        seen.extend_from_slice(h);
        false
    });
    assert_eq!(seen, b"HTTP/1.1 304 X\r\n\r\n");
}

/// 死んだ接続の印はやり直してよいときだけやり直し、クライアントの本文の誤りは 400 に回す。
#[test]
fn judge_sorts_the_errors() {
    let reset = || Err(io::Error::from(io::ErrorKind::ConnectionReset));
    assert!(matches!(
        judge(reset(), true, never),
        Attempt::RetryStale(_)
    ));
    assert!(matches!(judge(reset(), false, never), Attempt::Fail(_)));
    let timeout = || Err(io::Error::from(io::ErrorKind::WouldBlock));
    assert!(matches!(judge(timeout(), true, never), Attempt::Fail(_)));
    // 本文の誤りでも、やり直してよい試みなら死んだ接続の印 (種類) の方を先に見る (今までの順)。
    // 本文のある要求はやり直さないので、実際には重ならない
    let body = |kind| Err(client_body_error(io::Error::from(kind)));
    assert!(matches!(
        judge(body(io::ErrorKind::InvalidData), false, never),
        Attempt::ClientBody(_)
    ));
    assert!(matches!(
        judge(body(io::ErrorKind::InvalidData), true, never),
        Attempt::RetryStale(_)
    ));
    assert!(matches!(
        judge(body(io::ErrorKind::Other), true, never),
        Attempt::ClientBody(_)
    ));
}

#[test]
fn connect_error_status_matches_s2_contract() {
    assert_eq!(
        connect_error_status(&io::Error::from(io::ErrorKind::TimedOut)),
        (502, "Bad Gateway")
    );
    assert_eq!(
        connect_error_status(&io::Error::from(io::ErrorKind::ConnectionRefused)),
        (502, "Bad Gateway")
    );
}
