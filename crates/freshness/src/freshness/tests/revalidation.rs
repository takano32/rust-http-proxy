use super::*;

#[test]
fn cached_head_and_conditionals() {
    let head = b"HTTP/1.1 200 OK\r\nETag: \"v1\"\r\nLast-Modified: Sun, 06 Nov 1994 08:49:37 GMT\r\nCache-Control: max-age=60, must-revalidate\r\nContent-Length: 2\r\n\r\n";
    let h = parse_cached_head(head);
    assert_eq!(h.status, 200);
    assert_eq!(h.etag.as_deref(), Some("\"v1\""));
    assert!(h.must_revalidate);
    assert!(client_not_modified(&h, Some("\"v1\""), None));
    assert!(client_not_modified(&h, Some("W/\"v1\", \"other\""), None));
    assert!(client_not_modified(&h, Some("*"), None));
    assert!(!client_not_modified(&h, Some("\"v2\""), None));
    assert!(client_not_modified(
        &h,
        None,
        Some("Mon, 07 Nov 1994 00:00:00 GMT")
    ));
    assert!(!client_not_modified(
        &h,
        None,
        Some("Sat, 05 Nov 1994 00:00:00 GMT")
    ));
    // If-None-Match があれば If-Modified-Since は無視
    assert!(!client_not_modified(
        &h,
        Some("\"v2\""),
        Some("Mon, 07 Nov 1994 00:00:00 GMT")
    ));
    let cond = conditional_headers(&h);
    assert_eq!(cond[0], "If-None-Match: \"v1\"");
    assert!(cond[1].starts_with("If-Modified-Since: Sun"));
    let nm = not_modified_headers(&h);
    assert!(nm.iter().any(|l| l.starts_with("ETag:")));
    assert!(!nm.iter().any(|l| l.starts_with("Content-Length")));
}

/// 先頭の読み方の細部: `Cache-Control` が 2 行なら `,` で繋いで小文字にする、状態行が読めなければ 0、
/// `:` の無い行は飛ばす、名前は元の綴りも残す、値は前後の空白を落とす。
#[test]
fn parse_cached_head_joins_cache_control_lines_and_keeps_the_original_names() {
    let h = parse_cached_head(
        b"HTTP/1.1 203 Non-Authoritative\r\nCache-Control: Max-Age=60\r\nCache-Control: Must-Revalidate\r\nX-Odd\r\nETag:   \"e\"  \r\nExpires: E\r\nDate: D\r\n\r\n",
    );
    assert_eq!(h.status, 203);
    assert_eq!(
        h.cache_control.as_deref(),
        Some("max-age=60,must-revalidate")
    );
    assert!(h.must_revalidate && !h.no_stale);
    assert!(!h.may_serve_stale());
    assert_eq!(h.etag.as_deref(), Some("\"e\""));
    assert_eq!(
        (h.expires.as_deref(), h.date.as_deref()),
        (Some("E"), Some("D"))
    );
    assert_eq!(h.headers.len(), 5, "`:` の無い行は数えない");
    assert_eq!(
        h.headers[0],
        (
            "cache-control".to_string(),
            "Cache-Control".to_string(),
            "Max-Age=60".to_string()
        )
    );
    // 空の入力と読めない状態行
    let empty = parse_cached_head(b"");
    assert_eq!(empty.status, 0);
    assert!(empty.headers.is_empty() && empty.cache_control.is_none());
    assert!(empty.may_serve_stale(), "指示が無ければ stale を配ってよい");
    assert_eq!(parse_cached_head(b"HTTP/1.1 abc\r\n\r\n").status, 0);
    // `Cache-Control` が無ければ `None` (空文字列にはしない)
    assert_eq!(
        parse_cached_head(b"HTTP/1.1 200 OK\r\nETag: \"x\"\r\n\r\n").cache_control,
        None
    );
}

