//! `/metrics` の origin・connect・canary・lock・error 指標出力 (T49.29)。

use super::*;

/// 流した量とオリジンへの接続 (`bytes_forwarded_total`・`origin_connections_total`)。
pub(crate) fn origin_metrics(out: &mut String, m: &Metrics) {
    header(
        out,
        "bytes_forwarded_total",
        "counter",
        "Bytes sent to clients and origins",
    );
    line(
        out,
        "bytes_forwarded_total",
        "",
        m.bytes_forwarded.load(Ordering::Relaxed),
    );
    header(
        out,
        "origin_connections_total",
        "counter",
        "Origin connections by state",
    );
    line(
        out,
        "origin_connections_total",
        "state=\"new\"",
        m.origin_new.load(Ordering::Relaxed),
    );
    line(
        out,
        "origin_connections_total",
        "state=\"reused\"",
        m.origin_reused.load(Ordering::Relaxed),
    );
    let pool = crate::metrics::origin_pool_stats();
    header(
        out,
        "origin_pool_hit_ratio",
        "gauge",
        "Origin connection pool hit ratio (hits / (hits + misses))",
    );
    line(
        out,
        "origin_pool_hit_ratio",
        "",
        format_args!("{:.4}", pool.hit_ratio()),
    );
    header(
        out,
        "origin_pool_discards_total",
        "counter",
        "Pooled origin connections discarded by reason",
    );
    line(
        out,
        "origin_pool_discards_total",
        "reason=\"expired\"",
        pool.discard_expired,
    );
    line(
        out,
        "origin_pool_discards_total",
        "reason=\"peer_closed\"",
        pool.discard_peer_closed,
    );
    line(
        out,
        "origin_pool_discards_total",
        "reason=\"stray_bytes\"",
        pool.discard_stray_bytes,
    );
    line(
        out,
        "origin_pool_discards_total",
        "reason=\"io_error\"",
        pool.discard_io_error,
    );
    line(
        out,
        "origin_pool_discards_total",
        "reason=\"evicted\"",
        pool.discard_evicted,
    );
}

/// CONNECT の確立・名前解決・カーネルの RTT (`connect_seconds`・`dns_seconds`・`rtt_seconds`)。
pub(crate) fn connect_metrics(out: &mut String, m: &Metrics, totals: &Interval) {
    // CONNECT 確立の全体のヒストグラム (Phase 13 が最初に見る数字。T12.4)。
    // ホスト別の `sorahost_host_request_duration_seconds` と違い、**区間は 12 段**で
    // 履歴 (`/history`) と同じ刻み。合計は起動からの累計
    header(
        out,
        "connect_seconds",
        "histogram",
        "Time to establish a CONNECT tunnel (name resolution + TCP)",
    );
    window_histogram(out, "connect_seconds", "", &totals.connect);
    // 名前解決のミス 1 回の値段 (デプロイ先ではミス率 26%。Phase 13 の候補 1 の分子)
    let (dns_us, dns_misses) = crate::dns::resolve_cost_total();
    header(
        out,
        "dns_seconds",
        "summary",
        "Time spent in getaddrinfo (cache misses only)",
    );
    let _ = writeln!(out, "sorahost_dns_seconds_sum {}", dns_us as f64 / 1e6);
    let _ = writeln!(out, "sorahost_dns_seconds_count {}", dns_misses);
    // カーネルの平滑化 RTT (`TCP_INFO`。T14.5)。標本は**接続 1 本の終わりに 1 つ**で、
    // **ホスト別は出さない** (系列が増えすぎる)。利用者側 (`client`) と
    // オリジン側 (`origin`) を分けると「物理」と「自分」が切り分けられる
    header(
        out,
        "rtt_seconds",
        "summary",
        "Smoothed kernel RTT (TCP_INFO), sampled once per closed connection",
    );
    let rtt = m.rtt_totals();
    for (side, (us_sum, count)) in [
        ("client", rtt[crate::recent::CLIENT_SIDE]),
        ("origin", rtt[crate::recent::ORIGIN_SIDE]),
    ] {
        let _ = writeln!(
            out,
            "sorahost_rtt_seconds_sum{{side=\"{}\"}} {}",
            side,
            us_sum as f64 / 1e6
        );
        let _ = writeln!(
            out,
            "sorahost_rtt_seconds_count{{side=\"{}\"}} {}",
            side, count
        );
    }
}

