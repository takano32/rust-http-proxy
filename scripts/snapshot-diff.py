#!/usr/bin/env python3
# 2 枚の `/snapshot` から「**何が変わったか**」を全部出す (TODO.md T14.17)。
#
# T14.0 の分析は `/status` の差分・`/history` の再起動時刻での切り分け・`/dns` の個票・
# `/hosts` の差分を手作業で組み合わせたもので、Python を 5 回書いた。それを 1 コマンドにする。
# 出力は Markdown なので `TODO.md` にそのまま貼れる。
#
# 使い方:
#   scripts/snapshot-diff.py A.json B.json [--aaaa FILE | --no-dns] [--criteria phase22]
#                            [--out md|json] [--top N] [--burst N] [--major-hosts a,b,c]
#                            [--group domain] [--daily FILE]
#                            [--profile FILE] [--profile-before FILE]
#                            [--zero FILE] [--daily-snapshots DIR]
#     scripts/snapshot-diff.py status/2026-09-1*-snapshot.json
#     scripts/snapshot-diff.py a.json b.json --criteria phase14 >> TODO.md
#
#   **`/snapshot` より前の形** (`/status` と `/history` を 1 本ずつ curl で取ったファイル群) からも
#   組める。`--from-files` に **時刻までの接頭辞**を渡すと `PREFIX-*` を集めて 1 枚に見立てる:
#     scripts/snapshot-diff.py --from-files status/2026-09-12T2018Z \
#                              --from-files status/2026-09-16T0106Z
#   (`-status` `-history_res_3600` `-hosts_sort_requests_limit_1000` `-dns_sort_misses_limit_300`
#    `-errors_n_500` `-connections` `-log_n_500` … を名前で見分ける。取得時刻は接頭辞の
#    `YYYY-MM-DDTHHMM[SS]Z` から読む。`-metrics` と `-dashboard` は JSON ではないので見ない。)
#
# 出すもの (T14.17):
#   1. 再起動をまたいでいるか (`uptime_secs` / `since_start_secs` と `version`)
#   2. `/history` を**再起動時刻で切った**平常時 (1 時間 300 本未満の標本) の前後 — T14.0 の表の形。
#      `/history` の確立の区間には**失敗した接続の時間も入っている**ので、後のスナップショットの `/recent` から
#      **成功した接続だけ**の確立時間も 1 行並べる (T20.1。`--criteria` が phase14〜phase18 のときは
#      出さない — その 4 つの出力は過去の判定を出し直せるように 1 文字も変えない)
#   3. ホスト別 (`/hosts` 最大 1,000 件) の差分 (`status-diff.py` と同じ読み方)。
#      **`--group domain` で eTLD+1 にまとめられる** (T14.54。`img.dlsite.jp` と
#      `www.dlsite.jp` が `dlsite.jp` の 1 行。`www.dlsite.com` は別の単位)
#   4. 接続元別 (`/clients`) の差分と**新しく現れた接続元**
#   5. 名前解決 (`/dns`) の warm と引き直し
#   6. その間の出来事 (`/events`。無い版では飛ばす)
#   7. エラーの原因別の件数 (`/hosts` の `errors_by_cause` の差分と `/errors` の個票)
#   8. バーストの写真 (`/bursts`。無ければ `/history` から山の数だけ出す)
#   9. `--criteria phase14|phase15|phase17|phase18|phase20|phase21|phase22|phase23|phase24|phase25|phase26|phase27|phase28|phase29|phase30|T35|T36|T37|T38|T39|T40|T41|T43` で **Phase の完了の定義に対する判定表**
#      (満たした / 届かず / 判定できず)。判定の 1 行 = 1 つの関数で、`RULES` に並べてある
#      (**判定の部は `scripts/snapshot_criteria.py`**。T20.1 で割った)
#      (T15.0。**材料の部がスナップショットに無ければ「判定できず」**で、0 とは書かない)。
#      phase18 (T18.2) は phase17 の 8 行 + `--zero FILE` (0 時間のスナップショット) からの
#      `heap_used + mmap` の増え + `ipv6.request_probes` の 10 行。
#      phase20 (T20.1) は同じ 10 行の物差しを直したもの: `heap_used + mmap` から
#      `cache_memory` を引き、ミス率・`timeout`・`dns_warm` の最大の 3 行は表示だけ (集計に数えない)。
#      phase21 (T21.2) は phase20 の 10 行のうち 3 行の読み方を直したもの: 平常時のミスは表示だけ
#      (日ごとの幅と `cold` / `expired` の内訳)、conn 役の CPU/要求 は前か後の `/profile` が 12 時間に
#      満たなければ「参考」(集計に数えない)、`ipv6.request_probes` は 0 時間のスナップショットから 3 時間以内なら満たす。
#      phase22 (T22.1) は phase21 の 10 行 + 22a の 4 行 (`dns_slow` の新しい閾・T22.4 の戻す条件 2 つと目安)。
#      **平常時の切り方もこの定義だけ違う**: 300 本と、その期間の 1 標本の本数の中央値の 3 倍の大きい方
#      以上をバーストとする (`snapshot_criteria.normal_limit`)
#      `--daily-snapshots DIR` を足すと、`DIR` の日次のスナップショット (`<日付>T000000Z-snapshot.json`) のうち
#      後のスナップショットと同じ版のものを時刻順に並べた `memory` と `ipv6.attempts` の表が判定表の下に付く
#
# **応答の形の版 (`schema`。T14.49)**: 新しいプロキシの応答は先頭に `"schema":1` を持ちます。
# 読む側は版で分岐しますが、**版の無い古い出力 (版 0) も今までどおり読めます**
# (`status/` に残っているスナップショットはどれも版の無い形)。読んだ版は出力の
# 「形の版 `schema` A → B」の行と `--out json` の `a.schema` / `b.schema` に出ます。
#
# **平常時の切り出し方** (T14.0 と同じ): `/history?res=3600` の標本のうち **1 時間 300 本未満**
# のものだけを使う。バーストの時間帯 (2026-09-11 17〜23 時のような) を混ぜると、ミス 1 回の平均が
# 12.6 ms から 36.0 ms に化けて「直した効き」が読めなくなる。分位点の補間は
# `crates/metrics-profile/src/window.rs` の `Window::quantile_ms` と同じ (`proxydata.quantile_ms`)。
#
# **前後の境目**: 2 枚の間に再起動があれば**再起動の時刻**、無ければ **A の取得時刻**。
# 再起動をまたぐと `/status` の通算 (`total_requests` や `dns.misses`) は引き算できないので、
# そのときは「起動から」の値として出す (引き算できるのは `.rrd` に残る `/hosts` `/clients`)。
#
# 依存は Python 3 の標準ライブラリだけ (このリポジトリの方針どおり外部パッケージを使わない)。

import argparse
import glob
import json
import math
import os
import re
import sys

# 読む部分は `scripts/proxydata.py` (`status-diff.py` と共有)
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from proxydata import (  # noqa: E402
    CAUSE_NAMES,
    FOLDED_MARK,
    fmt_bytes,
    group_by_domain,
    is_folded,
    load,
    median,
    quantile_ms,
    resolve_aaaa,
    host_rotation,
    row_of,
    schema_of,
    taken_at_from_name,
    warn_newer,
)

# 判定の部 (`--criteria`) と、差分と判定の両方が使う小物は `scripts/snapshot_criteria.py` に
# 割ってある (T20.1)。**同じ名前で取り込み直す**ので、この道具の使い方・出力・外から見える名前
# (`sd.CRITERIA` `sd.RULES` `sd.judge` `sd.part` …。テストと `weekly-report.py` が使う) は変わらない
from snapshot_criteria import (  # noqa: E402,F401
    BURST_MEDIAN_K,
    BURST_PER_HOUR,
    CRITERIA, CRITERIA_ALIASES, criteria_name,
    FROZEN,
    HFIELDS,
    MAJOR_HOSTS,
    MET,
    MISSED,
    PHASE14,
    PHASE15,
    PHASE17,
    PHASE18,
    PHASE20,
    PHASE21,
    PHASE22,
    PHASE23,
    PHASE24,
    PHASE25,
    REFERENCE,
    RULES,
    SHOWN,
    UNKNOWN,
    _p14_connect_p50,
    _p14_dns_per_connect,
    _p14_major_hosts,
    _p14_overload,
    _p15_closed_shape,
    _p15_conn_cores,
    _p15_miss_band,
    _p15_refresh_rate,
    _p15_timeout,
    _p15_watch_host,
    _p17_cgroup,
    _p17_conn_per_request,
    _p17_events,
    _p17_warm_max,
    _p18_heap,
    _p18_request_probes,
    _p20_heap,
    _p20_timeout,
    _p20_warm_max,
    _p20_watch_host,
    _p21_conn_per_request,
    _p21_miss_band,
    _p21_request_probes,
    _p22_connect_errors,
    _p22_dns_slow,
    _p22_events,
    _p22_refresh_and_stale_misses,
    _p22_refresh_rate,
    _p22_stale_retries,
    anomaly_rates,
    cgroup_since_start,
    change,
    counter_rates,
    daily_band,
    display_only,
    dns_counter,
    dns_name_refreshes,
    dns_slow_events,
    history_res,
    judge,
    mb,
    memory_of,
    merged_histories,
    merged_history,
    minute_parts,
    miss_kinds,
    miss_rate,
    ms,
    n,
    norm_history,
    normal_limit,
    part,
    per_hour,
    profile_cost,
    profile_role_cores,
    profile_source,
    profile_span,
    ratio,
    render_criteria,
    restart_info,
    stamp,
    tunnel_closes,
    uptime_text,
)


# ---------------------------------------------------------------- 読み込み

def classify(suffix):
    """ファイル名の `PREFIX-` より後ろを `/snapshot` の部分の名前にする (使わないなら None)。

    `anonymize-snapshot.py` にも同じ名前の `classify` があるが、**中身が違うので寄せない** (T.34.134):
    あちらはファイル名まるごとから時刻を外して読み、`snapshot` も部として返し、`status.json` 以外の
    `status…` も `/status` と読み、返す部の一覧も違う (こちらは `daily`、あちらは `hosts_series` と
    `profile`)。寄せると片方の読み方が変わる。
    """
    s = suffix
    if s.startswith("status_sort_errors"):
        return "status_errors"
    if s.startswith("status_sort_dns"):
        return "status_dns"
    if s.startswith("status_sort_"):
        return None  # slow は `/status` と同じ中身なので読まない
    if s == "status" or s.startswith("status.json"):
        return "status"
    m = re.match(r"history_res_(\d+)", s)
    if m:
        return "history." + m.group(1)
    for name in ("hosts", "clients", "dns", "errors", "connections", "recent",
                 "log", "events", "bursts", "daily"):
        if s.startswith(name):
            return name
    return None


def preferred(name, suffix):
    """同じ部分の候補が複数あるときの好み (小さいほうを採る)。

    `/hosts` と `/clients` は**要求数順**、`/dns` は**ミスの多い順**が使いやすい
    (どの並びでも中身は同じだが、切り詰められたときに残る行が違う)。
    """
    want = {"hosts": "requests", "clients": "requests", "dns": "misses"}.get(name)
    return 0 if want is None or want in suffix else 1


def load_prefix(prefix):
    """`PREFIX-*` を集めて `/snapshot` と同じ形にする (`/snapshot` より前の形の入口)。"""
    base = os.path.basename(prefix)
    found, parts = {}, {}
    for path in sorted(glob.glob(prefix + "-*")):
        suffix = os.path.basename(path)[len(base) + 1:]
        name = classify(suffix)
        if name is None:
            continue
        rank = preferred(name.split(".", 1)[0], suffix)
        if name in found and found[name][0] <= rank:
            continue
        try:
            with open(path, encoding="utf-8") as f:
                parts[name] = json.load(f)
        except (OSError, ValueError):
            continue  # `-metrics` のような JSON でないものは黙って飛ばす
        found[name] = (rank, path)
    if not parts:
        raise SystemExit(f"{prefix}-* に読めるファイルが無い")
    snap = {"taken_at": taken_at_from_name(prefix), "parts": sorted(parts), "dropped": [],
            "history": {}}
    for name, body in parts.items():
        res = name.split(".", 1)
        if res[0] == "history":
            snap["history"][res[1]] = body
        else:
            snap[name] = body
    return normalize(snap, prefix, from_files=True)


