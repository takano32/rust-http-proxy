use super::loader::next_fetch_at;
use super::*;
use std::time::Duration;

/// グローバルな SET / OVERRIDES を触るテストを直列にする
static TEST_LOCK: Mutex<()> = Mutex::new(());

/// T34.64: 取れたら組み直した時刻、失敗なら RETRY 後、取りに行かなければ前のまま。
#[test]
fn the_next_fetch_time_has_three_forms() {
    let day = Duration::from_secs(86_400);
    assert_eq!(next_fetch_at(true, true, 1_000, 1_001, day, 5), 1_000);
    assert_eq!(
        next_fetch_at(false, true, 1_000, 200_000, day, 5),
        200_000 - 86_400 + RETRY.as_secs()
    );
    // 起動直後の時刻が refresh より小さくても溢れない
    assert_eq!(next_fetch_at(false, true, 10, 10, day, 5), RETRY.as_secs());
    assert_eq!(next_fetch_at(false, false, 1_000, 1_001, day, 5), 5);
}

/// T34.64: 対象外が一覧より先、一覧は親ドメインでも当たる。鍵は取らない。
#[test]
fn the_verdict_reads_the_exemptions_before_the_list() {
    let set = parse(
        "0.0.0.0 tracker.example
exact.example.com
",
    );
    let exempt = vec!["*.safe.tracker.example".to_string()];
    assert_eq!(verdict(&set, &exempt, "tracker.example"), Verdict::Listed);
    assert_eq!(
        verdict(&set, &exempt, "cdn.tracker.example"),
        Verdict::Listed
    );
    assert_eq!(
        verdict(&set, &exempt, "x.safe.tracker.example"),
        Verdict::Exempt
    );
    assert_eq!(
        verdict(&set, &exempt, "safe.tracker.example"),
        Verdict::Exempt
    );
    assert_eq!(verdict(&set, &exempt, "example.com"), Verdict::Clear);
    assert_eq!(verdict(&set, &[], "sub.exact.example.com"), Verdict::Listed);
    // 一覧に無いホストでも対象外に合えば Exempt (呼ぶ側は一覧が空でないときだけ呼ぶ)
    assert_eq!(
        verdict(&set, &["other.org".into()], "other.org"),
        Verdict::Exempt
    );
}

#[test]
fn parses_hosts_and_plain_formats() {
    let set = parse(
        "# comment\n127.0.0.1 localhost\n0.0.0.0 ads.example.com # trailing\n0.0.0.0 a.tracker.net b.tracker.net\n::1 ip6-localhost\nplain.example.org\nbad host name\n",
    );
    assert!(set.contains("ads.example.com"));
    assert!(set.contains("a.tracker.net") && set.contains("b.tracker.net"));
    assert!(set.contains("plain.example.org"));
    assert!(!set.contains("localhost") && !set.contains("ip6-localhost"));
    assert_eq!(set.len(), 4);
}

#[test]
fn overrides_win_over_the_list_and_expire() {
    let _g = TEST_LOCK.lock().unwrap();
    set_for_test(Some(parse("0.0.0.0 tracker.example\n")));
    assert_eq!(check("cdn.tracker.example"), Verdict::Listed);
    set_override("tracker.example", false, Duration::from_secs(60));
    assert_eq!(check("cdn.tracker.example"), Verdict::OverrideAllow);
    assert!(!is_blocked("tracker.example"));
    let o = set_override("Fresh.Example.", true, Duration::ZERO);
    assert_eq!(o.host, "fresh.example");
    assert_eq!(o.expires, 0);
    assert_eq!(check("www.fresh.example"), Verdict::OverrideBlock);
    assert!(is_blocked("www.fresh.example"));
    assert_eq!(overrides().len(), 2);
    assert!(clear_override("fresh.example"));
    assert!(!clear_override("fresh.example"));
    // 期限切れは無視される
    overrides::expire_all_for_test();
    assert_eq!(check("cdn.tracker.example"), Verdict::Listed);
    assert!(overrides().is_empty());
    overrides::clear_all();
    set_for_test(None);
}

#[test]
fn matches_exact_and_parent_domains_with_exemptions() {
    let _g = TEST_LOCK.lock().unwrap();
    set_for_test(Some(parse("0.0.0.0 doubleclick.net\nexact.example.com\n")));
    set_exempt_for_test(vec!["*.safe.example.com".into()]);
    assert!(is_blocked("doubleclick.net"));
    assert!(is_blocked("ad.doubleclick.net"));
    assert!(is_blocked("Exact.Example.com."));
    assert!(
        is_blocked("sub.exact.example.com"),
        "child of an entry is blocked too"
    );
    assert!(
        !is_blocked("example.com"),
        "parent of an entry is not blocked"
    );
    assert!(!is_blocked("net"));
    set_for_test(Some(parse("0.0.0.0 safe.example.com\n")));
    assert!(!is_blocked("x.safe.example.com"), "exempt pattern wins");
    assert!(!is_blocked("safe.example.com"));
    set_for_test(None);
    assert!(!is_blocked("doubleclick.net"));
}

/// T45.41: 小文字ホストは `Cow::Borrowed` のまま中間 `String` 確保が起きないこと。
#[test]
fn normalize_host_avoids_allocation_for_lowercase() {
    assert!(matches!(
        normalize_host("ads.example.com."),
        Cow::Borrowed("ads.example.com")
    ));
    assert!(matches!(
        normalize_host("Ads.Example.COM."),
        Cow::Owned(ref s) if s == "ads.example.com"
    ));
}

/// T45.42: `write_atomic` がファイルを原子的に保存・上書きし一時ファイルを残さないこと。
#[test]
fn write_atomic_replaces_target_without_leaving_temp_file() {
    let dir = std::env::temp_dir().join(format!("proxy_bl_atomic_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let target = dir.join("blocklist.txt");
    write_atomic(
        &target,
        "0.0.0.0 first.example
",
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "0.0.0.0 first.example
"
    );
    write_atomic(
        &target,
        "0.0.0.0 second.example
",
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "0.0.0.0 second.example
"
    );
    let tmp = PathBuf::from(format!("{}.tmp.{}", target.display(), std::process::id()));
    assert!(!tmp.exists(), "temporary file must be renamed away");
    let _ = std::fs::remove_dir_all(&dir);
}

/// T46.31: `SET_LEN == 0` 時は `SET` / `EXEMPT` ロックを取らず `Verdict::Clear` を返し、
/// `EXEMPT_LEN == 0` 時は `EXEMPT` ロックを取らずに判定する。
#[test]
fn check_is_lockless_when_disabled_or_no_exemptions() {
    let _g = TEST_LOCK.lock().unwrap();
    overrides::clear_all();
    set_for_test(None);
    set_exempt_for_test(Vec::new());

    // SET と EXEMPT の write lock を握ったまま呼んでもデッドロックしない
    {
        let _w_set = SET.write().unwrap();
        let _w_ex = EXEMPT.write().unwrap();
        assert_eq!(check("ads.example.com"), Verdict::Clear);
    }

    // SET 有効・EXEMPT 0 件なら EXEMPT の write lock を握ったまま判定できる
    set_for_test(Some(parse("0.0.0.0 ads.example.com\n")));
    {
        let _w_ex = EXEMPT.write().unwrap();
        assert_eq!(check("ads.example.com"), Verdict::Listed);
        assert_eq!(check("ok.example.com"), Verdict::Clear);
    }
    set_for_test(None);
}
