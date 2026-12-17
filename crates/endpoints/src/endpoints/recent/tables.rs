//! `/hosts`, `/hosts/series`, `/clients` のエンドポイント (T46.72 で `recent.rs` から分離)。

use std::fmt::Write as _;

use super::super::{
    Endpoint, next_offset, num_param_in, offset_param_in, parse_query, str_param_in,
};
use super::{MAX_BODY, array_within_budget_fn, array_within_fn};
use crate::metrics::SCHEMA_HEAD;

/// `/hosts?sort=requests|errors|dns|slow&limit=200&offset=0` — `.rrd` にある**全ホスト**を
/// `/status` の `hosts[]` と同じ形で (T13.4)。
///
/// `/status` の上位 50 は変えない (監視が 5 秒ごとに引く口を太らせない)。
/// 上位 50 に入らない残り 950 ホストを見るのがこちらの仕事で、
/// `scripts/status-diff.py` がそのまま読めるように窓の目印も同じ名前で出す。
///
/// **`?offset=` (T15.0)**: 1,000 件 × 408 B = 398 KiB は [`MAX_BODY`] に入らず
/// 639 件で切れていた (2 枚のスナップショットの差分から 8 ホストが黙って落ちた)。`offset` は
/// **`sort=` で並べたあとの列**を何本飛ばすかで、`next_offset` が次の頁の `offset`。
/// `limit` の最大 1,000 と「200 を越えたら重い口」はそのまま。
pub(in crate::endpoints) fn hosts(
    ep: &Endpoint<'_>,
    query: Option<&str>,
) -> (u16, &'static str, String) {
    hosts_within(ep, query, MAX_BODY)
}

/// [`hosts`] の本体。`limit_bytes` は応答の上限 (ふだんは [`MAX_BODY`]、ディスクに書くスナップショットだけ
/// 全体の上限。T38.7)。
pub(super) fn hosts_within(
    ep: &Endpoint<'_>,
    query: Option<&str>,
    limit_bytes: usize,
) -> (u16, &'static str, String) {
    let params = parse_query(query.unwrap_or(""));
    let sort = crate::metrics::HostSort::from_param(str_param_in(&params, "sort"));
    let limit = num_param_in(&params, "limit", 200, crate::metrics::MAX_HOSTS);
    let offset = offset_param_in(&params, crate::metrics::MAX_HOSTS);
    let all = ep.metrics.hosts_sorted_by(sort);
    let count = all.len();
    // `hosts[]` は `.rrd` の通算なので、いつからの通算かも一緒に出す (`/status` と同じ)
    let restored_since = all
        .iter()
        .map(|(_, s)| s.last_seen)
        .filter(|&t| t > 0)
        .min()
        .unwrap_or(0);
    let mut out = String::with_capacity(16384);
    out.push_str(SCHEMA_HEAD);
    out.push_str("\"hosts\":");
    let (shown, cut) = array_within_budget_fn(
        &mut out,
        all.iter().skip(offset).take(limit),
        limit_bytes,
        |o, (h, s)| {
            let _ = write!(o, "{{\"host\":\"{}\",", crate::json::escape(h));
            crate::metrics::push_stats_json(o, s, true);
            o.push('}');
        },
    );
    // 新しい欄は**末尾**に足す (既存の鍵の順は変えない)
    let _ = write!(
        out,
        ",\"count\":{},\"shown\":{},\"sort\":\"{}\",\"limit\":{},\"truncated\":{},\"uptime_secs\":{},\"total_requests\":{},\"restored_since\":{},\"offset\":{},\"next_offset\":{}}}",
        count,
        shown,
        sort_name(sort),
        limit,
        cut,
        ep.metrics.start_time.elapsed().as_secs(),
        ep.metrics
            .total_requests
            .load(std::sync::atomic::Ordering::Relaxed),
        restored_since,
        offset,
        next_offset(offset, shown, count)
    );
    (200, "application/json", out)
}