def normalize(snap, label, from_files=False):
    """`taken_at` / `version` / `uptime_secs` を埋めて、`history` の鍵を文字列に揃える。"""
    st = part(snap, "status")
    snap["label"] = label
    snap["from_files"] = from_files
    # 応答の形の版 (T14.49)。スナップショットに無ければ `/status` の部の版、それも無ければ 0
    snap["schema"] = schema_of(snap) or schema_of(st)
    snap["history"] = {str(k): v for k, v in (snap.get("history") or {}).items()}
    if not snap.get("version"):
        snap["version"] = st.get("version")
    if not snap.get("uptime_secs"):
        snap["uptime_secs"] = st.get("uptime_secs") or st.get("since_start_secs") or 0
    snap["since_start_secs"] = st.get("since_start_secs", snap["uptime_secs"])
    if not snap.get("taken_at"):
        snap["taken_at"] = taken_at_from_name(label) or last_sample_time(snap)
    return snap


def last_sample_time(snap):
    """取得時刻が名前から読めないときの当て推量 (履歴のいちばん新しい標本の終わり)。"""
    best = 0
    for h in (snap.get("history") or {}).values():
        rows = (h or {}).get("samples") or []
        if rows:
            best = max(best, rows[-1][0] + (h.get("interval_secs") or 0))
    return best


def as_status(d, src):
    """`/status` 1 枚を `/snapshot` と同じ形に見立てる (`/snapshot` より前の形の入口)。"""
    return normalize({"taken_at": taken_at_from_name(src), "parts": ["status"], "dropped": [],
                      "status": d, "history": {},
                      "hosts": {"hosts": d.get("hosts") or []},
                      "clients": {"clients": d.get("clients") or []}}, src)


def load_source(src, from_files):
    """1 枚を読む。**応答の形の版 (`schema`。T.14.49) で分岐する**。

    版 1 以降は先頭の版で形が決まっているので推測しない (`parts` があれば `/snapshot`、
    `"status":"ok"` があれば `/status`)。**版の無い古い出力 (版 0) は今までどおり**
    鍵の有無から推測する — 手元に残っているスナップショットはどれも版の無い形なので、
    そちらが読めなくなったら過去の分析をやり直せない。
    """
    if from_files or not os.path.isfile(src):
        return load_prefix(src)
    with open(src, encoding="utf-8") as f:
        d = json.load(f)
    if not isinstance(d, dict):
        raise SystemExit(f"{src}: JSON の object ではない")
    warn_newer(d, src)
    if schema_of(d) >= 1:
        # 版 1: 先頭の版があるので、あとは `parts` (スナップショット) か `status` (1 枚) かだけ
        if isinstance(d.get("parts"), list):
            return normalize(d, src)
        if d.get("status") == "ok":
            return as_status(d, src)
    # 版 0 (`schema` の無い古い出力): 今までどおり鍵の有無から推測する
    if "parts" in d:
        return normalize(d, src)
    if "uptime_secs" in d or "since_start_secs" in d:
        return as_status(d, src)
    raise SystemExit(f"{src}: /snapshot でも /status でもない JSON")


# ---------------------------------------------------------------- (2) 履歴
#
# (1) の `restart_info` と、ここの `norm_history` / `merged_history` は判定の関数も使うので
# `snapshot_criteria.py` に置いてある (上で取り込んでいる)。

def pick_res(a, b):
    """使う解像度 (粗いほど長く残っているので 3600 を第一希望。B から探す。本体は `history_res`)。"""
    return history_res((a, b))


def aggregate(rows, bounds, limit):
    """標本を足し合わせて T.14.0 の表の 1 列にする。`limit` 以上の標本はバーストとして外す。

    足し合わせ (`sum_samples`) と、そこから出す平均・分位点・率 (`derive_aggregate`) の 2 段 (T.34.131)。
    """
    out, warm_sum, warm_n = sum_samples(rows, limit)
    return derive_aggregate(out, warm_sum, warm_n, bounds)


def sum_samples(rows, limit):
    """`aggregate` の 1 段目: 平常時の標本の数を足す。返すのは (列の辞書, `dns_warm` の合計, 標本数)。"""
    out = {"samples": 0, "burst_samples": 0, "first_t": None, "last_t": None,
           "connects": 0, "connect_ms_sum": 0.0, "connect_ms_max": 0, "connect_buckets": None,
           "forwards": 0, "forward_ms_sum": 0.0, "forward_ms_max": 0, "forward_buckets": None,
           "waits": 0, "wait_ms_sum": 0.0, "wait_ms_max": 0, "wait_buckets": None,
           "dns_misses": 0, "dns_ms_sum": 0.0, "errors": 0,
           # T32.17: 名前解決に失敗したミスとその待ち (欄の無い版では None のまま。下で鍵ごと消す)
           "dns_fail_misses": None, "dns_fail_ms_sum": None,
           "causes": [0] * len(CAUSE_NAMES), "active_max": 0, "requests": None,
           # T15.0 の列 (無い版では `dns_warm_avg` が None、残りは 0 のまま)
           "active_peak": 0, "requests_delta": 0, "bytes_delta": 0, "dns_warm_avg": None,
           # T16.0 の列 (無い版では None)
           "dns_warm_max": None}
    warm_sum, warm_n = 0, 0
    for r in rows:
        c = r["connects"] or 0
        if limit is not None and c >= limit:
            out["burst_samples"] += 1
            continue
        out["samples"] += 1
        out["first_t"] = r["t"] if out["first_t"] is None else min(out["first_t"], r["t"])
        out["last_t"] = r["t"] if out["last_t"] is None else max(out["last_t"], r["t"])
        # `wait` は `connect` / `forward` と同じ 4 列の形 (件数は `waits`)
        for kind in ("connect", "forward", "wait"):
            out[kind + "s"] += (r[kind + "s"] or 0)
            out[kind + "_ms_sum"] += (r[kind + "_ms_sum"] or 0)
            out[kind + "_ms_max"] = max(out[kind + "_ms_max"], r[kind + "_ms_max"] or 0)
            b = r[kind + "_buckets"]
            if b:
                if out[kind + "_buckets"] is None:
                    out[kind + "_buckets"] = [0] * len(b)
                for j, v in enumerate(b):
                    out[kind + "_buckets"][j] += v
        out["dns_misses"] += (r["dns_misses"] or 0)
        out["dns_ms_sum"] += (r["dns_ms_sum"] or 0)
        for key in ("dns_fail_misses", "dns_fail_ms_sum"):
            if r.get(key) is not None:
                out[key] = (out[key] or 0) + r[key]
        out["errors"] += (r["errors"] or 0)
        for j, v in enumerate(r["errors_by_cause"] or []):
            if j < len(out["causes"]):
                out["causes"][j] += v
        out["active_max"] = max(out["active_max"], r["active_max"] or r["active"] or 0)
        out["active_peak"] = max(out["active_peak"], r["active_peak"] or 0)
        out["requests_delta"] += (r["requests_delta"] or 0)
        out["bytes_delta"] += (r["bytes_delta"] or 0)
        # **平均する** (`dns_warm` はその瞬間のゲージ)。T15.0 より前に撮った標本は 0 で
        # 読み戻るので、再起動をまたいだ「前」の期間では 0 に引きずられる。
        # T16.0 からは行ごとの合計と標本数 (`dns_warm_sum` / `gauge_n`) で Σsum / Σn
        # (行の平均は丸めてあるので、平均の平均にしない)。無い行は今までどおり 1 行 = 1 本
        if r["dns_warm"] is not None:
            if r["gauge_n"]:
                warm_sum += r["dns_warm_sum"] or 0
                warm_n += r["gauge_n"]
            else:
                warm_sum += r["dns_warm"]
                warm_n += 1
            # 最大は `dns_warm_max` (T16.0)。T16.0 より前の行は 0 なので平均を下限にする
            if r["dns_warm_max"] is not None:
                out["dns_warm_max"] = max(out["dns_warm_max"] or 0,
                                          r["dns_warm_max"] or 0, r["dns_warm"])
    return out, warm_sum, warm_n


def derive_aggregate(out, warm_sum, warm_n, bounds):
    """`aggregate` の 2 段目: 足した数から平均・p50 / p95・名前解決の率を出して `out` に足す。"""
    if warm_n:
        out["dns_warm_avg"] = warm_sum / warm_n
    for kind in ("connect", "forward", "wait"):
        cnt = out[kind + "s"]
        out[kind + "_avg"] = (out[kind + "_ms_sum"] / cnt) if cnt else None
        for q, name in ((0.5, "_p50"), (0.95, "_p95")):
            out[kind + name] = quantile_ms(out[kind + "_buckets"], cnt,
                                           out[kind + "_ms_max"], q, bounds)
    conn = out["connects"]
    miss = out["dns_misses"]
    out["dns_per_connect"] = (miss / conn) if conn else None
    out["ms_per_miss"] = (out["dns_ms_sum"] / miss) if miss else None
    out["dns_ms_per_connect"] = (out["dns_ms_sum"] / conn) if conn else None
    # 名前解決の失敗を除いたミスの率と、接続 1 本あたりの待ち (T32.17)。欄の無い版は鍵ごと足さない
    # (`--out json` の形を今までと同じにする)
    fail, fail_ms = out.pop("dns_fail_misses"), out.pop("dns_fail_ms_sum")
    if fail is not None:
        out["dns_fail_misses"] = fail
        out["dns_ok_per_connect"] = ((miss - fail) / conn) if conn else None
        if fail_ms is not None:
            out["dns_fail_ms_sum"] = fail_ms
            out["dns_ok_ms_per_connect"] = ((out["dns_ms_sum"] - fail_ms) / conn) if conn else None
    return out


def history_split(a, b, info, burst, median_k=None):
    """`/history` を前後の境目で切り、平常時 (バーストを外した標本) とバースト込みを畳む。

    `median_k` (phase22 の `burst_median_k`。T.22.1) があれば、前と後で別々に平常時の閾を
    「`burst` と、その期間の 1 標本の本数の中央値 × `median_k` の大きい方」にする (`normal_limit`)。
    そのときだけ `median_k` `medians` `limits` の 3 つの鍵を足す (無いときの形は今までと同じ)。
    """
    res = pick_res(a, b)
    if res is None:
        return None
    rows, bounds, causes, interval = merged_history(a, b, res)
    # 平常時の閾は 1 時間あたりの本数なので、解像度に合わせて割る
    limit = max(1, round(burst * interval / 3600.0)) if interval else burst
    edge = info["boundary"]
    before = [r for r in rows if r["t"] < edge]
    after = [r for r in rows if r["t"] >= edge]
    limits = {"before": limit, "after": limit}
    if median_k:
        for side, rs in (("before", before), ("after", after)):
            limits[side] = normal_limit(limit, [r["connects"] or 0 for r in rs], median_k)
    out = {
        "res": res, "interval_secs": interval, "limit": limit, "bounds": bounds,
        "causes": causes, "boundary": edge, "samples": len(rows),
        "before": aggregate(before, bounds, limits["before"]),
        "after": aggregate(after, bounds, limits["after"]),
        "before_all": aggregate(before, bounds, None),
        "after_all": aggregate(after, bounds, None),
    }
    if median_k:
        out["median_k"] = median_k
        out["medians"] = {side: median([r["connects"] or 0 for r in rs])
                          for side, rs in (("before", before), ("after", after))}
        out["limits"] = limits
    return out


# --------------------------------------------- (4a) 接続元の RTT 別 (`/recent`。T29.18)

# 接続元のカーネルの RTT で個票を 2 つに割る閾 (ms。`/recent?rtt_client=lt100|ge100` と同じ 100 ms)
RTT_CLIENT_SPLIT_MS = 100.0


