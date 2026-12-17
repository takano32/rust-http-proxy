# 判定表 (`scripts/snapshot_criteria.py`) の **T46 の行** (T46.17・T46.18)。
#
# T43 の 27 行のうち、5 番目 (`conn` 役の CPU)・25 番目 (暇なときの費用)・27 番目 (機械の速さの物差し) の
# 3 行を差し替える。並べるのは `RULES` (`criteria/rules.py`)。**T43 以前の行と文面は 1 バイトも動かさない**。
#
# - T46.17: `T45.5` の `history` 役 CPU 削減に伴う物差し (`machine_cost`) 跨ぎ比較破綻の対策。
#   前後の版が `0.45.0` を跨ぐ場合、または `history` 役だけが他の時間で決まる裏の役割 (`persist`・
#   `cache-probe`・`other`) から乖離して低下した場合は、物差し補正を `1.0` 倍 (同一ホスト補正なし) へ
#   退避し、`conn` 役・裏の役割が見かけ上 1.4〜2 倍へ歪む誤判定を防ぐ。
# - T46.18: `conn` 役中継 CPU の評価に転送量 (`us/MiB`) を組み込む。
#   `/history` から窓内の転送バイト数 (`window_bytes`) を取れるとき、中継秒ベースの値付け比 (`g_sec`) と
#   転送 MiB ベースの値付け比 (`g_mib`) の両方を算出し、`min(g_sec, g_mib)` を 1.1 倍未満 / 1.3 倍帯と
#   1 枚の中のぶれで判定する (大転送量日の秒単価跳ね上がりによる誤判定を防ぎ、両面で悪化した真の劣化は落とす)。

import math
import re
import statistics

