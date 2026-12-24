use super::*;

fn guard() -> std::sync::MutexGuard<'static, ()> {
    let g = TEST_LOCK.locked();
    clear();
    g
}

#[test]
fn the_newest_event_comes_first() {
    let _g = guard();
    push(EventKind::Start, "first");
    push(EventKind::Reload, "second");
    let (events, total) = select(0, 10);
    assert_eq!(total, 2);
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].text, "second");
    assert_eq!(events[0].kind, EventKind::Reload);
    assert_eq!(events[1].text, "first");
}

#[test]
fn the_ring_keeps_the_last_512_and_counts_the_rest() {
    let _g = guard();
    for i in 0..MAX_EVENTS + 100 {
        push(EventKind::Reload, &format!("n{}", i));
    }
    assert_eq!(len(), MAX_EVENTS);
    let (events, total) = select(0, MAX_EVENTS * 2);
    assert_eq!(total, (MAX_EVENTS + 100) as u64);
    assert_eq!(events.len(), MAX_EVENTS);
    assert_eq!(events[0].text, format!("n{}", MAX_EVENTS + 99));
    assert_eq!(events[MAX_EVENTS - 1].text, "n100");
}

#[test]
fn n_and_since_narrow_the_answer() {
    let _g = guard();
    push(EventKind::Start, "old");
    let mut r = RING.locked();
    r.newest_mut(0).at = 1000;
    drop(r);
    push(EventKind::Reload, "new");
    let now = crate::cache::now_epoch();
    let (events, _) = select(now, 10);
    assert_eq!(events.len(), 1, "since で古い 1 件が落ちる");
    assert_eq!(events[0].text, "new");
    let (events, _) = select(0, 1);
    assert_eq!(events.len(), 1, "n で 1 件に絞れる");
    assert_eq!(events[0].text, "new");
    assert!(select(now + 3600, 10).0.is_empty(), "先の時刻なら 0 件");
}

#[test]
fn the_text_is_clipped_to_128_bytes() {
    let _g = guard();
    push(EventKind::Reload, &"あ".repeat(100));
    let (events, _) = select(0, 1);
    assert!(
        events[0].text.len() <= MAX_TEXT,
        "{} B",
        events[0].text.len()
    );
    assert!(events[0].text.ends_with('…'));
}

#[test]
fn the_twelve_kinds_have_distinct_names() {
    let mut names: Vec<&str> = KINDS.iter().map(|k| k.name()).collect();
    assert_eq!(names.len(), 12);
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), 12, "名前が重なっている");
}

/// 永続化の符号 ([`KINDS`] の添字。T14.9) は**前の版から動かさない**。
/// 12 種目を足したときに 0〜10 がずれていないことを、ここで押さえる。
#[test]
fn the_codes_of_the_old_kinds_never_move() {
    for (want, kind) in [
        (0, EventKind::Start),
        (1, EventKind::Reload),
        (2, EventKind::Blocklist),
        (3, EventKind::Ipv6),
        (4, EventKind::Pressure),
        (5, EventKind::Ballast),
        (6, EventKind::StateFile),
        (7, EventKind::Evict),
        (8, EventKind::Emfile),
        (9, EventKind::Shutdown),
        (10, EventKind::Anomaly),
        (11, EventKind::NewClient),
    ] {
        assert_eq!(kind.code(), want, "{} の符号が動いた", kind.name());
        assert_eq!(EventKind::from_code(want), kind);
    }
}

#[test]
fn once_per_hour_lets_the_first_one_through_only() {
    static SLOT: AtomicU64 = AtomicU64::new(u64::MAX);
    assert!(once_per_hour(&SLOT), "最初の 1 回は通る");
    assert!(!once_per_hour(&SLOT), "同じ時間は通さない");
    SLOT.store(0, Ordering::Relaxed);
    assert!(once_per_hour(&SLOT), "時間が変われば通る");
}

/// 2 つの時間で 1 回ずつ通る (時刻を注入する。T34.53)。時計が戻っても「違う時間」なら通す。
#[test]
fn once_per_hour_at_lets_one_through_per_hour() {
    let slot = AtomicU64::new(u64::MAX);
    assert!(once_per_hour_at(&slot, 500_000));
    assert!(!once_per_hour_at(&slot, 500_000), "同じ時間の 2 回目");
    assert!(once_per_hour_at(&slot, 500_001), "次の時間の 1 回目");
    assert!(!once_per_hour_at(&slot, 500_001));
    assert!(
        once_per_hour_at(&slot, 500_000),
        "前の時間に戻っても違う時間"
    );
    assert_eq!(slot.load(Ordering::Relaxed), 500_000);
}

