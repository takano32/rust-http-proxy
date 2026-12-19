mod revalidation;

use std::time::Duration;

use super::policy::heuristic_ttl;
use super::*;
use crate::cache::CacheConfig;

/// 304 の `no-store`・`private`・`Vary: Cookie` は保存を禁じる。`Set-Cookie` と
/// `Vary: Accept-Encoding` は禁じない (T29.0)。
#[test]
fn not_modified_forbidding_storage() {
    let f = |hs: &[(&str, &str)]| not_modified_forbids_storing(&hdrs(hs));
    assert!(f(&[("cache-control", "max-age=60, No-Store")]));
    assert!(f(&[("cache-control", "private")]));
    assert!(f(&[("Pragma", "no-store")]));
    assert!(f(&[("vary", "Cookie")]));
    assert!(!f(&[("set-cookie", "a=b"), ("etag", "\"v1\"")]));
    assert!(!f(&[
        ("vary", "Accept-Encoding"),
        ("cache-control", "max-age=60")
    ]));
    assert!(!f(&[]));
}

fn cfg() -> CacheConfig {
    CacheConfig::disabled()
}

fn hdrs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

const NOW: u64 = 1_788_288_860;

/// epoch 秒を HTTP の日付 (IMF-fixdate。曜日は見ないので `Mon` 固定) にする。
fn http_date(epoch: u64) -> String {
    let (y, mo, d, h, mi, s) = crate::log::civil_from_epoch(epoch);
    format!(
        "Mon, {:02} {} {} {:02}:{:02}:{:02} GMT",
        d,
        [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"
        ][mo as usize - 1],
        y,
        h,
        mi,
        s
    )
}

#[test]
fn default_ttl_without_any_hint() {
    let p = response_policy(200, &hdrs(&[("content-type", "text/html")]), &cfg(), NOW).unwrap();
    assert_eq!(p.ttl, Duration::from_secs(300));
    assert!(!p.validators && !p.must_revalidate);
}

#[test]
fn max_age_s_maxage_and_expires() {
    let c = cfg();
    let p = response_policy(
        200,
        &hdrs(&[("cache-control", "public, max-age=120")]),
        &c,
        NOW,
    );
    assert_eq!(p.unwrap().ttl, Duration::from_secs(120));
    let p = response_policy(
        200,
        &hdrs(&[("cache-control", "max-age=120, s-maxage=600")]),
        &c,
        NOW,
    );
    assert_eq!(p.unwrap().ttl, Duration::from_secs(600));
    let p = response_policy(
        200,
        &hdrs(&[
            ("date", "Mon, 01 Sep 2025 00:00:00 GMT"),
            ("expires", "Mon, 01 Sep 2025 01:00:00 GMT"),
        ]),
        &c,
        NOW,
    );
    assert_eq!(p.unwrap().ttl, Duration::from_secs(3600));
    // 解析できない Expires は「既に古い」→ バリデータが無ければ保存しない
    assert!(response_policy(200, &hdrs(&[("expires", "0")]), &c, NOW).is_none());
}

/// 読めない `max-age` / `s-maxage` は「既に古い」(T28.10)。バリデータが無ければ保存しない、
/// あれば毎回再検証 (TTL 0) で保存する。読める値は今までどおり。
#[test]
fn unreadable_max_age_is_stale() {
    let c = cfg();
    for cc in [
        "max-age=abc",
        "max-age=-1",
        "max-age",
        "s-maxage=x, max-age=60",
    ] {
        assert_eq!(
            response_policy(200, &hdrs(&[("cache-control", cc)]), &c, NOW),
            None,
            "{}",
            cc
        );
        let p = response_policy(
            200,
            &hdrs(&[("cache-control", cc), ("etag", "\"v\"")]),
            &c,
            NOW,
        )
        .unwrap();
        assert_eq!(p.ttl, Duration::ZERO, "{}", cc);
    }
    let p = response_policy(200, &hdrs(&[("cache-control", "max-age=60")]), &c, NOW).unwrap();
    assert_eq!(p.ttl, Duration::from_secs(60));
    // `Expires` より先に見る (読めない max-age があれば Expires で延ばさない)
    assert_eq!(
        response_policy(
            200,
            &hdrs(&[
                ("cache-control", "max-age=abc"),
                ("expires", "Thu, 01 Jan 2099 00:00:00 GMT")
            ]),
            &c,
            NOW
        ),
        None
    );
}

