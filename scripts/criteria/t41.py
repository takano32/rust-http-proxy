# 判定表 (`scripts/snapshot_criteria.py`) の **T41 の行** (T41.0)。
#
# T40 の 27 行のうち、暇なときの費用の行 (25 番目) を、**時間で決まる裏の役割だけ**の CPU で読む行に差し替える (T41.0)。
# 並べるのは `RULES` (`criteria/rules.py`)。**T40 以前の行と文面は 1 つも動かさない** (`t36.py`・`phase29_30.py` は触らず、
# その小物をそのまま呼ぶ)。
#
# なぜ (T41.0): T36 の行は「`/profile` の全体 − `conn` − `accept`」を物差しで割って比べる。0.40.0 の締め (T40.99) で
# 548 → 618 us/秒 (1.13 倍) の届かずになった。要求は 24 時間で 17,932 → 27,859 本 (1.55 倍) に増え、増えたのは量で動く分
# だった: 役割に振れない分 (終わったスレッドの CPU。全体 − 役割の和) 178 → 209、`idle-watch` 44 → 63、`profile-sample`
# 97 → 104 us/秒。時間で決まる役割 (`history` 100 → 99・`cache-probe` 57 → 59・`persist` 14 → 15・`other` 28 → 30 us/秒)
# はほとんど動いていない。
#
# 材料を見て決めたこと (T41.0。手元の 24 時間の `/profile?res=60` 3 つ: 0.39.13 の 2026-11-24 と 2026-11-26、0.40.0 の
# 2026-11-28。どれも `scripts/testdata/` に写しがある。0.40.0 は 1 時間ずつ束ねた写し): 窓の頭から 1 時間ずつ 24 に束ね、役割ごとの CPU と、その時間の
# 要求の数・`conn` 役の標本の数 (接続スレッド × 秒。開いていた接続の量) との相関を見た。3 日のうちいちばん大きい正の相関
# (`ROLE_CORRELATION`) は:
#
#   役割                要求との相関 (3 日)       `conn` 役の標本との相関 (3 日)   いちばん大きい
#   `history`           +0.08 / -0.06 / +0.31      -0.32 / +0.15 / +0.30            0.31
#   `persist`           +0.18 / -0.37 / -0.01      +0.15 / -0.42 / +0.14            0.18
#   `cache-probe`       +0.09 / +0.00 / -0.03      -0.18 / -0.05 / +0.36            0.36
#   `other`             -0.18 / +0.08 / +0.02      -0.20 / +0.07 / -0.06            0.08
#   `idle-watch`        +0.03 / +0.10 / +0.30      +0.36 / +0.66 / +0.84            0.84
#   `dns-refresh`       +0.69 / +0.86 / +0.65      -0.20 / +0.59 / +0.49            0.86
#   `profile-sample`    +0.62 / +0.59 / +0.64      -0.16 / +0.66 / +0.81            0.81
#   役割に振れない分    +0.78 / +0.88 / +0.89      +0.59 / +0.81 / +0.68            0.89
#
# どの日も 0.5 未満の 4 つを**時間で決まる役割** (`TIMED_ROLES`) にして、その和を物差しで割って前の版の 1.1 倍未満かで
# 読む (閾は T36 と同じ `idle_cost_factor`)。0.5 以上の日がある 3 つの役割と役割に振れない分は**量で動く分**として
# 表示だけにする。`dns-refresh` は名前の数で決まる仕事に見えるが、引き直す名前は使われた名前なので要求の量で動く
# (同じ版の 2 日の 24 時間の窓で 24 → 30 us/秒 = 1.25 倍)。`idle-watch` は開いている接続を見回るので接続の量で動く
# (同じ版の 2 日で 56 → 44 us/秒 = 0.78 倍)。時間で決まる役割の和は同じ版の 2 日で 203 → 199 us/秒 (物差しで割って
# 0.98 倍、前と後を入れ替えると 1.02 倍)、0.40.0 の締めで 199 → 203 us/秒 (物差しで割って 1.03 倍)。
# `conn`・`accept` は T36 と同じく入れない (5 番目の行が見る)。表に無い役割 (本体が役割を足したとき) は量で動く分の
# 側に「表に無い役割」としてまとめて表示だけにする (分け方を材料で確かめていないので、判定に入れない)。

