# 判定表 (`scripts/snapshot_criteria.py`) の **T43 の行** (T43.2)。
#
# T41 の 27 行のうち、5 番目の `conn` 役の CPU の行を、**`/profile` の `conn_split` (要求・中継・空きの us) で値段を直に出して
# 比べる行**に差し替える。並べるのは `RULES` (`criteria/rules.py`)。**T41 以前の行と文面は 1 つも動かさない** (`t39.py`〜`t41.py`
# は触らず、その小物をそのまま呼ぶ)。
#
# なぜ (T43.2。T41.3 の続き): T39 からの行は、1 時間ごとに `CPU = a × 名前解決に成功した要求 + b × 中継の秒` の回帰で前と後の
# 値段を決め、互いの仕事を値付けし合う。0.42.0 の締め (T42.99) で前後とも schedstat の材料が初めてそろったが、1.167 倍の
# 判定できずで、値段は 前 724 + 80.5 us (決定係数 0.96)、後 727 + 129.9 us (0.58)。回帰の「要求 1 本の値段」は、
# `conn_split` の要求の分 ÷ 要求 (約 50 us) の 15 倍ある: 接続を持たないスレッドの分 (空き) が要求の数と一緒に動くので、
# 回帰がそれを要求の値段に吸い込む。T41.2 で役割ごとの CPU を schedstat の ns で数えるようになり、`conn_split` で直に読める。
#
# 読み方 (T43.2):
# - 値段は 3 つ。**要求 1 本** = `conn_split` の要求の分 ÷ 名前解決に成功した要求 (要求 − 同じ窓の `/history` の
#   `errors_by_cause.dns`。T39 からの行と同じ数え方)、**中継 1 秒** = 中継の分 ÷ connect の段の `relay` の時間の和 (閉じたトンネルの
#   中継の秒。T39 からの行と同じ)、**空き 1 秒** = 空きの分 ÷ 窓の秒。回帰は使わない。
# - 空きの分 (接続を持たないスレッドの CPU。1 秒の終わりの姿で振り分けるので、その秒の途中で接続を手放したスレッドの分も
#   入る) は、時間で払う分として窓の秒で割る (`SPLIT_IDLE_EVIDENCE`)。要求 1 本あたりにすると同じ版の別の日で 2 倍ぶれ、秒あたりは
#   1 割もぶれない。1 時間ごとには要求の数と一緒に動く (0.41.2 の 24 時間で相関 0.99。11,090 本の 1 時間は 1,013 us/秒) が、
#   1 日の和ではどの窓も 236〜254 us/秒にそろう。
# - 前と後の値段 (後は物差しで前の機械の値段に直す) で、**前の仕事と後の仕事をそれぞれ値付けし**、比の幾何平均で読む
#   (前の仕事で `Σ 後の値段 × 前の仕事 ÷ 前の CPU`、後の仕事で `後の CPU ÷ Σ 前の値段 × 後の仕事`)。T39 からの行の
#   「値付けし合う」比と同じ形で、値段を回帰ではなく直に出したもの。3 つの値段の前後の比は表示だけ。
# - 閾は T40 と同じ 3 段: 前の版の 1.1 倍 (`conn_per_resolved_factor`) 未満なら満たした、1.1 倍以上 `conn_split_band_max`
#   (1.3) 倍以下なら判定できず (同じ版の日ごとのぶれの内)、越えたら届かず。ただし越えても、前と後の 1 枚をそれぞれ前半と
#   後半・1 時間おきに割って値付けし合った比のいちばん大きい外れ (1 枚の中のぶれ) の内なら判定できず (T39 と同じ)。
# - 前か後の `/profile?res=60` の `cpu_source` が `"schedstat"` でないか、`conn_split` の欄が無ければ、判定できずにして
#   T41 の行 (回帰で値付けし合う読み方) の数字を参考に出す。stat の 10 ms 刻みの `conn_split` は、少しずつ CPU を使う
#   スレッドを 0 と数え、同じ版の 24 時間 2 つで要求の分が 65.5 → 32.9 us/要求とぶれた (T40.1)。
# - 材料の窓 (`/profile?res=60` の窓を同じスナップショットの `/history` が覆っているか。T40.5) と、`/profile` が 12 時間に満たない
#   ときの判定できずは T40 のまま。
#
# 帯の根拠 (`SPLIT_DAY_EVIDENCE`。手元の 0.41.2 の schedstat の `/profile?res=60` 3 つと 0.42.0 の 1 つ): 同じ版 0.41.2 の別の日
# (2026-12-07 の停止の前の 12 時間と、2026-12-09 の停止の前の 24 時間) を比べると 0.79 倍、前と後を入れ替えると 1.26 倍
# (2026-12-09 の 06:36 までの 24 時間と比べると 0.80 倍・1.24 倍)。同じ 2 日を T41 の読み方 (回帰で値付けし合う) で比べると
# 0.58 倍・1.71 倍で、入れ替えた向きは届かずになる。1 枚を前半と後半・1 時間おきに割った比は 0.78〜1.34 倍 (1.34 倍は
# 11,090 本の 1 時間が片方に入った割り方)。帯の上の端は T40 と同じ 1.3 倍に置いた (同じ版の別の日の外れ 1.26 倍の外。
# 1 枚の中の 1.34 倍は、1 枚の中のぶれの内の判定できずが受ける)。

