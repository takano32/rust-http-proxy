#!/usr/bin/env python3
# `/snapshot` (T14.4) を 1 枚の Markdown の「要点」に畳む (`scripts/collect-deployed.sh` が呼ぶ)。
#
# 見るのは T14.0 の分析で実際に要った順: 全体 → CPU → 名前解決 → エラー → 閉じた接続 → いまの接続。
# **`--prev` を渡すと通算の指標は差分**になる (`/status` の数はどれも起動からの通算なので、
# そのまま読むと「いつからの値か」が混ざる)。
#
# **T15.0 で足した欄** (どれも「無ければ出さない」ので、古いスナップショットもそのまま読める):
#   - CPU の表 … `/profile` の CPU (割り当てに対する使用率)・`/status` の `kernel.cgroup_cpu`
#     (絞られた周期の割合)・`threads_top` (上位スレッド)・`run_delay_us` (走れずに待った時間)
#   - 名前解決 … `misses_by_kind` (ミスの種類別) と引き直しの失敗・遅れ・最大 ms
#   - 待ち … `/history` の `wait` (利用者が待つ時間 = `queue + client_read + dns + connect`)
#   - いまの接続 … **動かないトンネル** (`idle_secs` ≥ 300 秒) の `spins` / `revents` / 半閉じ
#
# **T17.0c で足した表** (これも部が無ければ出さない):
#   - `/events` の anomaly を種類別に「起動からの件/時」(`cleared:` は数えない)
#   - 接続元の見張り … 新しく現れた接続元・IP リテラル宛て・443 / 80 以外の CONNECT・
#     `/events` の `new_client`・内部の口だけを引いた接続元 (`readers`)
#
# **T23.2 で足した行** (要点の**頭に 1 行**):
#   - 無言の再起動 … `/events` の `start` の直前に `shutdown` が無い起動。2026-10-17 22:14:52Z の
#     ように `shutdown` を残さずに起動し直すと、heap の行が黙って「判定できず」になる (T22.99)。
#     判定は `scripts/snapshot_criteria.py` の `silent_restarts()` (判定表の phase23 の行と同じ関数)
#
# **T24.0 で足した欄** (同じ行の後ろ):
#   - その無言の再起動のうち **ホストの再起動が M 回・プロセスだけの再起動が N 回**。
#     `start` の文面の `boot` (`/proc/sys/kernel/random/boot_id`) を 1 つ前の起動と比べて
#     切り分ける (変わっていればホストの再起動 = こちらでは防げない。同じならプロセスだけ =
#     落ちたか外から止められた)。`boot` の無い行 (T24.0 より前の版) は「判定できない」と添える
#
# **T29.16 で足した行** (要点の頭): スナップショットの**大きさと上限 (`limit_bytes`) に対する割合**・部の `truncated`。
#   90% 以上なら警告する (日次の 1 枚が上限を越えると、プロキシは `recent` を 256 KiB に戻して黙って
#   T28.18 の形に戻る。0.28.48 の日次 `2026-10-26` は 4 MiB の 88% だった)。`--size-check FILE...` は
#   この 1 行だけを並べる (`collect-deployed.sh --from-server` が取り寄せたスナップショットに使う)
#
# **T40.1 で足した行** (CPU の表の末尾): `conn` 役の CPU の内訳 (要求・中継・空き。`/profile` の `conn_split`。T39.11)
#   を秒と割合で、要求の分 ÷ その窓の要求の数 (us/要求) を添えて。**表示だけ** (判定表は変えない)。材料は
#   `--profile` (24 時間ぶんの `/profile?res=60`。`collect-deployed.sh` がスナップショットの隣に置く
#   `-profile_res_60.json`) があればそちら、無ければスナップショットの `/profile` の部で、どちらを使ったかと
#   窓の長さを行に書く。`conn_split` の無い版 (0.39.11 より前) では行ごと出さない。
#   T41.2 から `/profile` の頭に `cpu_source` (役割ごとの CPU を `schedstat` の ns と `stat` の tick のどちらで
#   数えたか) があり、あればその数え方も行に書く (無い版は tick で、行は前と同じ)
#
# 使い方: scripts/snapshot-summary.py SNAP.json [--prev PREV.json] [--status-before STATUS.json]
#                                     [--profile PROFILE60.json]
#         scripts/snapshot-summary.py --size-check FILE [FILE ...]
# 依存は Python 3 の標準ライブラリだけ (このリポジトリの方針どおり外部パッケージを使わない)。


