"""scripts/snapshot-summary.py の集計・成形補助モジュール (T46.80 で分離)。"""

import argparse
import ipaddress
import os
import statistics
import sys

# 無言の再起動の判定は**判定表と同じ関数**を使う (`--criteria` の行と要点の 1 行が食い違わないように)。
# 置き場は import できる側の `scripts/snapshot_criteria.py` (T20.1 の決まり。T23.2)
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from proxydata import fmt_bytes as _fmt_bytes  # noqa: E402
from proxydata import host_rotation, load_json, utc_stamp  # noqa: E402
from snapshot_criteria import silent_restart_text, silent_restarts  # noqa: E402
# `/events` の anomaly の数え方は判定表の T35 と同じ 1 つの関数 (`criteria/common.py`。T35.9)
from snapshot_criteria import anomaly_rates_since_start as anomaly_rates  # noqa: E402
from snapshot_criteria import started_at  # noqa: E402

# `/status` の `errors_by_cause` の並び (`crates/metrics-types` の ERR_CAUSE_NAMES)。
# T25.0 で後ろに 2 つ (`nxdomain` / `dns_temp` = `dns` の内訳) が足されたが、ここは
# **8 つだけ**を読む (要約では `dns` の合計で足りる。内訳は `/status` か
# `scripts/status-diff.py` で読む。足すと合計と内訳が二重に並ぶ)
CAUSE_NAMES = ["dns", "refused", "unreachable", "timeout", "reset", "tls", "loop", "other"]
# 名前解決のミスの種類 (`crates/net-dns/src/dns.rs` の `misses_by_kind_json`。この順で和が `misses`)
MISS_KINDS = ["cold", "expired", "warm_stale", "negative"]
# 「動かないトンネル」と見なす秒 (T15.0 の画面と同じ固定の閾。見出しに書く)
IDLE_TUNNEL_SECS = 300
# スナップショットの大きさの警告の割合 (T29.16)。上限はスナップショットの `limit_bytes` (無い古い版は 4 MiB)
SIZE_WARN = 0.90
# キャッシュの命中率を出す母数の下限 (1 日あたりの命中 + ミス。T29.19)
HIT_RATIO_MIN_PER_DAY = 100
DEFAULT_LIMIT_BYTES = 4 * 1024 * 1024
# `conn` 役の CPU の内訳の名前 (`/profile` の頭の `conn_split`。T39.11) の読み方 (T40.1)。知らない名前はそのまま出す
CONN_SPLIT_LABELS = {"request": "要求", "relay": "中継", "idle": "空き"}
# 役割ごとの CPU の数え方 (`/profile` の頭の `cpu_source`。T41.2) の読み方。知らない値はそのまま出す
CPU_SOURCE_LABELS = {"schedstat": "`schedstat` の ns (T41.2)", "stat": "`stat` の 10 ms の tick"}


# 包みを開かずに読む (`proxydata.load_json`。T34.134 で寄せた)
load = load_json


def num(v, unit=""):
    if v is None:
        return "—"
    if isinstance(v, float):
        return f"{v:,.1f}{unit}"
    return f"{v:,}{unit}"


def stamp(t):
    """epoch 秒を UTC の読める形に (`scripts/snapshot-diff.py` の `stamp()` と同じ綴り)。

    同じ Markdown の中で `1789601514` と `2026-09-16 23:31:54Z` が混ざると、
    読み手がどの時間帯の話か計算しないと分からない。
    """
    if not t:
        return "—"
    return utc_stamp(t)


def fmt_bytes(n):
    """バイト数を読める形に (`scripts/proxydata.py` の `fmt_bytes()` と同じ単位)。

    **割るのは 1,024 なので単位は GiB / MiB / KiB** (画面の `fmtBytes` と同じ)。値が無ければ `—`
    (`proxydata` の版は無い値を受けない。負の値の書き方は同じ。T34.134 で本体を寄せた)。
    """
    if n is None:
        return "—"
    return _fmt_bytes(n)


def quantile(buckets, count, top, p, bounds):
    """`/history` の対数バケツから分位点を出す (dashboard.html の `winQuantile` と同じ)。"""
    if not count or not buckets:
        return None
    rank = max(1.0, p * count)
    seen = 0
    for i, n in enumerate(buckets):
        if not n:
            continue
        if seen + n >= rank:
            lo = 0 if i == 0 else bounds[i - 1]
            hi = bounds[i] if i < len(bounds) else max(top, lo)
            return min(lo + (hi - lo) * ((rank - seen) / n), top)
        seen += n
    return top


# 分布の列に対する「件数」の列 (`wait` は T15.0 で足した `waits`)
COUNT_KEY = {"connect": "connects", "forward": "forwards", "wait": "waits"}