#[test]
fn negative_responses_get_a_short_implicit_ttl() {
    let c = cfg();
    let p = response_policy(404, &hdrs(&[]), &c, NOW).unwrap();
    assert_eq!(p.ttl, c.negative_ttl, "default TTL is capped for 404");
    let p = response_policy(410, &hdrs(&[("cache-control", "max-age=3600")]), &c, NOW).unwrap();
    assert_eq!(p.ttl.as_secs(), 3600, "explicit max-age wins");
    let p = response_policy(200, &hdrs(&[]), &c, NOW).unwrap();
    assert_eq!(p.ttl, c.default_ttl, "success keeps the default TTL");
}

#[test]
fn heuristic_from_last_modified_is_clamped() {
    let c = cfg();
    // 100 日前に更新 → 10% = 10 日 だが上限 7 日
    let lm_str = http_date(NOW - 100 * 86_400);
    let p = response_policy(200, &hdrs(&[("last-modified", &lm_str)]), &c, NOW).unwrap();
    assert_eq!(p.ttl, Duration::from_secs(7 * 86_400));
    assert!(p.validators);
    // 直近の更新なら既定 TTL が下限
    let p = response_policy(
        200,
        &hdrs(&[("last-modified", "Wed, 01 Jan 2025 00:00:00 GMT")]),
        &c,
        1_735_689_600 + 60,
    )
    .unwrap();
    assert_eq!(p.ttl, Duration::from_secs(300));
}

/// 経験則の TTL そのもの: 経過の 10% を既定 TTL (下限) と上限 7 日の間に収める。
/// `heuristic_percent` が 0 と `Last-Modified` 無しは「経験則なし」(`None`)。
#[test]
fn the_heuristic_ttl_is_a_share_of_the_age_between_the_floor_and_the_ceiling() {
    let c = cfg();
    assert_eq!(heuristic_ttl(None, &c, NOW), None);
    // 1,000 秒前 → 10% = 100 秒だが下限 300 秒
    assert_eq!(heuristic_ttl(Some(NOW - 1_000), &c, NOW), Some(300));
    // 10 日前 → 1 日
    assert_eq!(
        heuristic_ttl(Some(NOW - 10 * 86_400), &c, NOW),
        Some(86_400)
    );
    // 100 日前 → 10 日だが上限 7 日
    assert_eq!(
        heuristic_ttl(Some(NOW - 100 * 86_400), &c, NOW),
        Some(7 * 86_400)
    );
    // 未来の `Last-Modified` (時計のずれ) は経過 0 → 下限
    assert_eq!(heuristic_ttl(Some(NOW + 60), &c, NOW), Some(300));
    // 0% は経験則を使わない
    let off = CacheConfig {
        heuristic_percent: 0,
        ..cfg()
    };
    assert_eq!(heuristic_ttl(Some(NOW - 10 * 86_400), &off, NOW), None);
    // 上限が下限より小さい設定でも下限は守る (上限は下限まで引き上げる)
    let tight = CacheConfig {
        heuristic_max: Duration::from_secs(10),
        ..cfg()
    };
    assert_eq!(
        heuristic_ttl(Some(NOW - 10 * 86_400), &tight, NOW),
        Some(300)
    );
    assert_eq!(heuristic_ttl(Some(NOW - 1), &tight, NOW), Some(300));
}