def port_of(target):
    """`host:port` の port (無ければ `?`)。"""
    t = str(target or "")
    return t.rsplit(":", 1)[1] if ":" in t and t.rsplit(":", 1)[1].isdigit() else "?"


def rtt_split(snap):
    """`/recent` を接続元の RTT (100 ms) で 2 集団に割り、確立・first_relay・理由・宛先の種類を出す (T.29.18)。

    tokyo の接続元は NAT の 1 つに見えるが、RTT で 2 集団に割れる (近い 21% = first_relay p50 20 ms、
    遠い 79% = 4.1 秒。ダッシュボードの「利用者が待つ時間」はこの 2 つを混ぜていた)。RTT の読めない行
    (`rtt_ms.client` が `null`) は「RTT なし」に入れる。部が無ければ None。
    """
    r = part(snap, "recent")
    rows = r.get("recent")
    if not isinstance(rows, list):
        return None
    groups = {"lt100": [], "ge100": [], "none": []}
    for e in rows:
        if not isinstance(e, dict):
            continue
        rtt = (e.get("rtt_ms") or {}).get("client") if isinstance(e.get("rtt_ms"), dict) else None
        key = "none" if not rtt else ("lt100" if rtt < RTT_CLIENT_SPLIT_MS else "ge100")
        groups[key].append(e)
    out = {}
    for key, es in groups.items():
        conn = sorted((e.get("ms") or {}).get("connect") for e in es
                      if e.get("kind") == "connect" and not str(e.get("reason") or "").startswith("error")
                      and isinstance(e.get("ms"), dict) and (e.get("ms") or {}).get("connect") is not None)
        relay = sorted((e.get("ms") or {}).get("first_relay") for e in es
                       if isinstance(e.get("ms"), dict) and (e.get("ms") or {}).get("first_relay") is not None)
        rtts = sorted((e.get("rtt_ms") or {}).get("client") for e in es
                      if isinstance(e.get("rtt_ms"), dict) and (e.get("rtt_ms") or {}).get("client"))
        reasons, ports = {}, {}
        for e in es:
            reasons[e.get("reason") or "?"] = reasons.get(e.get("reason") or "?", 0) + 1
            p = port_of(e.get("target"))
            ports[p] = ports.get(p, 0) + 1
        out[key] = {"rows": len(es), "rtt_p50": rank_quantile(rtts, 0.5),
                    "connect_n": len(conn), "connect_p50": rank_quantile(conn, 0.5),
                    "connect_p95": rank_quantile(conn, 0.95),
                    "relay_n": len(relay), "relay_p50": rank_quantile(relay, 0.5),
                    "relay_p95": rank_quantile(relay, 0.95),
                    "reasons": sorted(reasons.items(), key=lambda kv: -kv[1]),
                    "ports": sorted(ports.items(), key=lambda kv: -kv[1]),
                    "targets": len({e.get("target") for e in es})}
    ats = [e["at"] for e in rows if isinstance(e, dict) and e.get("at")]
    out["window"] = {"rows": len(rows), "oldest": min(ats) if ats else None,
                     "taken_at": snap.get("taken_at") or 0, "truncated": bool(r.get("truncated"))}
    return out


# --------------------------------------------- (2a) 成功した接続だけの確立時間 (`/recent`)

# 後の期間のエラーが接続のこの割合を超えたら、確立の区間に失敗が混ざっていると断る (T20.1)
FAILED_SHARE_NOTE = 0.05


def rank_quantile(values, q):
    """整列済みの実測値の分位点 (下から `ceil(q × n)` 番目。補間しない)。空なら None。

    `/history` の分位点 (`quantile_ms`) は 12 段の区間の補間だが、こちらは 1 本ずつの実測なので
    その中の 1 本をそのまま返す。
    """
    if not values:
        return None
    return values[max(0, math.ceil(len(values) * q) - 1)]


def recent_connects(snap):
    """`/recent` の個票から、**成功した CONNECT だけ**の確立時間を出す (部が無ければ None。T.20.1)。

    **`0.18.0` など T.20.4 より前の版だけ**、`/history` の `connect_buckets` と `/status` の
    `recent_quantiles.connect` に、繋がらずに 502 を返した接続の「失敗するまでの時間」も入っていた
    (本体が成否を見ずに同じ窓へ足していた。いまは成功だけが入る。版ごとの判定は
    `connect-timeout-replay.py` の `failures_in_buckets()`)。**その古い版のスナップショットだけ**、黒穴の宛先を
    繰り返し叩く端末が居ると p95 がその失敗までの時間になる (T.18.99 は 1.3 秒 → p95 2,066 ms)。
    ここでは `kind == "connect"` で `reason` が `error` で始まらない行の `ms.connect` だけを読むので、
    版に関わらず成功した接続だけになる。
    **窓はスナップショットに入った個票のぶんだけ** (いちばん古い行から取得まで。256 KiB で切れる)。
    """
    r = part(snap, "recent")
    rows = r.get("recent")
    if not isinstance(rows, list):
        return None
    ok, failed = [], 0
    for e in rows:
        if e.get("kind") != "connect":
            continue
        if str(e.get("reason") or "").startswith("error"):
            failed += 1
            continue
        v = (e.get("ms") or {}).get("connect") if isinstance(e.get("ms"), dict) else None
        if v is not None:
            ok.append(v)
    ok.sort()
    ats = [e["at"] for e in rows if e.get("at")]
    return {"n": len(ok), "p50": rank_quantile(ok, 0.5), "p95": rank_quantile(ok, 0.95),
            "failed": failed, "rows": len(rows), "oldest": min(ats) if ats else None,
            "taken_at": snap.get("taken_at") or 0, "truncated": bool(r.get("truncated"))}


# --------------------------------------------- (2b) サーバー側の要約 (`?summary=1`)

def summary_url(since, until, res, normal=True):
    """同じ期間・同じ切り方をサーバーに畳ませる URL (T.14.24)。

    この道具が「平常時の前後」でやっている集計 (1 時間 300 本以上の標本を外して 12 段の
    ヒストグラムを足す) と**同じ求め方**がプロキシ側に入っているので、
    `/history` を丸ごと取らずに 1 要求で同じ数字が取れる。
    """
    q = f"/history?summary=1&since={int(since or 0)}"
    if until:
        q += f"&until={int(until)}"
    if res:
        q += f"&res={int(res)}"
    if normal:
        q += "&normal_hours_only=1"
    return q


def load_summary(src):
    """`/history?...&summary=1` の応答を読む (ファイルか `http://…`)。

    **手元の集計は残す** (これは突き合わせ用)。読めなければ `{"error": …}` を返す。
    """
    if not src:
        return None
    try:
        if src.startswith(("http://", "https://")):
            import urllib.request
            with urllib.request.urlopen(src, timeout=10) as r:  # noqa: S310
                return json.loads(r.read().decode("utf-8"))
        return load(src)
    except Exception as e:                                       # noqa: BLE001
        return {"error": f"{type(e).__name__}: {e}", "source": src}


def summary_check(server, local):
    """サーバー側の要約と手元の集計を並べる (差が出たら**どちらかの窓が違う**)。"""
    if not server or "error" in server or not local:
        return None
    pairs = [
        ("標本", "samples", local.get("samples"), 0),
        ("外した標本", "burst_samples", local.get("burst_samples"), 0),
        ("CONNECT 確立", "connects", local.get("connects"), 0),
        ("p50 (ms)", "p50_ms", local.get("connect_p50"), 1),
        ("p95 (ms)", "p95_ms", local.get("connect_p95"), 1),
        ("ミス/接続", "dns_miss_per_connect", local.get("dns_per_connect"), 2),
        ("ミス 1 回 (ms)", "dns_miss_avg_ms", local.get("ms_per_miss"), 1),
        ("エラー", "errors", local.get("errors"), 0),
        ("山", "active_max", local.get("active_max"), 0),
    ]
    rows = []
    for label, key, mine, digits in pairs:
        theirs = server.get(key)
        same = None
        if theirs is not None and mine is not None:
            same = round(float(theirs), digits) == round(float(mine), digits)
        rows.append({"label": label, "key": key, "server": theirs, "local": mine, "same": same})
    return {"rows": rows, "from": server.get("from"), "to": server.get("to"),
            "normal_hours_only": server.get("normal_hours_only"),
            "interval_secs": server.get("interval_secs")}


# ---------------------------------------------------------------- (3) ホスト別

def host_rows(snap):
    """`/hosts` (最大 1,000 件) を使う。無ければ `/status` の `hosts[]` (上位 50)。"""
    h = part(snap, "hosts")
    rows = h.get("hosts")
    if isinstance(rows, list):
        return rows, h.get("truncated", False), "/hosts"
    rows = part(snap, "status").get("hosts")
    return (rows if isinstance(rows, list) else []), False, "/status の hosts[]"


def restored_since(snap):
    """`.rrd` の通算が**いつから**のものか (無ければ None)。"""
    for name in ("hosts", "clients", "status"):
        v = part(snap, name).get("restored_since")
        if v:
            return v
    return None


def rotation(a, b):
    """前後の `/hosts` が満杯の表の入れ替わりか、作り直しか ([`host_rotation`]。T39.4)。"""
    return host_rotation(host_rows(a)[0], host_rows(b)[0],
                         part(b, "status").get("hosts_evicted"))


def rrd_reset(a, b, rows):
    """`.rrd` の通算が作り直されていないか (作り直されていたら差分は引き算できない)。

    ホスト別・接続元別は状態ファイルの通算なので、**ファイルを捨てて作り直すと数が減る**。
    2026-09-10 の実例: 05:37 のスナップショットの後 09:38 に `.rrd` が作り直され、09-10 → 09-12 の
    差分では AAAA ありのホストの Δ要求 が −1,529 と負になった。

    **満杯の表の入れ替わりは作り直しではない** (T39.4)。前後に `other` があって減っていなければ、
    要求数の減ったホストは捨てられてから入れ直した行で、`restored_since` が窓の中に進むのも
    捨てたせい。そのときは `None` を返し、減ったホストは [`readded_keys`] が差分から外す。
    """
    rot = rotation(a, b)
    since = restored_since(b)
    dropped = sum(1 for r in rows if r["requests"] < 0)
    if rot["reset"] is False:
        return None
    after_a = bool(since and a["taken_at"] and since > a["taken_at"])
    if not dropped and not after_a and not rot["reset"]:
        return None
    return {"restored_since": since, "dropped_hosts": dropped, "after_a": after_a,
            "other": rot["other"] if rot["reset"] else None}


def readded_keys(a, b, rows):
    """満杯の表から捨てられてから入れ直したホストの鍵 (要求数が減った行。T39.4)。

    作り直しでない入れ替わり ([`rotation`] の `reset` が False) のときだけ返す。入れ直したあと
    前の通算を越えたホストは見分けられない (差分に残る)。
    """
    if rotation(a, b)["reset"] is not False:
        return set()
    return {r["key"] for r in rows if r["requests"] < 0}


def host_diff(a, b, aaaa_mode, aaaa_table, group="host"):
    a_rows, a_cut, a_src = host_rows(a)
    b_rows, b_cut, b_src = host_rows(b)
    older = {h["host"]: h for h in a_rows}
    rows = [row_of(k, older.get(k), h) for k, h in ((x["host"], x) for x in b_rows)]
    names = sorted({r["name"] for r in rows})
    flags = resolve_aaaa(names, aaaa_mode, aaaa_table)
    for r in rows:
        r["aaaa"] = flags.get(r["name"])
    # `.rrd` の作り直しはまとめる前のホストの数で数える (まとめると負の行が打ち消し合う)
    reset = rrd_reset(a, b, rows)
    readded = readded_keys(a, b, rows)
    rows = [r for r in rows if r["key"] not in readded]
    if group == "domain":
        rows = group_by_domain(rows)  # eTLD+1 でまとめる (T.14.54)
    rows.sort(key=lambda r: (-r["requests"], r["name"]))
    gone = [h for k, h in older.items() if k not in {x["host"] for x in b_rows}]
    return {"rows": rows, "truncated": a_cut or b_cut, "source": [a_src, b_src],
            "gone": len(gone), "aaaa": aaaa_mode != "none", "group": group,
            "hosts": len(names), "rrd_reset": reset, "readded": len(readded),
            "evicted": part(b, "status").get("hosts_evicted")}


