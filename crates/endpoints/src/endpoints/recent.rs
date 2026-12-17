//! 個票を読み出すエンドポイント: `/errors` `/connections` `/dns` `/log` `/hosts` (T13.4)、
//! `/recent` と `/snapshot` (閉じた接続と、1 回で全部。T14.4)、接続元の個票 `/clients` (T14.7)、
//! 山の写真 `/bursts` (T14.6)、接続元 1 つの追跡 `/trace` (T14.27)。
//!
//! `/status` (集計) と `/history` (時系列) では「**誰が・いつ・なぜ**」が読めない。
//! ここは「今この瞬間の中身」と「直近に起きたこと」を、集計に畳む前の形で出す口で、
//! どれも JSON・`Cache-Control: no-store`・`Connection: close` (組み立ては
//! [`super::handle`] が共通で行う)。時刻は epoch 秒。
//!
//! **`"persisted"` と `"restored"`** (`/recent` `/errors` `/bursts` `/events` `/log`。T14.9):
//! この 4 つのリングは 5 秒ごとに `$HOME/.rust-http-proxy.recent` (固定 4 MiB、統計の
//! `.rrd` とは別のファイル) へ追記され、次の起動で読み戻される。`persisted` がその可否、
//! `restored` が**再起動前から引き継いだ件数**。
//!
//! **応答は必ず [`MAX_BODY`] 以下**にする。件数の上限 (`?n=` / `?limit=`) とは別に
//! バイト数でも打ち切り、切ったときは `"truncated":true` を出す。上限を件数だけで
//! 決めると、長いホスト名や多いアドレスで簡単に越えてしまう
//! (`/dns` は 1 ホストに A / AAAA が 10 本以上返ることがある)。

use std::fmt::Write as _;
use std::time::Instant;

use super::{
    Endpoint, next_offset, num_param, num_param_in, offset_param_in, param, parse_query,
    str_param_in,
};
#[cfg(test)]
use super::{offset_param, str_param};
use crate::events::MAX_EVENTS;
use crate::metrics::SCHEMA_HEAD;
use crate::recent::{BurstShot, MAX_BURSTS, MAX_ERRORS};
use crate::trace::{MAX_PATH, MAX_TRACE};

mod closed;
mod snapshot;
mod tables;
#[cfg(test)]
mod tests;

pub(super) use closed::recent;
use closed::recent_within;
pub(super) use snapshot::{disk_snapshot, snapshot, snapshot_file, snapshots};
use tables::hosts_within;
#[cfg(test)]
use tables::series_json;
pub(super) use tables::{clients, host_series, hosts};

/// 個票の応答 1 本の上限 (256 KiB)。監視が 1 分おきに引いても回線を埋めない大きさで、
/// `/errors` 500 件・`/connections` 240 件・`/hosts` 1,000 件のどれも収まる。
pub(super) const MAX_BODY: usize = 256 * 1024;

/// 末尾 (`],"truncated":true,...}`) のために空けておくぶん。
const TRAILER: usize = 512;

/// 要素を `out` へ直接書き出しながら上限のバイト数まで `[...]` に並べる (T45.62)。
/// 返すのは (書けた件数, 打ち切ったか)。
fn array_within_fn<T>(
    out: &mut String,
    items: impl IntoIterator<Item = T>,
    write_item: impl FnMut(&mut String, T),
) -> (usize, bool) {
    array_within_budget_fn(out, items, MAX_BODY, write_item)
}

/// [`array_within_fn`] の上限を `limit` にした版 (ディスクに書くスナップショットの `recent`・`dns`・`hosts`
/// が使う。T28.20・T38.7・T45.62)。
fn array_within_budget_fn<T>(
    out: &mut String,
    items: impl IntoIterator<Item = T>,
    limit: usize,
    write_item: impl FnMut(&mut String, T),
) -> (usize, bool) {
    proxy_endpoints_core::array_within_fn(out, items, limit - TRAILER, write_item)
}

/// 要素を上限のバイト数まで `[...]` に並べる (既存試験向け互換ラッパ)。
#[cfg(test)]
fn array_within(out: &mut String, items: impl IntoIterator<Item = String>) -> (usize, bool) {
    proxy_endpoints_core::array_within(out, items, MAX_BODY - TRAILER)
}

