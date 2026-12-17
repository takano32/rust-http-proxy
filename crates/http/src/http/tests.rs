//! `http` の単体テスト。

use super::fetch::not_modified_conflicts;
use super::serve::*;
use super::*;
use crate::body::RangeSpec;
use crate::cache::{Body, Meta};
use crate::cache::{CacheSource, CachedResponse};
use crate::freshness;
use crate::origin::Scheme;
use crate::request::*;
use std::io::{self, BufReader, Read};
use std::sync::Arc;

#[test]
fn test_parse_origin_forms() {
    let o = parse_origin("http://example.com/test?a=1", None).unwrap();
    assert_eq!(
        (o.scheme, o.host_port.as_str(), o.path.as_str(), o.mapped),
        (Scheme::Http, "example.com", "/test?a=1", false)
    );
    assert_eq!(o.server_addr(), "example.com:80");
    assert_eq!(o.url(), "http://example.com:80/test?a=1");

    let o = parse_origin("https://example.com", None).unwrap();
    assert_eq!((o.scheme, o.path.as_str()), (Scheme::Https, "/"));
    assert_eq!(o.server_addr(), "example.com:443");
    assert_eq!(o.pool_key(), "https://example.com:443");

    let o = parse_origin("/https/[2001:db8::1]:8443/v6", None).unwrap();
    assert_eq!(
        (o.scheme, o.host_port.as_str(), o.path.as_str(), o.mapped),
        (Scheme::Https, "[2001:db8::1]:8443", "/v6", true)
    );
    assert_eq!(o.host(), "2001:db8::1");
    assert_eq!(o.server_addr(), "[2001:db8::1]:8443");

    let o = parse_origin("/http/example.com", None).unwrap();
    assert_eq!(
        (o.scheme, o.path.as_str(), o.mapped),
        (Scheme::Http, "/", true)
    );

    let o = parse_origin("/index.html", Some("example.com")).unwrap();
    assert_eq!(
        (o.scheme, o.host_port.as_str(), o.path.as_str()),
        (Scheme::Http, "example.com", "/index.html")
    );
    assert!(parse_origin("/index.html", None).is_err());
    assert!(parse_origin("/https/", None).is_err());
    assert!(parse_origin("/https//path", None).is_err());
}

#[test]
fn test_map_locations() {
    let mut lines = vec![
        "Location: https://example.com/next".to_string(),
        "Content-Location: http://example.com:8080/x".to_string(),
        "X-Other: https://keep.me/".to_string(),
        "Location: /relative".to_string(),
    ];
    map_locations(&mut lines);
    assert_eq!(lines[0], "Location: /https/example.com/next");
    assert_eq!(lines[1], "Content-Location: /http/example.com:8080/x");
    assert_eq!(lines[2], "X-Other: https://keep.me/");
    assert_eq!(lines[3], "Location: /relative");
}

#[test]
fn test_read_response_head() {
    let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nCache-Control: max-age=60\r\n\r\nhello";
    let mut reader = BufReader::new(&raw[..]);
    let (head, status, headers) = read_response_head(&mut reader).unwrap();
    assert_eq!(status, 200);
    assert!(head.ends_with(b"\r\n\r\n"));
    assert_eq!(headers.len(), 2);
    assert_eq!(
        headers[1],
        ("cache-control".to_string(), "max-age=60".to_string())
    );

    let mut rest = Vec::new();
    reader.read_to_end(&mut rest).unwrap();
    assert_eq!(rest, b"hello");
}

fn cached(wire: &[u8]) -> CachedResponse {
    let offset = wire.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    CachedResponse {
        head: wire[..offset].to_vec().into(),
        size: wire.len() as u64,
        body: Body::Memory {
            data: Arc::new(wire.to_vec()),
            offset,
        },
        meta: Meta {
            stored_at: 0,
            expires_at: u64::MAX,
            validators: false,
        },
    }
}

fn serve(range: RangeSpec, head_only: bool) -> Serve<'static> {
    Serve {
        label: "HIT",
        source: CacheSource::Disk,
        age: 42,
        keep_alive: true,
        head_only,
        range,
        map_locations: false,
    }
}

