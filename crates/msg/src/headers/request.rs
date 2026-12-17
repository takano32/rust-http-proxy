//! クライアントから受けた要求ヘッダーを、オリジンへ転送する形に整える。

#[cfg(test)]
use std::net::SocketAddr;

#[cfg(test)]
use super::is_hop_by_hop;
use super::{ConnectionNames, FRAMING_HEADERS, is_hop_by_hop_name};
use crate::ascii;
use crate::via;

/// 転送するリクエストヘッダーを `out` へ直接書く (試験の手本 `sanitize_and_inject_headers` と同じ規則)。
///
/// `Vec<String>` を経由しないので、ヘッダー 1 本につき小文字化した名前と行の複製を作らない
/// (実測: ヘッダー 11 本の要求で確保が 137 → 62 回/要求)。`Host:` は呼び出し側がオリジンの
/// ものに差し替えるので、ここでは落とす。
pub fn write_request_headers(out: &mut Vec<u8>, headers: &[String], client_ip: Option<&str>) {
    write_request_headers_with_max_forwards(out, headers, client_ip, None);
}

/// [`write_request_headers`] の `Max-Forwards` 差し替え対応版 (T46.41)。
///
/// `max_forwards` が `Some((index, value))` のとき、該当行を `Vec<String>` 複製なしで
/// `Max-Forwards: <value>\r\n` へ書き換えて出力する。
pub fn write_request_headers_with_max_forwards(
    out: &mut Vec<u8>,
    headers: &[String],
    client_ip: Option<&str>,
    max_forwards: Option<(usize, u64)>,
) {
    // Connection: で指名された名前は借用のまま覚える (溢れたら元の行を読み直す)
    let custom = ConnectionNames::collect(headers.iter().map(String::as_str));
    let named_in_connection =
        |name: &str| -> bool { custom.contains(name, || headers.iter().map(String::as_str)) };

    // 0〜1 本はゼロ確保のまま借用し、2 本目以降が来たときだけ `, ` で結合する (RFC 9110 §5.3、T46.64)
    let mut xff_first: Option<&str> = None;
    let mut xff_joined: Option<String> = None;
    let mut has_via = false;
    // `Content-Length` は 1 本だけ転送する。重複が**同値**であることは入口
    // (`parse_request_headers`) が見ていて、違えば 400 で断っているので、ここでは
    // 2 本目以降を落とすだけでよい。両方書くとオリジンによっては 400 になる (T19.1)
    let mut cl_written = false;
    for (idx, line) in headers.iter().enumerate() {
        let Some((k, v)) = ascii::split_once(line, b':') else {
            continue;
        };
        let name = k.trim_ascii();
        // 枠組みのヘッダー (Content-Length / Transfer-Encoding) は Connection: で指名されても
        // 落とさない。落とすと「ヘッダーは枠組み無し・本文は送る」というずれが起き、
        // オリジンが本文を次の要求の先頭として読む (要求スマグリング)。
        // 本文を送るかどうかは Framing::of_request が生のヘッダーから決めるので、
        // ここだけで落とすと両者が食い違う
        let framing_header = FRAMING_HEADERS.iter().any(|f| name.eq_ignore_ascii_case(f));
        // `Expect` はこちらが受け持つ (100-continue は自分で 100 を返し、それ以外は 417 で
        // 断っている。T28.3) ので、オリジンへは転送しない
        if name.eq_ignore_ascii_case("host")
            || is_hop_by_hop_name(name)
            || name.eq_ignore_ascii_case("expect")
            || (!framing_header && named_in_connection(name))
        {
            continue;
        }
        if name.eq_ignore_ascii_case("x-forwarded-for") {
            let val = v.trim_ascii();
            if !val.is_empty() {
                if let Some(joined) = xff_joined.as_mut() {
                    joined.push_str(", ");
                    joined.push_str(val);
                } else if let Some(first) = xff_first {
                    let mut s = String::with_capacity(first.len() + 2 + val.len());
                    s.push_str(first);
                    s.push_str(", ");
                    s.push_str(val);
                    xff_joined = Some(s);
                } else {
                    xff_first = Some(val);
                }
            }
            continue;
        }
        if name.eq_ignore_ascii_case("content-length") {
            if cl_written {
                continue;
            }
            cl_written = true;
        }
        if name.eq_ignore_ascii_case("via") {
            has_via = true;
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(b": ");
            out.extend_from_slice(v.trim_ascii().as_bytes());
            out.extend_from_slice(b", ");
            out.extend_from_slice(via::token().as_bytes());
            out.extend_from_slice(b"\r\n");
            continue;
        }
        if let Some((mf_idx, mf_val)) = max_forwards
            && idx == mf_idx
        {
            out.extend_from_slice(b"Max-Forwards: ");
            let mut digits = [0u8; 20];
            let mut n = mf_val;
            let mut pos = digits.len();
            loop {
                pos -= 1;
                digits[pos] = b'0' + (n % 10) as u8;
                n /= 10;
                if n == 0 {
                    break;
                }
            }
            out.extend_from_slice(&digits[pos..]);
            out.extend_from_slice(b"\r\n");
            continue;
        }
        // 行末は CRLF にそろえる (T32.15)。行はクライアントの行末 (LF だけのこともある) を付けたまま
        // 来るので、そのまま書くと LF だけの行とこちらが足す CRLF の行が混ざり、CRLF でしか区切らない
        // オリジンと読み方が食い違いうる。ふつうの行 (CRLF で終わる) は今までどおり 1 回で写す
        match line.as_bytes() {
            [.., b'\r', b'\n'] => out.extend_from_slice(line.as_bytes()),
            [rest @ .., b'\n'] => {
                out.extend_from_slice(rest);
                out.extend_from_slice(b"\r\n");
            }
            bytes => {
                out.extend_from_slice(bytes);
                out.extend_from_slice(b"\r\n");
            }
        }
    }

    let existing_xff = xff_joined.as_deref().or(xff_first);
    if let Some(ip) = client_ip {
        out.extend_from_slice(b"X-Forwarded-For: ");
        if let Some(existing) = existing_xff {
            out.extend_from_slice(existing.as_bytes());
            out.extend_from_slice(b", ");
        }
        out.extend_from_slice(ip.as_bytes());
        out.extend_from_slice(b"\r\n");
    } else if let Some(existing) = existing_xff {
        out.extend_from_slice(b"X-Forwarded-For: ");
        out.extend_from_slice(existing.as_bytes());
        out.extend_from_slice(b"\r\n");
    }

    if !has_via {
        // 起動時に 1 回作った行をそのまま書く (要求ごとに String を作らない)
        out.extend_from_slice(via::line().as_bytes());
    }
}

