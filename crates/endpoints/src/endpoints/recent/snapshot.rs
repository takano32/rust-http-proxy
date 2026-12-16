//! 1 回で全部の `/snapshot` と、残してあるスナップショットの一覧・1 枚 (`/snapshots`。T14.34・T28.20)。

use super::super::history::history_body;
use super::super::profile;
use super::super::status::status_bodies;
use super::*;

/// `/snapshots` — 日次で残した `/snapshot` の一覧 (T14.34)。
///
/// 履歴スレッドが UTC の日付をまたいだ瞬間に `$HOME/.rust-http-proxy/snapshots/<日付>.json`
/// へ 1 ファイル書いている (既定 30 日ぶん、`PROXY_SNAPSHOT_DAYS`)。ここはその置き場所と
/// 日付・大きさを並べるだけで、中身を読むのは [`snapshot_file`] (`/snapshots/<date>`)。
/// `PROXY_STATS_PERSIST=off` と `PROXY_SNAPSHOT_DAYS=0` では 1 つも書いていないので
/// `dir` が `null` で `files` は空。
pub(in crate::endpoints) fn snapshots() -> (u16, &'static str, String) {
    let l = crate::snapshots::list();
    let mut out = String::with_capacity(1024);
    out.push_str(SCHEMA_HEAD);
    out.push_str("\"files\":");
    let (shown, cut) = array_within_fn(&mut out, l.files.iter(), |o, f| {
        let _ = write!(
            o,
            "{{\"date\":\"{}\",\"bytes\":{},\"t\":{}}}",
            f.date, f.bytes, f.t
        );
    });
    // 起動と停止の 1 枚 (T28.20) は別の並びにする (日次の `files` を読む道具が、日付で
    // 取りに行く口に名前を渡して 404 にならないように)。**新しい欄は末尾に足す**
    out.push_str(",\"moments\":");
    let (moments_shown, moments_cut) = array_within_fn(&mut out, l.moments.iter(), |o, m| {
        let _ = write!(
            o,
            "{{\"name\":\"{}\",\"kind\":\"{}\",\"bytes\":{},\"t\":{}}}",
            m.name,
            m.kind.name(),
            m.bytes,
            m.t
        );
    });
    let _ = write!(
        out,
        ",\"count\":{},\"shown\":{},\"bytes\":{},\"days\":{},\"max_bytes\":{},\"dir\":{},\"truncated\":{},\"moments_count\":{},\"moments_shown\":{},\"moments_bytes\":{},\"moments_truncated\":{},\"daily_max_bytes\":{}}}",
        l.files.len(),
        shown,
        l.bytes,
        l.days,
        crate::snapshots::MAX_FILE,
        crate::json::quote_opt(l.dir.as_ref().map(|p| p.display().to_string()).as_deref()),
        cut,
        l.moments.len(),
        moments_shown,
        l.moments_bytes,
        moments_cut,
        // ディスクに書く 1 枚の上限 (T29.16 で日次、T38.7 で起動と停止も)。`max_bytes` (`/snapshot` の上限) も T39.8 で同じ値
        crate::snapshots::DAILY_MAX_FILE
    );
    (200, "application/json", out)
}

/// `/snapshots/<YYYY-MM-DD>` — 残してある 1 日ぶんを**そのまま**返す (T14.34)。
/// `/snapshots/<YYYY-MM-DDTHHMMSSZ>-start|shutdown` (起動と停止の 1 枚。T28.20) と、停止の隣の
/// `-shutdown-profile` (`/profile?res=60` の全部。T40.0) も同じ口。
///
/// 中身は `/snapshot` の応答そのもの (組み直さない) なので、`scripts/snapshot-diff.py` や
/// `scripts/collect-deployed.sh --from-server` がそのまま読める。**版 (`schema`) も
/// 書いた時のまま**で、読む道具は版の無い古いファイルも今までどおり読める (T14.49)。日付として読めない名前と
/// 置いていない日は 404 (`..` を書かれても置き場所の外は見ない)。
pub(in crate::endpoints) fn snapshot_file(date: &str) -> (u16, &'static str, String) {
    match crate::snapshots::read(date) {
        Some(body) => (200, "application/json", body),
        None => (
            404,
            "application/json",
            format!(
                "{}\"error\":\"no snapshot for that day (or name)\",\"date\":{},\"see\":\"/snapshots\"}}",
                SCHEMA_HEAD,
                crate::json::quote(date)
            ),
        ),
    }
}