#[test]
fn test_write_cached_response_injects_framing_and_headers() {
    let entry =
        cached(b"HTTP/1.0 200 OK\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\nhi");
    let mut out = Vec::new();
    let (status, n) =
        write_cached_response(&mut out, entry, &serve(RangeSpec::Ignore, false)).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert_eq!(status, 200);
    // T28.10 から、キャッシュから返す応答にも自分の `Via` が 1 行付く
    let want = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nX-Cache: HIT from rust-http-proxy (disk)\r\nAge: 42\r\nContent-Length: 2\r\nVia: {}\r\nConnection: keep-alive\r\n\r\nhi",
        crate::via::token()
    );
    assert!(text.starts_with(&want), "{}", text);
    assert!(!text.contains("Connection: close"));
    assert_eq!(n, text.len() as u64);
}

#[test]
fn test_write_cached_response_range_and_head() {
    let wire = b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\n\r\n0123456789";
    let mut out = Vec::new();
    let (status, _) = write_cached_response(
        &mut out,
        cached(wire),
        &serve(RangeSpec::Bytes { start: 2, end: 5 }, false),
    )
    .unwrap();
    let text = String::from_utf8(out).unwrap();
    assert_eq!(status, 206);
    assert!(
        text.starts_with("HTTP/1.1 206 Partial Content\r\n"),
        "{}",
        text
    );
    assert!(text.contains("Content-Range: bytes 2-5/10\r\n"));
    assert!(text.contains("Content-Length: 4\r\n"));
    assert!(text.ends_with("\r\n\r\n2345"));

    let mut out = Vec::new();
    let (status, _) = write_cached_response(
        &mut out,
        cached(wire),
        &serve(RangeSpec::Unsatisfiable, false),
    )
    .unwrap();
    let text = String::from_utf8(out).unwrap();
    assert_eq!(status, 416);
    assert!(text.contains("Content-Range: bytes */10\r\n") && text.ends_with("\r\n\r\n"));

    let mut out = Vec::new();
    let (status, _) =
        write_cached_response(&mut out, cached(wire), &serve(RangeSpec::Ignore, true)).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert_eq!(status, 200);
    assert!(
        text.contains("Content-Length: 10\r\n") && text.ends_with("\r\n\r\n"),
        "{}",
        text
    );
}

/// 416 (Range Not Satisfiable) は本文を返さないので、保存してある `Content-Type` を
/// 落とすこと。**マッピング形式でない普通の経路**でも落ちること (T10.7 / T10.2 の取りこぼし)。
///
/// `head.lines.retain(...)` は `Location` を書き換えるとき (マッピング形式) にしか作らない
/// `ResponseHead` の側しか直していなかった。素の HIT は生の先頭をそのまま
/// `write_response_head` へ渡すので、`Content-Type` がそのまま残っていた。
#[test]
fn test_416_drops_the_stored_content_type_on_both_paths() {
    let wire = b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nETag: \"v1\"\r\n\r\n0123456789";
    for map_locations in [false, true] {
        let mut out = Vec::new();
        let served = Serve {
            map_locations,
            ..serve(RangeSpec::Unsatisfiable, false)
        };
        let (status, _) = write_cached_response(&mut out, cached(wire), &served).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert_eq!(status, 416);
        assert!(
            !text.to_ascii_lowercase().contains("content-type"),
            "416 に Content-Type が残っている (map_locations={}): {}",
            map_locations,
            text
        );
        // ほかのヘッダーは残る (落とすのは Content-Type だけ)
        assert!(text.contains("ETag: \"v1\"\r\n"), "{}", text);
        assert!(text.contains("Content-Range: bytes */10\r\n"), "{}", text);
        assert!(text.ends_with("\r\n\r\n"), "{}", text);
    }
}

/// 416 でないときは `Content-Type` を落とさない (上のテストの対照)。
#[test]
fn test_206_keeps_the_content_type() {
    let wire = b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\n\r\n0123456789";
    for map_locations in [false, true] {
        let mut out = Vec::new();
        let served = Serve {
            map_locations,
            ..serve(RangeSpec::Bytes { start: 2, end: 5 }, false)
        };
        let (status, _) = write_cached_response(&mut out, cached(wire), &served).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert_eq!(status, 206);
        assert!(text.contains("Content-Type: text/plain\r\n"), "{}", text);
    }
}

