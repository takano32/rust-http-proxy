//! `/metrics` のうちホスト別・接続元別の表。
//!
//! T34.27 で `prom.rs` の `render` から割った。行を動かしただけで、出す順も文面も変えていない。

use super::*;
use crate::metrics::HostStats;

/// ホスト別の数え物 (上位 100。`host_*_total`)。
pub(super) fn host_metrics(out: &mut String, hosts: &[(String, HostStats)]) {
    header(
        out,
        "host_requests_total",
        "counter",
        "Requests per origin host",
    );
    header(
        out,
        "host_hits_total",
        "counter",
        "Cache hits per origin host",
    );
    header(
        out,
        "host_misses_total",
        "counter",
        "Cache misses per origin host",
    );
    header(
        out,
        "host_bypass_total",
        "counter",
        "Uncacheable requests per origin host",
    );
    header(
        out,
        "host_errors_total",
        "counter",
        "5xx/502 responses per origin host",
    );
    header(out, "host_bytes_total", "counter", "Bytes per origin host");
    for (host, s) in hosts {
        let h = Escaped(host);
        line_args(
            out,
            "host_requests_total",
            format_args!("host=\"{}\"", h),
            s.requests,
        );
        line_args(
            out,
            "host_hits_total",
            format_args!("host=\"{}\"", h),
            s.hits,
        );
        line_args(
            out,
            "host_misses_total",
            format_args!("host=\"{}\"", h),
            s.misses,
        );
        line_args(
            out,
            "host_bypass_total",
            format_args!("host=\"{}\"", h),
            s.bypass,
        );
        line_args(
            out,
            "host_errors_total",
            format_args!("host=\"{}\"", h),
            s.errors,
        );
        line_args(
            out,
            "host_bytes_total",
            format_args!("host=\"{}\"", h),
            s.bytes,
        );
    }
    header(
        out,
        "host_blocked_total",
        "counter",
        "Requests refused by the ACL or blocklist per host",
    );
    for (host, s) in hosts {
        if s.blocked > 0 {
            line_args(
                out,
                "host_blocked_total",
                format_args!("host=\"{}\"", Escaped(host)),
                s.blocked,
            );
        }
    }
}

/// 接続元別の数え物 (上位 100。`client_*_total`)。
pub(super) fn client_metrics(out: &mut String, clients: &[(String, [u64; 3])]) {
    header(
        out,
        "client_requests_total",
        "counter",
        "Requests per client address",
    );
    header(
        out,
        "client_bytes_total",
        "counter",
        "Bytes per client address",
    );
    header(
        out,
        "client_blocked_total",
        "counter",
        "Refused requests per client address",
    );
    for (client, [requests, bytes, blocked]) in clients {
        let c = Escaped(client);
        line_args(
            out,
            "client_requests_total",
            format_args!("client=\"{}\"", c),
            requests,
        );
        line_args(
            out,
            "client_bytes_total",
            format_args!("client=\"{}\"", c),
            bytes,
        );
        line_args(
            out,
            "client_blocked_total",
            format_args!("client=\"{}\"", c),
            blocked,
        );
    }
}

/// [`crate::metrics::LATENCY_BOUNDS_MS`] に対応する秒文字列表記 (`+Inf` 含む。T45.67)。
pub(super) const LATENCY_LE_LABELS: [&str; crate::metrics::LATENCY_BOUNDS_MS.len() + 1] = [
    "0.001", "0.002", "0.003", "0.004", "0.006", "0.009", "0.013", "0.02", "0.03", "0.045",
    "0.065", "0.095", "0.14", "0.21", "0.315", "0.47", "0.7", "1", "1.5", "2.2", "3.3", "5", "7.5",
    "10", "+Inf",
];

/// ホスト別の応答時間のヒストグラム (上位 50。`host_request_duration_seconds`)。
pub(super) fn host_duration_metrics(out: &mut String, hosts: &[(String, HostStats)]) {
    header(
        out,
        "host_request_duration_seconds",
        "histogram",
        "Response time per origin host (CONNECT: time to establish the tunnel)",
    );
    // 区間が 10 段から 24 段になったので、**ヒストグラムは上位 50 ホストまで**にする
    // (`/status` の `hosts[]` と同じ数)。100 ホスト全部だと上限まで埋まったとき
    // `/metrics` が 389 KiB になり、400 KiB の予算に 1 KiB しか残らなかった (実測)。
    // 数え上げ (`host_requests_total` など) はこれまでどおり上位 100 ホスト
    for (host, s) in hosts.iter().take(50) {
        if s.timed == 0 {
            continue;
        }
        let h = Escaped(host);
        let mut cum = 0u64;
        for (&le, n) in LATENCY_LE_LABELS.iter().zip(s.buckets.iter()) {
            cum += n;
            let _ = writeln!(
                out,
                "sorahost_host_request_duration_seconds_bucket{{host=\"{}\",le=\"{}\"}} {}",
                h, le, cum
            );
        }
        let _ = writeln!(
            out,
            "sorahost_host_request_duration_seconds_sum{{host=\"{}\"}} {}",
            h,
            s.duration_ms_sum as f64 / 1000.0
        );
        let _ = writeln!(
            out,
            "sorahost_host_request_duration_seconds_count{{host=\"{}\"}} {}",
            h, s.timed
        );
    }
}