/// `/snapshot` の上限 (8 MiB = ディスクに書く 1 枚と同じ `snapshots::DAILY_MAX_FILE`。T39.8・T43.1)。
/// 個票 1 本 1 本の上限 ([`MAX_BODY`]) とは別枠。
///
/// デプロイ先から 1 日 1 回取って保存する大きさなので、回線を占めない・エディタで
/// 開ける・`python -m json.tool` が通る、の 3 つが収まる値にしてある。T39.8 より前は 4 MiB で、
/// 0.38.10 の締めの 1 枚は 3,400,448 B (81.1%) で `recent`・`hosts`・`dns`・`profile` が部ごとに切れ、
/// `collect-deployed.sh` が続きを 7.4 秒かけて繋いでいた。
pub(super) const MAX_SNAPSHOT: usize = crate::snapshots::DAILY_MAX_FILE as usize;

/// `/snapshot` が越えたときに落とす順 (大きいものから)。落としたものは `"dropped"` に出る。
const DROP_ORDER: [&str; 3] = ["recent", "log", "history.5"];

/// ディスクに書く 1 枚で部の上限を外す部と、全体の上限を越えたときに**切った形へ戻す順** (T38.7)。
///
/// 締めの判定の材料として大事なものほど後ろ (最後まで全部のまま残す): `profile` (段階とスレッドの
/// 標本) → `hosts` (ホスト別の通算) → `dns` (答えのある名前 1 つあたりの裏の引き直しの分母) →
/// `recent` (接続のエラーの行の分母。T28.20 から全部入れている)。
const WHOLE_ORDER: [&str; 4] = ["profile", "hosts", "dns", "recent"];

/// 部を組む問い合わせ (いつもの `/snapshot` とディスクに書く 1 枚で同じもの)。
const RECENT_QUERY: &str = "n=2000";
const DNS_QUERY: &str = "sort=age&limit=4096";
const HOSTS_QUERY: &str = "limit=1000";
const PROFILE_QUERY: &str = "res=5";

/// `/snapshot` — 上の全部を **1 要求で** 1 つの JSON にして返す (T14.4)。
///
/// デプロイ先のデータ収集が 17 本の URL を手で叩く作業になっていた (T14.0) ので、
/// `scripts/collect-deployed.sh` が 1 回で取って保存できる形にする。
///
/// **組み立ては同じプロセス内の関数呼び出し**で、自分へ HTTP で繋ぎ直さない
/// (17 本ぶんの接続を増やさない。上限に当たっている最中でも取れる。測る行為が
/// `/connections` や `/recent` を変えない)。**保持もしない** (要求ごとに組む)。
///
/// 中身: `status` (`?sort=` の 3 通り)、`history` (5 / 60 / 3600 秒)、`dns`、`errors`、
/// `connections`、`recent`、`hosts`、`clients` (T14.7)、`bursts` (T14.6)、
/// `profile` (T14.3)、`log`。
/// **`history.*` にはカーネルと cgroup の窓 (`kernel`) も一緒に入る** (T14.12。`/history` と同じ組み立て)。
/// **T14.3 の `/profile` は、入ったらここに 1 行足す** (`parts` に名前が出るので、
/// 読む側は「この版に何が入っていたか」を JSON だけで判別できる)。
///
/// **組み方はディスクに書く起動と停止の 1 枚と同じ** (T39.8): `recent`・`dns`・`hosts`・`profile` を部の
/// 256 KiB で切らずに入れ、全体が [`MAX_SNAPSHOT`] を越えたら [`WHOLE_ORDER`] の順に切った形へ戻す。
pub(in crate::endpoints) fn snapshot(ep: &Endpoint<'_>) -> (u16, &'static str, String) {
    disk_snapshot(ep, Some(MAX_SNAPSHOT), MAX_SNAPSHOT)
}