import argparse
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from _snapshot_summary_helpers import *  # noqa: E402,F401,F403

# 異常終了先行退避 (T45.73) の目印と直前ログ抜粋の上限 (T46.25)
EMERGENCY_FLUSH_MARK = "emergency flush ("
EMERGENCY_LOG_TAIL_LIMIT = 16
EMERGENCY_LOG_LOOKBACK_SECS = 600


def emergency_flush_excerpt(d, sr):
    """無言の再起動検知時に `.recent` 緊急フラッシュ (T45.73) 由来のメモリ内訳と直前ログ末尾を抜粋する (T46.25)。

    無言の再起動が無い、または緊急フラッシュ記録・直前ログのどちらも無ければ空の辞書を返す。
    """
    if not sr or not sr.get("silent"):
        return {}
    ev_rows = (part(d, "events").get("events") or [])
    log_rows = (part(d, "log").get("lines") or [])
    silent_times = [s["at"] for s in sr["silent"] if isinstance(s.get("at"), (int, float))]
    latest_silent = max(silent_times) if silent_times else None
    lo = (latest_silent - EMERGENCY_LOG_LOOKBACK_SECS) if latest_silent is not None else None

    def _in_window(ts):
        if latest_silent is None:
            return True
        return isinstance(ts, (int, float)) and lo <= ts <= latest_silent

    flushes = []
    seen = set()
    for e in ev_rows:
        if not isinstance(e, dict):
            continue
        text = e.get("text") or ""
        if EMERGENCY_FLUSH_MARK in text and _in_window(e.get("at")):
            key = (e.get("at"), text)
            if key not in seen:
                seen.add(key)
                flushes.append({"at": e.get("at"), "source": "/events", "text": text})
    for row in log_rows:
        if not isinstance(row, dict):
            continue
        msg = row.get("msg") or ""
        if EMERGENCY_FLUSH_MARK in msg and _in_window(row.get("at")):
            key = (row.get("at"), msg)
            if key not in seen:
                seen.add(key)
                flushes.append({"at": row.get("at"), "source": "/log", "text": msg})
    flushes.sort(key=lambda x: x.get("at") or 0)
    if not flushes:
        return {}

    # 無言の再起動の直前 (LOOKBACK 以内かつ <= silent_at) のログ末尾を最大 EMERGENCY_LOG_TAIL_LIMIT 件抜く
    tail_logs = []
    if latest_silent is not None:
        candidates = [
            row for row in log_rows
            if isinstance(row, dict)
            and isinstance(row.get("at"), (int, float))
            and lo <= row["at"] <= latest_silent
            and EMERGENCY_FLUSH_MARK not in (row.get("msg") or "")
        ]
        candidates.sort(key=lambda r: r["at"])
        tail_logs = candidates[-EMERGENCY_LOG_TAIL_LIMIT:]
    return {"flushes": flushes, "tail_logs": tail_logs}


def emergency_flush_lines(d, sr):
    """T46.25: 無言の再起動時に `.recent` 緊急フラッシュのメモリ内訳と直前ログ末尾を Markdown 行に組む。"""
    ex = emergency_flush_excerpt(d, sr)
    if not ex:
        return []
    out = ["### 異常終了直前の退避 (.recent 緊急フラッシュ / T45.73)", ""]
    out.append("| 時刻 (UTC) | 出どころ | 直前メモリ内訳・理由 |")
    out.append("|---|---|---|")
    for fl in ex["flushes"]:
        text = str(fl["text"]).replace("|", "\|")
        out.append(f"| {stamp(fl.get('at'))} | `{fl['source']}` | {text} |")
    if ex["tail_logs"]:
        out.append("")
        out.append(f"直前ログ末尾 ({len(ex['tail_logs'])} 件):")
        for row in ex["tail_logs"]:
            lvl = row.get("level") or "info"
            msg = str(row.get("msg") or "").replace("\n", " ")
            out.append(f"- `{stamp(row.get('at'))}` [{lvl}] {msg}")
    out.append("")
    return out


