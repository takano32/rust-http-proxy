//! URL からの取得。プロキシ自身のオリジン接続 (HTTPS 含む) を使い、リダイレクトを追う。

use std::io::{self, BufReader, Read, Write};
use std::time::Duration;

use crate::body::{BodyReader, Framing};
use crate::origin::Scheme;
use crate::request::parse_origin;
use crate::response::read_response_head;
use crate::{Upstream, acl, origin};

/// 取得した一覧の上限 (これを超えたらエラーにする。T45.42)。
const MAX_DOWNLOAD: usize = 64 * 1024 * 1024;

pub fn fetch(url: &str, upstream: &Upstream, timeout: Duration) -> io::Result<Vec<u8>> {
    fetch_with_limit(url, upstream, timeout, MAX_DOWNLOAD)
}

/// リダイレクト先の Location を検証して次の絶対 URL へ解決する (T45.42)。
///
/// - `http://` / `https://` の絶対 URL のみ許可し、ローカル/私設 IP 宛てへのリダイレクトは拒否する。
/// - 相対パスは `/` 始まり (`//` で始まるプロトコル相対は除外) のみ許可する。
fn resolve_redirect(scheme: Scheme, server_addr: &str, loc: &str) -> io::Result<String> {
    let loc = loc.trim();
    if loc.contains("://") {
        let is_http = loc.len() >= 7 && loc[..7].eq_ignore_ascii_case("http://");
        let is_https = loc.len() >= 8 && loc[..8].eq_ignore_ascii_case("https://");
        if !is_http && !is_https {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("unsupported redirect scheme: {}", loc),
            ));
        }
        let target = parse_origin(loc, None)?;
        let target_addr = target.server_addr();
        let (is_local, _) = acl::resolve_target(&target_addr, false);
        if is_local {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("refused redirect to local/private address: {}", target_addr),
            ));
        }
        return Ok(loc.to_string());
    }
    if loc.starts_with('/') && !loc.starts_with("//") {
        return Ok(format!("{}://{}{}", scheme, server_addr, loc));
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("invalid redirect location: {}", loc),
    ))
}

fn fetch_with_limit(
    url: &str,
    upstream: &Upstream,
    timeout: Duration,
    max_download: usize,
) -> io::Result<Vec<u8>> {
    let mut url = url.to_string();
    for _ in 0..6 {
        let o = parse_origin(&url, None)?;
        let server_addr = o.server_addr();
        let stream = origin::connect(
            o.scheme,
            &server_addr,
            &o.host(),
            timeout,
            upstream.tls.as_ref(),
            // ここは ACL の判定を経ない経路 (一覧の取得) なので、その場で解決する
            None,
        )?;
        let mut reader = BufReader::new(stream);
        let req = format!(
            "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: rust-http-proxy\r\nAccept: text/plain, */*\r\nConnection: close\r\n\r\n",
            o.path, o.host_port
        );
        reader.get_mut().write_all(req.as_bytes())?;
        reader.get_mut().flush()?;
        let (_, status, headers) = read_response_head(&mut reader)?;
        if (300..400).contains(&status)
            && let Some((_, loc)) = headers.iter().find(|(k, _)| k == "location")
        {
            url = resolve_redirect(o.scheme, &server_addr, loc)?;
            continue;
        }
        if status != 200 {
            return Err(io::Error::other(format!("HTTP {} from {}", status, url)));
        }
        let framing = Framing::of_response(status, false, &headers);
        let mut body = Vec::new();
        BodyReader::new(&mut reader, framing)
            .take((max_download as u64).saturating_add(1))
            .read_to_end(&mut body)?;
        if body.len() > max_download {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("blocklist response exceeds {} byte limit", max_download),
            ));
        }
        return Ok(body);
    }
    Err(io::Error::other("too many redirects"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pool::Pool;
    use std::net::TcpListener;
    use std::thread;

    fn dummy_upstream() -> Upstream {
        Upstream {
            pool: Pool::new(0, Duration::ZERO),
            tls: None,
        }
    }

    fn serve_once(response: &'static [u8]) -> (String, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                let mut buf = [0u8; 512];
                let _ = s.read(&mut buf);
                let _ = s.write_all(response);
                let _ = s.flush();
            }
        });
        (format!("http://{}/list.txt", addr), handle)
    }

    /// T45.42: 不正スキーム・非 `/` 相対パス・ローカル/私設 IP 宛てリダイレクトを拒否する。
    #[test]
    fn resolve_redirect_rejects_bad_schemes_relative_paths_and_local_targets() {
        for bad in [
            "ftp://example.com/list.txt",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "relative/path.txt",
            "//evil.example/list.txt",
            "http://127.0.0.1/secret",
            "http://169.254.169.254/latest/meta-data/",
            "http://10.0.0.1/internal",
            "http://192.168.1.1/admin",
            "http://[::1]/local",
        ] {
            assert!(
                resolve_redirect(Scheme::Https, "example.com:443", bad).is_err(),
                "must reject {:?}",
                bad
            );
        }
        assert_eq!(
            resolve_redirect(Scheme::Https, "example.com:443", "/new/list.txt").unwrap(),
            "https://example.com:443/new/list.txt"
        );
    }

    /// T45.42: リダイレクト応答でローカル宛てや不正スキームが返ったときに `fetch` がエラーを返す。
    #[test]
    fn fetch_rejects_local_and_non_http_redirects() {
        let up = dummy_upstream();
        let (url, h) = serve_once(
            b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/secret\r\nContent-Length: 0\r\n\r\n",
        );
        let err = fetch(&url, &up, Duration::from_secs(2)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "{}", err);
        h.join().unwrap();

        let (url2, h2) = serve_once(
            b"HTTP/1.1 301 Moved\r\nLocation: ftp://example.com/list\r\nContent-Length: 0\r\n\r\n",
        );
        let err2 = fetch(&url2, &up, Duration::from_secs(2)).unwrap_err();
        assert_eq!(err2.kind(), io::ErrorKind::InvalidInput, "{}", err2);
        h2.join().unwrap();
    }

    /// T45.42: 応答サイズが上限を超えた場合は不完全な一覧を返さずエラーにする。
    #[test]
    fn fetch_errors_when_response_exceeds_limit() {
        let up = dummy_upstream();
        let (url_ok, h1) = serve_once(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n12345");
        let body = fetch_with_limit(&url_ok, &up, Duration::from_secs(2), 5).unwrap();
        assert_eq!(body, b"12345");
        h1.join().unwrap();

        let (url_big, h2) = serve_once(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\n123456");
        let err = fetch_with_limit(&url_big, &up, Duration::from_secs(2), 5).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{}", err);
        h2.join().unwrap();
    }
}
