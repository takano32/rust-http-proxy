# 判定表 (`scripts/snapshot_criteria.py`) の **T41 の行** (T41.0・T41.1)。
#
# T40 の 27 行のうち、暇なときの費用の行 (25 番目) を、**時間で決まる裏の役割だけ**の CPU で読む行に差し替え (T41.0)、
# 接続のエラーの行 (13 番目) を、**前に一度でもつながった相手への失敗だけ**で読む行に差し替える (T41.1)。役割ごとの CPU を比べる 2 行 (5・25 番目) は、
# 前後の `/profile?res=60` の数え方 (`cpu_source`) が違えば判定できずにする (このファイルの末尾)。並べるのは `RULES` (`criteria/rules.py`)。**T40 以前の行と文面は 1 つも動かさない** (`t36.py`・`phase29_30.py` は触らず、
# その小物をそのまま呼ぶ)。
#
# なぜ (T41.0): T36 の行は「`/profile` の全体 − `conn` − `accept`」を物差しで割って比べる。0.40.0 の締め (T40.99) で
# 548 → 618 us/秒 (1.13 倍) の届かずになった。要求は 24 時間で 17,932 → 27,859 本 (1.55 倍) に増え、増えたのは量で動く分
# だった: 役割に振れない分 (終わったスレッドの CPU。全体 − 役割の和) 178 → 209、`idle-watch` 44 → 63、`profile-sample`
# 97 → 104 us/秒。時間で決まる役割 (`history` 100 → 99・`cache-probe` 57 → 59・`persist` 14 → 15・`other` 28 → 30 us/秒)
# はほとんど動いていない。
#
# 材料を見て決めたこと (T41.0。手元の 24 時間の `/profile?res=60` 3 つ: 0.39.13 の 2026-11-24 と 2026-11-26、0.40.0 の
# 2026-11-28。どれも `scripts/testdata/` に写しがある。0.40.0 は 1 時間ずつ束ねた写し): 窓の頭から 1 時間ずつ 24 に
# 束ね、役割ごとの CPU と、その時間の要求の数・`conn` 役の標本の数 (接続スレッド × 秒。開いていた接続の量) との相関を
# 見た。3 日のうちいちばん大きい正の相関 (`ROLE_CORRELATION`) は:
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

from .common import MET, MISSED, UNKNOWN, n
from .phase29_30 import _p29_profile_sides, history_since_start, profile_roles_us
from .t36 import CONNECT_ERROR_FLOOR, MACHINE_ROLE, machine_sides, machine_text
from .t38 import _t38_connect_errors
from .t40 import _t40_conn_priced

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
             "T36 の読み方 (全体 − `conn` − `accept`) は表示だけ。前後の `/profile?res=60` の数え方 (`cpu_source`) が違えば判定できず)")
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
    row = (label, limit, shown, MET if r < k else MISSED, src)
    source = cpu_source_mismatch(c, th)
    return unjudged_for_source(row, source) if source else row


# --- T41.1: 接続のエラー (443・80) の率を、前に一度でもつながった相手への失敗だけで読む (13 番目の行) ---
#
# なぜ (T41.1): この行で知りたいのは「プロキシが、つながるはずの相手につなげ失敗するようになっていないか」。T38 の行は全部の
# 失敗を数えるので、利用者が死んでいる相手に繰り返しつないだだけで跳ねる。0.40.0 の締め (T40.99) は、ある相手への 3 時間の
# 「到達できない」214 件で 0.00055 → 0.00515 の届かずだった。T38.1 の「窓の中で 1 本も確立できなかった宛先を外す」は外す宛先を
# `/hosts` (上位 1,000 件。満杯で入れ替わる) から選ぶので、表から追い出された宛先を外せなかった。
#
# 決めたこと (T41.1。利用者が整理し直した案から「つながったことのある相手だけ数える」を選んだ。2026-12-03):
# - 本体が、前に一度でもつながった相手 (ホスト別の表のその鍵の行で `misses + bypass` が 1 以上) への失敗を数え、
#   `/history` の標本に `known_peer_web_errors` (443・80 宛て、名前解決に成功した失敗) を出す (0.41 から)。表から追い出された
#   相手は分からないので数えない側に倒れる。この数を分子に、分母は T38 と同じ 443・80 宛ての試行にして、T38 と同じ閾
#   (前の版の 1.5 倍未満か、後が 0.001 未満) で読む。
# - 前と後の**どちらにも**この欄があるときだけ判定する。片方に無ければ (0.40.0 までの版)、数え方の違う 2 つは比べられないので
#   判定できずにして、T38.1 の読み方の数字を「参考」で出す (0.40.0 → 0.41 の締めがそう。次の締めから判定できる)。
# - 全部の失敗の率と T38.1 の読み方の率は表示だけ。


