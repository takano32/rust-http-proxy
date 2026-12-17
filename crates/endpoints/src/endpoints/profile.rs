//! `/profile?res=5|60` — 待ちの段階・スレッドの CPU と状態・ロックの取り合い (T14.3)。
//!
//! `/history` と同じく**標本は配列の配列**で返す (キーは 1 回だけ)。1 標本の中身は
//!
//! ```text
//! [t, requests, cpu_us, [connect の 7 段], [forward の 6 段], [役割 9 つ], [ロック 4 つ],
//!  [待ち行列 3 つ], [上位スレッド 最大 8], [走れずに待った時間 9 つ],
//!  [ユーザー空間の CPU 9 つ], プロセスのユーザー空間の CPU]
//! ```
//!
//! で、段階 1 つは `[count, ms_sum, ms_max, [12 段 + 上限なし]]`、役割 1 つは
//! `[cpu_us, samples, [状態 22 枠]]`、上位スレッド 1 本は
//! `[tid, "comm", roles の添字, cpu_us, running]` (T15.0)。
//! **件数 0 の段階と標本 0 の役割と上位スレッドの無い窓は `0` 1 文字**で書くので、
//! 静かな窓は 1 標本 60 バイト程度にしかならない。`run_delay_us` は
//! `/proc/<tid>/schedstat` が読めない環境では `null`。`user_us` (役割ごと) と `cpu_user_us`
//! (プロセス全体) は CPU のうちユーザー空間のぶん (us。T16.0)。カーネル側は `cpu_us` から引く。
//!
//! 応答は [`super::recent::MAX_BODY`] (256 KiB) 以下 (ディスクに書くスナップショットの部だけは全体の上限まで。T38.7)。入り切らないときは**新しい方を残して**
//! 古い標本から落とし、`"truncated":true` を出す (`/errors` などと同じ方針)。
//! 落ちたぶんは **`?offset=`** で続きが引ける (`?n=` は 1 枚に返す標本の数。T15.0)。
//! **`?summary=1` は標本を返さず**、5 分 / 1 時間 / 全部の 3 段に畳んだ CPU/要求 だけを返す
//! (**重い口の扱いから外してある**ので、スナップショットを組んでいる最中でも 503 にならない)。
//!
//! `--lite` では段階の時計も読んでいないので `{"profile":"off"}` だけを返す。

use std::fmt::{self, Write as _};

/// `Option<f64>` を一時 `String` なしで小数 2 桁または `null` として書く (T46.63)。
struct OptF64(Option<f64>);

impl fmt::Display for OptF64 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Some(v) => write!(f, "{:.2}", v),
            None => f.write_str("null"),
        }
    }
}

use super::{Endpoint, has_flag_in, next_offset, offset_param_in, param, parse_query};
use crate::metrics::{SCHEMA, SCHEMA_HEAD};
use crate::profile::{self, Profile};

/// 標本を書ける上限 (末尾のキーの並びぶんを空ける)。
pub(super) const HEADER_ROOM: usize = 4096;

/// `?summary=1` が畳む 3 段 (名前と秒数。`all` = 環に残っている全部)。
const SPANS: [(&str, u64); 3] = [("5m", 300), ("1h", 3600), ("all", 0)];

/// 1 標本の並び (`/history` の `keys` と同じ役。新しい欄は末尾にだけ足す)。
const SAMPLE_KEYS: [&str; 13] = [
    "t",
    "requests",
    "cpu_us",
    "connect",
    "forward",
    "threads",
    "locks",
    "queue",
    "threads_top",
    "run_delay_us",
    "user_us",
    "cpu_user_us",
    // T39.11: `conn` 役の CPU を要求・中継・空きに振り分けた us (並びは頭の `conn_split`)
    "conn_split",
];

/// 1 枚の頁の位置 (`?n=` `?offset=` と、環の何本のうち何本を出したか)。
struct Page {
    total: usize,
    shown: usize,
    cut: bool,
    n: usize,
    offset: usize,
}