/// **ディスクに書く 1 枚** (日次・起動・停止。`snapshots` の組み方として預ける。T38.7)。いつもの
/// `/snapshot` も同じ組み方 (T39.8)。
///
/// `recent` を `recent_max` まで入れ、`dns`・`hosts`・`profile` も部の 256 KiB ([`MAX_BODY`]) で切らずに
/// 全体の上限 (`limit`) まで入れる。0.36.34 の停止の 1 枚は全体が 4 MiB の 94% で、この 3 つの部が
/// 部ごとの上限で切れていた (`/dns` は 1,122 行のうち 694 行。締めの「前」の材料が欠けた)。
/// 合計が `limit` を越えるときは [`WHOLE_ORDER`] の順に**切った形に戻してから**いつもの順
/// ([`DROP_ORDER`]) に落とす (全部入れたせいで部ごと `null` にはしない)。
/// `/dns`・`/hosts`・`/profile` の口は変えない。
pub(in crate::endpoints) fn disk_snapshot(
    ep: &Endpoint<'_>,
    recent_max: Option<usize>,
    limit: usize,
) -> (u16, &'static str, String) {
    build_snapshot(ep, recent_max, true, limit)
}

/// [`disk_snapshot`] の本体。`recent_max` が `Some(上限)` なら **`recent` を部の 256 KiB ([`MAX_BODY`]) で
/// 切らずに、その上限まで入れる** (起動と停止と `/snapshot` は 2,000 件を全部。T28.20・T39.8。日次は
/// `snapshots::DAILY_RECENT_MAX` = 1 MiB。T28.46)。`whole` なら `dns`・`hosts`・`profile` も部の上限を外す
/// (T38.7)。`false` は試験だけが使う (T39.8 より前のいつもの `/snapshot` の形)。
///
/// `limit` は全体の上限 (どれも `snapshots::DAILY_MAX_FILE` = 8 MiB。T29.16・T38.7・T39.8・T43.1)。`limit_bytes` に出る。
/// 合計が上限を越えるときは**切った形に戻してから**いつもの順に落とす (全部入れたせいで部ごと `null` にはしない)。
fn build_snapshot(
    ep: &Endpoint<'_>,
    recent_max: Option<usize>,
    whole: bool,
    limit: usize,
) -> (u16, &'static str, String) {
    let mut part = collect_parts(ep, recent_max, whole, limit);
    // 部の上限を外した部 (`recent` は `recent_max` があるときだけ)
    let opened: Vec<&str> = WHOLE_ORDER
        .into_iter()
        .filter(|&name| {
            if name == "recent" {
                recent_max.is_some()
            } else {
                whole
            }
        })
        .collect();
    // 上限超過時は既に取得した JSON から MAX_BODY 境界へ切り詰め、ロックを再取得しない (T45.64)
    fit_whole_parts(&mut part, limit, &opened, cut_part);
    let dropped = drop_to_fit(&mut part, limit);
    let at = crate::cache::now_epoch();
    let uptime = ep.metrics.start_time.elapsed().as_secs();
    let body = render_snapshot(ep.version, uptime, at, limit, &part, &dropped);
    (200, "application/json", body)
}

