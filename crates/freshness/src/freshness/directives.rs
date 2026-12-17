//! `Cache-Control` の指示の読み方と、`Vary` / `Accept-Encoding` の扱い。どれも入力の文字列だけを
//! 見る純粋な関数で、要求ごとの熱い経路 (応答の先頭の判定・キャッシュキーの正規形) から呼ばれる。

use std::cmp::Ordering;

/// `Vary` が対応できる範囲か (`Accept-Encoding` のみ)。
pub fn vary_is_supported(v: &str) -> bool {
    v.split(',')
        .map(str::trim)
        .all(|t| t.is_empty() || t.eq_ignore_ascii_case("accept-encoding"))
}

/// `Accept-Encoding` の 1 要素からエンコーディング名を取り出す。空または `q=0` なら `None`。
#[inline]
fn parse_encoding_token(raw: &str) -> Option<&str> {
    let mut parts = raw.split(';');
    let name = parts.next()?.trim();
    if name.is_empty() {
        return None;
    }
    let zero_q = parts.any(|p| {
        p.split_once('=').is_some_and(|(k, v)| {
            k.trim().eq_ignore_ascii_case("q") && v.trim().parse::<f64>().is_ok_and(|q| q <= 0.0)
        })
    });
    (!zero_q).then_some(name)
}

#[inline]
fn cmp_ascii_lowercase(a: &str, b: &str) -> Ordering {
    a.bytes()
        .map(|c| c.to_ascii_lowercase())
        .cmp(b.bytes().map(|c| c.to_ascii_lowercase()))
}

fn format_sorted_encodings(tokens: &mut [&str]) -> String {
    if tokens.is_empty() {
        return String::new();
    }
    tokens.sort_unstable_by(|a, b| cmp_ascii_lowercase(a, b));
    let mut cap = 0usize;
    let mut prev: Option<&str> = None;
    for &t in tokens.iter() {
        if prev.is_some_and(|p| p.eq_ignore_ascii_case(t)) {
            continue;
        }
        if prev.is_some() {
            cap += 1;
        }
        cap += t.len();
        prev = Some(t);
    }
    let mut out = String::with_capacity(cap);
    let mut prev: Option<&str> = None;
    for &t in tokens.iter() {
        if prev.is_some_and(|p| p.eq_ignore_ascii_case(t)) {
            continue;
        }
        if prev.is_some() {
            out.push(',');
        }
        if t.bytes().any(|b| b.is_ascii_uppercase()) {
            for c in t.chars() {
                out.push(c.to_ascii_lowercase());
            }
        } else {
            out.push_str(t);
        }
        prev = Some(t);
    }
    out
}

/// キャッシュキーに含める `Accept-Encoding` の正規形 (小文字・q=0 除外・ソート・重複除去)。
pub fn accept_encoding_variant(value: Option<&str>) -> String {
    // 無い・空と、小文字のトークン 1 つ (`gzip` など) は並べ替えるものが無いので、そのまま返す
    // (`Vec` とトークンごとの `String` と `join` を作らない。T28.13)
    let v = value.unwrap_or("").trim();
    if v.is_empty() {
        return String::new();
    }
    if v.bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    {
        return v.to_string();
    }
    // 8 トークン以下はスタック配列 `[&str; 8]` で中間ヒープ確保ゼロの高速経路 (T46.57)
    let mut stack = [""; 8];
    let mut n = 0usize;
    let mut overflow: Option<Vec<&str>> = None;
    for raw in v.split(',') {
        let Some(name) = parse_encoding_token(raw) else {
            continue;
        };
        if let Some(vec) = overflow.as_mut() {
            vec.push(name);
        } else if n < stack.len() {
            stack[n] = name;
            n += 1;
        } else {
            let mut vec = Vec::with_capacity(16);
            vec.extend_from_slice(&stack);
            vec.push(name);
            overflow = Some(vec);
        }
    }
    match overflow {
        Some(mut vec) => format_sorted_encodings(&mut vec),
        None => format_sorted_encodings(&mut stack[..n]),
    }
}

/// `cache_control` に指示 `name` があるか (値付き指示も含む)。`cache_control` は小文字化されていること。
pub fn has_directive(cache_control: &str, name: &str) -> bool {
    comma_parts(cache_control).any(|part| {
        let part = part.trim();
        part == name
            || part
                .strip_prefix(name)
                .is_some_and(|r| r.trim_start().starts_with('='))
    })
}

/// 指示 `name` の値 (`max-age=60` の 60)。無い・読めない (`max-age=abc`・負の数・値なし) なら `None`。
/// 同じ指示が 2 つあれば先のものを読む。
pub fn directive_value(cache_control: &str, name: &str) -> Option<u64> {
    for part in comma_parts(cache_control) {
        let part = part.trim();
        if let Some(rest) = part.strip_prefix(name)
            && let Some(v) = rest.trim_start().strip_prefix('=')
        {
            return v.trim().trim_matches('"').parse::<u64>().ok();
        }
    }
    None
}

