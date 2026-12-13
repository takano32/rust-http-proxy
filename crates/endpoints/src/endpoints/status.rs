//! `/status` (集計の JSON。`?sort=` と `?hosts=0`) と `/metrics` (Prometheus) の組み立て。

use std::fmt::Write as _;

use super::respond::Reply;
use super::{Endpoint, param, parse_query};
use crate::metrics;
use crate::persist;
use crate::prom;
use crate::reload;

/// `/status` — `?sort=requests|errors|dns|slow` は `hosts[]` の上位 50 を切り出す鍵だけを変える
/// (T13.3)。`?hosts=0` は `hosts[]` を丸ごと省く軽い口 (T25.1 段 2)。どちらも知らない値は既定に倒す。
pub(super) fn status(ep: &Endpoint<'_>, query: Option<&str>) -> Reply {
    let params = parse_query(query.unwrap_or(""));
    let sort = host_sort(&params);
    let hosts = include_hosts(&params);
    (200, "application/json", status_body(ep, sort, hosts)).into()
}

/// `/metrics` — Prometheus のテキスト形式。
///
/// 上限といまのスレッド数はここで 1 回だけ引く (`/status` と同じ形)。
/// 版とビルドの種類は末尾に 1 行 (T29.19。描く側はこの層の `Endpoint` しか持たない)。
pub(super) fn prometheus(ep: &Endpoint<'_>) -> Reply {
    let mut body = prom::render(ep.metrics, Some(ep.cache), (ep.concurrency)());
    prom::build_info(&mut body, ep.version, ep.build);
    (200, "text/plain; version=0.0.4; charset=utf-8", body).into()
}

/// `/status?sort=requests|errors|dns|slow` の切り出しの鍵 (知らない値は既定 = 要求数順。T13.3)。
fn host_sort(params: &[(String, String)]) -> metrics::HostSort {
    param(params, "sort").map_or(metrics::HostSort::Requests, metrics::HostSort::from_param)
}

/// `/status?hosts=0` のときに `hosts[]` を省くか (T25.1 段 2)。
///
/// **`0` のときだけ偽**。書いていない・`1`・知らない値は今までどおり全部を返す
/// (`?sort=` と同じ「知らない値は既定に倒す」)。`/status` は `hosts` が応答の 8 割を
/// 占め、宛先が増えるほど育つ (`MAX_HOSTS` = 1,000 で約 538 KB) ので、監視が 30 秒ごとに
/// 引く口はここを落とした軽い形を使う。
fn include_hosts(params: &[(String, String)]) -> bool {
    param(params, "hosts").is_none_or(|v| v != "0")
}

/// `/status` の本体を組み立てる (`?sort=` は `hosts[]` の上位 50 を切り出す鍵。T13.3)。
///
/// `hosts` は `hosts[]` を出すかどうか (`/status?hosts=0` で偽。T25.1 段 2)。
/// 偽のときは `hosts` の鍵ごと省き、**ほかの鍵は 1 バイトも変えない**。
///
/// **`/snapshot` (T14.4) もここを呼ぶ** (`hosts` は常に真 = 今までどおり全部): 1 要求で
/// 全部取るのに自分へ HTTP で繋ぎ直すと、上限に当たっているときに取れない・接続を 17 本
/// 増やす・測る行為が状態を変える。同じプロセス内の関数呼び出しで組む。
///
/// `/status` の組み立てはこの層の仕事 (指標は部品を並べるだけにしてある。
/// 下の層が上の層を呼ぶと依存が輪になるため)。
pub(super) fn status_body(ep: &Endpoint<'_>, sort: metrics::HostSort, hosts: bool) -> String {
    let mut out = ep.metrics.to_json_with_cache(
        Some(ep.cache),
        metrics::StatusExtras {
            settings: &reload::status_json(),
            blocklist: &crate::blocklist::status_json(),
            state_file: &persist::status_json(),
            // 状態ファイルが持っている「起動 60 秒の heap」(`/status` の `memory.baseline`。T24.4)
            baseline: &persist::baseline_json(),
            version: ep.version,
            concurrency: (ep.concurrency)(),
            sort,
            hosts,
        },
    );
    // ビルドの種類は**末尾に足す** (T28.42。既存の鍵の順は 1 バイトも変えない)。
    // 値は cargo のプロファイル名なので英数字と `-` `_` だけ (逃がす文字は無いが、念のため通す)
    if out.ends_with('}') {
        out.pop();
        out.push_str(",\"build\":\"");
        out.push_str(&crate::json::escape(ep.build));
        out.push_str("\"}");
    }
    out
}

