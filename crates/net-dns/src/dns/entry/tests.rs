//! `Entry::look` の単体試験 (T34.55・T44.6)。表 (`TABLE`) にも時計にも触らないので、鍵は握らない。

use super::*;
use std::cell::Cell;
use std::net::Ipv4Addr;

const TTL: Duration = Duration::from_secs(60);
const WINDOW: Duration = Duration::from_secs(3600);
const NEG: Duration = Duration::from_secs(60);
const SERVE: Duration = Duration::from_secs(21_600);

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

/// `at` に答え (127.0.0.1) を得た行。
fn answered(at: Instant) -> Entry {
    let mut e = Entry::empty(at, None);
    e.addrs = vec![IpAddr::V4(Ipv4Addr::LOCALHOST)];
    e
}

fn look(e: &mut Entry, now: Instant) -> Lookup {
    e.look(now, TTL, WINDOW, || NEG, || SERVE)
}

fn is_hit(l: &Lookup) -> bool {
    matches!(l.found, Some(Looked::Hit(_)))
}

#[test]
fn a_hot_name_past_three_quarters_of_the_ttl_asks_for_one_refresh() {
    let t0 = Instant::now();
    let mut e = answered(t0);
    // 3/4 TTL (45 秒) の手前: 当たりで、頼まない
    let l = look(&mut e, t0 + secs(44));
    assert!(is_hit(&l) && !l.ask && !e.refreshing);
    // 3/4 を過ぎた (1 つ前の使用は 2 秒前 = 熱い): 当たりのまま裏に 1 回頼む
    let l = look(&mut e, t0 + secs(46));
    assert!(is_hit(&l) && l.ask && e.refreshing);
    // 旗が立っている間は二重に頼まない
    let l = look(&mut e, t0 + secs(47));
    assert!(is_hit(&l) && !l.ask);
}

#[test]
fn a_name_refreshed_in_the_background_but_unused_for_a_ttl_does_not_ask() {
    let t0 = Instant::now();
    // 裏の引き直しは `resolved_at` だけを進める。1 つ前の使用が TTL より前なら熱くない
    let mut e = answered(t0);
    e.last_used = t0 - secs(100);
    let l = look(&mut e, t0 + secs(50));
    assert!(is_hit(&l) && !l.ask && !e.refreshing);
    // その直後の 2 回目は熱い (1 つ前の使用が 1 秒前) ので頼む
    let l = look(&mut e, t0 + secs(51));
    assert!(is_hit(&l) && l.ask);
}

#[test]
fn a_remembered_failure_prefers_an_old_answer_as_stale() {
    let t0 = Instant::now();
    let mut e = answered(t0);
    let now = t0 + secs(120);
    e.failed_at = Some((now - secs(10), io::ErrorKind::NotFound, "nope".into()));
    let l = look(&mut e, now);
    assert!(
        matches!(l.found, Some(Looked::Stale(_))),
        "古い答えがあれば繋ぐ方"
    );
    assert!(!l.ask);
    // 答えが無ければ覚えている失敗をそのまま返す
    let mut e = Entry::empty(t0, None);
    e.failed_at = Some((now - secs(10), io::ErrorKind::NotFound, "nope".into()));
    match look(&mut e, now).found {
        Some(Looked::Negative(err)) => {
            assert_eq!(err.kind(), io::ErrorKind::NotFound);
            assert_eq!(err.to_string(), "nope");
        }
        _ => panic!("負のキャッシュの当たり"),
    }
}

#[test]
fn an_expired_answer_inside_the_serve_stale_window_is_served_and_asks_once() {
    let t0 = Instant::now();
    let mut e = answered(t0);
    let l = look(&mut e, t0 + secs(600));
    assert!(matches!(l.found, Some(Looked::Served(_))));
    assert!(l.ask && e.refreshing);
    let l = look(&mut e, t0 + secs(601));
    assert!(
        matches!(l.found, Some(Looked::Served(_))) && !l.ask,
        "二重に頼まない"
    );
    // 窓を 0 にすれば同期で引く (= ミス)
    let mut e = answered(t0);
    let l = e.look(t0 + secs(600), TTL, WINDOW, || NEG, || Duration::ZERO);
    assert!(l.found.is_none() && l.miss_kind == MissKind::Expired);
}