def status_delta(st, pst, prev, restarted):
    """`main` の節が使う `delta(path)` を作る (`status` の通算から前回を引く。T34.132 で外へ出した)。"""
    def delta(path, default=0):
        """`status` の通算から前回を引く (`--prev` が無ければそのまま)。

        **再起動をまたいだら引き算しない**。`/status` の通算は再起動で 0 に戻るので、
        前のスナップショット (別のプロセス) の値を引くとその分だけ足りなくなる
        (2026-09-16 の 2 枚では要求 3,312 − 11 = 3,301 と、前の版の 11 件を引いていた)。
        `snapshot-diff.py` の「再起動」と同じく「起動から」の値として読む。
        """
        cur, old = st, pst
        for k in path[:-1]:
            cur, old = cur.get(k, {}) or {}, (old.get(k, {}) or {})
        c = cur.get(path[-1], default)
        if not prev or restarted:
            return c
        o = old.get(path[-1], default)
        if isinstance(c, (int, float)) and isinstance(o, (int, float)) and c >= o:
            return c - o
        return c
    return delta


def head_lines(d, st, path, window):
    """頭の箇条書き (版・無言の再起動・大きさ・落とした部・切れている部)。"""
    out = []
    out.append(f"- 版 `{d.get('version')}` / 起動から {(st.get('uptime_secs') or 0) / 3600:.1f} 時間"
               f" / 取得 {stamp(d.get('taken_at'))} (`{d.get('taken_at')}`){window}")
    # 無言の再起動 (T23.2) を**頭に 1 行**。`/events` は 24 時間より長く残るので、`start` の
    # 直前に `shutdown` があるかで見分けられる (判定は判定表の phase23 の行と同じ関数)
    sr = silent_restarts(d)
    out.append("- 無言の再起動: " + silent_restart_text(sr))
    out.append("- 大きさ: " + size_report(path, d)[0])
    if d.get("dropped"):
        limit = d.get("limit_bytes") or DEFAULT_LIMIT_BYTES
        out.append(f"- **上限 {num(limit)} B を越えたので落とした部分**: {', '.join(d['dropped'])}")
    cut = truncated_parts(d)
    if cut:
        out.append("- **応答が 256 KiB で切れている部**: "
                   + "、".join(f"`{name}` ({num(shown)}"
                              + (f"/{num(count)}" if count and count != shown else "") + " 件)"
                              for name, shown, count in cut)
                   + " (top-level の `dropped` は**部ごと**落としたもの。部の中の打ち切りは"
                     "その部の `truncated` を見る)")
    out.append("")
    out.extend(emergency_flush_lines(d, sr))
    return out


def cgroup_mem_text(sysinfo):
    """cgroup のメモリ使用・回収不可・上限 (T43.0 / T44.9)。どれも無ければ空文字列。"""
    if not isinstance(sysinfo, dict):
        return ""
    usage = sysinfo.get("cgroup_usage_bytes")
    unreclaim = sysinfo.get("cgroup_unreclaimable_bytes")
    limit = sysinfo.get("cgroup_limit_bytes")
    if usage is None and unreclaim is None and limit is None:
        return ""
    if usage is not None:
        body = fmt_bytes(usage)
        if unreclaim is not None:
            body += f" (回収不可 {fmt_bytes(unreclaim)})"
    elif unreclaim is not None:
        body = f"回収不可 {fmt_bytes(unreclaim)}"
    else:
        body = "—"
    if limit is not None:
        body += f" / {fmt_bytes(limit)}"
    return f"、cgroup {body}"