/// `/profile?res=5|60&n=&offset=&summary=1&all=1` を組み立てる。
///
/// 既定の上限は [`super::recent::MAX_BODY`] (256 KiB)。`?all=1` を付けたときだけ上限を
/// [`crate::snapshots::DAILY_MAX_FILE`] (8 MiB = `/snapshot` と同じ) に広げて 1 回で全標本を返す (T44.8)。
pub fn profile(ep: &Endpoint<'_>, query: Option<&str>) -> (u16, &'static str, String) {
    let params = parse_query(query.unwrap_or(""));
    let limit = if has_flag_in(&params, "all") {
        crate::snapshots::DAILY_MAX_FILE as usize
    } else {
        super::recent::MAX_BODY
    };
    profile_within_params(ep, &params, limit)
}

/// [`profile`](fn@profile) の本体。`limit` は応答の上限 (ふだんは 256 KiB、ディスクに書く
/// スナップショットの部だけ全体の上限。T38.7)。
pub(super) fn profile_within(
    ep: &Endpoint<'_>,
    query: Option<&str>,
    limit: usize,
) -> (u16, &'static str, String) {
    let params = parse_query(query.unwrap_or(""));
    profile_within_params(ep, &params, limit)
}

/// 解いた問い合わせから `/profile` の本文を組む (1 リクエストで `parse_query` は 1 回。T45.63)。
fn profile_within_params(
    ep: &Endpoint<'_>,
    params: &[(String, String)],
    limit: usize,
) -> (u16, &'static str, String) {
    if ep.lite {
        return (
            200,
            "application/json",
            format!("{{\"schema\":{},\"profile\":\"off\"}}", SCHEMA),
        );
    }
    let num = |key: &str| param(params, key).and_then(|v| v.parse::<u64>().ok());
    let res = num("res").map(Profile::index_for).unwrap_or(0);
    let p = &ep.metrics.profile;
    // 標本を返さない要約 (**重い口ではない**。T15.0)
    if has_flag_in(params, "summary") {
        return (200, "application/json", summary(ep, res));
    }
    // `n=` と `offset=` の端はその解像度の環の大きさ (720 本 / 1,440 本)
    let cap = profile::RESOLUTIONS[res].1;
    let n = num("n").map_or(cap, |v| (v as usize).clamp(1, cap));
    // `offset=` の読み方は 3 つの口で 1 か所 (`super::offset_param_in`)
    let offset = offset_param_in(params, cap);
    let budget = limit.saturating_sub(HEADER_ROOM);
    let (rows, shown, total, cut) = p.rows_within_page(res, budget, n, offset);

    let mut out = String::with_capacity(rows.len() + HEADER_ROOM);
    write_head(&mut out, p, res);
    out.push_str(&rows);
    let page = Page {
        total,
        shown,
        cut,
        n,
        offset,
    };
    write_tail(&mut out, p, res, &page);
    (200, "application/json", out)
}

/// 停止の 1 枚の隣に書く `/profile?res=60` の全部 (T40.0)。`limit` は全体の上限 (8 MiB。T43.1)。
///
/// 中身は `/profile?res=60` の応答の形そのもので、`n` はその解像度の全部 (1,440)・`offset` は 0。
/// 上限に入れば `offset=` で繋いだ 1,440 標本と同じ標本が並び (`truncated` は偽、`next_offset` は `null`)、
/// 締めの道具 (`scripts/collect-deployed.sh --closeout`) がそのまま `--profile-before` に渡せる。
/// 越えるときは新しい方を残して古い方から落とし、`truncated` が立つ (いつもの口と同じ)。
pub(super) fn shutdown_profile(ep: &Endpoint<'_>, limit: usize) -> String {
    profile_within(ep, Some(SHUTDOWN_QUERY), limit).2
}

/// [`shutdown_profile`] の問い合わせ (1 分の解像度の全部)。
const SHUTDOWN_QUERY: &str = "res=60";