#[test]
fn not_cacheable_cases() {
    let c = cfg();
    let n = |h: &[(&str, &str)]| response_policy(200, &hdrs(h), &c, NOW);
    assert!(n(&[("cache-control", "no-store")]).is_none());
    assert!(n(&[("cache-control", "private")]).is_none());
    assert!(n(&[("cache-control", "max-age=0")]).is_none());
    assert!(n(&[("cache-control", "no-cache")]).is_none());
    assert!(n(&[("set-cookie", "a=b")]).is_none());
    assert!(n(&[("vary", "*")]).is_none());
    assert!(n(&[("vary", "Cookie")]).is_none());
    assert!(n(&[("vary", "Accept-Encoding")]).is_some());
    assert!(response_policy(500, &hdrs(&[]), &c, NOW).is_none());
    assert!(response_policy(302, &hdrs(&[]), &c, NOW).is_none());
}

#[test]
fn zero_ttl_with_validators_is_stored_for_revalidation() {
    let c = cfg();
    let p = response_policy(
        200,
        &hdrs(&[
            ("cache-control", "no-cache, must-revalidate"),
            ("etag", "\"abc\""),
        ]),
        &c,
        NOW,
    )
    .unwrap();
    assert_eq!(p.ttl, Duration::ZERO);
    assert!(p.validators && p.must_revalidate);
    let p = response_policy(
        200,
        &hdrs(&[("cache-control", "max-age=0"), ("etag", "x")]),
        &c,
        NOW,
    );
    assert_eq!(p.unwrap().ttl, Duration::ZERO);
}

/// `Pragma` は `Cache-Control` と同じ扱い (`no-cache` は TTL 0、バリデータがあれば保存)。
/// `proxy-revalidate` も `must-revalidate` と同じ。
#[test]
fn pragma_and_proxy_revalidate_count_like_cache_control() {
    let c = cfg();
    assert!(response_policy(200, &hdrs(&[("pragma", "no-cache")]), &c, NOW).is_none());
    let p = response_policy(
        200,
        &hdrs(&[
            ("pragma", "no-cache"),
            ("last-modified", &http_date(NOW - 60)),
        ]),
        &c,
        NOW,
    )
    .unwrap();
    assert_eq!(p.ttl, Duration::ZERO);
    assert!(p.validators && !p.must_revalidate);
    let p = response_policy(
        200,
        &hdrs(&[("cache-control", "max-age=10, proxy-revalidate")]),
        &c,
        NOW,
    )
    .unwrap();
    assert!(p.must_revalidate);
    assert_eq!(p.ttl, Duration::from_secs(10));
}

#[test]
fn accept_encoding_is_normalized() {
    assert_eq!(accept_encoding_variant(None), "");
    assert_eq!(
        accept_encoding_variant(Some("gzip, deflate, br")),
        "br,deflate,gzip"
    );
    assert_eq!(
        accept_encoding_variant(Some("BR, gzip;q=0.5, identity;q=0")),
        "br,gzip"
    );
    assert_eq!(accept_encoding_variant(Some("gzip, gzip")), "gzip");
}

/// T28.13: 速い道 (無い・空・小文字のトークン 1 つ) も遅い道と同じ正規形。
#[test]
fn accept_encoding_fast_path_matches_the_slow_one() {
    for (v, want) in [
        ("", ""),
        ("  ", ""),
        ("gzip", "gzip"),
        (" br ", "br"),
        ("x-gzip", "x-gzip"),
        ("GZIP", "gzip"),
        ("gzip;q=0", ""),
        (",", ""),
    ] {
        assert_eq!(accept_encoding_variant(Some(v)), want, "{:?}", v);
    }
}