/// 304 に載せる行は RFC 9110 §15.4.5 の 7 つだけで、**保存した順と元の綴り**のまま。
#[test]
fn not_modified_headers_keep_the_seven_names_in_stored_order() {
    let h = parse_cached_head(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nETag: \"v\"\r\nVary: Accept-Encoding\r\nDate: D\r\nContent-Location: /x\r\nExpires: E\r\nCache-Control: max-age=1\r\nLast-Modified: L\r\nContent-Length: 2\r\nServer: s\r\n\r\n",
    );
    assert_eq!(
        not_modified_headers(&h),
        [
            "ETag: \"v\"",
            "Vary: Accept-Encoding",
            "Date: D",
            "Content-Location: /x",
            "Expires: E",
            "Cache-Control: max-age=1",
            "Last-Modified: L",
        ]
    );
    // 再検証の条件は持っているものだけ (`Last-Modified` だけ・何も無い)
    let lm_only = parse_cached_head(b"HTTP/1.1 200 OK\r\nLast-Modified: L\r\n\r\n");
    assert_eq!(conditional_headers(&lm_only), ["If-Modified-Since: L"]);
    assert!(conditional_headers(&parse_cached_head(b"HTTP/1.1 200 OK\r\n\r\n")).is_empty());
}

/// `If-None-Match` の比べ方 (弱い比較、`*`、複数)。ETag を持たない表現には `*` だけが当たる。
#[test]
fn etag_lists_match_weakly() {
    assert!(etag_list_matches("\"a\"", "\"a\""));
    assert!(etag_list_matches("W/\"a\"", "\"a\""));
    assert!(etag_list_matches("\"a\"", "W/\"a\""));
    assert!(etag_list_matches("\"x\", \"a\" , \"y\"", "\"a\""));
    assert!(etag_list_matches("*", "\"anything\""));
    assert!(etag_list_matches("  *  ", "\"anything\""));
    assert!(!etag_list_matches("\"a\"", "\"b\""));
    assert!(!etag_list_matches("", "\"b\""));
    assert!(!etag_list_matches("\"a", "\"a\""), "引用符の有無は区別する");
    let no_etag = parse_cached_head(
        b"HTTP/1.1 200 OK\r\nLast-Modified: Sun, 06 Nov 1994 08:49:37 GMT\r\n\r\n",
    );
    assert!(client_not_modified(&no_etag, Some("*"), None));
    assert!(!client_not_modified(&no_etag, Some("\"a\""), None));
    // 読めない日付は「変わった」とみなす
    assert!(!client_not_modified(&no_etag, None, Some("yesterday")));
    assert!(!client_not_modified(&no_etag, None, None));
}

/// `Cache-Control` の指示の読み方: 名前だけ・値付き・`=` の前後の空白・引用符・似た名前。
/// 入力は小文字化されている前提なので、大文字の指示は当たらない。
#[test]
fn directives_are_matched_by_token_and_read_with_their_values() {
    assert!(has_directive("no-store", "no-store"));
    assert!(has_directive(" public ,  no-cache ", "no-cache"));
    assert!(has_directive("max-age=60", "max-age"));
    assert!(has_directive("max-age = 60", "max-age"));
    assert!(has_directive("private=\"x\"", "private"));
    assert!(
        !has_directive("no-cachex", "no-cache"),
        "前綴りが同じだけでは当たらない"
    );
    assert!(!has_directive("x-no-cache", "no-cache"));
    assert!(
        !has_directive("No-Store", "no-store"),
        "小文字化は呼ぶ側の仕事"
    );
    assert!(!has_directive("", "no-store"));
    assert!(!has_directive(",,", "no-store"));

    assert_eq!(directive_value("max-age=60", "max-age"), Some(60));
    assert_eq!(directive_value("max-age=\"60\"", "max-age"), Some(60));
    assert_eq!(
        directive_value("public, max-age = 60 , no-cache", "max-age"),
        Some(60)
    );
    assert_eq!(
        directive_value("s-maxage=10, max-age=20", "max-age"),
        Some(20)
    );
    assert_eq!(
        directive_value("max-age=1, max-age=2", "max-age"),
        Some(1),
        "先のものを読む"
    );
    assert_eq!(directive_value("max-age=abc", "max-age"), None);
    assert_eq!(directive_value("max-age=-1", "max-age"), None);
    assert_eq!(directive_value("max-age", "max-age"), None, "値なし");
    assert_eq!(
        directive_value("max-age-x=5", "max-age"),
        None,
        "似た名前は読まない"
    );
    assert_eq!(directive_value("", "max-age"), None);
}