#[test]
fn test_if_range_matching() {
    let head = freshness::parse_cached_head(
        b"HTTP/1.1 200 OK\r\nETag: \"v1\"\r\nLast-Modified: Sun, 06 Nov 1994 08:49:37 GMT\r\n\r\n",
    );
    assert!(if_range_matches(None, &head));
    assert!(if_range_matches(Some("\"v1\""), &head));
    assert!(!if_range_matches(Some("\"v2\""), &head));
    assert!(!if_range_matches(Some("W/\"v1\""), &head));
    assert!(if_range_matches(
        Some("Sun, 06 Nov 1994 08:49:37 GMT"),
        &head
    ));
    assert!(!if_range_matches(
        Some("Mon, 07 Nov 1994 08:49:37 GMT"),
        &head
    ));
}

#[test]
fn test_write_not_modified_keeps_validators_only() {
    let head = freshness::parse_cached_head(
        b"HTTP/1.1 200 OK\r\nETag: \"x\"\r\nContent-Length: 2\r\nContent-Type: text/plain\r\n\r\n",
    );
    let mut out = Vec::new();
    write_not_modified(&mut out, &head, "HIT", CacheSource::Memory, 3, false).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(text.starts_with(
        "HTTP/1.1 304 Not Modified\r\nX-Cache: HIT from rust-http-proxy (memory)\r\nAge: 3\r\n"
    ));
    assert!(text.contains("ETag: \"x\"\r\n"));
    assert!(!text.contains("Content-Length"));
    assert!(text.ends_with("Connection: close\r\n\r\n"));
}

#[test]
fn test_read_response_head_rejects_a_malformed_status_line() {
    // 再利用した接続に前のやり取りの読み残しがあると、それを応答として中継してしまうので、
    // 状態行の形を確かめて InvalidData で弾く (呼び出し側が 1 回だけ再試行する)
    for bad in [
        &b"garbage\r\n\r\n"[..],
        &b"HTTP/1.1 twohundred OK\r\n\r\n"[..],
        &b"HTTP/1.1 20 OK\r\n\r\n"[..],
        &b"HTTP/2 200\r\n\r\n"[..],
        &b"\x00\x01\x02\r\n\r\n"[..],
        &b"hello"[..], // 前の応答の本文がそのまま残っていた場合
    ] {
        let mut reader = BufReader::new(bad);
        let err = read_response_head(&mut reader).unwrap_err();
        assert_eq!(
            err.kind(),
            io::ErrorKind::InvalidData,
            "should reject {:?}",
            String::from_utf8_lossy(bad)
        );
    }
}

#[test]
fn test_read_response_head_skips_interim_responses() {
    // Expect: 100-continue はオリジンまで素通しているので、100 Continue を最終応答として
    // 中継しないこと。101 Switching Protocols は中間応答ではないので返すこと
    let raw = b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 201 Created\r\nContent-Length: 0\r\n\r\n";
    let mut reader = BufReader::new(&raw[..]);
    let (_head, status, _headers) = read_response_head(&mut reader).unwrap();
    assert_eq!(status, 201, "100 Continue は読み飛ばす");

    let raw = b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\r\n";
    let mut reader = BufReader::new(&raw[..]);
    let (_head, status, _headers) = read_response_head(&mut reader).unwrap();
    assert_eq!(status, 101, "101 は読み飛ばさない");
}