/// canary の最後の 1 回 (`canary_seconds`)。
pub(crate) fn canary_metrics(out: &mut String) {
    // canary (T14.10): 利用者の要求が無い時間帯も測っている**最後の 1 回**。
    // まだ 1 回も回っていない (`off`、起動直後、履歴スレッドが無い) ときは 1 行も出さない
    // — 0 秒を出すと「一瞬で繋がった」と読めてしまう
    if let Some(p) = crate::canary::last() {
        header(
            out,
            "canary_seconds",
            "gauge",
            "Last canary probe to the busiest CONNECT target (no TLS, no request)",
        );
        line(
            out,
            "canary_seconds",
            "stage=\"dns\"",
            p.dns_ms as f64 / 1000.0,
        );
        line(
            out,
            "canary_seconds",
            "stage=\"connect\"",
            p.connect_ms as f64 / 1000.0,
        );
        // IPv6 側だけの 1 本 (T14.37)。**繋がらなかった回は 1 行も出さない**
        // (0 秒を出すと「一瞬で繋がった」と読めてしまう。`stage="ipv6_connect"` が
        // 消えていること自体が「コンテナの IPv6 が死んでいる」の印)
        if let Some(v6) = p.ipv6_connect_ms {
            line(
                out,
                "canary_seconds",
                "stage=\"ipv6_connect\"",
                v6 as f64 / 1000.0,
            );
        }
    }
}

/// ロックの取り合い (`lock_contention_total`)。
pub(crate) fn lock_metrics(out: &mut String) {
    // ロックの取り合い (T14.3)。`try_lock` が失敗した = **本当に待たされた**回数の
    // 累計で、4 つのロックは別々のクレート (統計 / 名前解決 / 預かり所 / ワーカー) に居る
    header(
        out,
        "lock_contention_total",
        "counter",
        "Times a shared lock was already held when a thread took it (try_lock failed)",
    );
    for (lock, n) in crate::sync::LOCK_NAMES
        .iter()
        .zip(crate::sync::lock_contended())
    {
        line_args(
            out,
            "lock_contention_total",
            format_args!("lock=\"{}\"", lock),
            n,
        );
    }
}

/// エラーの原因 (`errors_total`。8 つの原因と名前解決の内訳)。
pub(crate) fn error_metrics(out: &mut String, m: &Metrics, totals: &Interval) {
    // エラーの原因 (デプロイ先の「エラー 12 件、原因は不明」を無くす)
    header(
        out,
        "errors_total",
        "counter",
        "Failed requests by cause (loop = 508 Loop Detected)",
    );
    for (i, name) in crate::metrics::ERR_CAUSE_NAMES.iter().enumerate() {
        line_args(
            out,
            "errors_total",
            format_args!("cause=\"{}\"", name),
            totals.errors_by_cause[i],
        );
    }
    // DNS の失敗の内訳 (T26.1)。**先頭 8 つの後ろ**に足すだけで、系列の名前・HELP・
    // 既存のラベルの並びは 1 つも変えていない (式を書いている監視側はそのまま動く)。
    // 値は `/status` の `errors_by_cause` の 9・10 番目と同じで、`dns` (合計) が
    // 動いていても「引き直せば直るのか、名前が無いのか」を監視側から切り分けられる。
    // **0 のときは行ごと出さない**: まだ 1 件も無い内訳に 0 を出すと「見えている」と
    // 読めてしまう (ホスト別の `host_blocked_total` と同じ約束で、`absent` で気づける)
    for (name, n) in crate::metrics::DNS_CAUSE_NAMES
        .iter()
        .zip(m.dns_cause_totals())
    {
        if n > 0 {
            line_args(out, "errors_total", format_args!("cause=\"{}\"", name), n);
        }
    }
    // 前に一度でもつながった相手への失敗 (T41.1。`/status` の `known_peer_errors` と同じ値)。
    // 原因は `errors_total` の先頭 8 つと同じ並びで、0 の原因も出す (`errors_total` と並べて割れるように)
    header(
        out,
        "known_peer_errors_total",
        "counter",
        "Failed requests to peers this proxy had reached before, by cause",
    );
    for (i, name) in crate::metrics::ERR_CAUSE_NAMES.iter().enumerate() {
        line_args(
            out,
            "known_peer_errors_total",
            format_args!("cause=\"{}\"", name),
            totals.known_errors_by_cause[i],
        );
    }
    header(
        out,
        "known_peer_web_errors_total",
        "counter",
        "Of those, failures to ports 443/80 after the name resolved",
    );
    line(
        out,
        "known_peer_web_errors_total",
        "",
        totals.known_web_errors,
    );
}
