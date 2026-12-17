"""scripts/snapshot-diff.py の読込・集計・一部整形補助モジュール (T46.80 で分離)。"""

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