def overall_lines(d, st, before, delta, reqs, secs, restarted):
    """「全体」の表 (要求・転送・接続・スレッド・断った数・キャッシュ・RSS)。"""
    out = []
    if restarted:
        out.append("**再起動をまたいでいるので、`/status` の通算 (要求・転送・名前解決・上限で断った) は"
                   "「起動から」の値** (引き算すると前の版のぶんを引いてしまう)。")
        out.append("")
    out.append("| 全体 | 値 |")
    out.append("|---|---|")
    out.append(f"| 要求 | {num(reqs)} ({reqs / secs:.3f} /s) |" if secs else f"| 要求 | {num(reqs)} |")
    out.append(f"| 転送 | {fmt_bytes(delta(['bytes_forwarded']))} |")
    out.append(f"| いまの接続 | {num(st.get('active_connections'))} / 上限 {num(st.get('max_conns'))}"
               f" (預かり所 {num(st.get('parked_connections'))}、うちトンネル {num(st.get('parked_tunnels'))}) |")
    out.append(f"| スレッド / fd | {num(st.get('live_threads'))} / {num(st.get('max_threads'))}"
               f" ・ {num(st.get('fds'))} / {num(st.get('max_fds'))} |")
    out.append(f"| 上限で断った / 追い出した | {num(delta(['rejected_overload']))}"
               f" / {num(delta(['evicted_idle']))} |")
    cache = st.get("cache") or {}
    sysinfo = cache.get("system") or {}
    mem = cache.get("memory") or {}
    mem_used = fmt_bytes(mem.get("used_bytes"))
    mem_limit = mem.get("limit_bytes")
    mem_text = (f"使用 {mem_used} / 上限 {fmt_bytes(mem_limit)}"
                if mem_limit is not None else f"使用 {mem_used}")
    out.append(f"| キャッシュ | 命中率 {hit_ratio_text(cache, st.get('uptime_secs'))} ({mem_text}) |")
    rss, rss_note, rss_sys = sysinfo.get("process_rss_bytes"), "", sysinfo
    if before:
        early_sys = (before.get("cache") or {}).get("system") or {}
        early = early_sys.get("process_rss_bytes")
        if early is not None:
            rss, rss_note, rss_sys = early, " (**RSS はスナップショットの前に取った `/status` の値**)", early_sys
    cg_text = cgroup_mem_text(rss_sys) or cgroup_mem_text(sysinfo)
    out.append(f"| RSS | {fmt_bytes(rss)}{cg_text}{rss_note} |")
    out.append("")
    return out


def cpu_lines(d, st, profile60=None):
    """「CPU」の表 (`/profile` と cgroup のどちらも無い版では空)。

    `profile60` は `--profile` で渡された `/profile?res=60` (末尾の `conn` 役の内訳の行の材料。T40.1)。
    """
    out = []
    # CPU (割り当てに対する使用率・絞られた周期の割合・上位スレッド・走れずに待った時間・`conn` 役の内訳)。
    # **どの源も無い版では表ごと出さない** (T15.0)
    prof = profile_totals(d)
    cg = (st.get("kernel") or {}).get("cgroup_cpu") or {}
    conn_row = conn_split_line(d, profile60)
    if prof or cg or conn_row:
        out.append("| CPU | 値 |")
        out.append("|---|---|")
        if prof:
            used = cores(prof["cpu_us"], prof["secs"])
            quota = cg.get("quota_cores")
            share = (f" / 割り当て {num(quota)} コア の **{used / quota * 100:.1f}%**"
                     if quota and used is not None else " (cgroup の割り当ては無い)")
            # **コアは 3 桁**。1 桁だと 0.006 コアも 0.04 コアも「0.0」に潰れる
            out.append(f"| 使用 | {'—' if used is None else f'{used:.3f}'} コア{share}"
                       f" (`/profile` {prof['samples']} 標本 × {prof['interval_secs']} 秒) |")
        split = user_kernel(prof, cg)
        if split:
            out.append(f"| ユーザー / カーネル | {split} |")
        periods = cg.get("nr_periods")
        if periods:
            since = cg.get("since_start") or {}
            sp, sth = since.get("nr_periods"), since.get("nr_throttled")
            extra = (f"、起動から {sth / sp * 100:.1f}% ({num(sth)}/{num(sp)})"
                     if sp else "")
            out.append(f"| 絞られた周期 | **{cg.get('nr_throttled', 0) / periods * 100:.1f}%** "
                       f"({num(cg.get('nr_throttled'))}/{num(periods)}){extra} |")
        elif cg:
            out.append(f"| 絞られた周期 | 絞られ {num(cg.get('nr_throttled'))} 回 "
                       "(**この版に分母 `nr_periods` が無い**ので割合は出せない) |")
        if prof and prof["top"]:
            roles = prof["roles"]
            shown = "、".join(
                f"`{t['comm']}` (tid {t['tid']}"
                + (f"、{roles[t['role']]}" if 0 <= t["role"] < len(roles) else "")
                + f"、{t['cpu_us'] / 1000:,.0f} ms、走行 {num(t['running'])} 標本)"
                for t in prof["top"][:3])
            out.append(f"| 上位スレッド | {shown} |")
        if prof and prof["run_delay_us"]:
            pairs = sorted(zip(prof["roles"], prof["run_delay_us"]), key=lambda kv: -kv[1])
            shown = "、".join(f"{r} {us / 1000:,.1f} ms" for r, us in pairs[:3] if us) or "—"
            out.append(f"| 走れずに待った (`run_delay_us`) | {shown} |")
        # `conn` 役の CPU の内訳 (T40.1)。`conn_split` の無い版 (0.39.11 より前) では行ごと出さない
        if conn_row:
            out.append(conn_row)
        out.append("")
    return out


