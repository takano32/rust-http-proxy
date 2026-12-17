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

import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import _snapshot_diff_data as _sdd  # noqa: E402
globals().update({k: v for k, v in vars(_sdd).items() if not k.startswith('__')})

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