/// `/snapshot` 用の複数の `/status` (`?sort=` 違い) を、共通部を **1 回だけ**組んで返す (T44.8)。
///
/// 共通の殻 (`hosts = false` = `/proc/self/smaps`・`mallinfo2`・`sysinfo`・`clients[]`・`cache` など) を
/// 1 回だけ組み立て、`"clients":[` の直前に各 `sort` の `"hosts":[…],` を差し込む。
/// 出す JSON は鍵の並びも書式も [`status_body`] と 1 バイトも変わらない。
pub(super) fn status_bodies<const N: usize>(
    ep: &Endpoint<'_>,
    sorts: [metrics::HostSort; N],
) -> [String; N] {
    let base = status_body(ep, metrics::HostSort::Requests, false);
    let fields = sorts.map(|sort| hosts_field(ep.metrics, sort));
    splice_hosts(&base, fields)
}

/// `hosts[]` の 1 欄 (`"hosts":[…],`) を組む ([`metrics::Metrics::to_json_with_cache`] と同じ形)。
fn hosts_field(m: &metrics::Metrics, sort: metrics::HostSort) -> String {
    let items = m.hosts_sorted_by(sort);
    let count = items.len().min(50);
    let mut out = String::with_capacity(12 + count * 256);
    out.push_str("\"hosts\":[");
    for (i, (h, s)) in items.into_iter().take(50).enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(
            out,
            "{{\"host\":\"{}\",{}}}",
            crate::json::escape(&h),
            metrics::stats_json(&s, true)
        );
    }
    out.push_str("],");
    out
}

/// `hosts = false` で組んだ `/status` の `"clients":[` の直前に各 `"hosts":[…],` を差し込む。
fn splice_hosts<const N: usize>(base: &str, fields: [String; N]) -> [String; N] {
    // `"origin_connections":{…},` の直後に `"clients":[` がある (version 文字列に紛れても誤爆しない)
    let anchor = base
        .find(",\"origin_connections\":{")
        .and_then(|from| base[from..].find(",\"clients\":[").map(|off| from + off))
        .or_else(|| base.find(",\"clients\":["))
        .expect("/status に clients の鍵が無い");
    let (head, tail) = base.split_at(anchor + 1);
    fields.map(|hosts| {
        let mut out = String::with_capacity(head.len() + hosts.len() + tail.len());
        out.push_str(head);
        out.push_str(&hosts);
        out.push_str(tail);
        out
    })
}