def aaaa_groups(rows):
    out = []
    total = sum(r["requests"] for r in rows)
    for flag, label in ((True, "AAAA あり"), (False, "AAAA なし"), (None, "AAAA 不明")):
        g = [r for r in rows if r["aaaa"] is flag]
        if not g:
            continue
        avgs = [r["avg_ms"] for r in g if r["avg_ms"] is not None]
        out.append({"label": label, "hosts": len(g),
                    "requests": sum(r["requests"] for r in g), "total": total,
                    "avg_median": median(avgs)})
    return out


def major_hosts(rows, names, count=MAJOR_HOSTS):
    """完了の定義が名指しする「主要ホスト」。既定は**その間の要求数の上位 3** (CONNECT)。

    `other` は「表からあふれたぶん」の疑似ホストなので外す
    (`crates/metrics/src/metrics.rs` の `MAX_HOSTS` を越えた要求の置き場)。
    """
    if names:
        want = [x.strip() for x in names if x.strip()]
        return [r for w in want for r in rows if r["name"] == w or r["key"] == w]
    pool = [r for r in rows if r["connect"] and r["name"] != "other" and r["requests"] > 0]
    return pool[:count]


# ---------------------------------------------------------------- (4) 接続元別

def client_rows(snap):
    c = part(snap, "clients").get("clients")
    if isinstance(c, list):
        return c
    c = part(snap, "status").get("clients")
    return c if isinstance(c, list) else []


def client_diff(a, b):
    older = {c["client"]: c for c in client_rows(a)}
    rows = []
    for c in client_rows(b):
        r = row_of(c["client"], older.get(c["client"]), c)
        r["client"] = c["client"]
        r["first_seen"] = c.get("first_seen")
        r["last_seen"] = c.get("last_seen")
        r["agent"] = c.get("agent")
        r["distinct_targets"] = c.get("distinct_targets")
        r["literal_targets"] = c.get("literal_targets")
        r["ports"] = c.get("ports")
        # **新しく現れた**: 前のスナップショットに居ない、または初めて見たのが前のスナップショットより後
        r["new"] = (c["client"] not in older) or bool(
            c.get("first_seen") and a["taken_at"] and c["first_seen"] > a["taken_at"])
        rows.append(r)
    rows.sort(key=lambda r: (-r["requests"], r["client"]))
    gone = [c for k, c in older.items() if k not in {x["client"] for x in client_rows(b)}]
    return {"rows": rows, "new": [r for r in rows if r["new"]], "gone": gone}


# ---------------------------------------------------------------- (5) 名前解決

IDLE_BUCKETS = ((60, "60 秒未満"), (600, "10 分未満"), (3600, "1 時間未満"), (None, "1 時間以上"))


def dns_info(a, b, restarted):
    sa, sb = part(a, "status").get("dns") or {}, part(b, "status").get("dns") or {}

    def d(key, default=0):
        cur = sb.get(key, default)
        if restarted or key not in sa:
            return cur
        return cur - sa.get(key, default)

    dns_part = part(b, "dns")
    entries = dns_part.get("entries") or []
    idle = {label: 0 for _, label in IDLE_BUCKETS}
    warm = 0
    for e in entries:
        v = e.get("idle_secs")
        for edge, label in IDLE_BUCKETS:
            if edge is None or (v is not None and v < edge):
                idle[label] += 1
                break
        if e.get("warm"):
            warm += 1
    refreshed = sorted(((e.get("refreshes") or 0, e.get("host")) for e in entries), reverse=True)
    return {
        "entries": sb.get("entries"), "warm": sb.get("warm"), "warm_secs": sb.get("warm_secs"),
        "warm_in_table": warm, "ttl_secs": sb.get("ttl_secs"),
        "misses": d("misses"), "refreshes": d("refreshes"),
        "hits": d("hits"), "negative_hits": d("negative_hits"), "stale_served": d("stale_served"),
        "miss_ms_sum": d("miss_ms_sum", 0.0),
        "table": len(entries), "idle": idle,
        # 一覧が切れているか (T32.31)。`/dns` は古い順 (`sort: age`) なので、切れたら古い側の N 件だけ
        "table_count": dns_part.get("count"), "table_truncated": bool(dns_part.get("truncated")),
        "table_sort": dns_part.get("sort"),
        "top_refreshed": [(h, n_) for n_, h in refreshed if n_][:5],
        "refreshes_in_table": sum(n_ for n_, _ in refreshed),
        "before": {"entries": sa.get("entries"), "misses": sa.get("misses"),
                   "refreshes": sa.get("refreshes"), "warm": sa.get("warm")},
        "windowed": not restarted and bool(sa),
    }


# ---------------------------------------------------------------- (6) 出来事

def events_between(a, b):
    ev = part(b, "events").get("events")
    if not isinstance(ev, list):
        return None
    lo, hi = a["taken_at"], b["taken_at"]
    rows = [e for e in ev if not lo or not e.get("at") or lo <= e["at"] <= (hi or e["at"])]
    return {"count": len(ev), "between": rows}


# ---------------------------------------------------------------- (7) エラー

def error_repeats(e):
    """`/errors` の 1 行が何回ぶんか (T.20.3。同じ失敗の繰り返しは 1 行にまとまる)。

    `repeats` の無い版 (`0.18.0` まで) と読めない値は 1 として読む。
    """
    v = e.get("repeats")
    return v if isinstance(v, int) and not isinstance(v, bool) and v > 1 else 1


def errors_info(a, b, hosts, hist):
    causes = [0] * len(CAUSE_NAMES)
    for r in hosts["rows"]:
        for i, v in enumerate(r["errors_by_cause"]):
            if i < len(causes):
                causes[i] += v
    recorded = part(b, "errors").get("errors")
    lo, hi = a["taken_at"], b["taken_at"]
    in_window = []
    if isinstance(recorded, list):
        # まとめた行 (T20.3) は `at` (最初) 〜 `last_at` (最後) の幅を持つので、窓に**掛かって
        # いれば**入れる (`last_at` の無い版は `at` だけ = 今までと同じ)。回数は行ごとにしか
        # 無いので、前のスナップショットより前から続いている行は**窓より前の回も一緒に数える**
        in_window = [e for e in recorded
                     if not lo or not e.get("at")
                     or (lo <= (e.get("last_at") or e["at"]) and e["at"] <= (hi or e["at"]))]
    by_cause = {}
    for e in in_window:
        by_cause[e.get("cause")] = by_cause.get(e.get("cause"), 0) + error_repeats(e)
    return {
        "hosts_total": sum(r["errors"] for r in hosts["rows"]),
        "hosts_causes": causes,
        "history_total": (hist or {}).get("after_all", {}).get("errors"),
        "history_causes": (hist or {}).get("after_all", {}).get("causes"),
        "recorded": len(recorded) if isinstance(recorded, list) else None,
        "in_window": in_window,
        "in_window_causes": dict(sorted(by_cause.items(), key=lambda kv: -kv[1])),
    }


# ---------------------------------------------------------------- (8) バースト

def shot_text(s):
    """`/bursts` の写真 1 枚の 1 行。

    **`peak` という欄は無い** (`crates/metrics-recent/src/recent.rs` の `Shot::to_json` は
    `at` / `seq` / `active` / `trigger_active` / `max_conns` / `threshold` …)。
    しかも写真は**閾を越えた瞬間**の 1 枚なので、その `active` はその時間帯の山ではない
    (山は `/history` の `active_max`)。`peak` は手で組んだ古いスナップショットのための保険。
    """
    act = s.get("active", s.get("peak"))
    th = s.get("threshold")
    mx = s.get("max_conns")
    tail = ""
    if th is not None:
        tail = f" / 閾 {n(th)}" + (f"・上限 {n(mx)}" if mx is not None else "")
    return f"{stamp(s.get('at'))} (越えた瞬間 {n(act)} 本{tail})"


def bursts_info(b, hist):
    shots = part(b, "bursts").get("bursts")
    out = {"shots": len(shots) if isinstance(shots, list) else None, "rows": shots or []}
    if hist:
        out["burst_windows"] = [hist["before"]["burst_samples"], hist["after"]["burst_samples"]]
        out["active_max"] = [hist["before_all"]["active_max"], hist["after_all"]["active_max"]]
        out["limit"] = hist["limit"]
    return out


# ---------------------------------------------------------------- 日次のスナップショット

# 日次のスナップショットの名前 (`collect-deployed.sh --from-server` が付ける `<日付>T000000Z-snapshot.json`)
DAILY_SNAPSHOT_NAME = re.compile(r"^\d{4}-\d{2}-\d{2}T000000Z-snapshot\.json$")


def daily_snapshots(dirname, b):
    """`dirname` の日次のスナップショットのうち、後のスナップショット `b` と同じ版のものを時刻順に並べる (T.18.2 (2))。

    T.17.99 で RSS の伸びの内訳 (`heap_free` だった) と `ipv6.attempts` が止まった時期を見るのに
    手で作った表。名前の日付は「その 1 日を写したもの」で、撮られたのは翌日 00:00 UTC の直後
    なので、並べる順は名前ではなく `taken_at`。読めないファイルは飛ばす。
    """
    rows, files = [], 0
    for path in sorted(glob.glob(os.path.join(glob.escape(dirname), "*T000000Z-snapshot.json"))):
        if not DAILY_SNAPSHOT_NAME.match(os.path.basename(path)):
            continue
        files += 1
        try:
            s = load_source(path, False)
        except (OSError, ValueError, SystemExit):
            continue
        if not b.get("version") or s.get("version") != b.get("version"):
            continue
        st = part(s, "status")
        m = memory_of(s)
        used = m.get("rings_used") if isinstance(m.get("rings_used"), dict) else {}
        ip = st.get("ipv6") if isinstance(st.get("ipv6"), dict) else {}
        rows.append({"file": os.path.basename(path), "taken_at": s.get("taken_at") or 0,
                     "uptime_secs": s.get("uptime_secs") or 0,
                     "rss": m.get("rss"), "heap_used": m.get("heap_used"),
                     "heap_free": m.get("heap_free"), "mmap": m.get("mmap"),
                     "rings_used_total": used.get("total"),
                     "ipv6_attempts": ip.get("attempts")})
    rows.sort(key=lambda r: (r["taken_at"], r["file"]))
    return {"dir": dirname, "version": b.get("version"), "files": files, "rows": rows}


# ---------------------------------------------------------------- 組み立て