#[test]
fn the_miss_kind_is_warm_stale_then_negative_then_expired_then_cold() {
    let t0 = Instant::now();
    let now = t0 + secs(30_000);
    // 負のキャッシュの期限を過ぎた失敗 (= 引き直す) を載せた行で比べる
    let failed = |e: &mut Entry| {
        e.failed_at = Some((now - secs(120), io::ErrorKind::NotFound, "x".into()));
    };
    let mut e = answered(t0);
    e.warm = true;
    failed(&mut e);
    assert_eq!(look(&mut e, now).miss_kind, MissKind::WarmStale);
    let mut e = answered(t0);
    failed(&mut e);
    assert_eq!(look(&mut e, now).miss_kind, MissKind::Negative);
    let mut e = answered(t0);
    assert_eq!(look(&mut e, now).miss_kind, MissKind::Expired);
    let mut e = Entry::empty(t0, Some(true));
    let l = look(&mut e, now);
    assert_eq!(l.miss_kind, MissKind::Cold);
    assert_eq!(l.pref, Some(true), "族の記憶は答えが無くても返す");
    // 当たりなら種類は決めない (既定の cold のまま)
    let mut e = answered(t0);
    e.warm = true;
    let l = look(&mut e, t0 + secs(1));
    assert!(is_hit(&l) && l.miss_kind == MissKind::Cold);
}

#[test]
fn the_second_use_inside_the_window_promotes_an_answered_name() {
    let t0 = Instant::now();
    let mut e = answered(t0);
    let l = look(&mut e, t0 + secs(100));
    assert!(l.promote, "窓の中で 2 回目");
    assert_eq!(e.prev_used, t0);
    assert_eq!(e.last_used, t0 + secs(100));
    // 既に warm・窓 0・窓の外・答えなし は上げない
    let mut e = answered(t0);
    e.warm = true;
    assert!(!look(&mut e, t0 + secs(100)).promote);
    let mut e = answered(t0);
    assert!(
        !e.look(t0 + secs(1), TTL, Duration::ZERO, || NEG, || SERVE)
            .promote
    );
    let mut e = answered(t0);
    assert!(!look(&mut e, t0 + WINDOW + secs(1)).promote);
    let mut e = Entry::empty(t0, None);
    assert!(!look(&mut e, t0 + secs(1)).promote);
}

#[test]
fn warm_requests_count_only_uses_made_while_warm() {
    let t0 = Instant::now();
    let mut e = answered(t0);
    look(&mut e, t0 + secs(1));
    assert_eq!(e.warm_requests, 0);
    e.warm = true;
    look(&mut e, t0 + secs(2));
    look(&mut e, t0 + secs(3));
    assert_eq!(e.warm_requests, 2);
}

#[test]
fn a_hit_reads_neither_the_negative_ttl_nor_the_serve_stale_window() {
    let t0 = Instant::now();
    let (neg, serve) = (Cell::new(0), Cell::new(0));
    let mut e = answered(t0);
    let read = |c: &Cell<u32>, d: Duration| {
        c.set(c.get() + 1);
        d
    };
    let l = e.look(
        t0 + secs(1),
        TTL,
        WINDOW,
        || read(&neg, NEG),
        || read(&serve, SERVE),
    );
    assert!(is_hit(&l));
    assert_eq!((neg.get(), serve.get()), (0, 0), "当たりの経路では読まない");
    let l = e.look(
        t0 + secs(600),
        TTL,
        WINDOW,
        || read(&neg, NEG),
        || read(&serve, SERVE),
    );
    assert!(matches!(l.found, Some(Looked::Served(_))));
    assert_eq!((neg.get(), serve.get()), (1, 1));
}