def merge(history, prefix, last=None):
    """履歴の標本を足し合わせて (件数, バケツ, 最大, 合計 ms) にする。`last` で直近 N 標本だけ。"""
    if not history:
        return 0, None, 0, 0.0
    keys = history.get("keys") or []
    rows = history.get("samples") or []
    if last:
        rows = rows[-last:]
    idx = {k: i for i, k in enumerate(keys)}
    need = [prefix + "_buckets", prefix + "_ms_max", prefix + "_ms_sum", COUNT_KEY[prefix]]
    if any(k not in idx for k in need):
        return 0, None, 0, 0.0
    count, buckets, top, total = 0, None, 0, 0.0
    for r in rows:
        b = r[idx[prefix + "_buckets"]]
        if not b:
            continue
        if buckets is None:
            buckets = [0] * len(b)
        for j, v in enumerate(b):
            buckets[j] += v
        count += r[idx[need[3]]] or 0
        total += r[idx[prefix + "_ms_sum"]] or 0
        top = max(top, r[idx[prefix + "_ms_max"]] or 0)
    return count, buckets, top, total


def latency_line(label, history, prefix, last=None):
    count, buckets, top, total = merge(history, prefix, last)
    if not count:
        # **「0 本」と「その列が無い」と「部ごと入っていない」は 3 つとも別**。
        # `wait` は T15.0 より前のスナップショットに無く、0 本と書くと「誰も待っていない」と
        # 読まれる。`history.5` は `/snapshot` が大きいときに落とす 3 つのうちの 1 つ
        # (`crates/endpoints/src/endpoints/recent/snapshot.rs` の `DROP_ORDER`) なので、
        # 落ちたときに「その列は無い」と書くと「この版は測っていない」と読まれる (T15.0)
        keys = history.get("keys") or []
        if not keys:
            return f"| {label} | (この部はスナップショットに入っていない) | — | — | — |"
        if prefix + "_buckets" not in keys:
            return f"| {label} | (このスナップショットにその列は無い) | — | — | — |"
        return f"| {label} | 0 本 | — | — | — |"
    bounds = history.get("bounds_ms") or []
    p50 = quantile(buckets, count, top, 0.5, bounds)
    p95 = quantile(buckets, count, top, 0.95, bounds)
    return (f"| {label} | {count:,} 本 | {total / count:.1f} ms | "
            f"{num(p50)} / {num(p95)} ms | {num(top)} ms |")


def tally(rows, key):
    out = {}
    for r in rows:
        out[r.get(key)] = out.get(r.get(key), 0) + 1
    return dict(sorted(out.items(), key=lambda kv: -kv[1]))


def repeats(e):
    """`/errors` の 1 行が何回ぶんか (T20.3。同じ失敗の繰り返しは 1 行にまとまる)。

    `repeats` の無い版 (`0.18.0` まで) と読めない値は 1 として読む。
    """
    v = e.get("repeats")
    return v if isinstance(v, int) and not isinstance(v, bool) and v > 1 else 1


def records_count(rows):
    """個票の件数の書き方。まとめた行があれば回数の合計と行数を並べる (無ければ今までどおり)。"""
    total = sum(repeats(e) for e in rows)
    return f"{len(rows)} 件" if total == len(rows) else f"{num(total)} 件 ({len(rows)} 行)"


def repeats_tail(e):
    """まとめた行の後ろに付ける `×N` と最後の時刻 (まとめていない行は空)。"""
    k = repeats(e)
    return "" if k == 1 else f" ×{num(k)} (最後 `{stamp(e.get('last_at') or e.get('at'))}`)"


def host_errors(snap):
    """`/hosts` を**ホストの鍵で引ける形**にする (エラー件数と原因別、切れているか)。

    `/status` にエラーの合計が無いのでホスト別を足すしかないが、**表ごと足して引く**と
    `/hosts` が 256 KiB で切れているときに「後の表から消えたホスト」のぶんが負の数になる。
    """
    h = part(snap, "hosts")
    rows = h.get("hosts") or []
    out = {}
    for r in rows:
        causes = [0] * len(CAUSE_NAMES)
        for i, v in enumerate(r.get("errors_by_cause") or []):
            if i < len(causes):
                causes[i] = v
        out[r.get("host")] = (r.get("errors", 0), causes)
    return {"rows": out, "truncated": bool(h.get("truncated")),
            "count": h.get("count"), "shown": h.get("shown") or len(rows)}