/// 個票を状態ファイルに残しているか (`$HOME/.rust-http-proxy.recent`。T14.9)。
///
/// `PROXY_STATS_PERSIST=off` と、ファイルが開けなかったときは `false`
/// (= 「この口の中身は再起動で消える」の意味)。
fn persisted(ep: &Endpoint<'_>) -> bool {
    // `PROXY_RECORDS=off` は個票そのものを作らないので、ファイルにも 1 バイトも書かない
    // (= `false`。T14.41)
    crate::records::recording()
        && ep
            .metrics
            .recent_persisted
            .load(std::sync::atomic::Ordering::Relaxed)
}

/// `/errors?n=100` — 直近のエラーの個票 (新しい順、既定 100 件・最大 [`MAX_ERRORS`])。
pub(super) fn errors(ep: &Endpoint<'_>, query: Option<&str>) -> (u16, &'static str, String) {
    let n = num_param(query, "n", 100, MAX_ERRORS);
    let (entries, total) = ep.metrics.errors.recent(n);
    let mut out = String::with_capacity(4096);
    out.push_str(SCHEMA_HEAD);
    out.push_str("\"errors\":");
    let (shown, cut) = array_within_fn(&mut out, entries.iter(), |o, e| e.push_json(o));
    let _ = write!(
        out,
        ",\"count\":{},\"kept\":{},\"capacity\":{},\"recorded\":{},\"persisted\":{},\"restored\":{},\"truncated\":{}}}",
        shown,
        ep.metrics.errors.len(),
        MAX_ERRORS,
        total,
        persisted(ep),
        ep.metrics.errors.restored(),
        cut
    );
    (200, "application/json", out)
}

/// `/connections` — いま開いている接続の一覧 (通し番号の小さい順 = 古い順)。
///
/// `--lite` では登録していないので空の一覧を返す (`"lite":true` でそれと分かる)。
/// 件数の上限は置かず、[`MAX_BODY`] に収まるところまで出す (`"truncated"` で分かる)。
pub(super) fn connections(ep: &Endpoint<'_>) -> (u16, &'static str, String) {
    let now = Instant::now();
    let all = ep.metrics.conns.snapshot();
    let count = all.len();
    let mut out = String::with_capacity(8192);
    out.push_str(SCHEMA_HEAD);
    out.push_str("\"connections\":");
    let (shown, cut) = array_within_fn(&mut out, all.iter(), |o, c| c.push_json(now, o));
    let _ = write!(
        out,
        ",\"count\":{},\"shown\":{},\"truncated\":{},\"lite\":{}}}",
        count,
        shown,
        cut,
        !ep.metrics.conns.enabled()
    );
    (200, "application/json", out)
}

/// `/dns?sort=age|host|misses&limit=300&offset=0` — 名前解決の表の中身 (T13.1 の効きを見る口)。
///
/// **`?offset=` (T27.1)**: スナップショットは `limit=4096` で引くが、tokyo の 811 名前は 256 KiB に 678 件しか
/// 入らなかった (T25.99)。`offset` は `sort=` で並べたあとの列を何本飛ばすかで、`next_offset` が
/// 次の頁の `offset` (`/hosts` と同じ読み方)。表は [`crate::dns`] の上限 4,096 件まで。
pub(super) fn dns(query: Option<&str>) -> (u16, &'static str, String) {
    dns_within(query, MAX_BODY)
}