/// T44.6: 永続的な失敗 (`NXDOMAIN` / `NO_DATA`) は 300 秒、一時的な失敗 (`EAI_AGAIN` / `dns_timeout`) は 60 秒。
#[test]
fn permanent_and_transient_failures_use_separate_negative_ttls() {
    let t0 = Instant::now();
    assert!(is_permanent_failure(
        "failed to lookup address information: Name or service not known"
    ));
    assert!(is_permanent_failure(
        "failed to lookup address information: No address associated with hostname"
    ));
    assert!(is_permanent_failure("Could not resolve host"));
    assert!(!is_permanent_failure(
        "failed to lookup address information: Temporary failure in name resolution"
    ));
    assert!(!is_permanent_failure(
        "dns_timeout: could not resolve host within 10s"
    ));

    // `PROXY_DNS_NEGATIVE_SECS=0` なら永続失敗も覚えない
    assert_eq!(
        effective_negative_ttl(Duration::ZERO, "Name or service not known"),
        Duration::ZERO
    );
    assert_eq!(
        effective_negative_ttl(NEG, "Name or service not known"),
        NEGATIVE_PERMANENT
    );
    assert_eq!(
        effective_negative_ttl(NEG, "Temporary failure in name resolution"),
        NEG
    );

    // 永続失敗は 61 秒後・299 秒後も負のキャッシュに当たり、300 秒で期限切れになる
    let mut perm = Entry::empty(t0, None);
    perm.failed_at = Some((
        t0,
        io::ErrorKind::Other,
        "failed to lookup address information: Name or service not known".into(),
    ));
    assert!(matches!(
        look(&mut perm, t0 + secs(61)).found,
        Some(Looked::Negative(_))
    ));
    assert!(matches!(
        look(&mut perm, t0 + secs(299)).found,
        Some(Looked::Negative(_))
    ));
    let l = look(&mut perm, t0 + secs(300));
    assert!(l.found.is_none() && l.miss_kind == MissKind::Negative);

    // 一時失敗は 59 秒後は当たり、60 秒で期限切れになる
    let mut temp = Entry::empty(t0, None);
    temp.failed_at = Some((
        t0,
        io::ErrorKind::Other,
        "dns_timeout: could not resolve host within 10s".into(),
    ));
    assert!(matches!(
        look(&mut temp, t0 + secs(59)).found,
        Some(Looked::Negative(_))
    ));
    let l = look(&mut temp, t0 + secs(60));
    assert!(l.found.is_none() && l.miss_kind == MissKind::Negative);
}

/// T44.6: 期限切れの負のキャッシュ専用行だけを掃除し、答えのある行や有効な負の行は残す。
#[test]
fn sweep_expired_negatives_reclaims_only_expired_negative_only_entries() {
    let now = Instant::now();
    let mut table = HashMap::new();

    // 1. 期限切れの一時失敗 (61 秒前) -> 掃除対象
    let mut exp_temp = Entry::empty(now - secs(61), None);
    exp_temp.failed_at = Some((
        now - secs(61),
        io::ErrorKind::Other,
        "Temporary failure in name resolution".into(),
    ));
    table.insert("exp-temp.invalid".to_string(), exp_temp);

    // 2. 有効な一時失敗 (30 秒前) -> 残す
    let mut live_temp = Entry::empty(now - secs(30), None);
    live_temp.failed_at = Some((
        now - secs(30),
        io::ErrorKind::Other,
        "Temporary failure in name resolution".into(),
    ));
    table.insert("live-temp.invalid".to_string(), live_temp);

    // 3. 120 秒前の永続失敗 (300 秒未満) -> 残す
    let mut live_perm = Entry::empty(now - secs(120), None);
    live_perm.failed_at = Some((
        now - secs(120),
        io::ErrorKind::Other,
        "Name or service not known".into(),
    ));
    table.insert("live-perm.invalid".to_string(), live_perm);

    // 4. 301 秒前の永続失敗 (300 秒以上) -> 掃除対象
    let mut exp_perm = Entry::empty(now - secs(301), None);
    exp_perm.failed_at = Some((
        now - secs(301),
        io::ErrorKind::Other,
        "No address associated with hostname".into(),
    ));
    table.insert("exp-perm.invalid".to_string(), exp_perm);

    // 5. 古い答えと期限切れの失敗を持つ行 (`addrs` あり) -> 残す
    let mut with_addrs = answered(now - secs(600));
    with_addrs.failed_at = Some((
        now - secs(400),
        io::ErrorKind::Other,
        "Name or service not known".into(),
    ));
    table.insert("with-addrs.example".to_string(), with_addrs);

    // 6. 族の記憶だけの行 (`failed_at` なし) -> 残す
    table.insert(
        "family-only.example".to_string(),
        Entry::empty(now, Some(true)),
    );

    let swept = sweep_expired_negatives_in(&mut table, now, NEG);
    assert_eq!(swept, 2);
    assert!(!table.contains_key("exp-temp.invalid"));
    assert!(!table.contains_key("exp-perm.invalid"));
    assert!(table.contains_key("live-temp.invalid"));
    assert!(table.contains_key("live-perm.invalid"));
    assert!(table.contains_key("with-addrs.example"));
    assert!(table.contains_key("family-only.example"));
}