/// 対応できる `Vary` は `Accept-Encoding` だけ (大小は問わず、空のトークンは無視)。
#[test]
fn only_accept_encoding_is_a_supported_vary() {
    assert!(vary_is_supported(""));
    assert!(vary_is_supported("accept-encoding"));
    assert!(vary_is_supported(" ACCEPT-ENCODING "));
    assert!(vary_is_supported("Accept-Encoding, "));
    assert!(vary_is_supported(","));
    assert!(!vary_is_supported("*"));
    assert!(!vary_is_supported("Accept-Encoding, User-Agent"));
    assert!(!vary_is_supported("Cookie"));
}

#[test]
fn revalidated_policy_prefers_304_headers_then_stored_directives() {
    let c = cfg();
    let head = parse_cached_head(
        b"HTTP/1.1 200 OK\r\nLast-Modified: Sun, 06 Nov 1994 08:49:37 GMT\r\n\r\n",
    );
    assert_eq!(
        revalidated_policy(&hdrs(&[("cache-control", "max-age=42")]), &head, &c, NOW).ttl,
        Duration::from_secs(42)
    );
    // 304 にヒント無し → 古い Last-Modified からの経験則 (上限 7 日)
    assert_eq!(
        revalidated_policy(&hdrs(&[]), &head, &c, NOW).ttl,
        Duration::from_secs(7 * 86_400)
    );
    let plain = parse_cached_head(b"HTTP/1.1 200 OK\r\nETag: \"e\"\r\n\r\n");
    assert_eq!(
        revalidated_policy(&hdrs(&[]), &plain, &c, NOW).ttl,
        Duration::from_secs(300)
    );
    // 保存済みが no-cache なら、304 が何も言わない限り TTL 0 のまま
    let nc =
        parse_cached_head(b"HTTP/1.1 200 OK\r\nETag: \"e\"\r\nCache-Control: no-cache\r\n\r\n");
    assert_eq!(
        revalidated_policy(&hdrs(&[]), &nc, &c, NOW).ttl,
        Duration::ZERO
    );
    assert!(!nc.may_serve_stale());
    assert_eq!(
        revalidated_policy(&hdrs(&[("cache-control", "max-age=10")]), &nc, &c, NOW).ttl,
        Duration::from_secs(10)
    );
}

/// 304 の `Set-Cookie` は方針に数えない (T29.0)。304 の `Expires` だけでも保存済みの
/// `Cache-Control` は引き継がず、304 が `private` なら保存済みのバリデータで TTL 0 の方針に倒す。
#[test]
fn revalidated_policy_ignores_set_cookie_and_falls_back_on_the_stored_validators() {
    let c = cfg();
    let nc = parse_cached_head(
        b"HTTP/1.1 200 OK\r\nETag: \"e\"\r\nCache-Control: max-age=5, must-revalidate\r\n\r\n",
    );
    // `Set-Cookie` があっても 304 の max-age で延びる
    let p = revalidated_policy(
        &hdrs(&[("set-cookie", "a=b"), ("cache-control", "max-age=42")]),
        &nc,
        &c,
        NOW,
    );
    assert_eq!(p.ttl, Duration::from_secs(42));
    assert!(p.validators);
    // 304 の `private` は `response_policy` が `None` → 保存済みの must_revalidate と
    // バリデータの有無を持った TTL 0
    let p = revalidated_policy(&hdrs(&[("cache-control", "private")]), &nc, &c, NOW);
    assert_eq!(p.ttl, Duration::ZERO);
    assert!(p.validators && p.must_revalidate);
    assert_eq!(p.age, 0);
    // 304 に `Expires` だけがあれば保存済みの `Cache-Control` は引き継がない (`Date` は 304 に無いので今から)
    let p = revalidated_policy(&hdrs(&[("expires", &http_date(NOW + 100))]), &nc, &c, NOW);
    assert_eq!(p.ttl, Duration::from_secs(100));
    assert!(
        !p.must_revalidate,
        "保存済みの must-revalidate は引き継がない"
    );
}