import math
import re

from .common import MET, MISSED, UNKNOWN, n
from .phase29_30 import _p29_profile_sides, dns_failures_between, profile_window
from .t36 import machine_sides, machine_text
from .t40 import window_mismatch
from .t41 import cpu_source, _t41_conn_priced

# この行が読む数え方 (`/profile` の頭の `cpu_source`)。前と後の両方がこれのときだけ判定する
SPLIT_SOURCE = "schedstat"
# 同じ版の日ごとのぶれの帯の上の端 (比が `conn_per_resolved_factor` 倍以上でも、この倍以下なら判定できず)
CONN_SPLIT_BAND_MAX = 1.3
# 値段の名前 (表示の並び。`conn_split` の並び `[request, relay, idle]` と同じ)
PRICE_NAMES = ("要求 1 本", "中継 1 秒", "空き 1 秒")
# 帯の根拠 (行の理由と前置きに書く): 同じ版 0.41.2 の別の日を、両方の向きで比べた値と、T41 の読み方で比べた値
SPLIT_DAY_EVIDENCE = ("同じ版 0.41.2 の別の日 (2026-12-07 の停止の前の 12 時間と 2026-12-09 の停止の前の 24 時間) を比べると 0.79 倍、"
                "前と後を入れ替えると 1.26 倍だった (T41 の読み方では 0.58 倍・1.71 倍)。")
# 空きの分を秒で割る根拠 (行の出どころと前置きに書く): 同じ 4 つの窓の (空き us/秒, 空き us/名前解決に成功した要求)
SPLIT_IDLE_EVIDENCE = ("空きの分は、0.41.2 の 3 つの窓と 0.42.0 の 1 つの窓で 1 秒あたり 236〜254 us とそろい (同じ版の別の日どうしは"
                 "物差しで割って 0.94 倍)、名前解決に成功した要求 1 本あたりでは 452〜880 us (同じ 2 日で 0.52 倍) とぶれる")