def dns_lines(st, pst, prev, restarted, reqs):
    """「名前解決」の表。"""
    out = []
    dns = st.get("dns") or {}
    pdns = (pst.get("dns") or {}) if (prev and not restarted) else {}
    misses = dns.get("misses", 0) - pdns.get("misses", 0)
    ms_sum = dns.get("miss_ms_sum", 0.0) - pdns.get("miss_ms_sum", 0.0)
    out.append("| 名前解決 | 値 |")
    out.append("|---|---|")
    # 完了の定義の閾が 0.15 なので、2 桁だと 0.146 が「0.15」に丸まって判定を読み違える
    out.append(f"| ミス | {num(misses)} ({misses / reqs:.3f} /要求) |" if reqs
               else f"| ミス | {num(misses)} |")
    out.append(f"| ミス 1 回 | {ms_sum / misses:.1f} ms |" if misses else "| ミス 1 回 | — |")
    out.append(f"| 表 / warm / 引き直し | {num(dns.get('entries'))} / {num(dns.get('warm'))}"
               f" / {num(dns.get('refreshes', 0) - pdns.get('refreshes', 0))} |")
    out.append(f"| 負のキャッシュ命中 / 古い答えで代用 | {num(dns.get('negative_hits'))}"
               f" / {num(dns.get('stale_served'))} |")
    # ミスの種類別と引き直しの様子 (T15.0)。**どちらも起動からの通算**なので
    # `--prev` でも引き算しない (`expired` が主なら窓、`warm_stale` なら引き直しの詰まり)
    kinds = dns.get("misses_by_kind")
    if kinds:
        out.append("| ミスの種類別 (起動から) | "
                   + " / ".join(f"{k} {num(kinds.get(k, 0))}" for k in MISS_KINDS) + " |")
    if any(k in dns for k in ("refresh_failures", "refresh_late", "refresh_ms_max")):
        out.append(f"| 引き直しの失敗 / 遅れ / 最大 (起動から) | "
                   f"{num(dns.get('refresh_failures'))} 回 / {num(dns.get('refresh_late'))} 回"
                   f" / {num(dns.get('refresh_ms_max'))} ms |")
    out.append("")
    return out