/// 転送するリクエストヘッダーを `Vec<String>` で組み立てる (`Host:` は残す)。
///
/// 熱い経路は [`write_request_headers`] が同じ規則で `out` へ直接書く。こちらは組を作る
/// 読みやすい形で、`write_request_tests` が 1 バイトも違わないことを突き合わせる相手 (手本) として残す。
/// 使うのは試験だけなので、試験のときだけ作る (クレートの外に利用者はいない。T34.23)。
#[cfg(test)]
pub(crate) fn sanitize_and_inject_headers(
    headers: &[String],
    client_addr: Option<SocketAddr>,
) -> Vec<String> {
    let mut out = Vec::new();
    let mut custom_hop_by_hop = Vec::new();
    let mut x_forwarded_for: Option<String> = None;
    let mut has_via = false;

    // First pass: check Connection header for custom hop-by-hop header names
    for line in headers {
        if let Some((k, v)) = ascii::split_once(line, b':')
            && k.trim_ascii().eq_ignore_ascii_case("connection")
        {
            for item in v.split(',') {
                custom_hop_by_hop.push(item.trim_ascii().to_ascii_lowercase());
            }
        }
    }

    // Second pass: filter and collect
    for line in headers {
        if let Some((k, v)) = ascii::split_once(line, b':') {
            let k_trim = k.trim_ascii();
            let k_lower = k_trim.to_ascii_lowercase();

            // 枠組みのヘッダーは Connection: で指名されても落とさない
            // (要求スマグリング対策。write_request_headers 側と同じ規則)
            let framing_header = FRAMING_HEADERS.contains(&k_lower.as_str());
            if is_hop_by_hop(&k_lower)
                || k_lower == "expect"
                || (!framing_header && custom_hop_by_hop.contains(&k_lower))
            {
                continue;
            }

            if k_lower == "x-forwarded-for" {
                let val = v.trim_ascii();
                if !val.is_empty() {
                    match &mut x_forwarded_for {
                        Some(existing) => {
                            existing.push_str(", ");
                            existing.push_str(val);
                        }
                        None => x_forwarded_for = Some(val.to_string()),
                    }
                }
                continue;
            }

            if k_lower == "via" {
                has_via = true;
                let new_via = format!("{}: {}, {}\r\n", k_trim, v.trim_ascii(), via::token());
                out.push(new_via);
                continue;
            }

            out.push(line.clone());
        }
    }

    // Add X-Forwarded-For
    if let Some(addr) = client_addr {
        let ip_str = addr.ip().to_string();
        let xff_val = match x_forwarded_for {
            Some(existing) => format!("{}, {}", existing, ip_str),
            None => ip_str,
        };
        out.push(format!("X-Forwarded-For: {}\r\n", xff_val));
    } else if let Some(existing) = x_forwarded_for {
        out.push(format!("X-Forwarded-For: {}\r\n", existing));
    }

    // Add Via if not already updated
    if !has_via {
        out.push(via::line().to_string());
    }

    out
}
