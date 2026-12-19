//! `merge` モジュールの単体試験 (T49.21)。

use super::*;
use crate::config::Source;
use std::time::Duration;

fn base() -> Config {
    Config::new("8080", None, None, Duration::from_secs(30)).unwrap()
}

fn live_names(applied: &[&'static str]) -> Vec<&'static str> {
    applied
        .iter()
        .copied()
        .filter(|n| *n != "PROXY_LOG_LEVEL")
        .collect()
}

/// T46.43: 新規・未分類だった全 12+2 項目が必ず「即時反映」か「要再起動」のどちらか一方に
/// 分類され、無言無視が 0 件であることを保証する。さらに `Config` の全フィールドを構造分解して
/// 将来のフィールド追加漏れをコンパイルエラーで検知する。
#[test]
fn all_newly_classified_fields_are_either_live_or_restart_never_ignored() {
    let b = base();
    // Config の全フィールドを列挙 (フィールド追加時にこのテストの更新漏れを防ぐ)
    let Config {
        port: _,
        bind_addrs: _,
        ipv6: _,
        listen_backlog: _,
        acl: _,
        timeout: _,
        min_transfer: _,
        connect_timeout: _,
        connect_negative: _,
        connect_negative_nonweb_strikes: _,
        header_timeout: _,
        he_stagger: _,
        keepalive: _,
        pool_per_host: _,
        pool_total: _,
        park_idle: _,
        park_grace: _,
        malloc_arenas: _,
        malloc_mmap_threshold_kb: _,
        tls_enabled: _,
        tls_verify: _,
        tls_ca_file: _,
        dns_ttl: _,
        dns_negative: _,
        dns_warm: _,
        dns_stale: _,
        dns_timeout: _,
        canary: _,
        canary_secs: _,
        canary_ipv6: _,
        pac_direct: _,
        blocklist_file: _,
        blocklist_url: _,
        blocklist_refresh: _,
        blocklist_exempt: _,
        stats_persist: _,
        snapshot_days: _,
        slo: _,
        lite: _,
        profile_sample_ms: _,
        self_bench: _,
        connect_ports: _,
        allow_local: _,
        tunnel_idle: _,
        max_conns: _,
        max_requests_per_conn: _,
        max_threads: _,
        burst_percent: _,
        burst_at: _,
        cache: _,
        endpoints_readonly: _,
        allow_clients: _,
        max_conns_per_client: _,
        trace_client: _,
        peek_sni: _,
        records: _,
        tcp_keepalive: _,
        sources: _,
        problems: _,
    } = &b;

    type LiveCase = (&'static str, fn(&mut Config));
    let live_cases: Vec<LiveCase> = vec![
        ("connect_negative_nonweb_strikes", |c| {
            c.connect_negative_nonweb_strikes += 1
        }),
        ("park_grace", |c| c.park_grace = Duration::from_millis(12)),
        ("max_requests_per_conn", |c| c.max_requests_per_conn = 500),
        ("burst_percent", |c| {
            c.burst_percent = 65;
            c.refresh_burst_at();
        }),
        ("burst_at", |c| c.burst_at = 42),
        ("peek_sni", |c| c.peek_sni = None),
    ];
    for (name, mutate) in live_cases {
        let mut fresh = base();
        mutate(&mut fresh);
        let (_, applied) = merge_live(&b, &fresh);
        let restart = restart_required(&b, &fresh);
        assert!(
            !live_names(&applied).is_empty(),
            "{name} must be applied live"
        );
        assert!(
            restart.is_empty(),
            "{name} must not also require restart: {restart:?}"
        );
    }

    type RestartCase = (&'static str, &'static str, fn(&mut Config));
    let restart_cases: Vec<RestartCase> = vec![
        ("park_idle", "PROXY_PARK_IDLE", |c| {
            c.park_idle = !c.park_idle
        }),
        ("malloc_arenas", "PROXY_MALLOC_ARENAS", |c| {
            c.malloc_arenas += 1
        }),
        (
            "malloc_mmap_threshold_kb",
            "PROXY_MALLOC_MMAP_THRESHOLD_KB",
            |c| c.malloc_mmap_threshold_kb += 64,
        ),
        ("snapshot_days", "PROXY_SNAPSHOT_DAYS", |c| {
            c.snapshot_days += 1
        }),
        ("slo", "PROXY_SLO", |c| c.slo.connect_p50_ms += 10.0),
        ("lite", "PROXY_PROFILE", |c| c.lite = !c.lite),
        ("profile_sample_ms", "PROXY_PROFILE_SAMPLE_MS", |c| {
            c.profile_sample_ms = 500
        }),
        ("self_bench", "PROXY_SELF_BENCH", |c| {
            c.self_bench = !c.self_bench
        }),
    ];
    for (name, expected_key, mutate) in restart_cases {
        let mut fresh = base();
        mutate(&mut fresh);
        let (_, applied) = merge_live(&b, &fresh);
        let restart = restart_required(&b, &fresh);
        assert_eq!(restart, vec![expected_key], "{name}");
        assert!(
            live_names(&applied).is_empty(),
            "{name} must not be applied live: {applied:?}"
        );
    }
}

/// T46.74: `sources.adopt` は即時反映項目だけ出どころを差し替え、要再起動項目は触らない。
#[test]
fn sources_adopt_updates_live_keys_and_preserves_restart_keys() {
    let old = base();
    let mut fresh = base();
    fresh.park_grace = Duration::from_millis(15);
    fresh
        .sources
        .mark_source("PROXY_PARK_GRACE_MS", Source::EnvFile);
    fresh.port = 9999;
    fresh.sources.mark_source("SERVER_PORT", Source::EnvFile);

    let (next, applied) = merge_live(&old, &fresh);
    assert!(live_names(&applied).contains(&"PROXY_PARK_GRACE_MS"));
    assert_ne!(next.sources.get("PROXY_PARK_GRACE_MS"), Source::Default);
    assert_eq!(next.sources.get("SERVER_PORT"), Source::Default);
    assert_eq!(next.port, old.port);
}

/// T46.74: `PROXY_TIMEOUT_SECS` の短縮に連動して `connect_timeout` / `header_timeout` が
/// まとめて即時反映され、`max_conns` 変更時に `burst_at` も再計算されること。
#[test]
fn coupled_timeouts_and_burst_threshold_recompute_on_merge() {
    let old = base();
    let mut fresh = Config::new("8080", None, None, Duration::from_secs(2)).unwrap();
    fresh.max_conns = 200;
    fresh.burst_percent = 50;
    fresh.refresh_burst_at();

    let (next, applied) = merge_live(&old, &fresh);
    let applied = live_names(&applied);
    assert!(applied.contains(&"PROXY_TIMEOUT_SECS"));
    assert!(applied.contains(&"PROXY_CONNECT_TIMEOUT_SECS"));
    assert!(applied.contains(&"PROXY_HEADER_TIMEOUT_SECS"));
    assert!(applied.contains(&"PROXY_MAX_CONNS"));
    assert_eq!(next.connect_timeout, Duration::from_secs(2));
    assert_eq!(next.header_timeout, Duration::from_secs(2));
    assert_eq!(next.burst_at, 100);
}