#[test]
fn test_locate_builds_one_string_for_url_pool_key_and_addr() {
    let cases = [
        (
            "http://example.com/a?b=1",
            None,
            "http://example.com:80/a?b=1",
            "http://example.com:80",
            "example.com:80",
        ),
        (
            "http://example.com:8080/",
            None,
            "http://example.com:8080/",
            "http://example.com:8080",
            "example.com:8080",
        ),
        (
            "https://example.com/x",
            None,
            "https://example.com:443/x",
            "https://example.com:443",
            "example.com:443",
        ),
        (
            "http://[2001:db8::1]:8080/p",
            None,
            "http://[2001:db8::1]:8080/p",
            "http://[2001:db8::1]:8080",
            "[2001:db8::1]:8080",
        ),
        (
            "http://[2001:db8::1]/p",
            None,
            "http://[2001:db8::1]:80/p",
            "http://[2001:db8::1]:80",
            "[2001:db8::1]:80",
        ),
        (
            "/path",
            Some("example.com"),
            "http://example.com:80/path",
            "http://example.com:80",
            "example.com:80",
        ),
    ];
    for (target, host, want_url, want_key, want_addr) in cases {
        let o = parse_origin(target, host).unwrap();
        let l = o.locate();
        // 従来の 3 つの関数と完全に一致すること
        assert_eq!(l.url(), o.url(), "url for {}", target);
        assert_eq!(l.pool_key(), o.pool_key(), "pool_key for {}", target);
        assert_eq!(
            l.server_addr(),
            o.server_addr(),
            "server_addr for {}",
            target
        );
        assert_eq!(l.url(), want_url);
        assert_eq!(l.pool_key(), want_key);
        assert_eq!(l.server_addr(), want_addr);
    }
}

#[test]
fn test_locate_matches_the_generic_normalisation_on_many_inputs() {
    // locate() は net::with_default_port / join_host_port と同じ正規化を自前で持っている。
    // 将来どちらか片方だけ直したときに気付けるよう、広い入力で突き合わせておく
    // (Location 先のキャッシュ無効化は、この 2 つが一致している前提で比較している)。
    let hosts = [
        "example.com",
        "example.com:8080",
        "127.0.0.1",
        "127.0.0.1:1",
        "[2001:db8::1]",
        "[2001:db8::1]:8080",
        "2001:db8::1",
        "::1",
        "[::1]:443",
        "[]",
        "[2001:db8::1",
        "host:notaport",
        "host:99999",
        "host:0",
        "UPPER.Example.COM:80",
        "a.b.c.d.e.f:65535",
        "x",
        "",
    ];
    let paths = ["/", "", "/a/b?c=d#e", "/%20%2f", "/?", "//double"];
    let schemes = [Scheme::Http, Scheme::Https];
    let mut checked = 0usize;
    for h in hosts {
        for p in paths {
            for scheme in schemes {
                let o = Origin {
                    scheme,
                    host_port: h.to_string(),
                    path: p.to_string(),
                    mapped: false,
                };
                let l = o.locate();
                // 汎用の正規化 (net) と、locate() の自前の組み立てが一致すること
                let generic_addr = crate::net::with_default_port(h, scheme.default_port());
                assert_eq!(l.server_addr(), generic_addr, "server_addr for {:?}", h);
                assert_eq!(
                    l.url(),
                    format!("{}://{}{}", scheme, generic_addr, p),
                    "url for {:?} {:?}",
                    h,
                    p
                );
                assert_eq!(
                    l.pool_key(),
                    format!("{}://{}", scheme, generic_addr),
                    "pool_key for {:?}",
                    h
                );
                // 委譲した旧 API とも一致すること
                assert_eq!(o.server_addr(), l.server_addr());
                assert_eq!(o.url(), l.url());
                assert_eq!(o.pool_key(), l.pool_key());
                checked += 1;
            }
        }
    }
    assert_eq!(checked, hosts.len() * paths.len() * schemes.len());
}