/// T44.6: `unchanged_streak` に応じて有効 TTL と `refresh_after` が `60s -> 120s -> 240s -> 480s` (上限) で伸びる。
#[test]
fn unchanged_streak_scales_effective_ttl_and_refresh_after_with_cap() {
    assert_eq!(effective_ttl(TTL, 0), secs(60));
    assert_eq!(effective_ttl(TTL, 1), secs(120));
    assert_eq!(effective_ttl(TTL, 2), secs(240));
    assert_eq!(effective_ttl(TTL, 3), secs(480));
    assert_eq!(effective_ttl(TTL, 4), secs(960));
    assert_eq!(effective_ttl(TTL, 5), secs(960));
    assert_eq!(effective_ttl(TTL, u8::MAX), secs(960));

    let t0 = Instant::now();
    let mut e = answered(t0);
    e.unchanged_streak = 2; // 有効 TTL 240 秒、先回り 180 秒
    // 179 秒ではまだ先回りしない
    let l = look(&mut e, t0 + secs(179));
    assert!(is_hit(&l) && !l.ask);
    // 180 秒で先回りを頼む (熱い)
    let l = look(&mut e, t0 + secs(180));
    assert!(is_hit(&l) && l.ask);
    // 239 秒でもまだ当たり (期限切れではない)
    let l = look(&mut e, t0 + secs(239));
    assert!(is_hit(&l));
    // 240 秒で serve-stale
    e.refreshing = false;
    let l = look(&mut e, t0 + secs(240));
    assert!(matches!(l.found, Some(Looked::Served(_))));
}