/// T32.35: 要求に `Cookie` があれば、明示の鮮度も `public` も無い応答は保存しない。
#[test]
fn cookie_request_needs_explicit_freshness_or_public() {
    let lm = "Sun, 06 Nov 1994 08:49:37 GMT";
    let with_cookie =
        |h: &[(&str, &str)]| response_policy_lines(200, h.iter().copied(), true, &cfg(), NOW);
    // 経験則 (既定 TTL・Last-Modified)・`no-cache` + validator は保存しない
    assert!(with_cookie(&[("Content-Type", "text/html")]).is_none());
    assert!(with_cookie(&[("Last-Modified", lm)]).is_none());
    assert!(with_cookie(&[("Cache-Control", "no-cache"), ("ETag", "\"a\"")]).is_none());
    // 明示の鮮度か `public` があれば今までどおり
    assert_eq!(
        with_cookie(&[("Cache-Control", "max-age=60")])
            .unwrap()
            .ttl
            .as_secs(),
        60
    );
    assert_eq!(
        with_cookie(&[("Cache-Control", "s-maxage=30")])
            .unwrap()
            .ttl
            .as_secs(),
        30
    );
    assert!(with_cookie(&[("Expires", "Sun, 06 Nov 2094 08:49:37 GMT")]).is_some());
    assert_eq!(
        with_cookie(&[("Cache-Control", "Public")]).unwrap().ttl,
        cfg().default_ttl
    );
    // `Cookie` の無い要求の経験則は変わらない
    assert_eq!(
        response_policy_lines(200, [("Content-Type", "text/html")], false, &cfg(), NOW)
            .unwrap()
            .ttl,
        cfg().default_ttl
    );
}

/// T28.13: 借用の並び (名前の大小を問わない) で読んでも、小文字の組と同じ方針。
#[test]
fn policy_from_borrowed_lines_matches_the_pairs() {
    let cases: &[&[(&str, &str)]] = &[
        &[("Cache-Control", "Max-Age=60"), ("ETag", "\"a\"")],
        &[("cache-control", "no-store")],
        &[
            ("Pragma", "no-cache"),
            ("Last-Modified", "Sun, 06 Nov 1994 08:49:37 GMT"),
        ],
        &[("Set-Cookie", "a=1"), ("Cache-Control", "max-age=60")],
        &[("Vary", "User-Agent")],
        &[
            ("Expires", "0"),
            ("Date", "Sun, 06 Nov 1994 08:49:37 GMT"),
            ("Age", "5"),
        ],
        &[("Content-Type", "text/html")],
    ];
    for case in cases {
        let lower: Vec<(String, String)> = case
            .iter()
            .map(|(k, v)| (k.to_ascii_lowercase(), v.to_string()))
            .collect();
        for status in [200, 404, 500] {
            assert_eq!(
                response_policy_lines(status, case.iter().copied(), false, &cfg(), NOW),
                response_policy(status, &lower, &cfg(), NOW),
                "{:?} {}",
                case,
                status
            );
        }
    }
}

#[test]
fn t49_46_s_maxage_precedence_and_invalid_age_boundaries() {
    let p_smax = response_policy_lines(
        200,
        [("Cache-Control", "max-age=30, s-maxage=120")],
        false,
        &cfg(),
        NOW,
    );
    let p_max = response_policy_lines(200, [("Cache-Control", "max-age=30")], false, &cfg(), NOW);
    assert_eq!(p_smax.unwrap().ttl, Duration::from_secs(120));
    assert_eq!(p_max.unwrap().ttl, Duration::from_secs(30));

    let p_expired_age = response_policy_lines(
        200,
        [("Cache-Control", "max-age=10"), ("Age", "20")],
        false,
        &cfg(),
        NOW,
    );
    assert!(
        p_expired_age
            .map(|p| p.age >= p.ttl.as_secs())
            .unwrap_or(true),
        "Age > max-age must leave zero remaining freshness: {:?}",
        p_expired_age
    );

    let p_bad_expires = response_policy_lines(
        200,
        [("Expires", "not-a-valid-http-date")],
        false,
        &cfg(),
        NOW,
    );
    assert!(p_bad_expires.is_none());
}