from .common import MET, MISSED, UNKNOWN
from .phase29_30 import _p29_profile_sides, profile_roles_us
from .t36 import MACHINE_ROLE, machine_sides, machine_text

# 時間で決まる裏の役割 (この和だけを判定に使う。T41.0)
TIMED_ROLES = ("history", "persist", "cache-probe", "other")
# 量で動く裏の役割 (表示だけ。役割に振れない分と、表に無い役割も表示だけ)
VOLUME_ROLES = ("idle-watch", "dns-refresh", "profile-sample")
# 5 番目の行が見る役割 (この行には入れない。T36 と同じ)
CONN_ROLES = ("conn", "accept")
# 役割を分けた線 (1 時間ごとの相関。3 日のどれかでこれ以上なら量で動く)
ROLE_CORRELATION_LINE = 0.5
# 3 日のうちいちばん大きい正の相関 (要求の数か `conn` 役の標本の数との。上の表の右の欄)。行の出どころに書く
ROLE_CORRELATION = {"history": 0.31, "persist": 0.18, "cache-probe": 0.36, "other": 0.08,
                    "idle-watch": 0.84, "dns-refresh": 0.86, "profile-sample": 0.81, "unassigned": 0.89}
UNASSIGNED = "役割に振れない分"
UNLISTED = "表に無い役割"


def role_split(p):
    """`/profile` の JSON 1 つを、時間で決まる分と量で動く分に分ける (us/秒)。

    返すのは `{"timed": 和, "parts": {役割: us/秒}, "volume": {名前: us/秒}, "idle": 全体 − conn − accept,
    "req": 要求/時, "secs": 秒}`。欄か時間で決まる役割が無ければ None。量で動く分の名前は `VOLUME_ROLES`・
    `UNASSIGNED` (全体 − 役割の和)・`UNLISTED` (表に無い役割の和。0 なら出さない)。
    """
    v = profile_roles_us(p)
    if v is None or not v[3]:
        return None
    by, cpu, req, secs = v
    if any(r not in by for r in TIMED_ROLES):
        return None
    parts = {r: by[r] / secs for r in TIMED_ROLES}
    volume = {r: by[r] / secs for r in VOLUME_ROLES if r in by}
    volume[UNASSIGNED] = (cpu - sum(by.values())) / secs
    unlisted = sum(x for r, x in by.items() if r not in TIMED_ROLES + VOLUME_ROLES + CONN_ROLES)
    if unlisted:
        volume[UNLISTED] = unlisted / secs
    return {"timed": sum(parts.values()), "parts": parts, "volume": volume,
            "idle": (cpu - sum(by.get(r, 0) for r in CONN_ROLES)) / secs, "req": req / secs * 3600, "secs": secs}


def idle_timed_sides(c, th):
    """前と後の `role_split` (`{誰: …}`, [出どころ], None) か (None, None, 判定できない理由)。材料は T36 の行と同じ `/profile`。"""
    sides, why = _p29_profile_sides(c, th)
    if sides is None:
        return None, None, why
    got, srcs = {}, []
    for who, _, p, src in sides:
        s = role_split(p)
        if s is None:
            missing = "・".join(f"`{r}`" for r in TIMED_ROLES)
            return None, None, f"{who}の `/profile` に `threads`・`requests`・`cpu_us` か、時間で決まる役割 ({missing}) が無い"
        got[who] = s
        srcs.append(f"{who}: {src} {s['secs'] / 3600:,.1f} 時間")
    return got, srcs, None


def ratio_text(b, a):
    return f"{b:,.0f} → {a:,.0f}" + (f" ({a / b:.2f} 倍)" if b else "")