/// 17 の部を、それぞれの口と同じ関数で組む (T34.91 で `/snapshot` の本体から出した)。
///
/// 並びは `parts` に出る順そのもの。`recent_max` と `whole` は [`build_snapshot`] と同じ。
fn collect_parts(
    ep: &Endpoint<'_>,
    recent_max: Option<usize>,
    whole: bool,
    limit: usize,
) -> Vec<(&'static str, String)> {
    use crate::history::History;
    use crate::metrics::HostSort;

    // 個票はどれも 256 KiB 以下、`/status` は 64 KiB 以下、履歴は 3 本で最大 2 MiB。
    // 先に全部組んでから、合計が上限を越えていたら切った形に戻し、それでも越えれば順に落とす
    // `status` の 3 通りは**今までどおり `hosts[]` も入れる** (軽い形は `/status?hosts=0`
    // だけの話で、`/snapshot` の `parts` は変えない。T25.1 段 2)
    // 共通の `/status` の殻 (`/proc/self/smaps`・`mallinfo2`・`sysinfo` 等) は 1 回だけ組み、
    // 3 通りの `hosts[]` だけを差し込む (T44.8)
    let [status_req, status_err, status_dns] =
        status_bodies(ep, [HostSort::Requests, HostSort::Errors, HostSort::Dns]);
    vec![
        ("status", status_req),
        ("status_errors", status_err),
        ("status_dns", status_dns),
        // `/history` と同じ組み立て (カーネルと cgroup の窓も一緒に入る。T14.12)
        ("history.5", history_body(ep, History::index_for(5), None)),
        ("history.60", history_body(ep, History::index_for(60), None)),
        (
            "history.3600",
            history_body(ep, History::index_for(3600), None),
        ),
        (
            "dns",
            if whole {
                dns_within(Some(DNS_QUERY), limit).2
            } else {
                dns(Some(DNS_QUERY)).2
            },
        ),
        ("errors", errors(ep, Some("n=500")).2),
        ("connections", connections(ep).2),
        (
            "recent",
            match recent_max {
                Some(max) => recent_within(ep, Some(RECENT_QUERY), max.min(limit)).2,
                None => recent(ep, Some(RECENT_QUERY)).2,
            },
        ),
        (
            "hosts",
            if whole {
                hosts_within(ep, Some(HOSTS_QUERY), limit).2
            } else {
                hosts(ep, Some(HOSTS_QUERY)).2
            },
        ),
        // ホスト別の時系列 (上位 16 × 5 分 × 24 時間。T14.22)
        ("hosts_series", host_series(ep, Some("top=16")).2),
        ("clients", clients(ep, Some("limit=1000")).2),
        ("bursts", bursts(ep, Some("n=50")).2),
        // 待ちの段階・スレッドの CPU と状態・ロックの取り合い (T14.3)。
        // `--lite` では `{"profile":"off"}` の 1 行になる
        (
            "profile",
            if whole {
                profile::profile_within(ep, Some(PROFILE_QUERY), limit).2
            } else {
                profile::profile(ep, Some(PROFILE_QUERY)).2
            },
        ),
        ("events", events(ep, Some("n=512")).2),
        ("log", log(ep, Some("n=1000")).2),
    ]
}