def known_web_counts(snap):
    """起動からの `/history?res=3600` の 443・80 宛ての `(つながったことのある相手への失敗, 試行, 時間)`。欄が無ければ None。

    試行の数え方は T38 の `web_error_counts` と同じ (`connects` + 名前解決に成功したエラー − `other_port_attempts`)。
    """
    keys = ("errors", "errors_by_cause", "connects", "other_port_attempts", "known_peer_web_errors")
    v = history_since_start(snap, 3600, keys)
    if v is None:
        return None
    causes = v["_causes"]
    dns = v["errors_by_cause"][causes.index("dns")] if "dns" in causes else 0
    errs = v["errors"] - dns
    return v["known_peer_web_errors"], v["connects"] + errs - v["other_port_attempts"], v["_samples"]


KNOWN_LABEL = ("接続のエラー (**前に一度でもつながった相手**への 443・80 宛て、名前解決の失敗を除く) ÷ 試行 が前の版の "
               "{k} 倍未満か、後が {floor} 未満 (T41.1。起動からの `/history?res=3600` の `known_peer_web_errors`。"
               "前後のどちらかにこの欄が無ければ判定できず、T38.1 の読み方の数字を参考に出す。全部の失敗の率は表示だけ)")


def _t41_connect_errors(c, th):
    """T41.1: 接続のエラー (443・80) の率を、前に一度でもつながった相手への失敗 (`known_peer_web_errors`) で読む。

    閾は T38 と同じ (前の版の `connect_error_factor` 倍未満か、後が `CONNECT_ERROR_FLOOR` 未満)。前か後に欄が無ければ
    判定できずにして、T38.1 の行の数字を「参考: 」を付けて出す。`/history` の欄が足りずに T38 の行が判定できないときは、
    その理由のまま。
    """
    k, floor = th["connect_error_factor"], CONNECT_ERROR_FLOOR
    label = KNOWN_LABEL.format(k=k, floor=floor)
    _, limit, shown38, verdict38, src38 = _t38_connect_errors(c, th)
    t38 = shown38.replace("**", "")
    got = {who: known_web_counts(snap) for who, snap in (("前", c["a"]), ("後", c["b"]))}
    missing = [who for who in ("前", "後") if got[who] is None]
    if missing:
        if verdict38 == UNKNOWN:
            return (label, limit, shown38, verdict38, src38)
        side = "・".join(missing)
        return (label, limit, "参考 (T38.1 の読み方): " + t38, UNKNOWN,
                f"{side}のスナップショットの `/history?res=3600` に `known_peer_web_errors` が無い (0.41 より前の版) ので、"
                "前に一度でもつながった相手への失敗を前後で比べられない。数字は T38.1 の読み方 (全部の失敗から、窓の中で 1 本も"
                "確立できなかった宛先を外す) の参考。前と後のどちらにもこの欄がある締めから判定できる (T41.1)。" + src38)
    (na, da, ha), (nb, db, hb) = got["後"], got["前"]

    def rate(num, den, bold=False):
        star = "**" if bold else ""
        return f"{star}{num / den:.5f}{star} ({n(num)} / {n(den)})" if den else "— (試行 0)"
    shown = (f"{rate(nb, db)} → {rate(na, da, True)} (前に一度でもつながった相手への失敗)。"
             f"表示だけ (T41.1): T38.1 の読み方 {t38}")
    src = ("`/history?res=3600` の起動からの `known_peer_web_errors` (前に一度でもつながった相手 = ホスト別の表のその鍵の行で "
           "`misses + bypass` が 1 以上 への、443・80 宛ての、名前解決に成功したエラー。表から追い出された相手は数えない) ÷ "
           "(`connects` + `errors` − `errors_by_cause.dns` − `other_port_attempts`)。"
           f"前 {n(hb)} / 後 {n(ha)} 標本 (T41.1)")
    if not da or not db:
        side = "後" if not da else "前"
        return (label, limit, shown, UNKNOWN, src + f"。{side}の 443・80 の試行が 0")
    ra, rb = na / da, nb / db
    if rb == 0:
        verdict = MET if ra == 0 else MISSED
    else:
        verdict = MET if ra < rb * k else MISSED
    if verdict == MISSED and ra < floor:
        verdict = MET
        src += f"。後の {ra:.5f} が下限 {floor} 未満なので、前の何倍かに依らず満たした (T36.3)"
    return (label, limit, shown, verdict, src)