def wait_lines(d):
    """「待ち」の表 (履歴の全標本の確立・`wait`・初バイト)。"""
    out = []
    hist = (d.get("history") or {})
    out.append("| 待ち (履歴の全標本) | 本数 | 平均 | p50 / p95 | 最大 |")
    out.append("|---|---|---|---|---|")
    # `wait` は**利用者が待つ時間** (`queue + client_read + dns + connect`。T15.0)。
    # `connect` は要求行を読んだ後からしか測らないので、次の完了の定義の基準線はこちら
    for label, prefix, res, last in (("CONNECT 確立 (直近 1 時間)", "connect", "5", None),
                                     ("CONNECT 確立 (直近 1 日)", "connect", "60", None),
                                     ("CONNECT 確立 (通算)", "connect", "3600", None),
                                     ("利用者が待つ `wait` (直近 1 日)", "wait", "60", None),
                                     ("forward 初バイト (直近 1 時間)", "forward", "5", None),
                                     ("forward 初バイト (通算)", "forward", "3600", None)):
        out.append(latency_line(label, hist.get(res) or {}, prefix, last))
    out.append("")
    return out



def _local_error_breakdown(errors):
    """`/errors` の `cause == "local"` (403 SSRF 遮断) をドメイン解決 / IP リテラル・非 Web ポート別に集計する (T52.0)。"""
    total = domain = domain_non_web = ip_lit = ip_non_web = 0
    for e in errors:
        if e.get("cause") != "local":
            continue
        rep = int(e.get("repeats") or 1)
        total += rep
        target = str(e.get("target") or "")
        host, port = target, ""
        if target.startswith("["):
            end = target.find("]")
            if end != -1:
                host = target[1:end]
                rest = target[end + 1:]
                port = rest[1:] if rest.startswith(":") else ""
        elif ":" in target:
            host, port = target.rsplit(":", 1)
        is_non_web = port not in ("80", "443")
        try:
            ipaddress.ip_address(host)
            ip_lit += rep
            if is_non_web:
                ip_non_web += rep
        except ValueError:
            domain += rep
            if is_non_web:
                domain_non_web += rep
    return total, domain, domain_non_web, ip_lit, ip_non_web


def error_lines(d, prev):
    """エラーの箇条書き (`/hosts` の差分か合計と、`/errors` の個票の頭 5 件)。"""
    out = []
    # エラーの合計は `/status` に無いので、`/hosts` (全ホスト) から出す。
    # **表ごとの合計は引き算しない** (切れた表どうしだと負になる。上の `error_delta` を見る)
    errors = part(d, "errors").get("errors") or []
    ed = error_delta(d, prev)
    where = "`/hosts` をホストの鍵で突き合わせた差分" if ed["windowed"] else "`/hosts` の合計"
    if ed["back"]:
        out.append(f"- エラー: **引き算できない** ({ed['back']} ホストで `/hosts` の通算が減っている"
                   f" — `.rrd` が作り直された疑い。`scripts/snapshot-diff.py` の「エラーの原因別」を見ること)"
                   f" / 個票 {records_count(errors)}")
    else:
        shown = " ".join(f"{CAUSE_NAMES[i]} {n}" for i, n in enumerate(ed["causes"]) if n) or "—"
        out.append(f"- エラー: {num(ed['total'])} 件 ({where}) / 原因 {shown}"
                   f" / 個票 {records_count(errors)}")
    if ed.get("readded"):
        out.append(f"  - 満杯の表から捨てられてから入れ直したホスト {ed['readded']} 件 (通算のエラーが"
                   "前より減った行) は差分から外した (作り直しではない。T39.4)")
    if ed["windowed"] and ed["gone"]:
        out.append(f"  - 後の `/hosts` から消えたホスト {ed['gone']} 件 (通算のエラー"
                   f" {ed['gone_errors']} 件) は差分から外した")
    if ed["truncated"]:
        pairs = "、".join(f"{num(s)}/{num(c)} 件" for s, c in zip(ed["shown"], ed["count"]))
        out.append(f"  - `/hosts` は **256 KiB で切れている** ({pairs}) ので、"
                   "下位のホストは前後で出入りする (合計どうしを引くと負になる)")
    loc_total, loc_dom, loc_dom_nw, loc_ip, loc_ip_nw = _local_error_breakdown(errors)
    if loc_total:
        out.append(f"  - local 403 内訳: {num(loc_total)} 件 "
                   f"(ドメイン解決 {num(loc_dom)} [非 Web ポート {num(loc_dom_nw)}]・"
                   f"IP リテラル {num(loc_ip)} [非 Web ポート {num(loc_ip_nw)}])")
    for e in errors[:5]:
        out.append(f"  - `{stamp(e.get('at'))}` {e.get('kind')} {e.get('target')} → {e.get('status')}"
                   f" ({e.get('cause')}、dns {e.get('dns_ms')} ms / connect {e.get('connect_ms')} ms、"
                   f"from {e.get('client')}){repeats_tail(e)}")
    out.append("")
    return out