def error_delta(cur, prev):
    """前後の `/hosts` を**ホストの鍵で突き合わせて**引く (`--prev` が無ければ後の合計)。

    2026-09-18 の実測 (`2026-09-18T053213Z-snapshot.json` と 2 日前のスナップショット): 表ごとの
    合計は 52 → 48 で **−4 件**、鍵で突き合わせると **+4 件** (dns 1・refused 1・timeout 2)
    で `/errors` の個票 4 件と一致した。差は「後の表から消えた 8 ホスト (エラー 8 件)」で、
    どちらの `/hosts` も `truncated` (1,000 件中 643 / 639 件) なので下位は簡単に出入りする。
    ホスト 1 件の通算が**減っている**ときは `.rrd` の作り直しなので引き算しない。
    ただし満杯の表の入れ替わり (前後の `other` が減っていない。[`host_rotation`]) なら、減ったのは
    捨てられてから入れ直したホストなので、そのホストだけ外して引く (`readded`。T39.4)。
    """
    now = host_errors(cur)
    zero = (0, [0] * len(CAUSE_NAMES))
    if prev is None:
        causes = [sum(c[i] for _, c in now["rows"].values()) for i in range(len(CAUSE_NAMES))]
        return {"total": sum(e for e, _ in now["rows"].values()), "causes": causes,
                "back": 0, "readded": 0, "gone": 0, "gone_errors": 0, "truncated": now["truncated"],
                "shown": [now["shown"]], "count": [now["count"]], "windowed": False}
    old = host_errors(prev)
    rotates = host_rotation(part(prev, "hosts").get("hosts"), part(cur, "hosts").get("hosts"),
                            part(cur, "status").get("hosts_evicted"))["reset"] is False
    total, causes, back, readded = 0, [0] * len(CAUSE_NAMES), 0, 0
    for key, (errs, cs) in now["rows"].items():
        oe, oc = old["rows"].get(key, zero)
        if errs < oe:
            if rotates:
                readded += 1
            else:
                back += 1
            continue
        total += errs - oe
        for i in range(len(CAUSE_NAMES)):
            causes[i] += cs[i] - oc[i]
    gone = [k for k in old["rows"] if k not in now["rows"]]
    return {"total": total, "causes": causes, "back": back, "readded": readded, "gone": len(gone),
            "gone_errors": sum(old["rows"][k][0] for k in gone),
            "truncated": now["truncated"] or old["truncated"],
            "shown": [old["shown"], now["shown"]], "count": [old["count"], now["count"]],
            "windowed": True}


def user_kernel(prof, cg):
    """CPU のユーザー空間とカーネル側 (T16.0)。どの源も無ければ None (行ごと出さない)。

    コンテナは `kernel.cgroup_cpu.since_start` の `user_usec` / `system_usec` (起動から)、
    プロセスは `/profile` の `cpu_user_us` (カーネル側は `cpu_us − cpu_user_us`)、
    役割は `user_us` の多い順に上位 3 つを「ユーザー / カーネル」で。
    """
    parts = []
    since = (cg or {}).get("since_start") or {}
    su, ss = since.get("user_usec"), since.get("system_usec")
    if su is not None and ss is not None and su + ss > 0:
        parts.append(f"コンテナ (起動から) {su / 1e6:,.1f} / {ss / 1e6:,.1f} 秒"
                     f" (ユーザー **{su / (su + ss) * 100:.1f}%**)")
    if prof and prof.get("cpu_user_us") is not None and prof["cpu_us"] > 0:
        u, c = prof["cpu_user_us"], prof["cpu_us"]
        parts.append(f"プロセス {u / 1000:,.0f} / {max(0, c - u) / 1000:,.0f} ms"
                     f" (ユーザー **{u / c * 100:.1f}%**)")
    if prof and prof.get("role_user_us"):
        rows = sorted(zip(prof["roles"], prof["role_user_us"], prof["role_cpu_us"]),
                      key=lambda x: (-x[1], -x[2]))
        shown = "、".join(f"{r} {u / 1000:,.0f} / {max(0, c - u) / 1000:,.0f} ms"
                         for r, u, c in rows[:3] if u or c)
        if shown:
            parts.append(f"役割の上位 {shown}")
    return "。".join(parts) or None