# --- 役割ごとの CPU の数え方 (`/profile` の `cpu_source`) が前と後で違えば、役割ごとの CPU を比べる 2 行を判定できずにする ---
#
# なぜ (2026-12-03、利用者が選んだ決まり): T41.2 で、本体は役割ごとの CPU (`threads` の `cpu_us`・`threads_top`・`conn_split`) を
# `/proc` の stat の 10 ms 刻みから、schedstat の走った ns の差で数えるようにした。`/profile` の頭 (`sampler` のすぐ後ろ) に
# `"cpu_source": "schedstat" | "stat"` が付く。欄の無い版 (0.40.0 まで) は `"stat"` と同じ。少しずつ CPU を使うスレッドは、stat
# では 5 秒の窓の 42〜50% が 0 と数えられていた (60 秒の `conn` 役で、stat 123〜146 ms に対して schedstat 181〜195 ms)。
# 数え方の違う 2 つの `/profile` を比べると、コードが同じでも役割ごとの CPU が何割も動く。そこで、役割ごとの CPU を前と後で
# 比べる 2 行 (5 番目の `conn` 役の CPU を値付けし合う行と、25 番目の暇なときの費用の行) は、前と後の `cpu_source` が違えば
# 判定できずにして、数字は参考で出す。プロセス全体の `cpu_us` (`/proc/self/stat` の tick のまま) で読む行は対象の外。
# 27 番目の物差しの行は表示だけなので、そのまま出す。

# 欄の無い版の数え方
CPU_SOURCE_DEFAULT = "stat"
# 数え方の書き方 (理由の文に入れる)
CPU_SOURCE_TEXT = {"stat": "stat の 10 ms 刻み", "schedstat": "schedstat の ns"}


def cpu_source(p):
    """`/profile` の JSON 1 つの、役割ごとの CPU の数え方 (`cpu_source`。欄が無ければ `"stat"`)。"""
    v = p.get("cpu_source") if isinstance(p, dict) else None
    return v if isinstance(v, str) and v else CPU_SOURCE_DEFAULT


def cpu_source_mismatch(c, th):
    """前と後の `/profile` の `cpu_source` が違えば、判定できずの理由の文。同じか、材料が無ければ None。"""
    sides, _ = _p29_profile_sides(c, th)
    if sides is None:
        return None
    got = {who: cpu_source(p) for who, _, p, _ in sides}
    if got["前"] == got["後"]:
        return None
    b, a = (CPU_SOURCE_TEXT.get(got[w], f"`{got[w]}`") for w in ("前", "後"))
    return (f"役割ごとの CPU の数え方が違う (前は {b}、後は {a}。`/profile` の `cpu_source`、欄が無ければ stat)。"
            "少しずつ CPU を使うスレッドは、stat では 5 秒の窓の 42〜50% が 0 と数えられる (T41.2。60 秒の `conn` 役で stat 123〜146 ms、"
            "schedstat 181〜195 ms) ので、数え方の違う 2 つは比べない。次の締めからは、同じ数え方どうしで比べられる。数字は参考")


def unjudged_for_source(row, why):
    """行 (`(名前, 閾, 実測, 判定, 出どころ)`) を、数え方の違いで判定できずにした形にする (数字は参考)。"""
    label, limit, shown, _, src = row
    shown = shown if shown == "—" else "参考: " + shown
    return (label, limit, shown, UNKNOWN, why + "。" + src)


SOURCE_LABEL = "前後の `/profile?res=60` の数え方 (`cpu_source`) が違えば判定できず"


def _t41_conn_priced(c, th):
    """T40 の `conn` 役の CPU を値付けし合う行 (`_t40_conn_priced`) に、数え方の違いの判定できずを足したもの。

    前と後の `cpu_source` が同じなら、名前の欄に断りが付くほかは T40 の行と同じ。
    """
    label, limit, shown, verdict, src = _t40_conn_priced(c, th)
    label = label.replace(" (", f" ({SOURCE_LABEL}。", 1) if " (" in label else label + f" ({SOURCE_LABEL})"
    why = cpu_source_mismatch(c, th)
    row = (label, limit, shown, verdict, src)
    return unjudged_for_source(row, why) if why else row