def recent_lines(d):
    """閉じた接続 (`/recent`) の箇条書き。"""
    out = []
    rec = part(d, "recent")
    rows = rec.get("recent") or []
    out.append(f"- 閉じた接続 (`/recent`): 通算 {num(rec.get('recorded'))} 本 / 覚えている {len(rows)} 本"
               + ("" if not rec.get("truncated") else " (**応答は 256 KiB で切れている**)"))
    if rows:
        # **そろっている窓は「いちばん早く閉じた接続」から取得まで** (`at` の最小からではない)。
        # 応答が切れているとき残っているのは「最後に閉じた N 本」なので、`at` の最小で窓を
        # 切ると、その窓の中に**開始して窓の中で閉じなかった**接続が抜けたまま「全部」に見える。
        ends = [r.get("at", 0) + r.get("secs", 0) for r in rows if r.get("at")]
        if ends:
            out.append(f"  - そろっている窓: {stamp(min(ends))} → {stamp(d.get('taken_at'))}"
                       " (`min(at + secs)` から取得まで)"
                       + ("。**これより前に閉じた接続は応答から落ちている** "
                          "(`/recent?since=` を付けて取り直せば切れない)"
                          if rec.get("truncated") else ""))
        out.append("  - 閉じた理由: " + ", ".join(f"{k} {v}" for k, v in tally(rows, "reason").items()))
        out.append("  - 種類: " + ", ".join(f"{k} {v}" for k, v in tally(rows, "kind").items()))
        secs_all = [r.get("secs", 0) for r in rows]
        out.append(f"  - 寿命: 中央値 {statistics.median(secs_all):.0f} 秒 / 最大 {max(secs_all):,} 秒")
        up = sum(r.get("up", 0) for r in rows)
        down = sum(r.get("down", 0) for r in rows)
        out.append(f"  - バイト: 上り {fmt_bytes(up)} / 下り {fmt_bytes(down)}")
        top_clients = tally(rows, "client")
        out.append("  - 接続元: " + ", ".join(f"{k} {v}" for k, v in list(top_clients.items())[:5]))
        slow = sorted(rows, key=lambda r: -(r.get("ms", {}).get("connect", 0)))[:5]
        out.append("  - 確立の遅かった 5 本:")
        for r in slow:
            ms = r.get("ms", {})
            out.append(f"    - {r.get('target')} connect {ms.get('connect', 0)} ms"
                       f" / dns {ms.get('dns', 0)} ms ({r.get('reason')}、{r.get('secs')} 秒、"
                       f"{fmt_bytes(r.get('up', 0) + r.get('down', 0))})")
    out.append("")
    return out


def connection_lines(d):
    """いまの接続 (`/connections`) と動かないトンネル、`/log` の箇条書き。"""
    out = []
    conns = part(d, "connections").get("connections") or []
    out.append(f"- いまの接続 (`/connections`): {len(conns)} 本"
               + ((" / " + ", ".join(f"{k} {v}" for k, v in tally(conns, "state").items())) if conns else ""))
    # 動かないトンネル (T15.0 の証拠つき)。**閾は固定の 300 秒**なので見出しに書く
    stuck = idle_tunnels(conns)
    if stuck:
        spins = sum(c.get("spins") or 0 for c in stuck)
        half = sum(1 for c in stuck if c.get("half_closed"))
        out.append(f"  - **動かないトンネル (`idle_secs` ≥ {IDLE_TUNNEL_SECS} 秒)**: {len(stuck)} 本"
                   f" (半閉じ {half} 本、`spins` の合計 {num(spins)})")
        for c in stuck[:5]:
            out.append(f"    - `{c.get('target')}` {conn_evidence(c)}")
    log = part(d, "log").get("lines") or []
    out.append(f"- 警告と失敗 (`/log`): {len(log)} 行"
               + ((" / 直近 `" + (log[0].get("msg") or "")[:120] + "`") if log else ""))
    return out