/// 標本の前まで: 版・解像度・段階とロックの名前・1 標本の並び (`"samples":[` まで。T34.95)。
fn write_head(out: &mut String, p: &Profile, res: usize) {
    // 応答の形の版は**いちばん先頭の鍵** (T14.49)
    out.push_str(SCHEMA_HEAD);
    // `cpu_source` (T41.2): 役割ごとの CPU を何で数えたか (`schedstat` の ns / `stat` の tick)
    let _ = write!(
        out,
        "\"interval_secs\":{},\"sample_ms\":{},\"sampler\":\"{}\",\"cpu_source\":\"{}\",\"bounds_ms\":[",
        profile::RESOLUTIONS[res].0,
        profile::sample_ms(),
        p.sampler().name(),
        p.cpu_source()
    );
    join(out, crate::history::WINDOW_BOUNDS_MS.iter(), |o, b| {
        let _ = write!(o, "{}", b);
    });
    out.push_str("],\"stages\":{\"connect\":[");
    join(out, profile::CONNECT_STAGES.iter(), quoted);
    out.push_str("],\"forward\":[");
    join(out, profile::FORWARD_STAGES.iter(), quoted);
    out.push_str("]},\"roles\":[");
    join(out, profile::ROLES.iter(), quoted);
    out.push_str("],\"states\":[");
    join(out, profile::state_names().iter(), quoted);
    out.push_str("],\"lock_names\":[");
    join(out, crate::sync::LOCK_NAMES.iter(), quoted);
    // 標本の `conn_split` の並び (T39.11)
    out.push_str("],\"conn_split\":[");
    join(out, profile::CONN_SPLIT.iter(), quoted);
    // 1 標本の並び (`/history` の `keys` と同じ役)
    out.push_str("],\"keys\":[");
    join(out, SAMPLE_KEYS.iter(), quoted);
    out.push_str("],\"samples\":[");
}

/// 標本の後ろ: 通算・直近 5 分の要約・頁の位置 (閉じ括弧まで。T34.95)。
fn write_tail(out: &mut String, p: &Profile, res: usize, page: &Page) {
    out.push_str("],\"locks_total\":[");
    join(out, crate::sync::lock_contended().iter(), |o, v| {
        let _ = write!(o, "{}", v);
    });
    out.push_str("],\"queue_total\":[");
    join(out, crate::sync::queue_totals().iter(), |o, v| {
        let _ = write!(o, "{}", v);
    });
    out.push_str("],\"unknown_syscalls\":[");
    join(out, p.unknown_syscalls().iter(), |o, (nr, n)| {
        let _ = write!(o, "[\"sys_{}\",{}]", nr, n);
    });
    // 直近 5 分の要約 (**プロセスの CPU/要求**。`docs/status.md` の loopback の 41 us/要求 と同じ物差し)
    let recent = p.recent_totals(res, 300 / profile::RESOLUTIONS[res].0 as usize);
    let _ = write!(
        out,
        "],\"recent\":{{\"secs\":{},\"requests\":{},\"cpu_us\":{},\"cpu_per_request_us\":{},\"cpu_user_us\":{}}}",
        300,
        recent.requests,
        recent.cpu_us,
        OptF64(recent.cpu_per_request_us()),
        recent.cpu_user_us
    );
    // 新しい欄は**末尾**に足す (古い読み手はそのまま動く)。`next_offset` が `null` なら
    // その並びはここで終わり = もう続きは無い
    let _ = write!(
        out,
        ",\"count\":{},\"shown\":{},\"truncated\":{},\"n\":{},\"offset\":{},\"next_offset\":{}}}",
        page.total,
        page.shown,
        page.cut,
        page.n,
        page.offset,
        next_offset(page.offset, page.shown, page.total)
    );
}