def build(a, b, args):
    # `/daily` はスナップショットに入っていないので、渡されたら新しいスナップショットの部として足す (T15.15)
    if getattr(args, "daily", None):
        b["daily"] = load(args.daily)
    # `/profile?res=60` もスナップショットに入らない (256 KiB で切れる部とは別に取る)。phase17 の CPU の行の材料 (T17.0a)
    if getattr(args, "profile", None):
        b["profile_res_60"] = load(args.profile)
    if getattr(args, "profile_before", None):
        a["profile_res_60"] = load(args.profile_before)
    # 0 時間のスナップショット (再起動の直後の 1 枚)。phase18 の `heap_used + mmap` の行の材料 (T18.2)
    if getattr(args, "zero", None):
        b["zero_snapshot"] = load_source(args.zero, False)
    info = restart_info(a, b)
    # 平常時の切り方は定義が `burst_median_k` を持つときだけ変わる (phase22。T22.1)。`--criteria` が無ければ
    # `--burst-median-k` (T29.13。既定は無し = T14.0 の 300 本だけ。tokyo は毎時 475〜1,760 本で、300 本で切ると
    # 後の 23 標本が全部バーストだったので、`collect-deployed.sh` は差分にこれを渡す)
    if args.criteria:
        median_k = CRITERIA[args.criteria].get("burst_median_k")
    else:
        median_k = getattr(args, "burst_median_k", None) or None
    hist = history_split(a, b, info, args.burst, median_k)
    mode, table = "dns", {}
    if args.no_dns:
        mode = "none"
    elif args.aaaa:
        mode, table = "file", load(args.aaaa)
    hosts = host_diff(a, b, mode, table, getattr(args, "group", "host"))
    majors = major_hosts(hosts["rows"], args.major_hosts.split(",") if args.major_hosts else None)
    status_b = part(b, "status")
    # `rejected_overload` は起動からの通算なので、再起動していなければその間の差を見る
    over_a, over_b = part(a, "status").get("rejected_overload"), status_b.get("rejected_overload")
    overload = over_b if (info["restarted"] or over_a is None or over_b is None) else over_b - over_a
    out = {
        "a": {"label": a["label"], "taken_at": a["taken_at"], "version": a["version"],
              "uptime_secs": a["uptime_secs"], "parts": a.get("parts") or [],
              "dropped": a.get("dropped") or [], "schema": a.get("schema", 0)},
        "b": {"label": b["label"], "taken_at": b["taken_at"], "version": b["version"],
              "uptime_secs": b["uptime_secs"], "parts": b.get("parts") or [],
              "dropped": b.get("dropped") or [], "schema": b.get("schema", 0)},
        "aaaa_source": {"dns": "getaddrinfo", "file": args.aaaa, "none": "引かない"}[mode],
        "restart": info,
        "history": hist,
        "hosts": hosts,
        "majors": [{"name": r["name"], "requests": r["requests"], "dns_misses": r["dns_misses"],
                    "miss_rate": miss_rate(r)} for r in majors],
        "clients": client_diff(a, b),
        "dns": dns_info(a, b, info["restarted"]),
        "events": events_between(a, b),
        "bursts": bursts_info(b, hist),
    }
    out["errors"] = errors_info(a, b, hosts, hist)
    add_extras(out, a, b, args, info, hist, hosts, majors, status_b, overload)
    return out


def add_extras(out, a, b, args, info, hist, hosts, majors, status_b, overload):
    """`build` の 2 段目: 定義 (`--criteria`) や引数で足したり足さなかったりする鍵を `out` に足す (T.34.131)。

    足す順は割る前と同じ (`--out json` の鍵の順が変わらない)。
    """
    # `other` (表からあふれたホストの畳み先) は「ホスト別」の比べの表から外して印を付ける (T28.19)。
    # **`--criteria` のときは足さない** (過去の判定表の出力を 1 バイトも変えない決まり。
    # 行そのものは `hosts.rows` に残すので、エラーの合計 (「エラーの原因別」) は変わらない)
    if not args.criteria:
        hosts["folded"] = [r for r in hosts["rows"] if is_folded(r)]
    # 成功した接続だけの確立時間 (T20.1)。**phase14〜phase18 の出力は変えない**ので、そのときは鍵ごと足さない
    if args.criteria not in FROZEN:
        out["recent_connect"] = recent_connects(b)
        # 接続元の RTT 別の表 (T29.18)。古い定義 (FROZEN) の出力は変えない
        out["rtt_split"] = rtt_split(b)
    # サーバー側の要約 (T14.24)。`--summary` があれば読んで手元の集計と並べる
    if hist:
        # T29.13 より前の版のサーバーの `normal_hours_only=1` は 300 本で切る。後の閾が上がって後の期間に
        # バーストが残らないなら、全部の標本 (`normal_hours_only` なし) が同じ窓になる (T22.1)
        normal = not (hist.get("limits") and hist["limits"]["after"] > hist["limit"]
                      and not hist["after"]["burst_samples"])
        out["summary_url"] = summary_url(info["boundary"], b["taken_at"],
                                         int(hist["res"]), normal)
        server = load_summary(getattr(args, "summary", None))
        out["summary"] = server
        out["summary_check"] = summary_check(server, hist["after"])
    if args.criteria:
        out["criteria"] = judge(args.criteria, hist, hosts, majors, status_b, overload,
                                CRITERIA[args.criteria], a=a, b=b, info=info,
                                dns=out["dns"], errors=out["errors"], burst=args.burst)
    # 日次のスナップショットの表 (T18.2)。渡されたときだけ鍵を足す
    if getattr(args, "daily_snapshots", None):
        out["daily_snapshots"] = daily_snapshots(args.daily_snapshots, b)


# ---------------------------------------------------------------- Markdown

def render(d, top):
    """`build()` の結果を Markdown で印字する。節ごとの関数を順に呼ぶ (T.34.131 で割った)。"""
    render_title(d)
    render_restart(d)
    render_history(d)
    render_hosts(d, top)
    render_clients(d, top)
    render_rtt_split(d)
    render_dns(d)
    render_events(d, top)
    render_errors(d)
    render_bursts(d, top)
    # 9 (判定表。中身は `snapshot_criteria.py`)
    if "criteria" in d:
        render_criteria(d, d["hosts"].get("group") == "domain")
    # 日次のスナップショットの表 (`--daily-snapshots`。T18.2)。判定表の下に置く
    if "daily_snapshots" in d:
        render_daily_snapshots(d)


def render_title(d):
    """見出しと、取得の時刻・形の版・落とした部分の箇条書き。"""
    p = print
    a, b = d["a"], d["b"]
    p(f"# snapshot-diff: `{a['label']}` → `{b['label']}`")
    p()
    p(f"- 取得 {stamp(a['taken_at'])} → {stamp(b['taken_at'])}"
      + (f" (窓 {d['restart']['wall_secs'] / 3600:.1f} 時間)" if d["restart"]["wall_secs"] else ""))
    # 応答の形の版 (T14.49)。0 = `schema` を持たない古い出力 (推測で読んだ)
    p(f"- 形の版 `schema` {a.get('schema', 0)} → {b.get('schema', 0)}"
      + ("" if a.get("schema") and b.get("schema")
         else " (0 = 版を持たない古い出力。鍵の有無から推測して読んだ)"))
    for who in (a, b):
        if who["dropped"]:
            p(f"- **4 MiB を越えて落とした部分** (`{who['label']}`): "
              f"{', '.join(who['dropped'])}")
    p()


def render_restart(d):
    """「再起動」の節 (`restart_info` の結果)。"""
    p = print
    r = d["restart"]
    p("## 1. 再起動")
    p()
    if r["restarted"]:
        p(f"**再起動をまたいでいる** ({'、'.join(r['reasons'])})。"
          f"起動は {stamp(r['started_at'])} ごろ。")
        p()
        p("`/status` の通算 (`total_requests` `dns.*` `rejected_overload`) は**引き算できない**ので "
          "「起動から」の値として読む。`.rrd` に残る `/hosts` `/clients` の差分と "
          "`/history` の標本は再起動をまたいでも続いている。")
    else:
        p(f"再起動はしていない (版 `{r['version'][1]}`、"
          f"`uptime_secs` {r['uptime'][0]:,} → {r['uptime'][1]:,} 秒)。")
    p()
    p("| | 前 | 後 |")
    p("|---|---|---|")
    p(f"| 版 | `{r['version'][0]}` | `{r['version'][1]}` |")
    p(f"| `uptime_secs` | {n(r['uptime'][0])} | {n(r['uptime'][1])} |")
    p(f"| `since_start_secs` | {n(r['since_start'][0])} | {n(r['since_start'][1])} |")
    p()


def render_history(d):
    """「平常時の前後」の節: 見出しと切り方の前置き (表と注は下の 2 つ)。"""
    p = print
    h = d["history"]
    p("## 2. 平常時の前後 (`/history` を再起動時刻で切る)")
    p()
    if not h:
        p("(`/history` がこの雪像に入っていない)")
        p()
        return
    if "limits" in h:
        # phase22 (T22.1)。前と後で閾が違う
        lb, la = h["limits"]["before"], h["limits"]["after"]
        md = h["medians"]
        p(f"`/history?res={h['res']}` の {h['samples']} 標本を {stamp(h['boundary'])} で切り、"
          f"**前は 1 標本 {lb:,} 本以上・後は {la:,} 本以上の窓 (バースト) を外した**もの同士で並べる "
          f"({'phase22' if d.get('criteria') else '`--burst-median-k`'} の切り方。T.22.1: "
          f"{h['limit']:,} 本 (T.14.0) と、その期間の 1 標本の本数の中央値 "
          f"(前 {n(md['before'])}・後 {n(md['after'])} 本) の {h['median_k']} 倍の大きい方)。")
        if la > h["limit"] and h["after"]["burst_samples"]:
            p()
            p(f"後の閾が {h['limit']:,} 本より上なので、下の「サーバー側で 1 要求」の URL "
              "(`normal_hours_only=1` は 300 本で切る) とは平常時の窓が違う。"
              "T.29.13 からのサーバーは中央値 × 3 で切るので同じ窓になる。")
    else:
        p(f"`/history?res={h['res']}` の {h['samples']} 標本を {stamp(h['boundary'])} で切り、"
          f"**1 標本 {h['limit']} 本以上の窓 (バースト) を外した**もの同士で並べる (T.14.0 と同じ切り方)。")
    p()
    render_history_table(d, h)
    render_history_notes(d, h)


def render_history_table(d, h):
    """「平常時の前後」の表 (確立・名前解決・初バイト・バースト込み・山とエラー)。"""
    p = print
    bef, aft = h["before"], h["after"]
    bef_all, aft_all = h["before_all"], h["after_all"]
    p("| 項目 | 前 | 後 | 出どころ |")
    p("|---|---|---|---|")
    p(f"| 期間 | {stamp(bef['first_t'])} → {stamp(h['boundary'])} "
      f"(平常時 {bef['samples']} / {bef['samples'] + bef['burst_samples']} 標本) "
      f"| {stamp(h['boundary'])} → {stamp(aft['last_t'])} "
      f"(平常時 {aft['samples']} / {aft['samples'] + aft['burst_samples']} 標本) "
      f"| `/history?res={h['res']}` |")
    p(f"| CONNECT 確立 | avg {ms(bef['connect_avg'])} / **p50 {ms(bef['connect_p50'])}** "
      f"/ p95 {ms(bef['connect_p95'])} ms ({n(bef['connects'])} 本) "
      f"| avg {ms(aft['connect_avg'])} / **p50 {ms(aft['connect_p50'])}** "
      f"/ p95 {ms(aft['connect_p95'])} ms ({n(aft['connects'])} 本) | 同上 |")
    if "recent_connect" in d:
        # T20.1。上の行 (`/history` の区間) には失敗した接続の時間も入っている
        rc = d["recent_connect"]
        if rc is None:
            p("| CONNECT 確立 (**成功した接続だけ**) | — | — | 後の雪像に `/recent` の部が無い |")
        else:
            window = ""
            if rc["oldest"] and rc["taken_at"]:
                window = (f"、{stamp(rc['oldest'])} → 取得までの "
                          f"{(rc['taken_at'] - rc['oldest']) / 3600:.1f} 時間")
            p(f"| CONNECT 確立 (**成功した接続だけ**) | — (前の雪像の個票は見ない) "
              f"| **p50 {n(rc['p50'])}** / p95 {n(rc['p95'])} ms ({n(rc['n'])} 本。"
              f"ほかに失敗 {n(rc['failed'])} 本) "
              f"| 後の雪像の `/recent` の `kind == \"connect\"` で `reason` が `error` で"
              f"始まらない行の `ms.connect` (個票 {n(rc['rows'])} 行{window}"
              + ("。**256 KiB で切れている**ので窓は短い" if rc["truncated"] else "") + ") |")
    p(f"| 名前解決のミス | **{ratio(bef['dns_per_connect'])} 回/接続**、"
      f"ミス 1 回 {ms(bef['ms_per_miss'])} ms、接続 1 本あたり {ms(bef['dns_ms_per_connect'])} ms "
      f"| **{ratio(aft['dns_per_connect'])} 回/接続**、"
      f"ミス 1 回 {ms(aft['ms_per_miss'])} ms、接続 1 本あたり {ms(aft['dns_ms_per_connect'])} ms "
      "| 同上 |")
    # 名前解決の失敗 (負のキャッシュの総当たり) を除いたミス (T32.17)。上の行は失敗も数えていて、
    # T31.99 は 0.94 回/接続・55.7 ms/接続 (失敗を除けば 0.048 回/接続)。欄の無い版と古い定義では出さない
    crit = (d.get("criteria") or {}).get("name")
    if crit not in FROZEN and any("dns_ok_per_connect" in x for x in (bef, aft, bef_all, aft_all)):
        p(f"| 名前解決のミス (**名前解決の失敗を除く**。T.32.17) | {dns_ok_text(bef, bef_all)} | {dns_ok_text(aft, aft_all)} "
          "| `dns_misses` − `dns_fail_misses` (待ちは `dns_ms_sum` − `dns_fail_ms_sum`) |")
    p(f"| forward 初バイト | avg {ms(bef['forward_avg'])} / p50 {ms(bef['forward_p50'])} "
      f"/ p95 {ms(bef['forward_p95'])} ms ({n(bef['forwards'])} 本) "
      f"| avg {ms(aft['forward_avg'])} / p50 {ms(aft['forward_p50'])} "
      f"/ p95 {ms(aft['forward_p95'])} ms ({n(aft['forwards'])} 本) | 同上 |")
    p(f"| (参考) バースト込み | {ratio(bef_all['dns_per_connect'])} 回/接続、"
      f"ミス 1 回 {ms(bef_all['ms_per_miss'])} ms、avg {ms(bef_all['connect_avg'])} "
      f"/ p50 {ms(bef_all['connect_p50'])} / p95 {ms(bef_all['connect_p95'])} ms "
      f"({n(bef_all['connects'])} 本、最大 {n(bef_all['connect_ms_max'])} ms) "
      f"| {ratio(aft_all['dns_per_connect'])} 回/接続、"
      f"ミス 1 回 {ms(aft_all['ms_per_miss'])} ms、avg {ms(aft_all['connect_avg'])} "
      f"/ p50 {ms(aft_all['connect_p50'])} / p95 {ms(aft_all['connect_p95'])} ms "
      f"({n(aft_all['connects'])} 本、最大 {n(aft_all['connect_ms_max'])} ms) | 同上 |")
    p(f"| 山 (`active_max`) / エラー | {n(bef_all['active_max'])} / {n(bef_all['errors'])} 件 "
      f"| {n(aft_all['active_max'])} / {n(aft_all['errors'])} 件 | 同上 |")
    p()