def profile_totals(snap):
    """`/profile` の標本を足して (窓の秒数・CPU・役割ごとの CPU・上位スレッド・遅れ) にする。

    1 標本は `[t, requests, cpu_us, [connect...], [forward...], [roles...], [locks...],
    [queue...], threads_top, run_delay_us, user_us, cpu_user_us]` で、**位置ではなく `keys` の名前で引く**
    (`crates/endpoints/src/endpoints/profile.rs` の `keys`)。役割の枠は標本 0 なら `0` 1 文字、
    上位スレッドは 1 本も無い窓なら `0`、`schedstat` の無いカーネルでは `run_delay_us` が `null`。
    `user_us` (役割ごと) と `cpu_user_us` (プロセス全体) は CPU のうちユーザー空間 (T16.0)。
    無い版では `role_user_us` / `cpu_user_us` が `None`。
    部が無い版では `None` を返す (呼ぶ側が表ごと出さない)。
    """
    p = part(snap, "profile")
    rows = p.get("samples") or []
    keys = p.get("keys") or []
    if not rows or "cpu_us" not in keys:
        return None
    idx = {k: i for i, k in enumerate(keys)}
    roles = p.get("roles") or []
    out = {"samples": len(rows), "interval_secs": p.get("interval_secs") or 0,
           "roles": roles, "cpu_us": 0, "role_cpu_us": [0] * len(roles),
           "run_delay_us": None, "top": [],
           # T16.0 (無い版では None のまま)
           "cpu_user_us": None, "role_user_us": None}

    def col(row, name):
        i = idx.get(name)
        return row[i] if i is not None and i < len(row) else None

    top = {}
    for r in rows:
        out["cpu_us"] += col(r, "cpu_us") or 0
        user = col(r, "cpu_user_us")
        if user is not None:
            out["cpu_user_us"] = (out["cpu_user_us"] or 0) + user
        role_user = col(r, "user_us")
        if role_user:
            if out["role_user_us"] is None:
                out["role_user_us"] = [0] * len(roles)
            for i, v in enumerate(role_user):
                if i < len(out["role_user_us"]):
                    out["role_user_us"][i] += v or 0
        for i, t in enumerate(col(r, "threads") or []):
            if t and i < len(out["role_cpu_us"]):
                out["role_cpu_us"][i] += t[0] or 0
        delay = col(r, "run_delay_us")
        if delay:
            if out["run_delay_us"] is None:
                out["run_delay_us"] = [0] * len(roles)
            for i, v in enumerate(delay):
                if i < len(out["run_delay_us"]):
                    out["run_delay_us"][i] += v or 0
        for t in col(r, "threads_top") or []:
            tid, comm, role, cpu_us, running = (list(t) + [0] * 5)[:5]
            cur = top.setdefault(tid, {"comm": comm, "role": role, "cpu_us": 0, "running": 0})
            cur["comm"], cur["role"] = comm, role
            cur["cpu_us"] += cpu_us or 0
            cur["running"] += running or 0
    out["secs"] = out["samples"] * out["interval_secs"]
    out["top"] = sorted(({"tid": k, **v} for k, v in top.items()), key=lambda x: -x["cpu_us"])
    return out


def cores(cpu_us, secs):
    """CPU の us と窓の秒から「何コアぶん」か (窓が 0 秒なら None)。"""
    return (cpu_us / 1e6 / secs) if secs else None


def conn_split_totals(p):
    """`/profile` の JSON 1 つから、`conn` 役の CPU の内訳 (`conn_split`。T39.11) の合計を出す (T40.1)。

    標本の `conn_split` の列は `[request, relay, idle]` の us で、並びの名前は頭の `conn_split`
    (`crates/endpoints/src/endpoints/profile.rs`)。**位置ではなく `keys` と頭の名前で引く**。
    `conn_split` の無い版 (0.39.11 より前) と、その列の入った標本が 1 本も無いときは None (呼ぶ側が行ごと出さない)。
    要求の数と窓の長さは、内訳と同じ標本だけで数える (内訳の us を割る相手なので)。
    """
    if not isinstance(p, dict):
        return None
    names = p.get("conn_split")
    keys = p.get("keys") or []
    if not isinstance(names, list) or not names or "conn_split" not in keys:
        return None
    ci = keys.index("conn_split")
    qi = keys.index("requests") if "requests" in keys else None
    us, requests, samples = [0] * len(names), 0, 0
    for r in p.get("samples") or []:
        split = r[ci] if ci < len(r) else None
        if not isinstance(split, list):
            continue
        samples += 1
        for i, v in enumerate(split[:len(us)]):
            us[i] += v or 0
        if qi is not None and qi < len(r):
            requests += r[qi] or 0
    if not samples:
        return None
    interval = p.get("interval_secs") or 0
    return {"names": names, "us": us, "requests": requests, "samples": samples,
            "interval_secs": interval, "secs": samples * interval}


def span_text(secs):
    """窓の長さの書き方 (1 時間以上は時間、それより短ければ分)。"""
    return f"{secs / 3600:.1f} 時間" if secs >= 3600 else f"{secs / 60:.1f} 分"