/// `?summary=1` — 標本を返さず、5 分 / 1 時間 / 全部の 3 段に畳んだ CPU/要求 だけ (T15.0)。
///
/// スナップショット 1 枚に入り切らないほど標本があるときでも、**どの解像度が何本残っていて、
/// この機械が 1 要求に何 us 使っているか**はこれ 1 本で読める。標本を組まないので
/// [`super::is_heavy`] からも外してあり、`/snapshot` を組んでいる最中でも 200 で返る。
fn summary(ep: &Endpoint<'_>, res: usize) -> String {
    let p = &ep.metrics.profile;
    let interval = profile::RESOLUTIONS[res].0;
    let count = p.len(res);
    let mut out = String::with_capacity(1024);
    out.push_str(SCHEMA_HEAD);
    let _ = write!(
        out,
        "\"summary\":true,\"interval_secs\":{},\"sample_ms\":{},\"sampler\":\"{}\",\"spans\":[",
        interval,
        profile::sample_ms(),
        p.sampler().name()
    );
    join(&mut out, SPANS.iter(), |o, (name, secs)| {
        // `all` (秒数 0) は環に残っている全部。ほかは「その秒数ぶんの標本数」で切る
        let want = match *secs {
            0 => count,
            s => (s / interval.max(1)) as usize,
        };
        let folded = want.min(count);
        let s = p.recent_totals(res, want);
        let _ = write!(
            o,
            "{{\"name\":\"{}\",\"secs\":{},\"samples\":{},\"requests\":{},\"cpu_us\":{},\"cpu_per_request_us\":{},\"cpu_user_us\":{}}}",
            name,
            folded as u64 * interval,
            folded,
            s.requests,
            s.cpu_us,
            OptF64(s.cpu_per_request_us()),
            s.cpu_user_us
        );
    });
    let _ = write!(
        out,
        "],\"count\":{},\"capacity\":{}}}",
        count,
        profile::RESOLUTIONS[res].1
    );
    out
}

/// `,` 区切りで並べる小道具 (`json` の配列を組み立てるだけ)。
fn join<T>(
    out: &mut String,
    items: impl Iterator<Item = T>,
    mut write: impl FnMut(&mut String, T),
) {
    for (i, item) in items.enumerate() {
        if i > 0 {
            out.push(',');
        }
        write(out, item);
    }
}