from .common import MET, MISSED, SHOWN, UNKNOWN, n, part
from .phase29_30 import _p29_profile_sides
from .t36 import MACHINE_ROLE, SAMPLER_ROLE, machine_sides, machine_text
from .t40 import window_mismatch
from .t41 import (
    TIMED_ROLES,
    UNASSIGNED,
    UNLISTED,
    VOLUME_ROLES,
    _t41_conn_priced,
    cpu_source_mismatch,
    idle_timed_sides,
    ratio_text,
    role_evidence_text,
    role_split,
    unjudged_for_source,
)
from .t43 import (
    CONN_SPLIT_BAND_MAX,
    SPLIT_DAY_EVIDENCE,
    SPLIT_IDLE_EVIDENCE,
    price_text,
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

# `T45.5` で `history` 役の仕事を削った境目の版 (前後のどちらかがこれ未満、もう一方がこれ以上なら跨ぎ比較)
T45_HISTORY_CUTOVER = (0, 45, 0)
# `history` 役の物差し (前 ÷ 後) が他の時間で決まる役割の倍率からこれ以上乖離したら `history` 単独変動とみなす
MACHINE_DIVERGENCE_MAX = 1.25
# `history` 以外の時間で決まる裏の役割 (物差しの妥当性確認に使う)
REF_TIMED_ROLES = ("persist", "cache-probe", "other")
# 転送量ベース値付けの値段ラベル
MIB_PRICE_NAMES = ("要求 1 本", "中継 1 MiB", "空き 1 秒")

_SEMVER_RE = re.compile(r"(\d+)\.(\d+)\.(\d+)")


def parse_semver(version):
    """版文字列 (例: `0.45.81+2e2372b9`) から `(major, minor, patch)` を取り出す。読めなければ None。"""
    if not isinstance(version, str):
        return None
    m = _SEMVER_RE.search(version)
    if not m:
        return None
    return (int(m.group(1)), int(m.group(2)), int(m.group(3)))


def snapshot_version(snap):
    """スナップショット辞書から版文字列を取る (トップレベル `version` または `/status` の `version`)。"""
    if not isinstance(snap, dict):
        return None
    v = snap.get("version")
    if isinstance(v, str) and v:
        return v
    st = part(snap, "status")
    if isinstance(st, dict):
        sv = st.get("version")
        if isinstance(sv, str) and sv:
            return sv
    return None


def crosses_t45_history_cutover(snap_a, snap_b):
    """前後のスナップショットが `T45.5` (`0.45.0`) を跨いでいるか。"""
    va = parse_semver(snapshot_version(snap_a))
    vb = parse_semver(snapshot_version(snap_b))
    if va is None or vb is None:
        return False
    return (va < T45_HISTORY_CUTOVER) != (vb < T45_HISTORY_CUTOVER)


def other_timed_scale(sides):
    """`history` を除く時間で決まる役割 (`persist`・`cache-probe`・`other`) の `前 ÷ 後` の中央値。読めなければ None。"""
    splits = {}
    for who, _, p, _ in sides:
        s = role_split(p)
        if s is None:
            return None
        splits[who] = s["parts"]
    scales = []
    for role in REF_TIMED_ROLES:
        b = splits["前"].get(role, 0)
        a = splits["後"].get(role, 0)
        if b > 0 and a > 0:
            scales.append(b / a)
    if not scales:
        return None
    return statistics.median(scales)


def t46_machine_scale(c, th):
    """T46.17: `T45.5` の `history` 削減跨ぎや `history` 単独変動に耐える機械の速さ補正係数。

    返すのは `(info, None)` または `(None, 判定できない理由)`。
    `info` は `{"scale": 採用係数, "raw_scale": history の 前÷後, "guarded": bool,
    "reason": 退避理由または None, "m": machine_sides, "other_scale": 他役割中央値または None}`。
    """
    sides, why = _p29_profile_sides(c, th)
    if sides is None:
        return None, why
    m, why = machine_sides(c, th)
    if m is None:
        return None, why
    raw_scale = m["前"]["us"] / m["後"]["us"]
    other_scale = other_timed_scale(sides)
    div_max = th.get("machine_divergence_max", MACHINE_DIVERGENCE_MAX)
    guarded = False
    reason = None

    if crosses_t45_history_cutover(c["a"], c["b"]):
        # `T45.5` の `history` 削減を跨ぐ比較では、`history` の縮小がそのまま他役割の見かけ倍率を膨らませる
        if raw_scale > 1.0 or (1.0 / raw_scale) > div_max:
            guarded = True
            reason = (
                f"前後の版 ({snapshot_version(c['a'])} → {snapshot_version(c['b'])}) が T45.5 (`0.45.0`) の "
                f"`{MACHINE_ROLE}` 削減を跨ぐため、物差し補正 ({raw_scale:.2f} 倍) を適用せず 1.00 倍に固定した (T46.17)"
            )
    elif other_scale is not None and raw_scale > div_max and (raw_scale / other_scale) >= div_max:
        guarded = True
        reason = (
            f"`{MACHINE_ROLE}` 役の物差し ({raw_scale:.2f} 倍) が他の時間で決まる役割の中央値 ({other_scale:.2f} 倍) から "
            f"{raw_scale / other_scale:.2f} 倍乖離しているため、`{MACHINE_ROLE}` 単独の変動とみなして補正を 1.00 倍に固定した (T46.17)"
        )

    return {
        "scale": 1.0 if guarded else raw_scale,
        "raw_scale": raw_scale,
        "guarded": guarded,
        "reason": reason,
        "m": m,
        "other_scale": other_scale,
    }, None


def t46_machine_text(info):
    """T46.17 の物差し説明文。"""
    if info["guarded"]:
        b, a = info["m"]["前"]["us"], info["m"]["後"]["us"]
        return (
            f"機械の速さの物差し (`{MACHINE_ROLE}` 役) は前 {b:,.1f} → 後 {a:,.1f} us/秒 ({a / b:.2f} 倍)。"
            + info["reason"]
        )
    return machine_text(info["m"])


def _mib_price_text(pb, pa):
    """転送 MiB ベースの 3 値段 (要求 1 本・中継 1 MiB・空き 1 秒)。"""
    out = []
    for name, b, a in zip(MIB_PRICE_NAMES, pb, pa):
        if b is None or a is None:
            out.append(f"{name} —")
            continue
        digits = 1 if max(b, a) < 1000 else 0
        out.append(f"{name} {b:,.{digits}f} → {a:,.{digits}f} us" + (f" ({a / b:.2f} 倍)" if b else ""))
    return "・".join(out)


def split_index_with_bytes(b, a, b_bytes, a_bytes, scale=1.0):
    """T46.18: 中継秒ベース (`idx_sec`) と転送 MiB ベース (`idx_mib`) の両方を計算する。

    返すのは `{"sec": idx_sec, "mib": idx_mib_or_None, "g": 採用比, "basis": "relay_sec"|"relay_mib"}` または None。
    """
    idx_sec = split_index(b, a, scale)
    if idx_sec is None:
        return None
    idx_mib = None
    if b_bytes and a_bytes and b_bytes > 0 and a_bytes > 0:
        mib = 1024.0 * 1024.0
        bm = {"us": b["us"], "work": [b["work"][0], b_bytes / mib, b["work"][2]]}
        am = {"us": a["us"], "work": [a["work"][0], a_bytes / mib, a["work"][2]]}
        idx_mib = split_index(bm, am, scale)
    if idx_mib is not None and idx_mib[0] < idx_sec[0]:
        return {"sec": idx_sec, "mib": idx_mib, "g": idx_mib[0], "basis": "relay_mib"}
    return {"sec": idx_sec, "mib": idx_mib, "g": idx_sec[0], "basis": "relay_sec"}


def _t46_conn_split(c, th):
    """T46.17・T46.18: `conn` 役の CPU を、物差し跨ぎ保護つきかつ中継秒・転送 MiB の両面で比べる。"""
    k, hi = th["conn_per_resolved_factor"], th["conn_split_band_max"]
    label = (
        f"`conn` 役の CPU を **`conn_split` で直に出した値段** (要求 1 本・中継 1 秒 / 中継 1 MiB・空き 1 秒) で比べて、"
        f"前の版の {k} 倍未満 (T46.17・T46.18。中継秒ベースと転送 MiB ベースの両方で値付けし、良い方の比で判定する。"
        f"T45.5 の `{MACHINE_ROLE}` 削減跨ぎや `{MACHINE_ROLE}` 単独変動時は物差し補正を 1.00 倍へ固定する。"
        f"{k} 倍以上 {hi} 倍以下は同じ版の日ごとのぶれの内で判定できず、{hi} 倍を越えても 1 枚の中のぶれの内なら判定できず)"
    )
    limit = (
        f"< 前 ×{k} (中継秒と転送 MiB の両面で値付けした比の小さい方。×{k} 以上 ×{hi} 以下は日ごとのぶれの内で判定できず、"
        f"×{hi} を越えたら届かず。1 枚の中のぶれの内・非 schedstat も判定できず)"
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
    info, why = t46_machine_scale(c, th)
    if info is None:
        return (label, limit, "—", UNKNOWN, why)
    got, rows, srcs = {}, {}, []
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
        got[who], rows[who] = w, (r, snap, p["interval_secs"])
        srcs.append(
            f"{who}: {src} {w['work'][2] / 3600:,.1f} 時間、要求 {n(w['req'])} 本のうち名前解決の失敗 {n(w['fail'])} 本、"
            f"`conn_split` 要求 {w['us'][0] / 1e6:,.2f}・中継 {w['us'][1] / 1e6:,.2f}・空き {w['us'][2] / 1e6:,.2f} 秒"
        )
    scale = info["scale"]
    b_bytes = window_bytes(rows["前"][1], rows["前"][0], rows["前"][2])
    a_bytes = window_bytes(rows["後"][1], rows["後"][0], rows["後"][2])
    both = split_index_with_bytes(got["前"], got["後"], b_bytes, a_bytes, scale)
    src = (
        "`/profile?res=60` の `conn_split` (`cpu_source` は前後とも schedstat) を、要求・中継 (秒および転送 MiB)・"
        "空きの 3 値段で値付けした (T46.17・T46.18)。"
        + "。".join(srcs)
        + "。"
        + t46_machine_text(info)
        + "。"
        + SPLIT_IDLE_EVIDENCE
        + "ので、空きは時間で払う分として秒で割る"
    )
    if both is None:
        return (label, limit, "—", UNKNOWN, "値段が出せない (CPU があるのに仕事が 0 か、CPU が 0)。" + src)
    g_sec, r1, r2, pb, pa = both["sec"]
    g = both["g"]
    spread = [x for who in ("前", "後") for x in split_spread(*rows[who])]
    worst = max((abs(math.log(x)) for x in spread), default=0.0)
    _, _, shown41, verdict41, _ = _t41_conn_priced(c, th)
    bytes_note = relay_bytes_text(b_bytes, a_bytes, got["前"]["us"][1], got["後"]["us"][1], scale)
    mib_part = ""
    if both["mib"] is not None:
        g_mib, mr1, mr2, mpb, mpa = both["mib"]
        basis_jp = "転送 MiB" if both["basis"] == "relay_mib" else "中継秒"
        mib_part = (
            f" (採用: {basis_jp}。中継秒ベース {g_sec:.3f} 倍 [前 {r1:.2f}・後 {r2:.2f}] / "
            f"転送 MiB ベース {g_mib:.3f} 倍 [前 {mr1:.2f}・後 {mr2:.2f}]。"
            f"MiB 値段: {_mib_price_text(mpb, mpa)})"
        )
    else:
        mib_part = f" (中継秒ベースのみ、転送バイト数なし。前の仕事で {r1:.2f}・後の仕事で {r2:.2f})"
    guard_tag = "・物差し 1.00 固定" if info["guarded"] else ""
    shown = (
        f"**{g:.3f}** 倍{guard_tag}{mib_part}。"
        f"値段: {price_text(pb, pa)}。仕事: {work_text(got['前'], got['後'])}。"
        f"1 枚の中のぶれは最大 {math.exp(worst):.2f} 倍。"
        f"表示だけ: T41 の読み方 {t41_text(shown41, verdict41)}{bytes_note}"
    )
    if g < k:
        return (label, limit, shown, MET, src)
    if g <= hi:
        return (
            label,
            limit,
            shown,
            UNKNOWN,
            f"値付け比 {g:.3f} 倍は {k} 倍以上だが、同じ版の日ごとのぶれの帯 ({k}〜{hi} 倍。T43.2・T46.18) の内。"
            + SPLIT_DAY_EVIDENCE
            + src,
        )
    if math.log(g) <= worst:
        return (
            label,
            limit,
            shown,
            UNKNOWN,
            f"値付け比 {g:.3f} 倍は同じ版の日ごとのぶれの帯 ({k}〜{hi} 倍) を越えているが、"
            f"1 枚の中のぶれ (最大 {math.exp(worst):.2f} 倍) の内なので届かずにしない。" + src,
        )
    return (
        label,
        limit,
        shown,
        MISSED,
        f"値付け比 {g:.3f} 倍は、同じ版の日ごとのぶれの帯 ({k}〜{hi} 倍。T46.18) も、1 枚の中のぶれ "
        f"(最大 {math.exp(worst):.2f} 倍) も越えている。" + src,
    )


def _t46_idle_cost(c, th):
    """T46.17: 暇なときの費用 (時間で決まる裏の役割) を、物差し跨ぎ保護つきで比べる。"""
    k = th["idle_cost_factor"]
    roles = "・".join(f"`{r}`" for r in TIMED_ROLES)
    volume = "・".join(f"`{r}`" for r in VOLUME_ROLES)
    label = (
        f"暇なときの費用: **時間で決まる裏の役割** ({roles}) の CPU を機械の速さの物差し (T46.17 跨ぎ保護つき) で割って、"
        f"前の版の {k} 倍未満 (us/秒。量で動く分 ({volume}・{UNASSIGNED}) と T36 の読み方は表示だけ)"
    )
    limit = f"< 前 ×{k} (物差しで割って。T45.5 跨ぎ時は補正 1.00 倍)"
    got, srcs, why = idle_timed_sides(c, th)
    if got is None:
        return (label, limit, "—", UNKNOWN, why)
    info, why = t46_machine_scale(c, th)
    if info is None:
        return (label, limit, "—", UNKNOWN, why)
    b, a = got["前"], got["後"]
    if not b["timed"]:
        return (label, limit, "—", UNKNOWN, "。".join(srcs) + "。前の時間で決まる役割の CPU が 0")
    scale = info["scale"]
    fixed = a["timed"] * scale
    r = fixed / b["timed"]
    parts = "・".join(f"`{x}` {ratio_text(b['parts'][x], a['parts'][x])}" for x in TIMED_ROLES)
    names = [x for x in VOLUME_ROLES + (UNASSIGNED, UNLISTED) if x in b["volume"] or x in a["volume"]]
    vol = "・".join(
        (f"`{x}`" if x in VOLUME_ROLES else x) + " " + ratio_text(b["volume"].get(x, 0), a["volume"].get(x, 0))
        for x in names
    )
    idle_r = a["idle"] * scale / b["idle"] if b["idle"] else None
    guard_note = "、物差し 1.00 固定 (T46.17)" if info["guarded"] else ""
    shown = (
        f"**{b['timed']:,.0f} → {fixed:,.0f}** us/秒 (前の機械の値段に直した{guard_note}。**{r:.2f}** 倍)。"
        f"表示だけ: 割る前 {ratio_text(b['timed'], a['timed'])} us/秒 ({parts})。"
        f"量で動く分 (割る前): {vol} us/秒。"
        f"T36 の読み方 (全体 − `conn` − `accept`) は {b['idle']:,.0f} → {a['idle'] * scale:,.0f} us/秒"
        + (f" ({idle_r:.2f} 倍)" if idle_r is not None else "")
        + f"。要求 {ratio_text(b['req'], a['req'])} 本/時"
    )
    src = (
        f"`/profile` の役割ごとの `cpu_us` のうち、時間で決まる役割 ({roles}) の和を秒で割ったもの (T41.0・T46.17)。"
        + "。".join(srcs)
        + "。"
        + t46_machine_text(info)
        + "。役割の分け方: "
        + role_evidence_text()
    )
    row = (label, limit, shown, MET if r < k else MISSED, src)
    source = cpu_source_mismatch(c, th)
    return unjudged_for_source(row, source) if source else row


def _t46_machine_speed(c, th):
    """T46.17 (表示だけ): 機械の速さの物差し (`history` 役) と T45.5 跨ぎ保護の適用状況。"""
    label = (
        f"機械の速さの物差し: `{MACHINE_ROLE}` 役の CPU ÷ 標本 (us/秒) の前後の比と T46.17 跨ぎ保護 "
        "(T45.5 跨ぎや単独変動時は補正 1.00 倍へ固定)"
    )
    limit = "—"
    info, why = t46_machine_scale(c, th)
    if info is None:
        return (label, limit, "—", SHOWN, why)
    b, a = info["m"]["前"], info["m"]["後"]
    mode = "補正 1.00 倍固定 (T46.17 保護発動)" if info["guarded"] else f"補正 {info['scale']:.2f} 倍適用"
    shown = f"**{b['us']:,.1f} → {a['us']:,.1f}** us/秒 (**{a['us'] / b['us']:.2f}** 倍、{mode})"
    if info["other_scale"] is not None:
        shown += f"。参考: 他裏役割 (`persist`・`cache-probe`・`other`) 逆比中央値 {info['other_scale']:.2f} 倍"
    if b["sampler"] and a["sampler"]:
        shown += (
            f"。参考: `{SAMPLER_ROLE}` 役の CPU ÷ 標本 {b['sampler']:,.2f} → {a['sampler']:,.2f} us "
            f"({a['sampler'] / b['sampler']:.2f} 倍)"
        )
    src = "。".join(
        f"{who}: `{MACHINE_ROLE}` 役の `cpu_us` {v['cpu']:,.0f} us ÷ 標本 {v['samples']:,.0f}"
        for who, v in (("前", b), ("後", a))
    )
    return (label, limit, shown, SHOWN, src + "。" + t46_machine_text(info))
