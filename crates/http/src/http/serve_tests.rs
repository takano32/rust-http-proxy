//! `serve` モジュールの追加ヘッダー行単体試験 (T49.19)。

use super::*;

/// スタックで組み立てた行が、以前の `format!` 版と 1 バイトも違わないこと。
#[test]
fn stack_built_lines_match_the_previous_implementation() {
    for label in ["HIT", "REVALIDATED", "REFRESHING", "COALESCED", "STALE"] {
        for source in [CacheSource::Memory, CacheSource::Disk] {
            for age in [0u64, 1, 42, 4_294_967_296, u64::MAX] {
                let mut xc_buf = [0u8; 96];
                let mut age_buf = [0u8; 32];
                let old = x_cache_lines(&mut xc_buf, &mut age_buf, label, source, age);
                let mut b1 = [0u8; 96];
                let mut b2 = [0u8; 32];
                assert_eq!(x_cache_line(&mut b1, label, source), old[0]);
                assert_eq!(age_line(&mut b2, age), old[1]);
            }
        }
    }
}

#[test]
fn content_range_and_status_match_the_previous_implementation() {
    for (start, end, total) in [(0u64, 0u64, 1u64), (2, 5, 10), (0, u64::MAX - 1, u64::MAX)] {
        let mut b = [0u8; 64];
        assert_eq!(
            content_range_line(&mut b, Some((start, end)), total),
            format!("Content-Range: bytes {}-{}/{}", start, end, total)
        );
        let mut b = [0u8; 64];
        assert_eq!(
            content_range_line(&mut b, None, total),
            format!("Content-Range: bytes */{}", total)
        );
    }
    // ステータスは sanitize_response_head 経由と同じ値になること
    for head in [
        &b"HTTP/1.1 200 OK\r\n\r\n"[..],
        b"HTTP/1.0 404 Not Found\r\n\r\n",
        b"HTTP/1.1 204\r\n\r\n",
        b"garbage",
        b"HTTP/1.1",
        b"",
    ] {
        let old = headers::sanitize_response_head(head)
            .status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(200);
        assert_eq!(status_of(head), old, "head={:?}", head);
    }
}

/// 206 は範囲と `Content-Range`、416 は本文なしで `Content-Type` を落とし、範囲を見ないときは
/// 保存済みのステータスのまま全体 (T34.24)。
#[test]
fn range_plan_of_each_range_spec() {
    let head = b"HTTP/1.1 203 Non-Authoritative Information\r\nContent-Length: 10\r\n\r\n";
    let p = range_plan(RangeSpec::Bytes { start: 2, end: 5 }, 10, head);
    assert_eq!(
        p,
        RangePlan {
            status: 206,
            status_line: Some("HTTP/1.1 206 Partial Content"),
            drop_names: &[],
            content_range: Some(Some((2, 5))),
            start: 2,
            len: 4,
        }
    );
    let p = range_plan(RangeSpec::Unsatisfiable, 10, head);
    assert_eq!((p.status, p.len, p.content_range), (416, 0, Some(None)));
    assert_eq!(p.drop_names, &["content-type"]);
    let p = range_plan(RangeSpec::Ignore, 10, head);
    assert_eq!(
        (p.status, p.status_line, p.content_range, p.start, p.len),
        (203, None, None, 0, 10)
    );
    assert!(p.drop_names.is_empty());
}