def dns_ok_text(x, x_all):
    """「平常時の前後」の「名前解決の失敗を除く」ミスの 1 セル (T.32.17)。欄の無い版はそう書く。"""
    if "dns_ok_per_connect" not in x:
        return "— (`/history` に `dns_fail_misses` が無い)"
    t = f"**{x['dns_ok_per_connect']:.3f} 回/接続**"
    if x.get("dns_ok_ms_per_connect") is not None:
        t += f"、接続 1 本あたり {ms(x['dns_ok_ms_per_connect'])} ms"
    if x_all.get("dns_ok_per_connect") is not None:
        t += f" (バースト込み {x_all['dns_ok_per_connect']:.3f})"
    return t


def render_history_notes(d, h):
    """「平常時の前後」の表の下の注 (失敗した接続の割合・サーバー側の要約の URL と突き合わせ)。"""
    p = print
    aft = h["after"]
    if "recent_connect" in d and aft["connects"] \
            and aft["errors"] / aft["connects"] > FAILED_SHARE_NOTE:
        # T20.1。本体は失敗した接続も同じ区間に足すので、失敗が多い期間は p95 がその時間になる
        by = "、".join(f"{CAUSE_NAMES[i]} {n(v)}"
                      for i, v in enumerate(aft["causes"]) if v) or "—"
        p(f"**確立の区間には失敗した接続の時間も入っている**: 後の期間 (平常時) のエラーは "
          f"{n(aft['errors'])} 件で、接続 {n(aft['connects'])} 本の "
          f"{100.0 * aft['errors'] / aft['connects']:.1f}% "
          f"(> {FAILED_SHARE_NOTE * 100:.0f}%。原因別: {by})。上の「CONNECT 確立」の avg / p50 / p95 は"
          "繋がらなかった接続の「失敗するまでの時間」を含むので、繋がった接続の速さは"
          "「成功した接続だけ」の行で読むこと。")
        p()
    if d.get("summary_url"):
        p(f"「後」の列と同じ数字は**サーバー側で 1 要求**でも取れる (T.14.24): "
          f"`curl \"http://PROXY{d['summary_url']}\"` "
          "(`since=restart` なら起動から。`/history` を丸ごと取らなくてよい)")
        p()
    sc = d.get("summary_check")
    if d.get("summary") and "error" in d["summary"]:
        p(f"**`--summary` が読めなかった** (`{d['summary']['error']}`)。手元の集計だけで読む。")
        p()
    elif sc:
        p(f"サーバー側の要約 (`?summary=1`、{stamp(sc['from'])} → {stamp(sc['to'])}、"
          f"{sc['interval_secs']} 秒の窓、平常時 {'あり' if sc['normal_hours_only'] else 'なし'}) "
          "と手元の集計を並べる (**窓が同じなら一致する**)。")
        p()
        p("| 項目 | サーバー (`?summary=1`) | 手元 (この道具) | |")
        p("|---|---|---|---|")
        for r in sc["rows"]:
            mark = "" if r["same"] is None else ("一致" if r["same"] else "**違う**")
            p(f"| {r['label']} | {n(r['server'])} | {n(r['local'])} | {mark} |")
        p()


def render_hosts(d, top):
    """「ホスト別」の節 (`/hosts` の差分)。"""
    p = print
    a, b = d["a"], d["b"]
    hs = d["hosts"]
    grouped = hs.get("group") == "domain"
    p("## 3. ホスト別 (`/hosts` の差分)"
      + ("、**eTLD+1 でまとめた** (`--group domain`)" if grouped else ""))
    p()
    if grouped:
        p(f"**{hs.get('hosts', 0)} ホストを {len(hs['rows'])} のまとめの単位に畳んだ** "
          "(`img.dlsite.jp` と `www.dlsite.jp` は `dlsite.jp` の 1 行。`www.dlsite.com` は"
          "別の単位)。要求数・名前解決・エラーは和、`Δavg` は計測数で重みづけ。"
          "**分位点 (p50 / p95) は足せない**ので 2 つ以上まとまった行では出さない。")
        p()
    p(f"出どころ `{hs['source'][0]}` → `{hs['source'][1]}`"
      + ("、**途中で切れている雪像がある** (`?limit=` か `?sort=` で絞ること)" if hs["truncated"] else "")
      + f"。AAAA の判定: {d['aaaa_source']}")
    p()
    if hs["rrd_reset"]:
        rr = hs["rrd_reset"]
        p(f"**`.rrd` の通算が作り直されている** (通算は {stamp(rr['restored_since'])} から"
          + (f"、{rr['dropped_hosts']} ホストで要求数が減った" if rr["dropped_hosts"] else "")
          + (f"、`other` の要求数 {n(rr['other'][0])} → {n(rr['other'][1])}" if rr.get("other") else "")
          + ")。**この差分は引き算できない** (下の Δ は当てにならない。"
            "新しいほうを 1 枚で読むこと: `scripts/status-diff.py B.json`)。")
        p()
    if hs.get("readded"):
        ev = hs.get("evicted")
        p(f"満杯の表から捨てられてから入れ直したホスト {n(hs['readded'])} 件 (要求数が前より減った行) は"
          "差分から外した (作り直しではない。捨てた行の通算は `other` に入る"
          + (f"。後の 1 枚の起動から捨てた行 {n(ev)} 回" if ev else "") + "。T39.4)。")
        p()
    if d["restart"]["restarted"]:
        # T14.0 の注意: `.rrd` の通算は再起動をまたぐので、差分の窓は「取得から取得まで」になる
        before = d["restart"]["started_at"] - a["taken_at"]
        p(f"**この差分の窓は {stamp(a['taken_at'])} → {stamp(b['taken_at'])}** "
          f"(`.rrd` の通算の引き算なので、**再起動前の {before / 3600:.1f} 時間を含む**)。"
          "再起動で切った平常時の前後は §2 を見ること。")
        p()
    p(("| まとめの単位 (ホスト数)" if grouped else "| ホスト")
      + " | Δ要求 | Δ計測 | Δavg (±) | Δ名前解決 | ミス率 | Δ確立/本 | Δエラー |")
    p("|---|---|---|---|---|---|---|---|")
    folded = hs.get("folded")
    rows3 = [r for r in hs["rows"] if not (folded is not None and is_folded(r))]
    shown = [r for r in rows3 if r["requests"] or r["errors"]][:top]
    for r in shown:
        per_m = (r["dns_ms_sum"] / r["dns_misses"]) if r["dns_misses"] else None
        per_c = (r["connect_ms_sum"] / r["timed"]) if r["timed"] else None
        flag = " (AAAA)" if hs["aaaa"] and r["aaaa"] else ""
        # `other` は表からあふれたぶんの置き場なので種類を持たない
        kind = "" if r["connect"] or "://" not in r["key"] else " (forward)"
        if grouped:
            kind += f" ({r['hosts']} ホスト)"
        dns = n(r["dns_misses"]) + " 回" + (f" / 1 回 {ms(per_m)} ms" if per_m is not None else "")
        p(f"| `{r['name']}`{kind}{flag} | {n(r['requests'])} | {n(r['timed'])} "
          f"| {ms(r['avg_ms'])} (±{ms(r['avg_err'])}) "
          f"| {dns} | {ratio(miss_rate(r))} "
          f"| {ms(per_c)} ms | {n(r['errors'])} |")
    if not shown:
        p("| (この間に動いたホストは無い) | | | | | | | |")
    p()
    for r in folded or []:
        p(f"- `other` (**{FOLDED_MARK}**。表の 1,000 行からあふれたホストの畳み先で、CONNECT・forward・"
          "死んだ宛先が混ざった版をまたぐ通算なので、上の表と AAAA 別の中央値には入れない): "
          f"Δ要求 {n(r['requests'])}、Δ計測 {n(r['timed'])}、Δavg {ms(r['avg_ms'])} ms、"
          f"Δ名前解決のミス {n(r['dns_misses'])} 回、Δエラー {n(r['errors'])}")
    if folded:
        p()
    if hs["aaaa"]:
        for g in aaaa_groups([r for r in rows3 if r["connect"]]):
            share = (100.0 * g["requests"] / g["total"]) if g["total"] else 0.0
            p(f"- CONNECT / {g['label']}: {g['hosts']} ホスト、要求 {n(g['requests'])} "
              f"({share:.1f}%)、その間の avg の中央値 **{ms(g['avg_median'])} ms**")
        p()


def render_clients(d, top):
    """「接続元別」の節 (`/clients` の差分)。"""
    p = print
    cl = d["clients"]
    # `distinct_targets` / `agent` / `ports` は `.rrd` に残らない**起動からの**欄なので、
    # 窓が再起動をまたぐと同じ行の中で時間軸が食い違う (Δ要求 9 なのに宛先 0 種、など)
    boundary = d["restart"]["started_at"] if d["restart"]["restarted"] else None
    p("## 4. 接続元別 (`/clients` の差分)")
    p()
    if boundary:
        p(f"**`宛先の種類` と `User-Agent` は差分ではなく起動 ({stamp(boundary)}) からの値** "
          "(`.rrd` に残らないので再起動で 0 に戻る)。**再起動より後に一度も見ていない接続元は "
          "`—`** にしてある — その行の Δ要求 は再起動の前に入ったぶん。")
        p()
    p("| 接続元 | Δ要求 | Δバイト | Δavg (±) | 宛先の種類 (起動から) | User-Agent | 初めて見た |")
    p("|---|---|---|---|---|---|---|")
    for r in cl["rows"][:top]:
        mark = " **新**" if r["new"] else ""
        seen_now = not boundary or (r.get("last_seen") or 0) >= boundary
        targets = n(r["distinct_targets"]) if seen_now else "—"
        agent = (r["agent"] or "—") if seen_now else "—"
        p(f"| `{r['client']}`{mark} | {n(r['requests'])} | {fmt_bytes(r['bytes'])} "
          f"| {ms(r['avg_ms'])} (±{ms(r['avg_err'])}) | {targets} "
          f"| {agent} | {stamp(r['first_seen'])} |")
    if not cl["rows"]:
        p("| (接続元の記録が無い) | | | | | | |")
    p()
    if cl["new"]:
        p(f"**新しく現れた接続元 {len(cl['new'])} 件**: "
          + "、".join(f"`{r['client']}` ({n(r['requests'])} 要求)" for r in cl["new"]))
    else:
        p("新しく現れた接続元は無い。")
    if cl["gone"]:
        p()
        p(f"前の雪像に居て今は居ない接続元 {len(cl['gone'])} 件: "
          + "、".join(f"`{c['client']}`" for c in cl["gone"][:10]))
    p()