def emit(lines):
    """節の関数が返した行を 1 行ずつ印字する。"""
    for line in lines:
        print(line)


def main(argv=None):
    p = argparse.ArgumentParser(description="/snapshot を 1 枚の要点に畳む")
    p.add_argument("snapshot", nargs="?")
    p.add_argument("--size-check", nargs="+", metavar="FILE",
                   help="スナップショットの大きさと上限に対する割合・部の truncated だけを 1 枚 1 行で並べる (T29.16)")
    p.add_argument("--prev", metavar="PREV.json", help="前回のスナップショット (通算の指標を差分にする)")
    # スナップショットを配ること自体が RSS を約 1.0 MB 押し上げるので、RSS だけはスナップショットの**前**に
    # 取った `/status` を使う (T15.0。ほかの通算は 1 秒差で意味が変わらない)
    p.add_argument("--status-before", metavar="STATUS.json",
                   help="スナップショットの前に取った /status (**RSS だけ**こちらの値を使う)")
    # `conn` 役の CPU の内訳 (T40.1) は、1 時間ぶんしか無いスナップショットの `/profile` の部より、24 時間ぶんの
    # `/profile?res=60` で読む (`snapshot-diff.py --profile` と同じファイル)
    p.add_argument("--profile", metavar="PROFILE60.json",
                   help="/profile?res=60 の応答 (スナップショットの隣の -profile_res_60.json)。CPU の表の conn 役の内訳の行の材料 "
                        "(無ければスナップショットの /profile の部で出す。T40.1)")
    args = p.parse_args(argv)
    if args.size_check:
        for path in args.size_check:
            try:
                snap = load(path)
            except (OSError, ValueError) as e:
                print(f"- `{path}`: 読めない ({e})")
                continue
            print(f"- `{path}`: " + size_report(path, snap)[0])
        return 0
    if not args.snapshot:
        p.error("スナップショット (SNAP.json) か --size-check が要る")
    d = load(args.snapshot)
    prev = load(args.prev) if args.prev else None
    before = load(args.status_before) if args.status_before else None
    profile60 = load(args.profile) if args.profile else None
    if "parts" not in d:
        print("(これは /snapshot の JSON ではない)")
        return 1

    st = part(d, "status")
    pst = part(prev, "status") if prev else {}
    window, restarted = "", False
    if prev:
        dt = (d.get("taken_at") or 0) - (prev.get("taken_at") or 0)
        restarted = restart_between(prev, d, dt)
        window = (f" (前回からの窓 {dt / 3600:.1f} 時間"
                  + ("、**再起動をまたいでいる**" if restarted else "") + ")")
    delta = status_delta(st, pst, prev, restarted)
    reqs = delta(["total_requests"])
    # 通算を引き算した窓は「取得から取得まで」、引かないなら「起動から」
    secs = ((d.get("taken_at", 0) - prev.get("taken_at", 0)) if (prev and not restarted)
            else (st.get("uptime_secs") or 0))
    # 節ごとに行の list を作って、作ったそばから印字する (T34.132 で割った。印字の順と文は割る前と同じ)
    emit(head_lines(d, st, args.snapshot, window))
    emit(overall_lines(d, st, before, delta, reqs, secs, restarted))
    emit(cpu_lines(d, st, profile60))
    emit(dns_lines(st, pst, prev, restarted, reqs))
    emit(wait_lines(d))
    emit(error_lines(d, prev))
    emit(recent_lines(d))
    emit(connection_lines(d))

    # T17.0c: `/events` の anomaly の種類別 件/時 と、接続元の見張り。
    # **どちらも部が無い版では出さない** (古いスナップショットもそのまま読める)
    rates = anomaly_rates(d)
    if rates is not None:
        print()
        print_anomalies(rates)
    watch = client_watch(d, prev)
    if watch is not None:
        print()
        print_client_watch(watch)
    return 0


if __name__ == "__main__":
    sys.exit(main())
