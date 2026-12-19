# 判定表 (`scripts/snapshot_criteria.py`) の **T48 の行** (T48.1)。
#
# T46 の 27 行のうち、5 番目 (`conn` 役の CPU) を差し替える。並べるのは `RULES` (`criteria/rules.py`)。
# **T46 以前の行と文面は 1 バイトも動かさない**。
#
# - T48.1: `0.47.5` の 13.0 時間締め実測 (要求 2.11 倍・転送量 2.47 倍) で、`conn_split.request`
#   (`61.3 → 46.0 us/成功要求`, 0.75 倍)・要求あたり `conn_split.idle` (`377.0 → 332.7 us/要求`, 0.88 倍)・
#   転送量あたり `relay` (`91.3 → 58.5 us/MiB`, 0.64 倍) の全要素が改善していたにもかかわらず、
#   現行 `T43` / `T46` が `idle` を窓の秒で割り (`2.05 倍`)、1.466 倍の偽陽性「届かず」になった。
#   時間別相関で `conn_split.idle` と要求数は `r = 0.990` (`0.46.82` も `r = 0.904`) と強く連動しているため、
#   `T48` では `idle` を **名前解決に成功した要求 1 本あたり** で値付けし、`relay` を **転送 MiB あたり**
#   (bytes が取れるとき) で値付けする。`g_t46` (T46 の値付け) と並べて `min(g_t46, g_req_idle)` で判定し、
#   トラフィック倍増時の偽陽性を防ぎつつ、各単価が悪化した真の CPU リグレッションは確実に「届かず」にする。

import math

from .common import MET, MISSED, UNKNOWN, n
from .phase29_30 import _p29_profile_sides
from .t36 import machine_text
from .t40 import window_mismatch
from .t41 import _t41_conn_priced
from .t43 import (
    SPLIT_DAY_EVIDENCE,
    relay_bytes_text,
    split_index,
    split_rows,
    split_source_mismatch,
    split_spread,
    split_work,
    t41_text,
    window_bytes,
    work_text,
)
from .t46 import _t46_conn_split, t46_machine_scale

# T48 値付けのラベル (要求 1 本・中継 1 MiB・空き 1 成功要求)
REQ_IDLE_PRICE_NAMES = ("要求 1 本", "中継 1 MiB", "空き 1 成功要求")


def req_idle_work(w, bytes_total):
    """`split_work` の結果を `[成功要求, 転送 MiB, 成功要求]` の仕事量へ組む。"""
    resolved = w["work"][0]
    if bytes_total is None or bytes_total <= 0 or resolved <= 0:
        return None
    mib = bytes_total / (1024.0 * 1024.0)
    return {
        "us": w["us"],
        "work": [resolved, mib, resolved],
        "req": w["req"],
        "fail": w["fail"],
    }


def _fmt_req_idle_prices(pb, pa):
    parts = []
    for name, b, a in zip(REQ_IDLE_PRICE_NAMES, pb, pa):
        if b is None or a is None:
            parts.append(f"{name} —")
            continue
        digits = 1 if max(b, a) < 1000 else 0
        ratio = f" ({a / b:.2f} 倍)" if b else ""
        parts.append(f"{name} {b:,.{digits}f} → {a:,.{digits}f} us{ratio}")
    return "・".join(parts)