def render_rtt_split(d):
    """「接続元別」の下の、接続元の RTT 別の表 (T.29.18。`rtt_split` があるときだけ)。"""
    p = print
    rs = d.get("rtt_split")
    if rs:
        w = rs["window"]
        p(f"### 接続元の RTT 別 (後の雪像の `/recent`。{RTT_CLIENT_SPLIT_MS:.0f} ms で 2 つに割る。T.29.18)")
        p()
        p(f"NAT の向こうの利用者は接続元 IP では 1 つに見えるが、カーネルの client RTT で集団が分かれる。"
          f"窓は `/recent` の {stamp(w['oldest'])}〜{stamp(w['taken_at'])} の {n(w['rows'])} 行"
          + ("(**切れている**)" if w["truncated"] else "") + "。確立は成功した CONNECT の `ms.connect`、"
          "first_relay は `ms.first_relay` (要求を受けてから最初の中継まで = 利用者が待った時間の近似) の実測の分位点。")
        p()
        p("| 接続元の RTT | 行 | RTT p50 | 確立 p50 / p95 (本) | first_relay p50 / p95 (本) | 閉じた理由 (上位) | 宛先の種類 (ポート上位・宛先の数) |")
        p("|---|---|---|---|---|---|---|")
        for key, label in (("lt100", f"< {RTT_CLIENT_SPLIT_MS:.0f} ms (近い)"),
                           ("ge100", f"≥ {RTT_CLIENT_SPLIT_MS:.0f} ms (遠い)"), ("none", "RTT なし")):
            g = rs[key]
            if key == "none" and not g["rows"]:
                continue
            reasons = "、".join(f"`{k}` {n(v)}" for k, v in g["reasons"][:3]) or "—"
            ports = "、".join(f"`{k}` {n(v)}" for k, v in g["ports"][:3])
            rtt = f"{ms(g['rtt_p50'])} ms" if g['rtt_p50'] is not None else "—"
            p(f"| {label} | {n(g['rows'])} | {rtt} "
              f"| {ms(g['connect_p50'])} / {ms(g['connect_p95'])} ms ({n(g['connect_n'])}) "
              f"| {ms(g['relay_p50'])} / {ms(g['relay_p95'])} ms ({n(g['relay_n'])}) "
              f"| {reasons} | {ports or '—'}・{n(g['targets'])} 宛先 |")
        p()


def render_dns(d):
    """「名前解決」の節 (`/dns` の warm と引き直し)。"""
    p = print
    dn = d["dns"]
    p("## 5. 名前解決 (`/dns` の warm と引き直し)")
    p()
    win = "その間" if dn["windowed"] else "起動から"
    p(f"- 表 {n(dn['entries'])} 件 / warm **{n(dn['warm'])}** 件"
      + (f" (`PROXY_DNS_WARM_SECS` {n(dn['warm_secs'])} 秒)" if dn["warm_secs"] else "")
      + f" / TTL {n(dn['ttl_secs'])} 秒")
    per = ms(dn["miss_ms_sum"] / dn["misses"]) if dn["misses"] else None
    p(f"- {win}のミス **{n(dn['misses'])}** 回 (1 回 {per or '—'} ms)")
    p(f"- {win}の裏の引き直し **{n(dn['refreshes'])}** 回"
      + (f" (表の内訳: {'、'.join(f'{h} {v}' for h, v in dn['top_refreshed'])})"
         if dn["top_refreshed"] else " (引き直した名前は表に無い)"))
    p(f"- 負のキャッシュ命中 {n(dn['negative_hits'])} / 古い答えで代用 {n(dn['stale_served'])}")
    if dn["table"]:
        # 一覧が切れていれば表全体とは読めない (T32.31。`MAX_PAGES` で止まると古い順の頭の側しか来ない)
        if dn.get("table_truncated"):
            side = "古い側の" if dn.get("table_sort") == "age" else "頭の"
            whole = (f"表 {n(dn['table_count'])} 件のうち{side} {n(dn['table'])} 件だけ"
                     if dn.get("table_count") else f"一覧が切れていて{side} {n(dn['table'])} 件だけ")
            scope = f"{whole}を見た。warm 印つき {dn['warm_in_table']} 件"
        else:
            scope = f"表 {dn['table']} 件中、warm 印つき {dn['warm_in_table']} 件"
        p("- 最後に使ってから: "
          + "、".join(f"{label} **{dn['idle'][label]}** 件" for _, label in IDLE_BUCKETS)
          + f" ({scope})")
    p()


def render_events(d, top):
    """「その間の出来事」の節 (`/events`)。"""
    p = print
    ev = d["events"]
    p("## 6. その間の出来事 (`/events`)")
    p()
    if ev is None:
        p("(この版に `/events` は無い — T.14.11 が入ったら埋まる)")
    elif not ev["between"]:
        p(f"この窓の出来事は無い (`/events` 全体で {ev['count']} 件)。")
    else:
        p("| 時刻 | 種類 | 中身 |")
        p("|---|---|---|")
        for e in ev["between"][:top]:
            # 本文の鍵は `text` (`crates/metrics-recent/src/events.rs` の `Event::to_json`)。
            # `what` / `msg` は手で組んだ古いスナップショットのための保険。
            p(f"| {stamp(e.get('at'))} | {e.get('kind', '—')} "
              f"| {e.get('text') or e.get('what') or e.get('msg') or '—'} |")
    p()


def render_errors(d):
    """「エラーの原因別」の節。"""
    p = print
    er = d["errors"]
    p("## 7. エラーの原因別")
    p()
    shown = "、".join(f"{CAUSE_NAMES[i]} {v}" for i, v in enumerate(er["hosts_causes"]) if v) or "—"
    p(f"- `/hosts` の差分: **{n(er['hosts_total'])} 件** / 原因 {shown}")
    if er["history_total"] is not None:
        hshown = "、".join(f"{CAUSE_NAMES[i]} {v}"
                           for i, v in enumerate(er["history_causes"] or []) if v) or "—"
        p(f"- `/history` (後の期間、バースト込み): {n(er['history_total'])} 件 / 原因 {hshown}")
    if er["recorded"] is None:
        p("- `/errors` の個票はこの雪像に入っていない")
    else:
        # 件数は `repeats` を足して数える (T20.3)。まとめた行があるときだけ行数を並べる
        # (無い版の出力は 1 文字も変えない)
        rows_n = len(er["in_window"])
        total_n = sum(error_repeats(e) for e in er["in_window"])
        counted = f"**{rows_n} 件**" if total_n == rows_n else f"**{n(total_n)} 件** ({rows_n} 行)"
        p(f"- `/errors` の個票: 窓の中 {counted} (雪像には {er['recorded']} "
          f"{'件' if total_n == rows_n else '行'})"
          + (f" / 原因 {'、'.join(f'{k} {v}' for k, v in er['in_window_causes'].items())}"
             if er["in_window_causes"] else ""))
        for e in er["in_window"][:5]:
            p(f"  - `{stamp(e.get('at'))}` {e.get('kind')} {e.get('target')} → {e.get('status')} "
              f"({e.get('cause')}、dns {e.get('dns_ms')} ms / connect {e.get('connect_ms')} ms、"
              f"from {e.get('client')})"
              + ("" if error_repeats(e) == 1 else
                 f" ×{n(error_repeats(e))} (最後 `{stamp(e.get('last_at') or e.get('at'))}`)"))
    p()


def render_bursts(d, top):
    """「バースト」の節 (`/bursts`)。"""
    p = print
    bu = d["bursts"]
    p("## 8. バースト (`/bursts`)")
    p()
    if bu["shots"] is None:
        p("(この版に `/bursts` は無い — T.14.6 が入ったら埋まる)")
    else:
        p(f"写真 **{bu['shots']} 枚**"
          + (": " + "、".join(shot_text(s) for s in bu["rows"][:top]) if bu["rows"] else ""))
        if bu["rows"]:
            # 写真は**閾を越えた瞬間**の 1 枚なので、その `active` はその時間帯の山ではない
            p("(写真の数は閾を越えた瞬間の同時接続。その時間帯の山は下の `active_max`)")
    if "burst_windows" in bu:
        p(f"- `/history` から数えたバーストの窓 (1 標本 {bu['limit']} 本以上): "
          f"前 **{bu['burst_windows'][0]}** / 後 **{bu['burst_windows'][1]}**"
          f"、同時接続の山 {n(bu['active_max'][0])} → {n(bu['active_max'][1])}")
    p()


def render_daily_snapshots(d):
    """判定表の下の日次のスナップショットの表 (`--daily-snapshots`。T.18.2 (2))。"""
    p = print
    ds = d["daily_snapshots"]
    p(f"**日次の雪像** (`--daily-snapshots {ds['dir']}` の `<日付>T000000Z-snapshot.json` "
      f"{ds['files']} 枚のうち、後の雪像と同じ版 `{ds['version']}` の **{len(ds['rows'])} 枚**。"
      "撮った時刻の順。名前の日付はその 1 日を写したもので、撮ったのは翌日 00:00 UTC の直後。"
      "MB は 10^6 B)")
    p()
    if ds["rows"]:
        p("| 雪像 | 起動から (時間) | `rss` | `heap_used` | `heap_free` | `mmap` "
          "| `rings_used.total` | `ipv6.attempts` |")
        p("|---|---:|---:|---:|---:|---:|---:|---:|")
        for r in ds["rows"]:
            p(f"| `{r['file']}` | {r['uptime_secs'] / 3600:,.1f} | {mb(r['rss'])} "
              f"| {mb(r['heap_used'])} | {mb(r['heap_free'])} | {mb(r['mmap'])} "
              f"| {mb(r['rings_used_total'])} | {n(r['ipv6_attempts'])} |")
    else:
        p("(同じ版の日次の雪像が無い。`collect-deployed.sh --from-server` で取り寄せられる)")
    p()


# ---------------------------------------------------------------- 入口