/// [`dns`] の本体。`limit_bytes` は応答の上限 (ふだんは [`MAX_BODY`]、ディスクに書くスナップショットだけ
/// 全体の上限。T38.7)。
fn dns_within(query: Option<&str>, limit_bytes: usize) -> (u16, &'static str, String) {
    let params = parse_query(query.unwrap_or(""));
    let sort = crate::dns::DnsSort::from_param(str_param_in(&params, "sort"));
    let limit = num_param_in(&params, "limit", 300, 4096);
    let offset = offset_param_in(&params, 4096);
    let rows = crate::dns::table(sort);
    let count = rows.len();
    let mut out = String::with_capacity(8192);
    out.push_str(SCHEMA_HEAD);
    out.push_str("\"entries\":");
    let (shown, cut) = array_within_budget_fn(
        &mut out,
        rows.iter().skip(offset).take(limit),
        limit_bytes,
        |o, r| r.push_json(o),
    );
    // 新しい欄は**末尾**に足す (既存の鍵の順は変えない)
    let _ = write!(
        out,
        ",\"count\":{},\"shown\":{},\"sort\":\"{}\",\"ttl_secs\":{},\"negative_ttl_secs\":{},\"truncated\":{},\"offset\":{},\"next_offset\":{}}}",
        count,
        shown,
        sort.name(),
        crate::dns::ttl().as_secs(),
        crate::dns::negative_ttl().as_secs(),
        cut,
        offset,
        next_offset(offset, shown, count)
    );
    (200, "application/json", out)
}

/// `/log?n=200` — warn 以上の直近 N 行 (新しい順、既定 200 行・最大 1,000)。
///
/// `info` のアクセスログは写していない (熱い経路を重くしないため。T10.10)。
/// 動作環境 (Pterodactyl) のコンソールは流れて消えるので、これがその代わり。
pub(super) fn log(ep: &Endpoint<'_>, query: Option<&str>) -> (u16, &'static str, String) {
    let n = num_param(query, "n", 200, crate::log::MAX_LOG_LINES);
    let (lines, total) = crate::log::recent(n);
    let mut out = String::with_capacity(8192);
    out.push_str(SCHEMA_HEAD);
    out.push_str("\"lines\":");
    let (shown, cut) = array_within_fn(&mut out, lines.iter(), push_log_line_json);
    let _ = write!(
        out,
        ",\"count\":{},\"kept\":{},\"capacity\":{},\"recorded\":{},\"level\":\"{}\",\"persisted\":{},\"restored\":{},\"truncated\":{}}}",
        shown,
        crate::log::recent_len(),
        crate::log::MAX_LOG_LINES,
        total,
        crate::log::current_level()
            .as_str()
            .trim()
            .to_ascii_lowercase(),
        persisted(ep),
        crate::log::restored_count(),
        cut
    );
    (200, "application/json", out)
}

/// `/daily?n=365` — 1 日 1 行の要約 (**古い順**。既定 1 年、最大
/// [`crate::daily::MAX_DAYS`] 日。T14.20)。
///
/// `/history` は 30 日で消えるが、この口が読むファイル
/// (`$HOME/.rust-http-proxy.daily.jsonl`) は**永久に残る** (上限 2 MiB = 11 年ぶん)。
/// 行はファイルにある JSON をそのまま並べるだけ (プロキシは組み立て直さない)。
/// `PROXY_STATS_PERSIST=off` では 1 行も書いていないので `days` は空で `path` が `null`。
pub(super) fn daily(query: Option<&str>) -> (u16, &'static str, String) {
    let n = num_param(
        query,
        "n",
        crate::daily::DEFAULT_DAYS,
        crate::daily::MAX_DAYS,
    );
    let d = crate::daily::recent(n);
    let mut out = String::with_capacity(8192);
    out.push_str(SCHEMA_HEAD);
    out.push_str("\"days\":");
    let (shown, cut) = array_within_fn(&mut out, d.lines, |o, line| o.push_str(&line));
    let _ = write!(
        out,
        ",\"count\":{},\"shown\":{},\"bytes\":{},\"max_bytes\":{},\"max_line\":{},\"path\":{},\"truncated\":{}}}",
        d.count,
        shown,
        d.bytes,
        crate::daily::MAX_BYTES,
        crate::daily::MAX_LINE,
        crate::json::quote_opt(d.path.as_ref().map(|p| p.display().to_string()).as_deref()),
        cut || d.truncated
    );
    (200, "application/json", out)
}