/// RFC 9111 §5.2 に従い、引用符 (`"..."`, `\"` エスケープ含む) 内のカンマを無視して分割する (T46.57)。
///
/// 引用符を含まない通常の入力では `s.split(',')` と同じ切り方 (空の部分も、末尾の空も出す)。
/// `"`・`\`・`,` はすべて 1 バイト ASCII なので、バイト走査でも UTF-8 境界は崩れない。
#[inline]
fn comma_parts(s: &str) -> CommaParts<'_> {
    CommaParts { rest: Some(s) }
}

struct CommaParts<'a> {
    /// まだ切っていない残り (`None` = 出し終えた)
    rest: Option<&'a str>,
}

impl<'a> Iterator for CommaParts<'a> {
    type Item = &'a str;

    #[inline]
    fn next(&mut self) -> Option<&'a str> {
        let rest = self.rest?;
        let bytes = rest.as_bytes();
        let mut in_quotes = false;
        let mut escaped = false;
        for (i, &b) in bytes.iter().enumerate() {
            if in_quotes {
                if escaped {
                    escaped = false;
                } else if b == b'\\' {
                    escaped = true;
                } else if b == b'"' {
                    in_quotes = false;
                }
            } else if b == b'"' {
                in_quotes = true;
            } else if b == b',' {
                self.rest = Some(&rest[i + 1..]);
                return Some(&rest[..i]);
            }
        }
        self.rest = None;
        Some(rest)
    }
}

#[cfg(test)]
mod comma_parts_tests {
    use super::{accept_encoding_variant, comma_parts, directive_value, has_directive};

    /// [`comma_parts`] は引用符が無い入力では `split(',')` と同じ部分を同じ順に出す (T36.7)。
    #[test]
    fn comma_parts_matches_split() {
        for s in [
            "",
            ",",
            ",,",
            "a",
            "a,",
            ",a",
            "max-age=60, no-cache",
            " public ,  max-age=0 ,",
            "é,ü,,日本",
            "no-store,private,must-revalidate,s-maxage=5",
        ] {
            let got: Vec<&str> = comma_parts(s).collect();
            let want: Vec<&str> = s.split(',').collect();
            assert_eq!(got, want, "{:?}", s);
        }
    }

    /// 引用符内のカンマと `\"` エスケープを区切りと誤認しない (RFC 9111 §5.2, T46.57)。
    #[test]
    fn comma_parts_ignores_commas_inside_quoted_strings() {
        let cc = r#"private="x-a, max-age=10", s-maxage=30"#;
        let parts: Vec<&str> = comma_parts(cc).map(str::trim).collect();
        assert_eq!(parts, vec![r#"private="x-a, max-age=10""#, "s-maxage=30"]);
        assert!(has_directive(cc, "private"));
        assert!(!has_directive(cc, "max-age"));
        assert_eq!(directive_value(cc, "max-age"), None);
        assert_eq!(directive_value(cc, "s-maxage"), Some(30));

        // バックスラッシュでエスケープされた引用符 `\"` の後ろのカンマも引用符内
        let escaped = r#"no-cache="x-\"a, no-store", max-age=42"#;
        assert!(has_directive(escaped, "no-cache"));
        assert!(!has_directive(escaped, "no-store"));
        assert_eq!(directive_value(escaped, "max-age"), Some(42));
    }

    /// 複数トークンの `Accept-Encoding` (`q=0`・重複・大文字・8 トークン超) を正規化する (T46.57)。
    #[test]
    fn accept_encoding_variant_normalizes_multi_token_and_overflow() {
        assert_eq!(accept_encoding_variant(None), "");
        assert_eq!(accept_encoding_variant(Some("gzip")), "gzip");
        assert_eq!(
            accept_encoding_variant(Some("gzip, deflate, br")),
            "br,deflate,gzip"
        );
        assert_eq!(
            accept_encoding_variant(Some("GZip, br;q=0.8, deflate;q=0, BR, gzip;q=1.0")),
            "br,gzip"
        );
        assert_eq!(
            accept_encoding_variant(Some("identity;q=0, gzip;q=0.0")),
            ""
        );
        // スタック高速経路 (8 要素) を超える 10 要素のフォールバック
        assert_eq!(
            accept_encoding_variant(Some("e9, E8, e7, e6, e5, e4, e3, e2, e1, e0, e5")),
            "e0,e1,e2,e3,e4,e5,e6,e7,e8,e9"
        );
    }
}