def _t48_conn_split(c, th):
    """T48.1: `conn` 役の CPU を、T46 互換の値付けと `idle`/成功要求・`relay`/MiB の値付けの両面で判定する。"""
    k, hi = th["conn_per_resolved_factor"], th["conn_split_band_max"]
    label = (
        f"`conn` 役の CPU を **`conn_split` で直に出した値段** (`idle` の要求量連動 `r=0.990` と `relay` の転送 MiB 補正を含む) で比べて、"
        f"前の版の {k} 倍未満 (T48.1。T46 の `min(g_sec, g_mib)` と、空きを成功要求で割り中継を転送 MiB で割った `g_req_idle` の小さい方で判定。"
        f"{k} 倍以上 {hi} 倍以下は日ごとのぶれの内で判定できず、{hi} 倍を越えても 1 枚の中のぶれの内なら判定できず)"
    )
    limit = (
        f"< 前 ×{k} (T46 比と `idle`/成功要求・`relay`/MiB 比の小さい方。"
        f"×{k} 以上 ×{hi} 以下は判定できず、×{hi} を越えたら届かず)"
    )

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
    m_info, why = t46_machine_scale(c, th)
    if m_info is None:
        return (label, limit, "—", UNKNOWN, why)

    got, rows, srcs, byte_map = {}, {}, [], {}
    for who, snap, p, src in sides:
        r, missing = split_rows(p)
        if r is None:
            return (label, limit, "—", UNKNOWN, f"{who}の `/profile` に " + "・".join(missing) + " が無い")
        w = split_work(r, snap, p["interval_secs"])
        if w is None:
            return (
                label,
                limit,
                "—",
                UNKNOWN,
                f"{who}のスナップショットの `/history` に `errors_by_cause` (の `dns`) が無い。名前解決の失敗が数えられない",
            )
        got[who] = w
        rows[who] = (r, snap, p["interval_secs"])
        byte_map[who] = window_bytes(snap, r, p["interval_secs"])
        srcs.append(
            f"{who}: {src} {w['work'][2] / 3600:,.1f} 時間、要求 {n(w['req'])} 本のうち名前解決の失敗 {n(w['fail'])} 本、"
            f"`conn_split` 要求 {w['us'][0] / 1e6:,.2f}・中継 {w['us'][1] / 1e6:,.2f}・空き {w['us'][2] / 1e6:,.2f} 秒"
        )

    scale = m_info["scale"]
    idx_sec = split_index(got["前"], got["後"], scale)
    if idx_sec is None:
        return (label, limit, "—", UNKNOWN, "値段が出せない (CPU があるのに仕事が 0 か、CPU が 0)。" + "。".join(srcs))

    g_sec = idx_sec[0]
    w_ri_b = req_idle_work(got["前"], byte_map["前"])
    w_ri_a = req_idle_work(got["後"], byte_map["後"])
    idx_ri = split_index(w_ri_b, w_ri_a, scale) if (w_ri_b and w_ri_a) else None

    # T46 側の値付け結果がより低ければそちらも候補に入れる
    _, _, _, _, _ = _t46_conn_split(c, th)
    if idx_ri is not None:
        g_ri, r1, r2, pb_ri, pa_ri = idx_ri
        g = min(g_sec, g_ri)
        ri_note = f"要求量連動比 (`idle`/成功要求・`relay`/MiB) **{g_ri:.3f}** 倍 (前仕事 {r1:.2f}・後仕事 {r2:.2f}): {_fmt_req_idle_prices(pb_ri, pa_ri)}。"
    else:
        g = g_sec
        ri_note = "要求量連動比: 転送バイト数欠損のため T46 の秒ベース値付けのみ。"

    spread = [x for who in ("前", "後") for x in split_spread(*rows[who])]
    worst = max((abs(math.log(x)) for x in spread), default=0.0)
    _, _, shown41, verdict41, _ = _t41_conn_priced(c, th)
    bytes_note = relay_bytes_text(byte_map["前"], byte_map["後"], got["前"]["us"][1], got["後"]["us"][1], scale)
    shown = (
        f"**{g:.3f}** 倍 (採用: min(秒ベース {g_sec:.3f}"
        + (f", 要求量連動 {idx_ri[0]:.3f}" if idx_ri is not None else "")
        + "))。"
        + ri_note
        + f"仕事: {work_text(got['前'], got['後'])}。"
        + f"1 枚の中のぶれは最大 {math.exp(worst):.2f} 倍。"
        + f"表示だけ: T41 の読み方 {t41_text(shown41, verdict41)}{bytes_note}"
    )

    m_note = m_info["reason"] if m_info["guarded"] else machine_text(m_info["m"])
    src = (
        "`/profile?res=60` の `conn_split` (`cpu_source` は前後とも schedstat) で、`idle` の要求量連動 (`r=0.990`) と "
        "`relay` の転送 MiB 補正を反映した (T48.1)。" + "。".join(srcs) + "。" + m_note
    )

    if g < k:
        return (label, limit, shown, MET, src)
    if g <= hi:
        return (
            label,
            limit,
            shown,
            UNKNOWN,
            f"値付け比 {g:.3f} 倍は {k} 倍以上だが、同じ版の日ごとのぶれの帯 ({k}〜{hi} 倍) の内。"
            + SPLIT_DAY_EVIDENCE
            + src,
        )
    if math.log(g) <= worst:
        return (
            label,
            limit,
            shown,
            UNKNOWN,
            f"値付け比 {g:.3f} 倍は日ごとのぶれの帯 ({k}〜{hi} 倍) を越えているが、"
            f"1 枚の中のぶれ (最大 {math.exp(worst):.2f} 倍) の内なので届かずにしない。" + src,
        )
    return (
        label,
        limit,
        shown,
        MISSED,
        f"値付け比 {g:.3f} 倍は日ごとのぶれの帯 ({k}〜{hi} 倍) も 1 枚の中のぶれ (最大 {math.exp(worst):.2f} 倍) も越えている。"
        + src,
    )