/// `/slo?days=7` — SLO の達成率 (T14.50)。
///
/// 閾は `PROXY_SLO` の 4 つ (`connect_p50_ms` / `connect_p95_ms` / `error_rate` /
/// `dns_miss_per_connect`) で、**5 秒の標本 1 本ごと**に 4 つとも満たしたかを
/// 履歴スレッドが判定している (`crate::slo`)。ここはその時間ごとの集計を
/// 日ごと・時間ごとに畳んで、**外れた時間帯 (連続する外れは 1 行)** と一緒に返すだけ。
/// 応答は [`crate::slo::MAX_BODY`] (64 KiB) 以下。判定していない標本
/// (確立が 1 本も無い 5 秒) は分母に入らないので `ratio` が `null` になることがある。
pub(super) fn slo(query: Option<&str>) -> (u16, &'static str, String) {
    let days = num_param(
        query,
        "days",
        crate::slo::DEFAULT_DAYS as usize,
        crate::slo::MAX_DAYS as usize,
    ) as u64;
    let body = crate::slo::report(crate::cache::now_epoch(), days).to_json();
    (200, "application/json", body)
}

/// `/log` の 1 要素を `out` へ直接書く (`conn` は `[conn#N]` の N、`[main]` なら `null`。T45.62)。
fn push_log_line_json(out: &mut String, line: &crate::log::Line) {
    let _ = write!(out, "{{\"at\":{},\"level\":\"", line.at);
    for b in line.level.as_str().trim().bytes() {
        out.push(b.to_ascii_lowercase() as char);
    }
    out.push_str("\",\"conn\":");
    match line.conn {
        Some(id) => {
            let _ = write!(out, "{}", id);
        }
        None => out.push_str("null"),
    }
    let _ = write!(out, ",\"msg\":\"{}\"}}", crate::json::escape(&line.msg));
}

#[cfg(test)]
fn log_line_json(line: &crate::log::Line) -> String {
    let mut out = String::new();
    push_log_line_json(&mut out, line);
    out
}

/// `/trace?n=200&since=<epoch>` — 追跡中の接続元 1 つの要求の並び (新しい順、既定 200 行・
/// 最大 [`MAX_TRACE`]。T14.27)。
///
/// `PROXY_TRACE_CLIENT=<ip>` を設定している間だけ、**その接続元の**要求行 (メソッド +
/// URL の先頭 [`MAX_PATH`] バイト + HTTP の版)・応答の状態・段階の ms・運んだバイトと、
/// CONNECT の宛先と閉じた理由が 1 行ずつ並ぶ。全体のログ水準を `trace` に上げると
/// アクセスログが全員に乗る (T10.10 の 7.2 us/要求) のに対し、ここは 1 人ぶんだけ。
///
/// **他の個票と違い URL のパスが入る**ので (T14.4〜T14.8 の共通の決まりの唯一の例外)、
/// `/snapshot` には**入れない** (パスがスナップショットのファイルに残らないように)。リングは
/// **メモリだけ**なので再起動で消える (T14.9 の永続化の対象ではない)。
/// `--lite` は枠 (`ConnSlot`) を作らないので旗も立たず、1 行も残らない。
pub(super) fn trace(ep: &Endpoint<'_>, query: Option<&str>) -> (u16, &'static str, String) {
    let params = parse_query(query.unwrap_or(""));
    let n = num_param_in(&params, "n", 200, MAX_TRACE);
    // `?since=` は `/recent` `/events` と同じ扱い (「その時刻以降に書いたもの」)
    let since = param(&params, "since")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    let (rows, total) = crate::trace::select(since, n);
    let mut out = String::with_capacity(8192);
    out.push_str(SCHEMA_HEAD);
    out.push_str("\"trace\":");
    let (shown, cut) = array_within_fn(&mut out, rows.iter(), |o, r| r.push_json(o));
    let _ = write!(
        out,
        ",\"count\":{},\"kept\":{},\"capacity\":{},\"recorded\":{},\"since\":{},\"max_path\":{},\"persisted\":false,\"truncated\":{},\"lite\":{}}}",
        shown,
        crate::trace::len(),
        MAX_TRACE,
        total,
        since,
        MAX_PATH,
        cut,
        !ep.metrics.conns.enabled()
    );
    (200, "application/json", out)
}