#[cfg(test)]
mod status_query_tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use super::{host_sort, include_hosts, parse_query, status_bodies, status_body};
    use crate::endpoints::Endpoint;
    use crate::metrics::{Concurrency, Detail, HostOutcome, HostSort, Metrics};

    /// `?hosts=0` のときだけ `hosts[]` を省き、書いていない・`1`・知らない値は
    /// 今までどおり全部を返すこと (T25.1 段 2)。
    #[test]
    fn only_hosts_zero_drops_the_hosts_table() {
        let q = |s: &str| parse_query(s);
        assert!(include_hosts(&q("")), "書いていなければ今までどおり");
        assert!(include_hosts(&q("sort=errors")));
        assert!(include_hosts(&q("hosts=1")));
        // 知らない値は既定 (全部) に倒す
        assert!(include_hosts(&q("hosts=off")));
        assert!(include_hosts(&q("hosts=")));
        // `0` のときだけ省く。`?sort=` と一緒でも読める (順は問わない)
        assert!(!include_hosts(&q("hosts=0")));
        assert!(!include_hosts(&q("sort=errors&hosts=0")));
        assert!(!include_hosts(&q("hosts=0&sort=errors")));
    }

    /// `?sort=` の読み方は今までどおり (T13.3。知らない値は要求数順に倒す)。
    #[test]
    fn the_sort_key_still_falls_back_to_requests() {
        let q = |s: &str| parse_query(s);
        assert_eq!(host_sort(&q("")), HostSort::Requests);
        assert_eq!(host_sort(&q("sort=errors")), HostSort::Errors);
        assert_eq!(host_sort(&q("sort=dns")), HostSort::Dns);
        assert_eq!(host_sort(&q("sort=slow")), HostSort::Slow);
        assert_eq!(host_sort(&q("sort=nope")), HostSort::Requests);
        // `?hosts=0` と一緒でも鍵は読める
        assert_eq!(host_sort(&q("hosts=0&sort=slow")), HostSort::Slow);
    }

    /// T44.8: `status_bodies` は共通の `/status` 組み立てを 1 回だけ実行し、3 通りの `hosts[]` を
    /// 単体の `status_body` と 1 バイト違わず差し込む。
    #[test]
    fn status_bodies_computes_common_envelope_once_and_matches_status_body() {
        let m = Metrics::new();
        // 3 つの並び順 (`requests` / `errors` / `dns`) で先頭が異なるように 3 ホスト入れる
        for _ in 0..5 {
            m.record_host_detail(
                "connect://req-top.example:443",
                HostOutcome::Bypass,
                100,
                Some(Duration::from_millis(5)),
                Detail::default(),
            );
        }
        for _ in 0..3 {
            m.record_host_detail(
                "connect://err-top.example:443",
                HostOutcome::Error,
                0,
                Some(Duration::from_millis(5)),
                Detail::default(),
            );
        }
        m.record_host_detail(
            "connect://dns-top.example:443",
            HostOutcome::Bypass,
            100,
            Some(Duration::from_millis(5)),
            Detail {
                dns_misses: 4,
                dns_ms: 800,
                ..Detail::default()
            },
        );

        let cache = crate::cache::Cache::new(crate::cache::CacheConfig::disabled());
        let calls = AtomicUsize::new(0);
        let concurrency = || {
            calls.fetch_add(1, Ordering::Relaxed);
            Concurrency {
                max_conns: 100,
                max_threads: 16,
                live_threads: 4,
                idle_threads: 2,
                queued_jobs: 0,
            }
        };
        let ep = Endpoint {
            metrics: &m,
            cache: &cache,
            conn_id: 0,
            port: 8080,
            host: None,
            client: None,
            pac_direct: &[],
            lite: false,
            readonly: false,
            version: "test",
            build: "test",
            concurrency: &concurrency,
        };

        let sorts = [HostSort::Requests, HostSort::Errors, HostSort::Dns];
        let [s_req, s_err, s_dns] = status_bodies(&ep, sorts);
        assert_eq!(
            calls.load(Ordering::Relaxed),
            1,
            "共通の /status 組み立ては 1 回だけ"
        );

        // 各応答から `"hosts":[…],` を切り出すと、残りの殻は 3 つで完全に一致し、
        // `"hosts":[…],` 自体は単体 `status_body` と 1 バイトも変わらない
        let split_hosts = |body: &str| -> (String, String) {
            let start = body.find("\"hosts\":[").expect("hosts が無い");
            let end = body[start..]
                .find(",\"clients\":[")
                .expect("clients が無い")
                + start
                + 1;
            let hosts = body[start..end].to_string();
            let envelope = format!("{}{}", &body[..start], &body[end..]);
            (hosts, envelope)
        };

        let (h_req, env_req) = split_hosts(&s_req);
        let (h_err, env_err) = split_hosts(&s_err);
        let (h_dns, env_dns) = split_hosts(&s_dns);
        assert_eq!(env_req, env_err, "共通の殻が一致する");
        assert_eq!(env_req, env_dns, "共通の殻が一致する");
        assert_ne!(h_req, h_err, "並び順ごとに hosts[] が変わる");
        assert_ne!(h_req, h_dns, "並び順ごとに hosts[] が変わる");
        assert!(h_req.starts_with("\"hosts\":[{\"host\":\"connect://req-top.example:443\","));
        assert!(h_err.starts_with("\"hosts\":[{\"host\":\"connect://err-top.example:443\","));
        assert!(h_dns.starts_with("\"hosts\":[{\"host\":\"connect://dns-top.example:443\","));

        for (sort, got_hosts) in sorts.into_iter().zip([h_req, h_err, h_dns]) {
            let single = status_body(&ep, sort, true);
            let (want_hosts, _) = split_hosts(&single);
            assert_eq!(got_hosts, want_hosts, "sort={:?} の hosts[] が一致", sort);
        }
    }
}
