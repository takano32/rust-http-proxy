//! `/metrics` のうちプロセス全体の数え物 (名前解決・IPv6・ブロックリスト・要求・オリジン・確立・canary・ロック・エラー)。
//!
//! T34.27 で `prom.rs` の `render` から割った。行を動かしただけで、出す順も文面も変えていない。

use super::*;
use crate::metrics::Interval;

/// 名前解決の数え物 (`dns_lookups_total`・`warm_names`)。
pub(super) fn dns_metrics(out: &mut String) {
    header(
        out,
        "dns_lookups_total",
        "counter",
        "Name resolutions by result (hit = served from the DNS cache, refresh = re-resolved in the background)",
    );
    let [hits, misses, stale, negative, refresh] = crate::dns::counters();
    line(out, "dns_lookups_total", "result=\"hit\"", hits);
    line(out, "dns_lookups_total", "result=\"miss\"", misses);
    line(out, "dns_lookups_total", "result=\"stale\"", stale);
    line(out, "dns_lookups_total", "result=\"negative\"", negative);
    // 期限前に裏で引き直した回数 (T13.1)。利用者は待っていないので `miss` とは別系列
    line(out, "dns_lookups_total", "result=\"refresh\"", refresh);
    // keep-warm で裏から引き直し続けている名前の数 (T14.1)。
    // `PROXY_DNS_WARM_SECS=0` (keep-warm を止めた) と `--lite` では 0
    header(
        out,
        "warm_names",
        "gauge",
        "Names kept warm by background re-resolution (PROXY_DNS_WARM_SECS)",
    );
    line(out, "warm_names", "", crate::dns::warm_count());
}

/// Happy Eyeballs の族ごとの勝敗 (`ipv6_*`) と、確立の時間切れの表 (`connect_negative_*`。T36.8)。
pub(super) fn ipv6_metrics(out: &mut String) {
    // Happy Eyeballs の族ごとの勝敗 (T12.1)。`v4_first` は `/status` に出す
    header(
        out,
        "ipv6_attempts_total",
        "counter",
        "Connections where an IPv6 candidate was tried (Happy Eyeballs)",
    );
    let [attempts, wins, losses] = crate::net::ipv6_counters();
    line(out, "ipv6_attempts_total", "", attempts);
    header(
        out,
        "ipv6_wins_total",
        "counter",
        "Connections established by the IPv6 candidate",
    );
    line(out, "ipv6_wins_total", "", wins);
    header(
        out,
        "ipv6_losses_total",
        "counter",
        "Connections where IPv6 was tried but IPv4 established first",
    );
    line(out, "ipv6_losses_total", "", losses);
    // 続けて時間切れになった宛先を待たずに断る表 (T36.8。`PROXY_CONNECT_NEGATIVE_SECS`)
    let [entries, skipped] = crate::net::connect_negative_counters();
    header(
        out,
        "connect_negative_entries",
        "gauge",
        "Targets remembered after connect timeouts (PROXY_CONNECT_NEGATIVE_SECS)",
    );
    line(out, "connect_negative_entries", "", entries);
    header(
        out,
        "connect_negative_skipped_total",
        "counter",
        "Connects refused with 504 without trying, after the target timed out twice in a row",
    );
    line(out, "connect_negative_skipped_total", "", skipped);
}

/// ブロックリスト (`blocklist_*`)。
pub(super) fn blocklist_metrics(out: &mut String) {
    header(
        out,
        "blocklist_entries",
        "gauge",
        "Domains in the blocklist",
    );
    line(out, "blocklist_entries", "", crate::blocklist::len());
    header(
        out,
        "blocklist_blocked_total",
        "counter",
        "Requests refused because the host is on the blocklist",
    );
    line(
        out,
        "blocklist_blocked_total",
        "",
        crate::blocklist::blocked_total(),
    );
}