def conn_split_line(d, profile60):
    """CPU の表の `conn` 役の内訳の 1 行 (T40.1)。材料が無ければ None (行ごと出さない)。

    材料は 24 時間ぶんの `/profile?res=60` (`--profile`。`collect-deployed.sh` がスナップショットの隣に置く
    `-profile_res_60.json`) に `conn_split` があればそちら、無ければスナップショットの `/profile` の部
    (5 秒の標本で 1 時間)。どちらを使ったかと窓の長さを行に書く。

    **表示だけで、判定には使わない** (判定表の `conn` 役の CPU の行は T39 の値付けし合う読み方のまま。T40 で同じ版の
    日ごとのぶれの帯を足した)。
    要求の分 ÷ 要求の数 は、同じ版 0.39.13 の 24 時間 2 つ (2026-11-24 と 2026-11-26 の `/profile?res=60`) で
    65.5 → 32.9 us/要求 と 2 倍ぶれた。CPU の読みは 10 ms 刻みで、標本を取るスレッドが 1 秒に 1 回見た接続の
    状態で振り分ける (S22) ので、1 秒より短い要求に使った CPU の行き先は、刻みが進んだ 1 秒の終わりにその
    スレッドがまだ要求を持っていたかで決まる。3 つの合計 (= `conn` 役の CPU) は 16.55 → 15.64 秒 (0.95 倍) で
    安定していた。
    """
    for p, src in ((profile60, "`--profile` の `/profile?res=60`"),
                   (part(d, "profile"), "スナップショットの `/profile` の部")):
        t = conn_split_totals(p)
        if t:
            break
    else:
        return None
    total = sum(t["us"])
    shown = "・".join(
        f"{CONN_SPLIT_LABELS.get(name, name)} {us / 1e6:,.2f} 秒"
        + (f" ({us / total * 100:.1f}%)" if total else "")
        for name, us in zip(t["names"], t["us"]))
    text = (f"{shown}、計 {total / 1e6:,.2f} 秒 ({src} {num(t['samples'])} 標本 × {t['interval_secs']} 秒"
            f" = {span_text(t['secs'])})")
    # T41.2: 役割ごとの CPU の数え方 (頭の `cpu_source`)。無い版 (T41.2 より前) は tick なので何も足さない
    source = p.get("cpu_source")
    if source:
        text += "。数え方は " + CPU_SOURCE_LABELS.get(source, f"`{source}`")
    if "request" in t["names"]:
        if t["requests"]:
            per = t["us"][t["names"].index("request")] / t["requests"]
            text += (f"。要求の分 ÷ 窓の要求 {num(t['requests'])} 本 = {per:,.1f} us/要求"
                     " (**ぶれが大きいので判定には使わない**: 同じ版の 24 時間 2 つで 2 倍違った。T40.1)")
        else:
            text += "。窓の要求が 0 本なので us/要求 は出さない"
    return f"| `conn` 役の内訳 (`conn_split`) | {text} |"


def idle_tunnels(conns, edge=IDLE_TUNNEL_SECS):
    """**1 バイトも動いていないトンネル** (`idle_secs` ≥ `edge`) を長い順に (T15.0)。

    `idle_secs` は CONNECT の行にしか出ず、既定値 (0) の行では**欄ごと出ない**ので
    「無ければ 0」と読む (`crates/metrics-recent/src/recent.rs` の `Slot::to_json`)。
    """
    rows = [c for c in conns if (c.get("idle_secs") or 0) >= edge]
    return sorted(rows, key=lambda c: -(c.get("idle_secs") or 0))


def conn_evidence(c):
    """`/connections` の 1 行のうち T15.0 が足した証拠だけを 1 行に (無い欄は飛ばす)。"""
    out = [f"idle {num(c.get('idle_secs'))} 秒", f"齢 {num(c.get('age_secs'))} 秒",
           fmt_bytes(c.get("bytes")), f"{num(c.get('rate_bps'))} bps"]
    if c.get("tid"):
        out.append(f"tid {c['tid']}")
    if c.get("spins"):
        out.append(f"spins {num(c['spins'])}")
    if c.get("half_closed"):
        out.append(f"半閉じ {c['half_closed']} {num(c.get('half_closed_secs'))} 秒")
    # 旗は**立っている側だけ**書く (`{"client":"HUP","origin":""}` の空の側を出すと読みにくい)
    rev = c.get("revents") or {}
    flags = [f"{side}=`{rev[side]}`" for side in ("client", "origin") if rev.get(side)]
    if flags:
        out.append("revents " + " ".join(flags))
    return " / ".join(out)


def part(snap, name):
    """スナップショットの部を取り出す (`parts` の `history.5` のような入れ子の名前も辿る)。"""
    v = snap
    for key in name.split("."):
        v = v.get(key) if isinstance(v, dict) else None
    return v if isinstance(v, dict) else {}