#[test]
fn age_and_date_reduce_remaining_freshness() {
    let c = cfg();
    let p = response_policy(
        200,
        &hdrs(&[("cache-control", "max-age=60"), ("age", "55")]),
        &c,
        NOW,
    )
    .unwrap();
    assert_eq!(p.ttl, Duration::from_secs(60));
    assert_eq!(p.age, 55);
    let date = http_date(NOW - 600);
    let p = response_policy(
        200,
        &hdrs(&[("cache-control", "max-age=900"), ("date", &date)]),
        &c,
        NOW,
    )
    .unwrap();
    assert_eq!(p.age, 600);
    let sm =
        parse_cached_head(b"HTTP/1.1 200 OK\r\nCache-Control: s-maxage=60\r\nETag: \"x\"\r\n\r\n");
    assert!(!sm.may_serve_stale(), "s-maxage forbids stale");
    // 素の LF で終わるヘッダーも解析できる
    let lf = parse_cached_head(b"HTTP/1.1 200 OK\nETag: \"lf\"\n\n");
    assert_eq!(lf.etag.as_deref(), Some("\"lf\""));
}

/// T45.45: 304 応答のヘッダー名に大文字が含まれていても保存済みの古い鮮度指示を引き継がない。
#[test]
fn revalidated_policy_matches_304_header_names_case_insensitively() {
    let c = cfg();
    let cached = parse_cached_head(
        b"HTTP/1.1 200 OK\r\nETag: \"e\"\r\nCache-Control: max-age=1, must-revalidate\r\n\r\n",
    );
    let p = revalidated_policy(&hdrs(&[("Cache-Control", "max-age=600")]), &cached, &c, NOW);
    assert_eq!(p.ttl, Duration::from_secs(600));
    assert!(p.validators);
    assert!(
        !p.must_revalidate,
        "保存済みの Cache-Control (max-age=1, must-revalidate) は混入しない"
    );

    // 大文字混在の Expires でも保存済みの Cache-Control は引き継がない
    let p = revalidated_policy(
        &hdrs(&[("EXPIRES", &http_date(NOW + 240))]),
        &cached,
        &c,
        NOW,
    );
    assert_eq!(p.ttl, Duration::from_secs(240));
    assert!(!p.must_revalidate);
}

/// T45.50: `Accept-Encoding` の `q=0` 判定は大文字 `Q` や `=` 前後の空白も扱う。
#[test]
fn accept_encoding_handles_uppercase_and_spaced_q_zero() {
    assert_eq!(accept_encoding_variant(Some("gzip, br; Q = 0")), "gzip");
    assert_eq!(
        accept_encoding_variant(Some("gzip; q = 0.000, br; Q=0.8, deflate; Q = 0")),
        "br"
    );
    assert_eq!(
        accept_encoding_variant(Some("gzip; foo=1; Q = 0, br")),
        "br"
    );
    assert_eq!(
        accept_encoding_variant(Some("gzip; Q = 0.5, br")),
        "br,gzip"
    );
}

/// T45.51: `etag_list_matches` は引用符内のカンマを区切りとみなさず一致判定する。
#[test]
fn etag_list_matches_handles_commas_inside_quotes() {
    assert!(etag_list_matches("\"x\", \"a,b\"", "\"a,b\""));
    assert!(etag_list_matches("W/\"a,b\", \"x\"", "\"a,b\""));
    assert!(etag_list_matches("\"a,b\", \"x\"", "W/\"a,b\""));
    assert!(etag_list_matches("\"x\", \"a,b,c\", \"y\"", "\"a,b,c\""));
    assert!(!etag_list_matches("\"a,b\"", "\"a\""));
    assert!(!etag_list_matches("\"a,b\"", "\"b\""));
    assert!(!etag_list_matches("\"a\", \"b\"", "\"a,b\""));
}