/// 要求と接続とスレッドの数、断った数 (`requests_total` 〜 `silent_closes_total`)。
pub(super) fn request_metrics(out: &mut String, m: &Metrics, conc: Concurrency) {
    header(out, "requests_total", "counter", "Requests received");
    line(
        out,
        "requests_total",
        "",
        m.total_requests.load(Ordering::Relaxed),
    );
    header(
        out,
        "active_connections",
        "gauge",
        "Open client connections",
    );
    line(
        out,
        "active_connections",
        "",
        m.active_connections.load(Ordering::Relaxed),
    );
    // 上限といまのスレッドの数 (`/status` に出しているのと同じ値。T11.5)。
    // `auto` で決まった上限を、起動ログを見なくても監視側から確かめられるようにするためのもの
    header(
        out,
        "max_connections",
        "gauge",
        "Client connection limit (PROXY_MAX_CONNS after auto sizing; 0 = unlimited)",
    );
    line(out, "max_connections", "", conc.max_conns);
    header(
        out,
        "max_threads",
        "gauge",
        "Connection thread limit (PROXY_MAX_THREADS after auto sizing; 0 = unlimited)",
    );
    line(out, "max_threads", "", conc.max_threads);
    // 接続スレッドの数はラベル付きの 1 系列にそろえた (T11.5 の候補 → T12.4)。
    // **旧名 (`sorahost_live_threads` / `sorahost_idle_threads`) も出し続ける** (はじめは 1 版だけのつもりだった。T28.23 で残すと決めた)
    // ので、監視側は次の版までに `sorahost_threads{state=...}` へ移せる
    header(
        out,
        "threads",
        "gauge",
        "Connection threads by state (replaces sorahost_live_threads / sorahost_idle_threads)",
    );
    line(out, "threads", "state=\"live\"", conc.live_threads);
    line(out, "threads", "state=\"idle\"", conc.idle_threads);
    header(
        out,
        "live_threads",
        "gauge",
        "Connection threads alive (deprecated: use sorahost_threads{state=\"live\"})",
    );
    line(out, "live_threads", "", conc.live_threads);
    header(
        out,
        "idle_threads",
        "gauge",
        "Connection threads waiting for work (deprecated: use sorahost_threads{state=\"idle\"})",
    );
    line(out, "idle_threads", "", conc.idle_threads);
    // プロセス全体の数え物 (接続スレッドとは別。`/proc` を読むのはこのパスだけ。T12.4)
    if let Some(n) = crate::sysinfo::process_threads() {
        header(
            out,
            "process_threads",
            "gauge",
            "Threads in the process (including the watcher, history and connect-attempt threads)",
        );
        line(out, "process_threads", "", n);
    }
    if let Some((fds, max_fds)) = crate::sysinfo::process_fds() {
        header(out, "fds", "gauge", "Open file descriptors");
        line(out, "fds", "", fds);
        header(
            out,
            "max_fds",
            "gauge",
            "File descriptor limit (RLIMIT_NOFILE soft)",
        );
        line(out, "max_fds", "", max_fds);
    }
    header(
        out,
        "queued_jobs",
        "gauge",
        "Jobs waiting because the connection thread limit was reached",
    );
    line(out, "queued_jobs", "", conc.queued_jobs);
    header(
        out,
        "rejected_overload_total",
        "counter",
        "Connections refused with 503 because PROXY_MAX_CONNS was reached",
    );
    line(
        out,
        "rejected_overload_total",
        "",
        m.rejected_overload.load(Ordering::Relaxed),
    );
    header(
        out,
        "evicted_idle_total",
        "counter",
        "Idle CONNECT tunnels closed to make room when PROXY_MAX_CONNS was reached",
    );
    line(
        out,
        "evicted_idle_total",
        "",
        m.evicted_idle.load(Ordering::Relaxed),
    );
    header(
        out,
        "rejected_client_acl_total",
        "counter",
        "Connections closed right after accept because the peer is not in PROXY_ALLOW_CLIENTS",
    );
    line(
        out,
        "rejected_client_acl_total",
        "",
        m.rejected_client_acl.load(Ordering::Relaxed),
    );
    header(
        out,
        "rejected_per_client_total",
        "counter",
        "Connections refused with 503 because the peer was over PROXY_MAX_CONNS_PER_CLIENT",
    );
    line(
        out,
        "rejected_per_client_total",
        "",
        m.rejected_per_client.load(Ordering::Relaxed),
    );
    // 読めずに断った要求の理由別 (T14.28)。10 種で固定なので系列は 10 本きり
    header(
        out,
        "rejected_requests_total",
        "counter",
        "Requests refused before proxying them, by reason (400, 414 or 431)",
    );
    for (i, name) in crate::metrics::BAD_REQUEST_REASON_NAMES.iter().enumerate() {
        line_args(
            out,
            "rejected_requests_total",
            format_args!("reason=\"{}\"", name),
            m.rejected_requests[i].load(Ordering::Relaxed),
        );
    }
    // 1 バイトも来ないまま締め切りを過ぎ、408 を返さずに閉じた接続 (先張りの接続。T33.0)
    header(
        out,
        "silent_closes_total",
        "counter",
        "Connections closed without a 408 because not a byte arrived within PROXY_HEADER_TIMEOUT_SECS",
    );
    line(
        out,
        "silent_closes_total",
        "",
        m.silent_closes.load(Ordering::Relaxed),
    );
    header(
        out,
        "sni_ip_literals_total",
        "counter",
        "TLS ClientHellos carrying an IP literal in SNI (RFC 6066 violation)",
    );
    line(
        out,
        "sni_ip_literals_total",
        "",
        m.sni_ip_literals.load(Ordering::Relaxed),
    );
}

#[path = "process_extra.rs"]
mod extra;
pub(super) use extra::{
    canary_metrics, connect_metrics, error_metrics, lock_metrics, origin_metrics,
};