fn quoted(out: &mut String, s: &&str) {
    let _ = write!(out, "\"{}\"", s);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 1 標本の並び 13 個は、この順のまま (読む側は添字で引く。T34.95。末尾の `conn_split` は T39.11)。
    #[test]
    fn the_sample_keys_keep_their_order() {
        assert_eq!(
            SAMPLE_KEYS,
            [
                "t",
                "requests",
                "cpu_us",
                "connect",
                "forward",
                "threads",
                "locks",
                "queue",
                "threads_top",
                "run_delay_us",
                "user_us",
                "cpu_user_us",
                "conn_split"
            ]
        );
        let m = crate::metrics::Metrics::new();
        let mut out = String::new();
        write_head(&mut out, &m.profile, 0);
        assert!(out.starts_with(SCHEMA_HEAD), "{}", out);
        // 前は 1 本の文字列で書いていた並びに、T39.11 の `conn_split` を足した形
        assert!(
            out.ends_with(
                "],\"conn_split\":[\"request\",\"relay\",\"idle\"],\
                 \"keys\":[\"t\",\"requests\",\"cpu_us\",\"connect\",\"forward\",\"threads\",\
                 \"locks\",\"queue\",\"threads_top\",\"run_delay_us\",\"user_us\",\"cpu_user_us\",\
                 \"conn_split\"],\"samples\":["
            ),
            "{}",
            out
        );
        for key in [
            "\"interval_secs\":",
            "\"bounds_ms\":[",
            "\"stages\":{\"connect\":[",
            "],\"forward\":[",
            "]},\"roles\":[",
            "],\"states\":[",
            "],\"lock_names\":[",
        ] {
            assert!(out.contains(key), "{} が無い: {}", key, out);
        }
    }

    /// 1 分の環を 1,440 本の忙しい標本で埋める (役割 9 つ・上位スレッド 8 本・段階・走れずに待った時間)。
    fn fill_busy_day(m: &crate::metrics::Metrics) {
        use crate::profile::{ROLES, RoleWindow, Sample, Stages, TOP_THREADS, TopThread};
        let role = RoleWindow {
            cpu_us: 1_234_567,
            user_us: 234_567,
            samples: 6_000,
            states: [999; crate::profile::NSTATES],
        };
        let mut comm = [0u8; 16];
        comm[..15].copy_from_slice(b"conn-worker-123");
        let top = TopThread {
            cpu_us: 9_876_543,
            tid: 4_000_000,
            running: 60,
            role: 1,
            comm,
        };
        let mut stages = Stages::default();
        let d = crate::metrics::Detail {
            dns_ms: 7,
            connect_ms: 23,
            ..crate::metrics::Detail::default()
        };
        stages.observe_connect(&d);
        stages.observe_forward(&d);
        let busy = Sample {
            requests: 12_345,
            cpu_us: 4_567_890,
            stages,
            threads: [role; ROLES.len()],
            locks: [123; crate::sync::LOCK_NAMES.len()],
            queue_waited: 12,
            queue_ms_sum: 345,
            queue_ms_max: 67,
            threads_top: [top; TOP_THREADS],
            run_delay_us: Some([123_456; ROLES.len()]),
            cpu_user_us: 1_234_567,
            conn_split: [1_000_000, 200_000, 34_567],
            ..Sample::default()
        };
        // 5 秒の標本を 1 日 + 1 分ぶん足す (1 分の窓は次の分の頭で閉じる)
        let start = 1_800_000_000 / 60 * 60;
        for i in 0..(profile::RESOLUTIONS[1].1 as u64 + 1) * 12 {
            m.profile.push(Sample {
                t: start + i * 5,
                ..busy
            });
        }
    }

    /// 停止の隣に書く `/profile?res=60` (T40.0) は、`offset=` で繋いだ 1,440 標本と同じ標本を 1 枚に持ち、
    /// 頭と尾は `/profile?res=60` の形のまま (`truncated` は偽・`next_offset` は `null`)。大きさと組む時間も出す。
    #[test]
    fn the_shutdown_profile_holds_every_minute_of_the_day() {
        let m = crate::metrics::Metrics::new();
        fill_busy_day(&m);
        let cache = crate::cache::Cache::new(crate::cache::CacheConfig::disabled());
        let concurrency = || crate::metrics::Concurrency {
            max_conns: 0,
            max_threads: 0,
            live_threads: 0,
            idle_threads: 0,
            queued_jobs: 0,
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
        let limit = crate::snapshots::DAILY_MAX_FILE as usize;
        let t = std::time::Instant::now();
        let whole = shutdown_profile(&ep, limit);
        let took = t.elapsed();
        let cap = profile::RESOLUTIONS[1].1;
        println!(
            "T40.0 忙しい標本 {} 本の停止の隣の /profile?res=60: {} B (上限 {} B の {:.0}%)、組むのに {:.1} ms",
            cap,
            whole.len(),
            limit,
            whole.len() as f64 * 100.0 / limit as f64,
            took.as_secs_f64() * 1000.0
        );
        assert!(whole.len() <= limit, "{} B", whole.len());
        assert!(whole.contains("\"interval_secs\":60,"), "{}", &whole[..200]);
        assert!(
            whole.ends_with(&format!(
                ",\"count\":{0},\"shown\":{0},\"truncated\":false,\"n\":{0},\"offset\":0,\"next_offset\":null}}",
                cap
            )),
            "{}",
            &whole[whole.len() - 200..]
        );
        // いつもの口の頁を `offset=` で繋いだ標本の並びと同じ (`collect_follow.py profile-join` と同じ繋ぎ方)
        let rows = |body: &str| -> String {
            let from = body.find("\"samples\":[").unwrap() + "\"samples\":[".len();
            let to = body.find("],\"locks_total\":").unwrap();
            body[from..to].to_string()
        };
        let mut pages: Vec<String> = Vec::new();
        let mut offset = 0;
        loop {
            let page = profile(&ep, Some(&format!("res=60&offset={}", offset))).2;
            assert!(page.len() <= super::super::recent::MAX_BODY);
            pages.push(rows(&page));
            let at = page.rfind("\"next_offset\":").unwrap() + "\"next_offset\":".len();
            match page[at..].trim_end_matches('}').parse::<usize>() {
                Ok(next) => offset = next,
                Err(_) => break,
            }
        }
        assert!(pages.len() > 1, "1 枚に入り切らない量で試す");
        pages.reverse();
        assert_eq!(rows(&whole), pages.join(","));
        // 頭 (`samples` の前) もいつもの口と同じ
        let head = |body: &str| body[..body.find("\"samples\":[").unwrap()].to_string();
        assert_eq!(head(&whole), head(&profile(&ep, Some("res=60")).2));
    }

    /// 尾は通算・直近 5 分・頁の位置の順で、頁の位置は末尾 (T34.95)。
    #[test]
    fn the_tail_ends_with_the_page_position() {
        let m = crate::metrics::Metrics::new();
        let mut out = String::new();
        let page = Page {
            total: 3,
            shown: 2,
            cut: true,
            n: 5,
            offset: 0,
        };
        write_tail(&mut out, &m.profile, 0, &page);
        assert!(out.starts_with("],\"locks_total\":["), "{}", out);
        let order = [
            "],\"queue_total\":[",
            "],\"unknown_syscalls\":[",
            "],\"recent\":{\"secs\":300,\"requests\":0,\"cpu_us\":0,\"cpu_per_request_us\":null,",
        ];
        let mut at = 0;
        for key in order {
            let i = out[at..]
                .find(key)
                .unwrap_or_else(|| panic!("{} が無い: {}", key, out));
            at += i + key.len();
        }
        assert!(
            out.ends_with(
                ",\"count\":3,\"shown\":2,\"truncated\":true,\"n\":5,\"offset\":0,\"next_offset\":2}"
            ),
            "{}",
            out
        );
        // 続きが無ければ `null`
        let mut out = String::new();
        let last = Page {
            total: 3,
            shown: 1,
            cut: false,
            n: 1,
            offset: 2,
        };
        write_tail(&mut out, &m.profile, 0, &last);
        assert!(
            out.ends_with("\"offset\":2,\"next_offset\":null}"),
            "{}",
            out
        );
    }

    /// T44.8: `/profile?res=60` は既定では 256 KiB で打ち切るが、`?all=1` を付けると
    /// 8 MiB 上限で全 1,440 標本を 1 回で返し、`shutdown_profile` と 1 バイト違わず一致する。
    #[test]
    fn profile_all_flag_returns_all_buckets_without_changing_default() {
        let m = crate::metrics::Metrics::new();
        fill_busy_day(&m);
        let cache = crate::cache::Cache::new(crate::cache::CacheConfig::disabled());
        let concurrency = || crate::metrics::Concurrency {
            max_conns: 0,
            max_threads: 0,
            live_threads: 0,
            idle_threads: 0,
            queued_jobs: 0,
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
        let default_body = profile(&ep, Some("res=60")).2;
        assert!(default_body.len() <= super::super::recent::MAX_BODY);
        assert!(default_body.contains("\"truncated\":true"));

        let all_zero = profile(&ep, Some("res=60&all=0")).2;
        assert_eq!(all_zero, default_body, "all=0 は既定と同じ");

        let all_body = profile(&ep, Some("res=60&all=1")).2;
        let limit = crate::snapshots::DAILY_MAX_FILE as usize;
        let expected = shutdown_profile(&ep, limit);
        assert_eq!(all_body, expected, "all=1 は shutdown_profile と完全一致");
        assert!(all_body.len() > super::super::recent::MAX_BODY);
        assert!(all_body.contains("\"truncated\":false"));
        assert!(all_body.ends_with("\"next_offset\":null}"));
    }
}