def split_rows(p):
    """`/profile?res=60` の標本を `[(t, 要求, [要求の us, 中継の us, 空きの us], 中継の秒)]` に読む。無い欄の名前の並びも返す。

    中継の秒は connect の段の `relay` の時間の和 (`[数, 和 ms, …]`。空の段は `0`)。`conn_split` の無い標本は `[0, 0, 0]`。
    """
    keys = p.get("keys") or []
    stages = ((p.get("stages") or {}).get("connect")) or []
    missing = [f"`{k}`" for k in ("t", "requests", "connect", "conn_split") if k not in keys]
    if "relay" not in stages:
        missing.append("connect の段の `relay`")
    if not p.get("interval_secs"):
        missing.append("`interval_secs`")
    if missing:
        return None, missing
    ti, qi, ci, xi = (keys.index(k) for k in ("t", "requests", "connect", "conn_split"))
    si = stages.index("relay")
    out = []
    for r in p.get("samples") or []:
        t = r[ti] if ti < len(r) else None
        if not isinstance(t, (int, float)):
            continue
        split = r[xi] if xi < len(r) else None
        split = [(x or 0) for x in split[:3]] if isinstance(split, list) and len(split) >= 3 else [0, 0, 0]
        cf = r[ci] if ci < len(r) else None
        s = cf[si] if isinstance(cf, list) and si < len(cf) else None
        relay = ((s[1] or 0) / 1000) if isinstance(s, list) and len(s) > 1 else 0.0
        out.append((t, (r[qi] if qi < len(r) else 0) or 0, split, relay))
    return out, None


def split_work(rows, snap, interval):
    """標本の並び 1 つ (窓が続いていなくてよい) の `{"us": [3 つの us], "work": [名前解決に成功した要求, 中継の秒, 窓の秒], "req", "fail"}`。

    名前解決の失敗は、続いている所ごとに同じスナップショットの `/history` から数える (`dns_failures_between`)。数えられなければ None。
    """
    us, req, relay, fail = [0, 0, 0], 0, 0.0, 0
    runs, start, prev = [], None, None
    for t, q, split, r in sorted(rows, key=lambda x: x[0]):
        us = [a + b for a, b in zip(us, split)]
        req += q
        relay += r
        if prev is None or t - prev > interval:
            if start is not None:
                runs.append((start, prev + interval))
            start = t
        prev = t
    if start is not None:
        runs.append((start, prev + interval))
    for t0, t1 in runs:
        f = dns_failures_between(snap, t0, t1)
        if f is None:
            return None
        fail += f
    return {"us": us, "work": [req - fail, relay, len(rows) * interval], "req": req, "fail": fail}


def split_prices(w):
    """`split_work` の 3 つの値段 (us)。仕事が 0 の値段は None。"""
    return [u / x if x > 0 else None for u, x in zip(w["us"], w["work"])]


def split_index(b, a, scale=1.0):
    """前 (`b`) と後 (`a`) の `(幾何平均, 前の仕事で, 後の仕事で, 前の値段, 後の値段 (前の機械に直した))` か None。

    後の値段には `scale` (前 ÷ 後の物差し) を掛ける。値段が出ない (仕事が 0 で CPU がある) か、CPU が 0 なら None。
    仕事も CPU も 0 の値段 (中継が無い日など) は両方の和から外す。
    """
    pb, pa = split_prices(b), [None if x is None else x * scale for x in split_prices(a)]
    use = []
    for i in range(3):
        if pb[i] is None or pa[i] is None:
            if b["us"][i] or a["us"][i] or b["work"][i] > 0 or a["work"][i] > 0:
                return None
            continue
        use.append(i)
    cb = sum(b["us"][i] for i in use)
    ca = sum(a["us"][i] for i in use) * scale
    on_b = sum(pa[i] * b["work"][i] for i in use)
    on_a = sum(pb[i] * a["work"][i] for i in use)
    if not use or cb <= 0 or ca <= 0 or on_a <= 0:
        return None
    r1, r2 = on_b / cb, ca / on_a
    return math.sqrt(r1 * r2), r1, r2, pb, pa