def restart_between(a, b, wall):
    """2 枚の間に再起動があったか (`snapshot-diff.py` の `restart_info()` と同じ見方)。

    `uptime_secs` の大小だけを見ると、**再起動の直後に取ったスナップショット**が前のときに見落とす
    (2026-09-16 の 0 時間のスナップショットは `uptime_secs` 61 秒で、後の 131,881 秒より小さい)。
    版の違いと「`uptime_secs` の伸びが窓に足りない」も再起動として数える。
    """
    va, vb = a.get("version"), b.get("version")
    if va and vb and va != vb:
        return True
    ua = (part(a, "status").get("uptime_secs") or 0)
    ub = (part(b, "status").get("uptime_secs") or 0)
    if ub < ua:
        return True
    # 時計のずれと取得の間の分を見込んで、窓の 1% (最低 60 秒) は許す
    return bool(wall and wall > 0 and (ub - ua) + max(60, wall // 100) < wall)


def truncated_parts(snap):
    """**応答が 256 KiB で切れている部**を (名前, 出た件数, 全件) で並べる。

    スナップショットの top-level の `dropped` は「上限を越えたので**部ごと**落とした」の意味で
    (`crates/endpoints/src/endpoints/recent/snapshot.rs`)、部の中の打ち切りは載らない。
    2026-09-18 のスナップショットは `dropped` が空のまま `recent` / `hosts` / `profile` の 3 つが
    切れていて、要約からは「CPU は 1 日ぶんでなく 456 標本ぶん」が読めなかった。
    """
    out = []
    for name in snap.get("parts") or []:
        v = part(snap, name)
        if v.get("truncated"):
            out.append((name, v.get("shown"), v.get("count")))
    return out


def size_report(path, snap):
    """スナップショットの大きさと上限 (`limit_bytes`) に対する割合・部の `truncated`・`dropped` の 1 行と、警告するかを返す (T29.16)。"""
    nbytes = os.path.getsize(path)
    limit = snap.get("limit_bytes") or DEFAULT_LIMIT_BYTES
    # `collect-deployed.sh` が切れた部の続きを繋いだ 1 枚 (`joined`。T30.2) は、繋いだあとの大きさでは
    # なく**プロキシが返した 1 枚の大きさ** (`served_bytes`) で判定する。繋いだあとは表示だけ
    joined = snap.get("joined") if isinstance(snap.get("joined"), dict) else None
    if joined and isinstance(joined.get("served_bytes"), int):
        served = joined["served_bytes"]
        share = served / limit if limit else 0.0
        text = (f"プロキシが返した 1 枚 {served:,} B = 上限 {limit:,} B の **{share * 100:.1f}%** "
                f"(道具が " + "・".join(f"`{x}`" for x in joined.get("parts") or []) +
                f" の続きを繋いだあとは {nbytes:,} B。表示だけ)")
    else:
        share = nbytes / limit if limit else 0.0
        text = f"{nbytes:,} B = 上限 {limit:,} B の **{share * 100:.1f}%**"
    cut = truncated_parts(snap)
    if cut:
        text += "、部の `truncated`: " + "・".join(f"`{name}`" for name, _, _ in cut)
    dropped = snap.get("dropped") or []
    if dropped:
        text += "、落とした部: " + "・".join(f"`{x}`" for x in dropped)
    warn = share >= SIZE_WARN or bool(dropped)
    if warn:
        text = ("**警告**: " + text + f" (上限の {SIZE_WARN * 100:.0f}% 以上か部を落としている。日次の 1 枚は上限を"
                "越えると `recent` を 256 KiB に戻す。T29.16)")
    return text, warn


def hit_ratio_text(cache, uptime):
    """キャッシュの命中率に母数を添える (T29.19)。1 日あたり 100 本未満なら率は「—」。

    0.28.48 の 24 時間は命中 43 / ミス 37 の母数 80 (転送の 5.2%) で、要約の「命中率 0.5」は読めなかった。
    母数は `/status` の `cache.hits + cache.misses` (起動から)。
    """
    hits, misses = cache.get("hits"), cache.get("misses")
    if hits is None or misses is None:
        return num(cache.get("hit_ratio"))
    total = hits + misses
    per_day = total * 86400 / uptime if uptime else None
    if total == 0 or (per_day is not None and per_day < HIT_RATIO_MIN_PER_DAY):
        return f"— (n={num(total)}。1 日 {HIT_RATIO_MIN_PER_DAY} 本未満は率を出さない)"
    ratio = cache.get("hit_ratio")
    shown = f"{ratio:.2f}" if isinstance(ratio, (int, float)) else num(ratio)
    return f"{shown} (n={num(total)})"


def target_host_port(target):
    """`/recent` の `target` (`host:port`、IPv6 は `[addr]:port`) を (ホスト, ポート) に。

    forward の古い形 (`http://host:port/…`) も念のため読む。ポートが読めなければ None。
    """
    t = target or ""
    if "://" in t:
        t = t.split("://", 1)[1].split("/", 1)[0]
    if t.startswith("["):
        host, _, rest = t[1:].partition("]")
        port = rest[1:] if rest.startswith(":") else ""
    else:
        host, sep, port = t.rpartition(":")
        if not sep:
            host, port = t, ""
    return host, (int(port) if port.isdigit() else None)


def is_ip_literal(host):
    try:
        ipaddress.ip_address(host)
        return True
    except ValueError:
        return False


def recent_watch(snap):
    """`/recent` の窓の中で、接続元ごとに**IP リテラル宛て**と**443 / 80 以外への CONNECT**を数える。

    `/recent` は 256 KiB で切れる (覚えているのは最後に閉じた N 本) ので「窓の中で」の数。
    通算は `/clients` の `literal_targets` / `nonstandard_ports` の方。
    """
    out = {}
    for r in part(snap, "recent").get("recent") or []:
        host, port = target_host_port(r.get("target"))
        lit = is_ip_literal(host)
        odd = r.get("kind") == "connect" and port is not None and port not in (443, 80)
        if lit or odd:
            cur = out.setdefault(r.get("client"), [0, 0])
            cur[0] += 1 if lit else 0
            cur[1] += 1 if odd else 0
    return out


def client_watch(snap, prev):
    """接続元の見張り (T17.0c)。認証なしプロキシで実際に起きる危険は乱用なので、その手がかりを 1 か所に。

    - **新しく現れた**: `--prev` があれば前の `/clients` に居ない / `first_seen` が前の取得より後
      (`snapshot-diff.py` の `client_diff` と同じ見方)。無ければ `first_seen` が起動より後
      (`first_seen` 0 は状態ファイルから読み戻した = この起動より前から居た)
    - **IP リテラル / 非標準ポート**: `/clients` の `literal_targets` / `nonstandard_ports`
      (**起動からの通算**。`.rrd` に残らない欄) と、`/recent` の窓の中の数
    - `/events` の `new_client` (規則 6。**起動をまたいで残る**ので窓の外のものも印を付けて出す)
    - `/readers` に居て `/clients` に居ない = **プロキシは使わず内部の口だけを引いた**接続元
      (走査が `GET /` で来ると、こちらにだけ残る)

    ホスト名と IP はそのまま出す (要約は手元に置くもの。匿名化は T17.16)。
    """
    rows = part(snap, "clients").get("clients")
    if not isinstance(rows, list):
        return None
    older = None
    if prev is not None:
        pr = part(prev, "clients").get("clients")
        older = {c.get("client"): c for c in pr} if isinstance(pr, list) else None
    since = prev.get("taken_at") if (prev is not None and older is not None) else started_at(snap)
    recent = recent_watch(snap)
    out = []
    for c in rows:
        key = c.get("client")
        req = c.get("requests") or 0
        o = (older or {}).get(key)
        if o is not None and req >= (o.get("requests") or 0):
            req -= o.get("requests") or 0
        first = c.get("first_seen") or 0
        if older is not None:
            new = key not in older or bool(first and since and first > since)
        else:
            new = bool(first and since and first >= since)
        rl, rn = recent.get(key, (0, 0))
        out.append({"client": key, "requests": req, "new": new, "first_seen": first,
                    "last_seen": c.get("last_seen"), "agent": c.get("agent"),
                    "targets": c.get("distinct_targets"),
                    "capped": c.get("distinct_targets_capped"),
                    "literal": c.get("literal_targets"), "nonstandard": c.get("nonstandard_ports"),
                    "recent_literal": rl, "recent_nonstandard": rn})
    known = {c.get("client") for c in rows}
    readers = [r for r in (part(snap, "status").get("readers") or [])
               if r.get("client") not in known]
    events = [e for e in (part(snap, "events").get("events") or []) if e.get("kind") == "new_client"]
    events.sort(key=lambda e: -(e.get("at") or 0))
    c = part(snap, "clients")
    # `/recent` は `/snapshot` が上限 (`limit_bytes`) を越えると部ごと落ちる (`dropped`)。そのときの「窓」は 0 本ではなく不明
    has_recent = isinstance(part(snap, "recent").get("recent"), list)
    return {"rows": out, "since": since, "windowed": older is not None, "readers": readers,
            "has_recent": has_recent,
            "events": events, "recent_truncated": bool(part(snap, "recent").get("truncated")),
            "recent_literal": sum(v[0] for v in recent.values()),
            "recent_nonstandard": sum(v[1] for v in recent.values()),
            "truncated": bool(c.get("truncated")), "count": c.get("count"),
            "prev_without_clients": prev is not None and older is None}


# 接続元の見張りの表に出す行数 (印の付いた行は全部、残りは要求の多い順にここまで)
WATCH_TOP = 5


def print_client_watch(w):
    """`client_watch` の結果を Markdown に (表 1 つ + 箇条書き)。"""
    since = stamp(w["since"])
    base = "前回の取得" if w["windowed"] else "起動"
    print(f"- 接続元の見張り (`/clients` {len(w['rows'])} 件"
          + (f"/{num(w['count'])} 件、**256 KiB で切れている**" if w["truncated"] else "")
          + f"。「新」は {base} ({since}) より後に初めて見た。"
          "IP リテラル / 非標準ポートは `/clients` の起動からの通算と、`/recent` の窓の中の数)")
    flagged = [r for r in w["rows"]
               if r["new"] or r["literal"] or r["nonstandard"]
               or r["recent_literal"] or r["recent_nonstandard"]]
    rest = sorted((r for r in w["rows"] if r not in flagged), key=lambda r: -r["requests"])
    shown = flagged + rest[:WATCH_TOP]
    print()
    print(f"| 接続元 | 要求 ({'前回から' if w['windowed'] else '通算'}) | 宛先の種類 "
          "| IP リテラル (起動から / 窓) | 443・80 以外の CONNECT (起動から / 窓) "
          "| 初めて見た | 最後 | User-Agent |")
    print("|---|---|---|---|---|---|---|---|")
    win = (lambda v: num(v)) if w["has_recent"] else (lambda v: "—")
    for r in shown:
        mark = " **新**" if r["new"] else ""
        targets = num(r["targets"]) + ("+" if r["capped"] else "")
        print(f"| `{r['client']}`{mark} | {num(r['requests'])} | {targets} "
              f"| {num(r['literal'])} / {win(r['recent_literal'])} "
              f"| {num(r['nonstandard'])} / {win(r['recent_nonstandard'])} "
              f"| {stamp(r['first_seen']) if r['first_seen'] else '(前の起動から)'} "
              f"| {stamp(r['last_seen'])} | {r['agent'] or '—'} |")
    if not shown:
        print("| (接続元の記録が無い) | | | | | | | |")
    if len(w["rows"]) > len(shown):
        print(f"\n(印の無い残り {len(w['rows']) - len(shown)} 件は省いた)")
    print()
    new = [r for r in w["rows"] if r["new"]]
    print(f"  - 新しく現れた接続元: {len(new)} 件"
          + (": " + "、".join(f"`{r['client']}` ({num(r['requests'])} 要求)" for r in new[:10])
             if new else "")
          + (" (前のスナップショットに `/clients` が無いので差分は取れず、`first_seen` で見た)"
             if w["prev_without_clients"] else ""))
    if w["has_recent"]:
        print("  - `/recent` の窓の中 (256 KiB で切れることがある"
              + ("。**このスナップショットは切れている**" if w["recent_truncated"] else "")
              + f"): IP リテラル宛て {num(w['recent_literal'])} 本、443・80 以外の CONNECT"
              f" {num(w['recent_nonstandard'])} 本")
    else:
        print("  - `/recent` はこのスナップショットに入っていない (窓の中の数は出せない。表の「窓」は `—`)")
    ev = w["events"]
    if ev:
        inside = [e for e in ev if w["since"] and (e.get("at") or 0) >= w["since"]]
        print(f"  - `/events` の `new_client`: リングに {len(ev)} 件 (うち {base}より後 {len(inside)} 件)。"
              "新しい順に:")
        for e in ev[:5]:
            out = "" if (w["since"] and (e.get("at") or 0) >= w["since"]) else " (窓の外)"
            print(f"    - `{stamp(e.get('at'))}`{out} {e.get('text') or '—'}")
    if w["readers"]:
        print("  - **内部の口だけを引いた接続元** (`/status` の `readers` に居て `/clients` に居ない。"
              "走査が `GET /` で来るとここにだけ残る): "
              + "、".join(f"`{r.get('client')}` {num(r.get('count'))} 回 (最後 `{r.get('last_path')}`"
                         f" {stamp(r.get('last_at'))})" for r in w["readers"][:10]))


def print_anomalies(a):
    """`anomaly_rates` の結果を Markdown の表に。"""
    hours = f"{a['hours']:.1f} 時間" if a["hours"] else "起動からの時間が分からない"
    print(f"| `/events` の anomaly (起動から {hours}) | 件 | 件/時 |")
    print("|---|---|---|")
    for kind, n, rate in a["rows"]:
        # **件/時は 3 桁**。閾 0.1 件/時の近くで 2 桁に丸めると判定を読み違える
        print(f"| `{kind}` | {num(n)} | {'—' if rate is None else f'{rate:.3f}'} |")
    if not a["rows"]:
        print("| (起動から 1 件も立っていない) | 0 | — |")
    notes = [f"収まった (`cleared:`) {a['cleared']} 件は数えない"]
    if a["before"]:
        notes.append(f"起動より前の {a['before']} 件 (状態ファイルから読み戻した前の版のぶん) は外した")
    if a["truncated"]:
        notes.append("**リングが満杯か応答が切れているので、起動直後のぶんが落ちているかもしれない**"
                     + (f" (残っている最古は {stamp(a['oldest'])})" if a["oldest"] else ""))
    print()
    print("- " + "。".join(notes))