def role_evidence_text():
    """役割の分け方の根拠 (行の出どころと前置きに書く)。"""
    timed = "・".join(f"`{r}` {ROLE_CORRELATION[r]:.2f}" for r in TIMED_ROLES)
    volume = "・".join(f"`{r}` {ROLE_CORRELATION[r]:.2f}" for r in VOLUME_ROLES)
    return (f"0.39.13 の 2 つの 24 時間と 0.40.0 の 24 時間の `/profile?res=60` を 1 時間ずつ束ね、役割ごとの CPU と、"
            f"その時間の要求の数・`conn` 役の標本の数 (開いていた接続の量) との相関を見て、どの日も {ROLE_CORRELATION_LINE} 未満の"
            f"役割を時間で決まる役割にした (3 日のうちいちばん大きい相関は {timed}。量で動く分は {volume}・"
            f"{UNASSIGNED} {ROLE_CORRELATION['unassigned']:.2f})")


def _t41_idle_cost(c, th):
    """T41.0: 暇なときの費用を、**時間で決まる裏の役割** (`TIMED_ROLES`) の CPU だけで、物差しで割ってから前の版と比べる。

    材料と物差しは T36 の行 (`_t36_idle_cost`) と同じ。後の値を前の機械の値段に直して、その比が `idle_cost_factor`
    倍未満なら満たした。量で動く分 (`VOLUME_ROLES`・役割に振れない分・表に無い役割)、T36 の読み方 (全体 − `conn` −
    `accept`)、要求の量は表示だけ。
    """
    k = th["idle_cost_factor"]
    roles = "・".join(f"`{r}`" for r in TIMED_ROLES)
    volume = "・".join(f"`{r}`" for r in VOLUME_ROLES)
    label = (f"暇なときの費用: **時間で決まる裏の役割** ({roles}) の CPU を**機械の速さの物差しで割って**、前の版の {k} 倍未満 "
             f"(us/秒。T41.0。物差しは `{MACHINE_ROLE}` 役の us/秒。量で動く分 ({volume}・{UNASSIGNED}) と、"
             "T36 の読み方 (全体 − `conn` − `accept`) は表示だけ)")
    limit = f"< 前 ×{k} (物差しで割って)"
    got, srcs, why = idle_timed_sides(c, th)
    if got is None:
        return (label, limit, "—", UNKNOWN, why)
    m, why = machine_sides(c, th)
    if m is None:
        return (label, limit, "—", UNKNOWN, why)
    b, a = got["前"], got["後"]
    if not b["timed"]:
        return (label, limit, "—", UNKNOWN, "。".join(srcs) + "。前の時間で決まる役割の CPU が 0")
    scale = m["前"]["us"] / m["後"]["us"]
    fixed = a["timed"] * scale
    r = fixed / b["timed"]
    parts = "・".join(f"`{x}` {ratio_text(b['parts'][x], a['parts'][x])}" for x in TIMED_ROLES)
    names = [x for x in VOLUME_ROLES + (UNASSIGNED, UNLISTED) if x in b["volume"] or x in a["volume"]]
    vol = "・".join((f"`{x}`" if x in VOLUME_ROLES else x) + " " + ratio_text(b["volume"].get(x, 0), a["volume"].get(x, 0))
                    for x in names)
    idle_r = a["idle"] * scale / b["idle"] if b["idle"] else None
    shown = (f"**{b['timed']:,.0f} → {fixed:,.0f}** us/秒 (前の機械の値段に直した。**{r:.2f}** 倍)。"
             f"表示だけ: 割る前 {ratio_text(b['timed'], a['timed'])} us/秒 ({parts})。"
             f"量で動く分 (割る前): {vol} us/秒。"
             f"T36 の読み方 (全体 − `conn` − `accept`) は物差しで割って {b['idle']:,.0f} → {a['idle'] * scale:,.0f} us/秒"
             + (f" ({idle_r:.2f} 倍)" if idle_r is not None else "") +
             f"。要求 {ratio_text(b['req'], a['req'])} 本/時")
    src = (f"`/profile` の役割ごとの `cpu_us` のうち、時間で決まる役割 ({roles}) の和を秒で割ったもの (T41.0)。"
           + "。".join(srcs) + "。" + machine_text(m) + "。役割の分け方: " + role_evidence_text())
    return (label, limit, shown, MET if r < k else MISSED, src)