/// 再検証の 304 が別の表現を指しているか (T32.9)。validator の無い 304・比べる相手の無いときは偽
#[test]
fn not_modified_conflicts_only_when_a_validator_differs() {
    let cached = freshness::parse_cached_head(
        b"HTTP/1.1 200 OK\r\nETag: \"e\"\r\nLast-Modified: Mon, 01 Jan 2024 00:00:00 GMT\r\n\r\n",
    );
    let pairs = |v: &[(&str, &str)]| -> Vec<(String, String)> {
        v.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    };
    assert!(!not_modified_conflicts(
        &cached,
        &pairs(&[("etag", "\"e\"")])
    ));
    assert!(!not_modified_conflicts(
        &cached,
        &pairs(&[("etag", "W/\"e\"")])
    ));
    assert!(not_modified_conflicts(
        &cached,
        &pairs(&[("etag", "\"other\"")])
    ));
    assert!(!not_modified_conflicts(&cached, &pairs(&[])));
    assert!(!not_modified_conflicts(
        &cached,
        &pairs(&[("last-modified", "Mon, 01 Jan 2024 00:00:00 GMT")])
    ));
    assert!(not_modified_conflicts(
        &cached,
        &pairs(&[("last-modified", "Tue, 02 Jan 2024 00:00:00 GMT")])
    ));
    // 保存済みに ETag が無ければ Last-Modified で比べる。どちらも無ければ延ばす
    let lm_only = freshness::parse_cached_head(
        b"HTTP/1.1 200 OK\r\nLast-Modified: Mon, 01 Jan 2024 00:00:00 GMT\r\n\r\n",
    );
    assert!(!not_modified_conflicts(
        &lm_only,
        &pairs(&[("etag", "\"x\"")])
    ));
    let none = freshness::parse_cached_head(b"HTTP/1.1 200 OK\r\n\r\n");
    assert!(!not_modified_conflicts(&none, &pairs(&[("etag", "\"x\"")])));
}

/// T45.25: `Max-Forwards: 0` の `OPTIONS`/`TRACE` 応答時に接続統計 (`ConnTally`) と
/// 転送バイト統計が計上され、200 応答が返ること。
#[test]
fn max_forwards_zero_records_metrics_and_tally() {
    use std::cell::Cell;
    use std::net::{TcpListener, TcpStream};
    use std::time::Duration;

    let min_transfer = proxy_base::minrate::MinRate::default();
    let workers = Arc::new(crate::workers::Workers::new(2));

    for (req_line, expect_body) in [
        ("OPTIONS http://example.com/ HTTP/1.1\r\n", false),
        ("TRACE http://example.com/ HTTP/1.1\r\n", true),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let mut peer = TcpStream::connect(addr).unwrap();
        let (server_side, _) = listener.accept().unwrap();

        let metrics = Arc::new(crate::metrics::Metrics::default());
        let cache = Arc::new(crate::cache::Cache::new(
            crate::cache::CacheConfig::default(),
        ));
        let upstream = Arc::new(crate::Upstream {
            pool: crate::pool::Pool::new(4, Duration::from_secs(30)),
            tls: None,
        });
        let tally = Cell::new(crate::recent::ConnTally::default());
        let shared = Shared {
            timeout: Duration::from_secs(5),
            connect_timeout: Duration::from_secs(5),
            min_transfer: &min_transfer,
            keepalive: Duration::from_secs(30),
            conn_id: 42,
            metrics: Arc::clone(&metrics),
            cache,
            upstream,
            workers: &workers,
            resolved: None,
            last: false,
            stages: crate::metrics::StageMs::default(),
            read_started: None,
            tally: Some(&tally),
            traced: false,
        };
        let raw_headers = vec![
            "Host: example.com\r\n".to_string(),
            "Max-Forwards: 0\r\n".to_string(),
        ];
        let mut cbuf = crate::clientio::ClientBuf::new();
        let mut reader = cbuf.reader(&server_side);
        let keep = handle_http_with_headers(
            &server_side,
            Some("127.0.0.1"),
            req_line,
            &raw_headers,
            &mut reader,
            &shared,
        )
        .unwrap();
        assert!(!keep);
        drop(server_side);

        let mut resp = String::new();
        peer.read_to_string(&mut resp).unwrap();
        assert!(resp.starts_with("HTTP/1.1 200 OK\r\n"), "{}", resp);
        if expect_body {
            assert!(resp.contains("Content-Type: message/http\r\n"), "{}", resp);
        } else {
            assert!(resp.contains("Content-Length: 0\r\n"), "{}", resp);
        }

        let t = tally.get();
        assert_eq!(t.status, 200);
        assert_eq!(t.down, resp.len() as u64);
    }
}