/// 組んだ部を 1 つの JSON にする (I/O も時計も読まない純粋な関数。T34.91)。
///
/// `parts` の名前は落とした部 (`null`) も含めて全部 `"parts"` に並び、`dropped` に
/// 落とした名前が並ぶ。`history.*` の部は `"history":{"5":…,"60":…}` に入れ子にする。
fn render_snapshot(
    version: &str,
    uptime: u64,
    at: u64,
    limit: usize,
    part: &[(&'static str, String)],
    dropped: &[&'static str],
) -> String {
    let names: Vec<&'static str> = part.iter().map(|(k, _)| *k).collect();
    let total: usize = overhead_of(part) + part.iter().map(|(_, v)| v.len()).sum::<usize>();

    let mut out = String::with_capacity(total + 1024);
    // 応答の形の版は**いちばん先頭の鍵** (T14.49)。**各部にもそれぞれ入っている**
    // (部はどれもその口の出力そのものなので、切り出して 1 本の応答として読める)
    out.push_str(SCHEMA_HEAD);
    let _ = write!(
        out,
        "\"taken_at\":{},\"version\":\"{}\",\"uptime_secs\":{},\"limit_bytes\":{},\"parts\":[",
        at,
        crate::json::escape(version),
        uptime,
        limit,
    );
    for (i, name) in names.iter().enumerate() {
        let _ = write!(out, "{}\"{}\"", if i == 0 { "" } else { "," }, name);
    }
    out.push_str("],\"dropped\":[");
    for (i, name) in dropped.iter().enumerate() {
        let _ = write!(out, "{}\"{}\"", if i == 0 { "" } else { "," }, name);
    }
    out.push(']');
    // `history` だけは `{"5":…,"60":…,"3600":…}` に入れ子にする (`/history?res=` と同じ鍵)
    let mut history_open = false;
    for (name, body) in part {
        match name.strip_prefix("history.") {
            Some(res) => {
                out.push_str(if history_open { "," } else { ",\"history\":{" });
                history_open = true;
                let _ = write!(out, "\"{}\":{}", res, body);
            }
            None => {
                if history_open {
                    out.push('}');
                    history_open = false;
                }
                let _ = write!(out, ",\"{}\":{}", name, body);
            }
        }
    }
    if history_open {
        out.push('}');
    }
    out.push('}');
    out
}

/// 部の上限を外した部 (`opened`) で合計が `limit` を越えるなら、[`WHOLE_ORDER`] の順に 1 つずつ
/// `cut` (いつもの 256 KiB で切った形) に置き換え、収まったらそこで止める (T28.20・T38.7・T45.64)。
/// 置き換えた部の名前を返す。
fn fit_whole_parts(
    part: &mut [(&'static str, String)],
    limit: usize,
    opened: &[&str],
    mut cut: impl FnMut(&str, &str) -> String,
) -> Vec<&'static str> {
    let mut total: usize = overhead_of(part) + part.iter().map(|(_, v)| v.len()).sum::<usize>();
    let mut cuts = Vec::new();
    for name in WHOLE_ORDER {
        if total <= limit {
            break;
        }
        if !opened.contains(&name) {
            continue;
        }
        if let Some((_, body)) = part.iter_mut().find(|(k, _)| *k == name) {
            let short = cut(name, body);
            total = total - body.len() + short.len();
            *body = short;
            cuts.push(name);
        }
    }
    cuts
}

/// 既に取得済みの全量 JSON から `MAX_BODY` (256 KiB) 境界の有効要素へ切り詰める (T45.64)。
///
/// ロックを再取得せず (`Endpoint` を受け取らない)、`dns`・`hosts`・`recent` は先頭から、
/// `profile` は末尾 (新しい標本側) から `MAX_BODY` の予算に収まる件数だけを残して
/// 末尾の `shown` / `truncated` / `next_offset` (`recent` は `count` も) を更新する。
fn cut_part(name: &str, whole: &str) -> String {
    match name {
        "recent" => cut_prefix_array(whole, "\"recent\":[", true),
        "dns" => cut_prefix_array(whole, "\"entries\":[", false),
        "hosts" => cut_prefix_array(whole, "\"hosts\":[", false),
        "profile" => cut_profile_array(whole),
        _ => unreachable!("切った形の無い部: {}", name),
    }
}

/// JSON 配列 `[...]` のトップレベル要素のバイト範囲 `(start, end)` と閉じ `]` の位置を返す。
fn scan_json_array(s: &str, open_bracket: usize) -> Option<(Vec<(usize, usize)>, usize)> {
    let bytes = s.as_bytes();
    if bytes.get(open_bracket).copied() != Some(b'[') {
        return None;
    }
    let start_pos = open_bracket + 1;
    if bytes.get(start_pos).copied() == Some(b']') {
        return Some((Vec::new(), start_pos));
    }
    let mut spans = Vec::new();
    let mut elem_start = start_pos;
    let mut depth = 0usize;
    let mut in_str = false;
    let mut escape = false;
    for (i, &b) in bytes.iter().enumerate().skip(start_pos) {
        if in_str {
            if escape {
                escape = false;
            } else if b == b'\\' {
                escape = true;
            } else if b == b'"' {
                in_str = false;
            }
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'[' | b'{' => depth += 1,
            b']' | b'}' => {
                if depth == 0 {
                    if b != b']' {
                        return None;
                    }
                    spans.push((elem_start, i));
                    return Some((spans, i));
                }
                depth -= 1;
            }
            b',' if depth == 0 => {
                spans.push((elem_start, i));
                elem_start = i + 1;
            }
            _ => {}
        }
    }
    None
}

/// JSON 末尾のプリミティブ欄 `"<key>":<val>` を `new_val` に差し替える。
fn replace_json_field(tail: &str, key: &str, new_val: &str) -> String {
    let needle = format!("\"{}\":", key);
    let Some(pos) = tail.rfind(&needle) else {
        return tail.to_string();
    };
    let val_start = pos + needle.len();
    let val_end = tail[val_start..]
        .find([',', '}'])
        .map_or(tail.len(), |i| val_start + i);
    let mut out = String::with_capacity(tail.len() - (val_end - val_start) + new_val.len());
    out.push_str(&tail[..val_start]);
    out.push_str(new_val);
    out.push_str(&tail[val_end..]);
    out
}

/// `dns`・`hosts`・`recent` 用: 先頭から `MAX_BODY - TRAILER` に収まる要素だけを残す。
fn cut_prefix_array(whole: &str, arr_key: &str, update_count: bool) -> String {
    let Some(key_pos) = whole.find(arr_key) else {
        return whole.to_string();
    };
    let open_bracket = key_pos + arr_key.len() - 1;
    let Some((spans, close_bracket)) = scan_json_array(whole, open_bracket) else {
        return whole.to_string();
    };
    let budget = MAX_BODY - TRAILER;
    let mut out_len = open_bracket + 1;
    let mut shown = 0usize;
    let mut cut = false;
    let mut cut_end = open_bracket + 1;
    for &(start, end) in &spans {
        let item_len = end - start;
        if out_len + item_len + 2 > budget {
            cut = true;
            break;
        }
        if shown > 0 {
            out_len += 1;
        }
        out_len += item_len;
        cut_end = end;
        shown += 1;
    }
    if !cut {
        return whole.to_string();
    }
    let shown_s = shown.to_string();
    let mut tail = whole[close_bracket + 1..].to_string();
    if update_count {
        tail = replace_json_field(&tail, "count", &shown_s);
    }
    tail = replace_json_field(&tail, "shown", &shown_s);
    tail = replace_json_field(&tail, "truncated", "true");
    tail = replace_json_field(&tail, "next_offset", &shown_s);
    let mut out = String::with_capacity(cut_end + 1 + tail.len());
    out.push_str(&whole[..cut_end]);
    out.push(']');
    out.push_str(&tail);
    out
}

/// `profile` 用: 新しい方 (配列末尾) から `MAX_BODY - HEADER_ROOM` に収まる標本だけを残す。
fn cut_profile_array(whole: &str) -> String {
    const ARR_KEY: &str = "\"samples\":[";
    let Some(key_pos) = whole.find(ARR_KEY) else {
        return whole.to_string();
    };
    let open_bracket = key_pos + ARR_KEY.len() - 1;
    let Some((spans, close_bracket)) = scan_json_array(whole, open_bracket) else {
        return whole.to_string();
    };
    let budget = MAX_BODY.saturating_sub(profile::HEADER_ROOM);
    let mut used = 0usize;
    let mut shown = 0usize;
    let mut cut = false;
    let mut keep_start = close_bracket;
    for &(start, end) in spans.iter().rev() {
        let row_len = end - start;
        if used + row_len + 1 > budget {
            cut = true;
            break;
        }
        used += row_len + 1;
        keep_start = start;
        shown += 1;
    }
    if !cut {
        return whole.to_string();
    }
    let shown_s = shown.to_string();
    let mut tail = whole[close_bracket + 1..].to_string();
    tail = replace_json_field(&tail, "shown", &shown_s);
    tail = replace_json_field(&tail, "truncated", "true");
    tail = replace_json_field(&tail, "next_offset", &shown_s);
    let kept = if shown == 0 {
        ""
    } else {
        &whole[keep_start..close_bracket]
    };
    let mut out = String::with_capacity(open_bracket + 1 + kept.len() + 1 + tail.len());
    out.push_str(&whole[..open_bracket + 1]);
    out.push_str(kept);
    out.push(']');
    out.push_str(&tail);
    out
}

/// 頭 (`taken_at` など) と鍵の飾りぶんの余白。
fn overhead_of(part: &[(&'static str, String)]) -> usize {
    512 + part.iter().map(|(k, _)| k.len() + 8).sum::<usize>()
}

/// 合計が `limit` を越えていたら [`DROP_ORDER`] の順に `null` へ置き換え、落とした名前を返す。
///
/// 落とす順は「大きい割に後から取り直せるもの」から: `recent` (2,000 件) →
/// `log` (1,000 行) → `history.5` (5 秒標本 720 本。60 秒と 3600 秒があれば形は見える)。
fn drop_to_fit(part: &mut [(&'static str, String)], limit: usize) -> Vec<&'static str> {
    let mut total: usize = overhead_of(part) + part.iter().map(|(_, v)| v.len()).sum::<usize>();
    let mut dropped = Vec::new();
    for name in DROP_ORDER {
        if total <= limit {
            break;
        }
        if let Some((_, body)) = part.iter_mut().find(|(k, _)| *k == name) {
            total = total - body.len() + 4;
            *body = "null".to_string();
            dropped.push(name);
        }
    }
    dropped
}

#[cfg(test)]
mod tests;