def split_spread(rows, snap, interval):
    """同じ 1 枚を前半と後半・時計の 1 時間おきに割って値付けし合った比 (`[比]`)。理想は 1.00。"""
    by = {}
    for row in rows:
        by.setdefault(int(row[0] // 3600), []).append(row)
    hours = [by[h] for h in sorted(by)]
    half = len(hours) // 2
    out = []
    for x, y in ((hours[:half], hours[half:]), (hours[0::2], hours[1::2])):
        if not x or not y:
            continue
        wx = split_work([r for h in x for r in h], snap, interval)
        wy = split_work([r for h in y for r in h], snap, interval)
        got = split_index(wx, wy) if wx and wy else None
        if got is not None:
            out.append(got[0])
    return out


def split_source_mismatch(sides):
    """前か後が schedstat の `conn_split` で読めないときの理由の文 (読めれば None)。"""
    why = []
    for who, _, p, _ in sides:
        src = cpu_source(p)
        if src != SPLIT_SOURCE:
            why.append(f"{who}の `/profile` の `cpu_source` が `\"{src}\"` (欄が無ければ stat)")
        elif "conn_split" not in (p.get("keys") or []):
            why.append(f"{who}の `/profile` に `conn_split` が無い")
    if not why:
        return None
    return ("・".join(why) + "。この行は schedstat の ns で数えた `conn_split` (要求・中継・空き) で値段を出すので判定しない "
            "(stat の 10 ms 刻みの `conn_split` は、少しずつ CPU を使うスレッドを 0 と数え、同じ版の 24 時間 2 つで要求の分が "
            "65.5 → 32.9 us/要求とぶれた。T40.1)。数字は T41 の読み方 (要求と中継の時間の回帰で値付けし合う) の参考")


def price_text(pb, pa):
    """3 つの値段の前後 (後は前の機械の値段に直したもの)。"""
    out = []
    for name, b, a in zip(PRICE_NAMES, pb, pa):
        if b is None or a is None:
            out.append(f"{name} —")
            continue
        digits = 1 if max(b, a) < 1000 else 0
        out.append(f"{name} {b:,.{digits}f} → {a:,.{digits}f} us" + (f" ({a / b:.2f} 倍)" if b else ""))
    return "・".join(out)


def work_text(b, a):
    return (f"名前解決に成功した要求 {n(b['work'][0])} → {n(a['work'][0])} 本、"
            f"中継 {b['work'][1]:,.0f} → {a['work'][1]:,.0f} 秒、窓 {b['work'][2] / 3600:,.1f} → {a['work'][2] / 3600:,.1f} 時間")


def t41_text(shown, verdict):
    """T41 の行の実測の欄から、比と回帰の値段だけを抜いた短い文 (表示だけに添える)。"""
    ratio = re.search(r"\*\*([0-9.]+)\*\* 倍", shown)
    fit = re.search(r"値段 \(要求 1 本 \+ 中継 1 秒\): ([^。]*)", shown)
    if ratio is None:
        return f"— ({verdict})"
    return f"{ratio.group(1)} 倍 ({verdict})" + (f"、値段 (要求 1 本 + 中継 1 秒) {fit.group(1)}" if fit else "")



def window_bytes(snap, rows, interval):
    """窓と同じ時間帯の `/history` (`res=60`、無い頭は `res=3600`) から転送バイト合計を返す (T45.3)。無ければ None。"""
    if not rows or not isinstance(snap, dict):
        return None
    hist = snap.get("history")
    if not isinstance(hist, dict):
        return None
    ts = [r[0] for r in rows]
    t0, t1 = min(ts), max(ts) + interval
    got = 0
    seen_any = False
    covered_from = t1
    for res_key, step in (("60", 60), ("3600", 3600)):
        h = hist.get(res_key)
        if not isinstance(h, dict):
            continue
        keys = h.get("keys") or []
        if "t" not in keys or "bytes" not in keys:
            continue
        ti, bi = keys.index("t"), keys.index("bytes")
        hi = covered_from if res_key == "3600" else t1
        for smp in h.get("samples") or []:
            if ti >= len(smp) or bi >= len(smp):
                continue
            t = smp[ti]
            if not isinstance(t, (int, float)):
                continue
            if t0 <= t < hi:
                b = smp[bi] or 0
                got += b
                seen_any = True
                if res_key == "60" and t < covered_from:
                    covered_from = t
        if covered_from <= t0:
            break
    return got if seen_any and got > 0 else None


def relay_bytes_text(b_bytes, a_bytes, b_relay_us, a_relay_us, scale):
    """T45.3: 前後の転送量 (GB) と中継 CPU/MiB (前の機械に直した us/MiB) を 1 節に組む。"""
    if not b_bytes or not a_bytes or b_relay_us <= 0 or a_relay_us <= 0:
        return ""
    mib = 1024.0 * 1024.0
    gb_b, gb_a = b_bytes / 1e9, a_bytes / 1e9
    um_b = b_relay_us / (b_bytes / mib)
    um_a = (a_relay_us * scale) / (a_bytes / mib)
    return (f"、転送量 {gb_b:,.1f} → {gb_a:,.1f} GB ({gb_a / gb_b:.2f} 倍)・"
            f"中継 CPU/MiB {um_b:,.1f} → {um_a:,.1f} us/MiB ({um_a / um_b:.2f} 倍)")


def _t43_conn_split(c, th):
    """T43.2: `conn` 役の CPU を、`conn_split` で直に出した 3 つの値段 (要求 1 本・中継 1 秒・空き 1 秒) で前の版と比べる。

    前と後の値段 (後は物差しで前の機械の値段に直す) で前の仕事と後の仕事をそれぞれ値付けした比の幾何平均が
    `conn_per_resolved_factor` 倍未満なら満たした、`conn_split_band_max` 倍以下なら判定できず (同じ版の日ごとのぶれの内)、
    越えても前か後の 1 枚の中のぶれ (`split_spread` のいちばん大きい外れ) の内なら判定できず、外なら届かず。前か後が
    schedstat の `conn_split` で読めなければ判定できずにして T41 の行の数字を参考に出す。材料の窓が合っていない (T40.5)
    ときも判定できず。
    """
    k, hi = th["conn_per_resolved_factor"], th["conn_split_band_max"]
    label = (f"`conn` 役の CPU を **`conn_split` で直に出した値段** (要求 1 本・中継 1 秒・空き 1 秒) で比べて、前の版の {k} 倍未満 "
             "(T43.2。値段は 要求の分 ÷ 名前解決に成功した要求、中継の分 ÷ connect の段の `relay` の秒、空きの分 ÷ 窓の秒 で、回帰は"
             "使わない。前と後の仕事をそれぞれ前と後の値段で値付けした比の幾何平均を機械の速さの物差しで割る。"
             f"{k} 倍以上 {hi} 倍以下は同じ版の日ごとのぶれの内で判定できず、{hi} 倍を越えても 1 枚の中のぶれの内なら判定できず。"
             "前か後の `cpu_source` が schedstat でないか `conn_split` が無ければ判定できずで、T41 の読み方を参考に出す。"
             "前か後の `/profile?res=60` の窓を同じスナップショットの `/history` が覆っていなければ判定できず。T40.5)")
    limit = (f"< 前 ×{k} (直に出した値段で値付けし合った比。×{k} 以上 ×{hi} 以下は日ごとのぶれの内で判定できず、"
             f"×{hi} を越えたら届かず。1 枚の中のぶれの内も、材料が schedstat の `conn_split` でないときも判定できず)")
    sides, why = _p29_profile_sides(c, th)
    if sides is None:
        return (label, limit, "—", UNKNOWN, why)
    why = split_source_mismatch(sides)
    if why is not None:
        _, _, shown41, verdict41, src41 = _t41_conn_priced(c, th)
        shown = shown41 if shown41 == "—" else "参考 (T41 の読み方): " + shown41.replace("参考: ", "", 1)
        return (label, limit, shown, UNKNOWN, why + f" (T41 の行は「{verdict41}」)。" + src41)
    mismatch = window_mismatch(c, th)
    if mismatch is not None:
        return (label, limit, "—", UNKNOWN, mismatch)
    m, why = machine_sides(c, th)
    if m is None:
        return (label, limit, "—", UNKNOWN, why)
    got, rows, srcs = {}, {}, []
    for who, snap, p, src in sides:
        r, missing = split_rows(p)
        if r is None:
            return (label, limit, "—", UNKNOWN, f"{who}の `/profile` に " + "・".join(missing) + " が無い")
        w = split_work(r, snap, p["interval_secs"])
        if w is None:
            return (label, limit, "—", UNKNOWN,
                    f"{who}のスナップショットの `/history` に `errors_by_cause` (の `dns`) が無い。名前解決の失敗が数えられない")
        got[who], rows[who] = w, (r, snap, p["interval_secs"])
        srcs.append(f"{who}: {src} {w['work'][2] / 3600:,.1f} 時間、要求 {n(w['req'])} 本のうち名前解決の失敗 {n(w['fail'])} 本、"
                    f"`conn_split` 要求 {w['us'][0] / 1e6:,.2f}・中継 {w['us'][1] / 1e6:,.2f}・空き {w['us'][2] / 1e6:,.2f} 秒")
    scale = m["前"]["us"] / m["後"]["us"]
    src = ("`/profile?res=60` の `conn_split` (`cpu_source` は前後とも schedstat) の窓の和を、名前解決に成功した要求 (要求 − 同じ窓の "
           "`/history` の `errors_by_cause.dns`)・connect の段の `relay` の時間の和 (閉じたトンネルの中継の秒)・窓の秒 (標本の数 × 60) で"
           "割った (T43.2)。" + "。".join(srcs) + "。" + machine_text(m) + "。" + SPLIT_IDLE_EVIDENCE + "ので、空きは時間で払う分として秒で割る")
    idx = split_index(got["前"], got["後"], scale)
    if idx is None:
        return (label, limit, "—", UNKNOWN, "値段が出せない (CPU があるのに仕事が 0 か、CPU が 0)。" + src)
    g, r1, r2, pb, pa = idx
    spread = [x for who in ("前", "後") for x in split_spread(*rows[who])]
    worst = max((abs(math.log(x)) for x in spread), default=0.0)
    _, _, shown41, verdict41, _ = _t41_conn_priced(c, th)
    b_bytes = window_bytes(rows["前"][1], rows["前"][0], rows["前"][2])
    a_bytes = window_bytes(rows["後"][1], rows["後"][0], rows["後"][2])
    bytes_note = relay_bytes_text(b_bytes, a_bytes, got["前"]["us"][1], got["後"]["us"][1], scale)
    shown = (f"**{g:.3f}** 倍 (前の機械の値段に直した。前の仕事で {r1:.2f}・後の仕事で {r2:.2f})。"
             f"値段: {price_text(pb, pa)}。仕事: {work_text(got['前'], got['後'])}。"
             f"1 枚の中のぶれ (前と後の 1 枚をそれぞれ前半と後半・1 時間おきに値付けし合った比) は最大 {math.exp(worst):.2f} 倍。"
             f"表示だけ: T41 の読み方 (回帰で値付けし合う) {t41_text(shown41, verdict41)}{bytes_note}")
    if g < k:
        return (label, limit, shown, MET, src)
    if g <= hi:
        return (label, limit, shown, UNKNOWN,
                f"直に出した値段で値付けし合った比 {g:.3f} 倍は {k} 倍以上だが、同じ版の日ごとのぶれの帯 ({k}〜{hi} 倍。T43.2) の内。"
                + SPLIT_DAY_EVIDENCE + src)
    if math.log(g) <= worst:
        return (label, limit, shown, UNKNOWN,
                f"直に出した値段で値付けし合った比 {g:.3f} 倍は同じ版の日ごとのぶれの帯 ({k}〜{hi} 倍) を越えているが、"
                f"1 枚の中のぶれ (最大 {math.exp(worst):.2f} 倍) の内なので届かずにしない。" + src)
    return (label, limit, shown, MISSED,
            f"直に出した値段で値付けし合った比 {g:.3f} 倍は、同じ版の日ごとのぶれの帯 ({k}〜{hi} 倍。T43.2) も、1 枚の中のぶれ "
            f"(最大 {math.exp(worst):.2f} 倍) も越えている。" + src)