#[test]
fn the_json_escapes_quotes_and_keeps_the_arrow() {
    let e = Event {
        at: 1789251465,
        kind: EventKind::Reload,
        text: "PROXY_TIMEOUT_SECS 30 -> 10 \"x\"".to_string(),
    };
    assert_eq!(
        e.to_json(),
        "{\"at\":1789251465,\"kind\":\"reload\",\"text\":\"PROXY_TIMEOUT_SECS 30 -> 10 \\\"x\\\"\"}"
    );
}

#[test]
fn a_change_is_written_once_per_edge() {
    let _g = guard();
    let state = AtomicU8::new(0);
    assert!(!on_change(&state, false, EventKind::Ipv6, || "no".to_string()));
    assert!(on_change(&state, true, EventKind::Ipv6, || "on".to_string()));
    assert!(!on_change(&state, true, EventKind::Ipv6, || {
        panic!("変わっていないのに説明を組んだ")
    }));
    assert!(on_change(&state, false, EventKind::Ipv6, || "off".to_string()));
    let (events, _) = select(0, 10);
    assert_eq!(events.len(), 2, "変わり目の数だけ");
    assert_eq!(events[0].text, "off");
    assert_eq!(events[1].text, "on");
    assert_eq!(events[0].kind, EventKind::Ipv6);
}

#[test]
fn the_ballast_is_written_only_when_it_moves_64_mib() {
    let _g = guard();
    let state = AtomicU64::new(0);
    let mib = 1024 * 1024;
    assert!(!on_ballast(&state, 32 * mib, 0), "幅に満たない");
    assert!(on_ballast(&state, 64 * mib, 0), "64 MiB で 1 件");
    assert!(
        !on_ballast(&state, 64 * mib, 32 * mib),
        "そこから 32 MiB は幅の中"
    );
    assert!(on_ballast(&state, 0, 0), "返したときも 1 件");
    let (events, _) = select(0, 10);
    assert_eq!(events.len(), 2);
    assert_eq!(
        events[1].text,
        "ballast +64 MiB -> 64 MiB (memory 64 MiB, disk 0 MiB)"
    );
    assert_eq!(
        events[0].text,
        "ballast -64 MiB -> 0 MiB (memory 0 MiB, disk 0 MiB)"
    );
    assert_eq!(events[0].kind, EventKind::Ballast);
}

/// 静かな (圧迫も IPv6 の負けもバラストも無い) プロセスでは 1 件も書かない。
#[test]
fn polling_a_quiet_process_writes_nothing() {
    let _g = guard();
    let cache = crate::cache::Cache::new(proxy_cache::config::CacheConfig {
        enabled: false,
        ..Default::default()
    });
    poll(&cache);
    poll(&cache);
    assert!(is_empty(), "静かなときは 1 件も書かない");
}

#[test]
fn a_full_ring_fits_in_96_kib() {
    let _g = guard();
    for i in 0..MAX_EVENTS {
        push(EventKind::Blocklist, &format!("{}{}", "x".repeat(120), i));
    }
    let (events, _) = select(0, MAX_EVENTS);
    let bytes: usize = events.iter().map(|e| e.to_json().len() + 1).sum();
    assert!(bytes <= 96 * 1024, "{} B", bytes);
}

/// T54.2: 緊急退避の `pressure` が連続しても 1 時間に 1 件までに抑えられ、起動 `start` が残る。
#[test]
fn t54_2_emergency_pressure_is_rate_limited_to_preserve_lifecycle_events() {
    let _g = guard();
    push(EventKind::Start, "boot v0.54.90");
    let slot = AtomicU64::new(u64::MAX);
    let mut written = 0usize;
    for _ in 0..600 {
        if note_emergency_pressure_at(&slot, 500_000, "emergency flush (cgroup 92%)") {
            written += 1;
        }
    }
    assert_eq!(written, 1, "同一時間内は 1 件だけに畳み込まれる");
    assert!(note_emergency_pressure_at(
        &slot,
        500_001,
        "emergency flush (cgroup 93%)"
    ));
    let (events, _) = select(0, 10);
    assert_eq!(events.len(), 3);
    assert!(
        events
            .iter()
            .any(|e| e.kind == EventKind::Start && e.text == "boot v0.54.90"),
        "起動 start イベントがリングに残る"
    );
}