/// `/hosts/series?top=16&host=<name>` — ホスト別の時系列 (T14.22)。
///
/// `/hosts` は**通算**、`/history` は**全体**しか無いので、その間を埋める口。
/// 直近 1 時間の要求数で選んだ**上位 16 ホスト**について、5 分の窓ごとの
/// 件数・確立 (forward は初バイト) の合計 ms・最大 ms・名前解決 ms・エラー数を
/// 24 時間ぶん (288 標本) 返す。`?host=` を渡すとそのホストだけ。
///
/// 標本は**古い順**で、`i` 番目の時刻は `t0 + i * window_secs` (`t` を 288 × 16 個
/// 並べると応答が 50 KB 太るので置いていない)。上位に居ないホストは系列を持たない
/// (空の一覧になる) ので、`tracked` で「いま何本あるか」が分かる。
pub(in crate::endpoints) fn host_series(
    ep: &Endpoint<'_>,
    query: Option<&str>,
) -> (u16, &'static str, String) {
    let params = parse_query(query.unwrap_or(""));
    let host = str_param_in(&params, "host");
    let top = num_param_in(
        &params,
        "top",
        crate::hostseries::SLOTS,
        crate::hostseries::SLOTS,
    );
    let want = (!host.is_empty()).then_some(host);
    let view = ep.metrics.host_series(want, top);
    let count = view.series.len();
    let mut out = String::with_capacity(64 * 1024);
    out.push_str(SCHEMA_HEAD);
    out.push_str("\"series\":");
    let (shown, cut) = array_within_fn(&mut out, view.series.iter(), push_series_json);
    out.push_str(",\"keys\":[");
    for (i, k) in crate::hostseries::FIELD_NAMES.iter().enumerate() {
        let _ = write!(out, "{}\"{}\"", if i == 0 { "" } else { "," }, k);
    }
    let _ = write!(
        out,
        "],\"window_secs\":{},\"samples\":{},\"slots\":{},\"t0\":{},\"tracked\":{},\"rotations\":{},\"count\":{},\"shown\":{},\"host\":\"{}\",\"top\":{},\"truncated\":{}}}",
        view.window_secs,
        crate::hostseries::SAMPLES,
        crate::hostseries::SLOTS,
        view.t0,
        view.tracked,
        view.rotations,
        count,
        shown,
        crate::json::escape(host),
        top,
        cut
    );
    (200, "application/json", out)
}

/// `/hosts/series` の 1 ホストぶんを `out` へ直接書く (標本は古い順の配列の配列。T45.62)。
fn push_series_json(out: &mut String, s: &crate::hostseries::Series) {
    let t = s.totals();
    let _ = write!(
        out,
        "{{\"host\":\"{}\",\"hour_requests\":{},\"total\":[{},{},{},{},{}],\"samples\":[",
        crate::json::escape(&s.host),
        s.hour_requests,
        t[0],
        t[1],
        t[2],
        t[3],
        t[4]
    );
    for (i, r) in s.rows.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "[{},{},{},{},{}]", r[0], r[1], r[2], r[3], r[4]);
    }
    out.push_str("]}");
}

#[cfg(test)]
pub(super) fn series_json(s: &crate::hostseries::Series) -> String {
    let mut out = String::with_capacity(8192);
    push_series_json(&mut out, s);
    out
}

/// `/clients?sort=requests|recent|targets|literal&limit=200` — **全接続元**の個票 (T14.7)。
///
/// `/status` の `clients[]` は上位 50 で欄も 4 つだけ。こちらは全部を、`User-Agent` ・
/// 宛先の種類・使ったポート・IP リテラル宛て・443 / 80 以外のポートまで付けて出す。
/// 認証なしの公開プロキシなので、**見知らぬ接続元が「誰のどのプログラムで、何をしているか」**
/// を読むのがこの口の仕事 (T14.0 の判断 5)。
///
/// `"persisted":false` は「この行の新しい欄は状態ファイルに残らない (再起動で消える)」の意味。
/// `.rrd` のスロットに余白が無いので**版を上げずにメモリだけで持つ**と決めた ([`crate::metrics::ClientStats`])。
pub(in crate::endpoints) fn clients(
    ep: &Endpoint<'_>,
    query: Option<&str>,
) -> (u16, &'static str, String) {
    let params = parse_query(query.unwrap_or(""));
    let sort = crate::metrics::ClientSort::from_param(str_param_in(&params, "sort"));
    let limit = num_param_in(&params, "limit", 200, crate::metrics::MAX_CLIENTS);
    let all = ep.metrics.clients_sorted_by(sort);
    let count = all.len();
    // `clients[]` は `.rrd` の通算なので、いつからの通算かも一緒に出す (`/hosts` と同じ)
    let restored_since = all
        .iter()
        .map(|(_, s)| s.stats().last_seen)
        .filter(|&t| t > 0)
        .min()
        .unwrap_or(0);
    let mut out = String::with_capacity(16384);
    out.push_str(SCHEMA_HEAD);
    out.push_str("\"clients\":");
    let (shown, cut) = array_within_fn(&mut out, all.iter().take(limit), |o, (c, s)| {
        s.push_json(c, o);
    });
    let _ = write!(
        out,
        ",\"count\":{},\"shown\":{},\"sort\":\"{}\",\"limit\":{},\"truncated\":{},\"persisted\":false,\"max_targets\":{},\"uptime_secs\":{},\"total_requests\":{},\"restored_since\":{}}}",
        count,
        shown,
        sort.name(),
        limit,
        cut,
        crate::metrics::MAX_CLIENT_TARGETS,
        ep.metrics.start_time.elapsed().as_secs(),
        ep.metrics
            .total_requests
            .load(std::sync::atomic::Ordering::Relaxed),
        restored_since
    );
    (200, "application/json", out)
}

/// `?sort=` に出す名前 (`/status?sort=` と同じ綴り)。
fn sort_name(sort: crate::metrics::HostSort) -> &'static str {
    match sort {
        crate::metrics::HostSort::Requests => "requests",
        crate::metrics::HostSort::Errors => "errors",
        crate::metrics::HostSort::Dns => "dns",
        crate::metrics::HostSort::Slow => "slow",
    }
}