/// T45.11: `serve_stale` 窓 + 猶予を過ぎた長期未使用エントリを掃除し、`last_win_v6` 記憶を持つ行は
/// `IDLE_MAX` (24 時間) まで保持してから掃除する。`serve_stale` 窓内・warm・refreshing・負の行は残す。
#[test]
fn sweep_idle_entries_reclaims_long_idle_and_keeps_serve_stale_and_family_until_24h() {
    let now = Instant::now();
    let stale_window = secs(21_600); // 6h
    let mut table = HashMap::new();

    // 1. serve_stale 窓内 (5h 前解決・5h 未使用) -> 残す
    let mut within_stale = answered(now - secs(5 * 3600));
    within_stale.last_used = now - secs(5 * 3600);
    table.insert("within-stale.example".to_string(), within_stale);

    // 2. serve_stale 超過 (7h 前解決) だが猶予内 (idle 7h < 8h) -> 残す
    let mut in_grace = answered(now - secs(7 * 3600));
    in_grace.last_used = now - secs(7 * 3600);
    table.insert("in-grace.example".to_string(), in_grace);

    // 3. serve_stale + 猶予超過 (9h 未使用)・族の記憶なし -> 掃除対象
    let mut old_no_v6 = answered(now - secs(9 * 3600));
    old_no_v6.last_used = now - secs(9 * 3600);
    table.insert("old-no-v6.example".to_string(), old_no_v6);

    // 4. 12h 未使用だが `last_win_v6` 記憶あり (24h 未満) -> 残す
    let mut mid_with_v6 = answered(now - secs(12 * 3600));
    mid_with_v6.last_used = now - secs(12 * 3600);
    mid_with_v6.last_win_v6 = Some(false);
    table.insert("mid-with-v6.example".to_string(), mid_with_v6);

    // 5. 25h 未使用で `last_win_v6` 記憶あり (24h 超過) -> 掃除対象
    let mut very_old_v6 = answered(now - secs(25 * 3600));
    very_old_v6.last_used = now - secs(25 * 3600);
    very_old_v6.last_win_v6 = Some(true);
    table.insert("very-old-v6.example".to_string(), very_old_v6);

    // 6. 族の記憶のみの行: 12h は残し、25h は掃除
    let mut fam_mid = Entry::empty(now - secs(12 * 3600), Some(true));
    fam_mid.last_used = now - secs(12 * 3600);
    table.insert("fam-mid.example".to_string(), fam_mid);

    let mut fam_old = Entry::empty(now - secs(25 * 3600), Some(false));
    fam_old.last_used = now - secs(25 * 3600);
    table.insert("fam-old.example".to_string(), fam_old);

    // 7. warm / refreshing の行は古くても残す
    let mut warm_old = answered(now - secs(30 * 3600));
    warm_old.last_used = now - secs(30 * 3600);
    warm_old.warm = true;
    table.insert("warm-old.example".to_string(), warm_old);

    let mut ref_old = answered(now - secs(30 * 3600));
    ref_old.last_used = now - secs(30 * 3600);
    ref_old.refreshing = true;
    table.insert("ref-old.example".to_string(), ref_old);

    // 8. 負のキャッシュ専用行は `sweep_expired_negatives_in` の責務なので触らない
    let mut neg_old = Entry::empty(now - secs(30 * 3600), None);
    neg_old.last_used = now - secs(30 * 3600);
    neg_old.failed_at = Some((now - secs(30 * 3600), io::ErrorKind::Other, "err".into()));
    table.insert("neg-old.invalid".to_string(), neg_old);

    let swept = sweep_idle_entries_in(&mut table, now, stale_window);
    assert_eq!(swept, 3);
    assert!(!table.contains_key("old-no-v6.example"));
    assert!(!table.contains_key("very-old-v6.example"));
    assert!(!table.contains_key("fam-old.example"));
    assert!(table.contains_key("within-stale.example"));
    assert!(table.contains_key("in-grace.example"));
    assert!(table.contains_key("mid-with-v6.example"));
    assert!(table.contains_key("fam-mid.example"));
    assert!(table.contains_key("warm-old.example"));
    assert!(table.contains_key("ref-old.example"));
    assert!(table.contains_key("neg-old.invalid"));
}

/// T45.11: 表満杯時の追い出し (`evict_oldest_in`) は、答えの無い行 → `serve_stale` 超過行 → 有効行の順に落とす。
#[test]
fn evict_oldest_in_prioritizes_empty_then_past_serve_stale_then_active() {
    let now = Instant::now();
    let stale_window = secs(21_600);
    let mut table = HashMap::new();

    // 答えの無い行 (新しくても最優先で落ちる)
    table.insert(
        "empty.invalid".to_string(),
        Entry::empty(now - secs(10), None),
    );

    // serve_stale 超過行 (答えはあるが 7h 前)
    let mut past_stale = answered(now - secs(7 * 3600));
    past_stale.last_used = now - secs(100);
    table.insert("past-stale.example".to_string(), past_stale);

    // 有効行 (last_used がもっと古くても serve_stale 内なので最後に残る)
    let mut active = answered(now - secs(1000));
    active.last_used = now - secs(500);
    table.insert("active.example".to_string(), active);

    evict_oldest_in(&mut table, now, stale_window);
    assert!(!table.contains_key("empty.invalid"), "1 回目は答えの無い行");

    evict_oldest_in(&mut table, now, stale_window);
    assert!(
        !table.contains_key("past-stale.example"),
        "2 回目は serve_stale 超過行"
    );
    assert!(table.contains_key("active.example"), "有効行が残る");
}