/// `/bursts?n=50` — 同時接続数が上限の一定割合を越えた瞬間の**写真** (新しい順。T14.6)。
///
/// T13.2 (上限に当たったら暇なトンネルを 1 本閉じる) が本当に効くかは「バーストが来たとき」
/// にしか見えないが、来たときに `/connections` を見ている人はいない。そこで、
/// `active_connections` が `PROXY_MAX_CONNS × PROXY_BURST_PERCENT` を**下から上に越えた
/// 瞬間**に 1 枚だけ自動で撮る (同じ山では 1 枚。閾の 80% を下回ると次の 1 枚に備える)。
///
/// 撮るのは history スレッドなので、**accept の経路には比較 1 回しか増えていない**。
/// 裏を返すと **`PROXY_STATS_PERSIST=off` (履歴スレッドを起こさない) では撮らない**。
/// `--lite` では `/connections` の表そのものが空なので写真も撮らない (`"lite":true`)。
pub(super) fn bursts(ep: &Endpoint<'_>, query: Option<&str>) -> (u16, &'static str, String) {
    let n = num_param(query, "n", MAX_BURSTS, MAX_BURSTS);
    let (shots, total) = ep.metrics.bursts.recent(n);
    let mut out = String::with_capacity(8192);
    out.push_str(SCHEMA_HEAD);
    out.push_str("\"bursts\":");
    let (shown, cut) = array_within_fn(&mut out, shots.iter(), |o, s: &BurstShot| {
        s.push_json(o);
    });
    let _ = write!(
        out,
        ",\"count\":{},\"shown\":{},\"kept\":{},\"capacity\":{},\"recorded\":{},\"threshold\":{},\"max_conns\":{},\"active\":{},\"armed\":{},\"pending\":{},\"persisted\":{},\"restored\":{},\"truncated\":{},\"lite\":{}}}",
        shown,
        shown,
        ep.metrics.bursts.len(),
        MAX_BURSTS,
        total,
        ep.metrics.bursts.threshold(),
        ep.metrics.bursts.max_conns(),
        ep.metrics
            .active_connections
            .load(std::sync::atomic::Ordering::Relaxed),
        ep.metrics.bursts.armed(),
        ep.metrics.bursts.pending(),
        persisted(ep),
        ep.metrics.bursts.restored(),
        cut,
        !ep.metrics.conns.enabled()
    );
    (200, "application/json", out)
}

/// `/events?n=200&since=<epoch>` — 起きたことの時系列 (新しい順、既定 200 件・最大
/// [`MAX_EVENTS`]。T14.11)。
///
/// 起動・設定の再読込・ブロックリストの更新・IPv4 優先の切替・メモリの圧迫・バラストの
/// 増減・状態ファイルの異常・上限での追い出し・accept の失敗・停止シグナルを **1 本の
/// 時系列**にしたもの。`/log` は warn 以上なので info の出来事が入らず、`/status` の
/// `settings` は最後の 1 回しか残さない。種類は `kinds` に並ぶ 12 種で固定
/// (11 種目は異常の自動検知 `anomaly` (T14.23)、12 種目は初めて見た接続元
/// `new_client` (T14.54 の規則 6))。
pub(super) fn events(ep: &Endpoint<'_>, query: Option<&str>) -> (u16, &'static str, String) {
    let params = parse_query(query.unwrap_or(""));
    let n = num_param_in(&params, "n", 200, MAX_EVENTS);
    // `?since=` は `/recent` と同じ扱い (「その時刻以降に起きたもの」。無ければ 0 = 全部)
    let since = param(&params, "since")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    let (events, total) = crate::events::select(since, n);
    let mut out = String::with_capacity(8192);
    out.push_str(SCHEMA_HEAD);
    out.push_str("\"events\":");
    let (shown, cut) = array_within_fn(&mut out, events.iter(), |o, e| e.push_json(o));
    let _ = write!(
        out,
        ",\"count\":{},\"kept\":{},\"capacity\":{},\"recorded\":{},\"since\":{},\"kinds\":{},\"persisted\":{},\"restored\":{},\"truncated\":{}}}",
        shown,
        crate::events::len(),
        MAX_EVENTS,
        total,
        since,
        crate::json::list(crate::events::KINDS.iter().map(|k| k.name())),
        persisted(ep),
        crate::events::restored_count(),
        cut
    );
    (200, "application/json", out)
}