def parser():
    p = argparse.ArgumentParser(
        description="2 枚の /snapshot から「何が変わったか」を全部出す (T.14.17)")
    p.add_argument("files", nargs="*", metavar="SNAPSHOT.json",
                   help="/snapshot の JSON を 2 つ (古いほう・新しいほうの順は問わない)")
    p.add_argument("--from-files", action="append", metavar="PREFIX", default=[],
                   help="`/snapshot` より前の形 (`PREFIX-status` `PREFIX-history_res_3600` …) "
                        "から組む。2 回まで渡せる")
    p.add_argument("--aaaa", metavar="FILE", help='{"host": true/false} の JSON で AAAA の有無を与える')
    p.add_argument("--no-dns", action="store_true", help="AAAA を引かない")
    p.add_argument("--criteria", choices=sorted(set(CRITERIA) | set(CRITERIA_ALIASES)), metavar="NAME",
                   help="完了の定義に対する判定表を出す (phase14 = Phase 14 の 4 行、"
                        "phase15 = T.15.4 / T.15.5 / T.15.6 の 6 行。T.15.15 で物差しを直した。"
                        "phase17 = T.17.99 の 8 行、phase18 = phase17 の 8 行 + T.18.0 の (g)(h) の "
                        "10 行、phase20 = phase18 の物差しを直した 10 行。`cache_memory` を引き、"
                        "3 行は表示だけ。T.20.1。phase21 = phase20 のミスの行を表示だけ、conn 役の行を短い "
                        "材料で参考、IPv6 の探りを起動直後なら満たすにした 10 行。T.21.2。"
                        "phase22 = phase21 の 10 行 + `dns_slow` の新しい閾と keep-warm を戻す条件の 4 行で、"
                        "平常時を「300 本と期間の中央値の 3 倍の大きい方」未満で切る。T.22.1。"
                        "phase23 = phase22 の 14 行のうち、接続のエラーの行を「名前解決に成功した試行あたり」"
                        "(分母は `/recent` の試行から `dns` の失敗を外した本数) に差し替え、heap の行に "
                        "`/events` の `start` の時刻を添え、無言の再起動の行を足した 16 行。T.23.1。"
                        "phase24 = phase23 の 16 行を持ち越し、heap の行を「起動から 60 秒の基準 "
                        "(`/status` の `memory.baseline`) からの増え」に、無言の再起動の行を "
                        "「こちらが原因 (同じ `boot` のまま起動し直した回) が 0 回」に読み替え、"
                        "17 番目に確立の尾を「同じ窓のカーネル RTT + 5 ms」で読む行を足したもの。"
                        "T.24.2・T.24.3。phase25 = phase24 の 17 行を持ち越し、接続のエラーの行に試行 1,000 本の"
                        "下限、引き直しの行を「1 名前あたりが前の 1.5 倍未満」、無言の再起動の行を「前のスナップショットより"
                        "後の `start` だけ」に読み替えたもの。T.27.0。phase26 = phase25 の 17 行 + 408 の件数・`/log` の error・"
                        "`/errors` の `local`・3 秒で切った確立・`rejected_requests`・RSS の返していない分・cgroup の CPU・"
                        "裏の役割の CPU の割合・`/log` の 502 の 1 分あたりの行数の 9 行。T.29.10・T.29.15。"
                        "phase27 = phase26 の 26 行のうち、接続のエラーの行の下限を分母 (名前解決に成功した試行) に掛け、"
                        "RSS の行を「前の版より下がる」に読み替えたもの。T.30.0・T.30.1。"
                        "phase28 = phase27 の 26 行のうち、cgroup の CPU を要求 1 本あたりに、RSS の行を "
                        "「`malloc_trim` が毎時動いて返している」に読み替えたもの。T.31.0・T.31.1。"
                        "phase29 = phase28 の 26 行のうち 6 行を名前解決の失敗の割合で動かない形にしたもの "
                        "(`conn` 役の CPU を名前解決に成功した要求あたり、裏の役割を us/秒、cgroup の CPU を表示だけ、"
                        "接続のエラーを起動からの `/history` の 443・80、`dns_slow` を成功したミスで立った件/時、"
                        "表示だけのミスの行に失敗を除いた率)。T.32.16・T.32.17・T.32.29・T.32.30。"
                        "phase30 = phase29 の 26 行のうち `dns_slow` の行を「立った窓の名前解決に成功したミスの平均が"
                        "前の版の 1.5 倍未満」(件/時は表示だけ) に、1 名前あたりの引き直しの行を「答えのある名前 1 つあたり "
                        "(`/dns` の一覧が切れていれば引き直しの合計) が前の期間の 1.5 倍未満」に読み替えたもの。T.33.1・T.33.2。"
                        "T35 = phase30 の 26 行のうち `/events` の anomaly の行 (表示だけ) を要約 "
                        "(`snapshot-summary.py`) と同じ関数で数え、heap の行をキャッシュの持ち物 (本文の確保の端数と"
                        "索引) を引いた残りで読むもの。T35.9・T35.11。"
                        "T36 = T35 の 26 行のうち heap の行を、キャッシュに加えて名前解決の表の持ち物 "
                        "(`dns.entries` × 1 名前あたりの大きさ) も引いた残りで読み、接続のエラーの行に下限 0.001、`dns_slow` の行に"
                        "前が 0 件のときの絶対値の閾 500 ms を置き、`conn` 役の CPU と暇なときの費用の行を機械の速さの"
                        "物差し (`history` 役の us/秒) で前と後を割ってから比べ、物差しの前後の比を表示だけの 27 行目に"
                        "出したもの。T36.1・T36.2・T36.3。"
                        "T37 = T36 の 27 行のうち `dns_slow` の行を、前の版との比ではなくいつも絶対値の 500 ms 未満で読むもの。T37.1。"
                        "T38 = T37 の 27 行のうち `conn` 役の CPU の行を、要求の量 (名前解決に成功した要求/時) が前の版の "
                        "0.8〜1.25 倍の外なら判定できずにし、接続のエラー (443・80) の行から窓の中で 1 本も確立できなかった"
                        "宛先を外したもの。T38.0・T38.1。"
                        "T39 = T38 の 27 行のうち `conn` 役の CPU の行を、名前解決に成功した要求と中継の時間 (connect の段の "
                        "`relay`) で前と後の値段を 1 時間ごとに決め、互いの仕事を値付けし合った比で読むもの (同じ版の中の"
                        "ぶれの内なら判定できず)。T39.9。"
                        "T40 = T39 の 27 行のうち 2 行の 4 か所を直したもの。`conn` 役の CPU を値付けし合う行に、同じ版の"
                        "日ごとのぶれの帯を入れ (値付けし合った比が前の版の 1.1 倍未満なら満たした、1.1 倍以上 1.3 倍以下なら"
                        "判定できず、1.3 倍を越えたら届かず。同じ版の中のぶれ (1 枚の中) の内も判定できず。T40.4)、同じ行を、"
                        "前か後の `/profile?res=60` の窓のうち同じスナップショットの `/history` が覆っているのが 99%% に満たなければ"
                        "判定できずにし (名前解決の失敗を、覆われていない所は 0 本と数えてしまう。別の日の `/profile?res=60` を"
                        "渡したときなど。T40.5)、裏の引き直しの行を、答えのある名前 1 つあたりではなく合計 (回/時) が前の期間の "
                        "1.5 倍未満かで読む (名前 1 つあたりは起動からの時間で値が変わる。T40.5。前か後を割った時間が "
                        "3 時間に満たなければ判定できず。T40.7)。"
                        "T41 = T40 の 27 行のうち 2 行を直したもの。暇なときの費用の行を、時間で決まる裏の役割 (`history`・"
                        "`persist`・`cache-probe`・`other`) の CPU だけを物差しで割って前の版の 1.1 倍未満かで読み (量で動く "
                        "`idle-watch`・`dns-refresh`・`profile-sample`・役割に振れない分は表示だけ。T41.0)、接続のエラー "
                        "(443・80) の行を、前に一度でもつながった相手への失敗 (`/history` の `known_peer_web_errors`。0.41 から) "
                        "だけで読む (前後のどちらかに欄が無ければ判定できず。T41.1)。"
                        "T43 = T41 の 27 行のうち `conn` 役の CPU の行を、`/profile?res=60` の `conn_split` で値段を直に出して"
                        "読むもの (要求 1 本 = 要求の分 ÷ 名前解決に成功した要求、中継 1 秒 = 中継の分 ÷ connect の段の `relay` の秒、"
                        "空き 1 秒 = 空きの分 ÷ 窓の秒。回帰は使わない。前と後の仕事を互いの値段で値付けし合った比を物差しで割り、"
                        "1.1 倍未満なら満たした、1.3 倍以下なら判定できず、越えたら届かず。前か後が schedstat の `conn_split` で"
                        "なければ判定できずで、T41 の読み方を参考に出す。T43.2)")
    p.add_argument("--out", choices=["md", "json"], default="md", help="出力の形 (既定 md)")
    p.add_argument("--top", type=int, default=20, metavar="N", help="各表に出す行数 (既定 20)")
    p.add_argument("--burst-median-k", type=int, default=None, metavar="K",
                   help="`--criteria` が無いときの平常時の切り方 (T.29.13): `--burst` と、その期間の 1 標本の本数の"
                        f"中央値 × K の大きい方 (phase22 と同じ規則。サーバーの `normal_hours_only=1` は {BURST_MEDIAN_K})。"
                        "既定は無し (`--burst` だけ)。`--criteria` を付けたときはその定義の切り方")
    p.add_argument("--burst", type=int, default=BURST_PER_HOUR, metavar="N",
                   help=f"平常時の閾 (1 時間の本数。既定 {BURST_PER_HOUR}。phase22 はこれと"
                        "期間の中央値の 3 倍の大きい方)")
    p.add_argument("--summary", metavar="SRC",
                   help="`/history?...&summary=1` の応答 (ファイルか http:// の URL) を読んで "
                        "手元の集計と並べる (T.14.24。手元の集計はそのまま残る)")
    p.add_argument("--daily", metavar="FILE",
                   help="`/daily` の応答 (`{\"days\":[...]}`) を新しいスナップショットに足す。phase15 の "
                        "ミスの行に日ごとの幅を並べる (T.15.15 (2)。スナップショットには入っていない)")
    p.add_argument("--profile", metavar="FILE",
                   help="`/profile?res=60` の応答を新しいスナップショットに足す。phase17 の conn 役の "
                        "CPU/要求 の行の材料 (T17.0a。無ければスナップショットの `/profile` の部で参考)")
    p.add_argument("--profile-before", metavar="FILE",
                   help="同じものを古いスナップショットに足す (前の CPU/要求 も `/profile?res=60` で比べる)。"
                        "`--profile` は新しい方、`--profile-before` は古い方に付く (2 枚は取得の古い順に並べ直す)。"
                        "T40 の `conn` 役の CPU の行は、付けた `/profile?res=60` の窓をそのスナップショットの `/history` が"
                        "覆っていなければ判定できず (T40.5)")
    p.add_argument("--zero", metavar="FILE",
                   help="0 時間のスナップショット (再デプロイの直後に撮った 1 枚)。phase18 / phase20 / phase21 / phase22 の "
                        "`heap_used + mmap` の増えの行 (phase21 と phase22 は IPv6 の探りの行も) の材料 (T.18.2。無ければその行は「判定できず」)")
    p.add_argument("--daily-snapshots", metavar="DIR",
                   help="`DIR` の日次のスナップショット (`<日付>T000000Z-snapshot.json`) のうち新しいスナップショットと同じ版の"
                        "ものを時刻順に並べ、`memory` と `ipv6.attempts` の表を判定表の下に出す (T.18.2)")
    p.add_argument("--major-hosts", metavar="a,b,c",
                   help="主要ホストを名指しする (既定はその間の要求数の上位 3)")
    p.add_argument("--group", choices=["host", "domain"], default="host", metavar="KEY",
                   help="ホスト別の表のまとめ方 (既定 host)。domain は eTLD+1 でまとめる "
                        "(img.dlsite.jp と www.dlsite.jp が dlsite.jp の 1 行。T.14.54)")
    return p


def main(argv=None):
    p = parser()
    args = p.parse_args(argv)
    if args.criteria:
        # タスクの番号の別名 (T33 など) は、元の phaseNN に引いて同じ判定表を出す (T35.14)
        args.criteria = criteria_name(args.criteria)
    sources = [(f, False) for f in args.files] + [(f, True) for f in args.from_files]
    if len(sources) != 2:
        p.error("渡せるのは 2 つ (位置引数か --from-files で 2 枚)")
    a, b = (load_source(src, ff) for src, ff in sources)
    if a["taken_at"] and b["taken_at"] and a["taken_at"] > b["taken_at"]:
        a, b = b, a  # 古いほうを「前」にする
    d = build(a, b, args)
    if args.out == "json":
        json.dump(d, sys.stdout, ensure_ascii=False, indent=1, default=str)
        print()
    else:
        render(d, args.top)
    return 0


if __name__ == "__main__":
    sys.exit(main())
