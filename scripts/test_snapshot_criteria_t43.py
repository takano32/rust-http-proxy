#!/usr/bin/env python3
"""判定表 T43 の試験。

    python3 -m unittest discover -s scripts        # リポジトリの根から
    cd scripts && python3 -m unittest              # scripts の中から

作り物は `scripts/_criteria_testing.py` にある (T38.6)。判定表 T43 が T41 から直したのは 5 行目 (`conn` 役の CPU) だけ (T43.2):

    Criteria43ConnSplit       作り物で、直に出した値段 (要求 1 本・中継 1 秒・空き 1 秒) と 3 段の判定、判定できずの形
    ConnSplitOfTheDeployed    0.41.2・0.42.0・0.43.1 の実物の材料 (下の 5 つ) で、行が出す数字と、行と前置きに書いた根拠
    DeployedConnSplit         手元に実物があるときだけ回る: 最小の形と実物で、行が 1 文字も違わない

**実物の材料** (いつも回る) は `scripts/testdata/deployed-<日付>-conn_split.json` の 5 つ:

    2026-12-07   0.41.2 の停止 (2026-12-07 06:29Z) の隣の `/profile?res=60` (起動からの 12.1 時間、725 標本)
    2026-12-09   0.41.2 の停止 (2026-12-09 10:24Z) の隣の `/profile?res=60` (24 時間、1,440 標本)。0.42.0 の締めの「前」
    2026-12-11   0.42.0 の 2026-12-11 10:30Z の `/profile?res=60` (24 時間、1,440 標本)。0.42.0 の締めの「後」
    2026-12-12   0.43.1 の 2026-12-12 19:05Z の `/profile?res=60` (24 時間、1,440 標本)。0.43.1 の 1 日目 (T44.10)
    2026-12-13   0.43.1 の 2026-12-13 19:06Z の `/profile?res=60` (24 時間、1,440 標本)。0.43.1 の 2 日目 (T44.10)

行が読むのは、`/profile?res=60` の標本ごとの時刻・要求の数・全体の `cpu_us`・connect の段の `relay` の `[数, 和 ms]`・`conn` 役と
`history` 役の `[cpu_us, 標本の数]`・`conn_split` と、頭の `interval_secs`・`cpu_source` と、スナップショットの `/history` の
名前解決の失敗の数 (`errors_by_cause` の `dns`) だけ。それだけを抜いた: `profile` は `/profile?res=60` の形のまま (`roles` は
`conn` と `history`、connect の段は `relay` だけ)、`history` は T40.4 の `deployed-<日付>-history_dns.json` と同じ形 (`t0`・
`interval_secs`・`dns` の並び。res=60 は `/profile` の窓とその前後 1 標本、res=3600 は最後の 72 標本)。スレッドの名前・状態の内訳・
ほかの段・接続元・宛先は入れていない。ほかに入っているのは、説明 (`what`)・元のスナップショットの時刻 (`snapshot`)・版 (`version`)
の 3 つの文字列だけ。手元に実物 (リポジトリの `status/`。リポジトリには入れない) があれば、`DeployedConnSplit` が、最小の形と
実物で行が 1 文字も違わないことを見る。
"""

import json
import math
import os
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from _criteria_testing import (  # noqa: E402
    A,
    B,
    DEPLOYED,
    build,
    read,
    run,
    sc,
    sd,
)

import criteria.rules as rules  # noqa: E402

DATA = os.path.join(os.path.dirname(os.path.abspath(__file__)), "testdata")
# 実物の材料の日付と、元のスナップショットの時刻 (手元の `status/tokyo/` の名前の頭)
DAYS = {"2026-12-07": "2026-12-07T062919Z-shutdown", "2026-12-09": "2026-12-09T102425Z-shutdown",
        "2026-12-11": "2026-12-11T103049Z", "2026-12-12": "2026-12-12T190546Z",
        "2026-12-13": "2026-12-13T190618Z"}
VERSIONS = {"2026-12-07": "0.41.2+8b187920", "2026-12-09": "0.41.2+8b187920", "2026-12-11": "0.42.0+25036b22",
            "2026-12-12": "0.43.1+ca688cb8", "2026-12-13": "0.43.1+ca688cb8"}
MATERIAL_WHAT = ("`/profile?res=60` の `conn_split` の行 (T43.2) が読む数字だけを、`/profile?res=60` とその隣のスナップショットの "
                 "`/history` から抜いたもの。中身と使い方は `scripts/test_snapshot_criteria_t43.py` の頭に書いてある")


def material(day):
    return read(os.path.join(DATA, "deployed-%s-conn_split.json" % day))


def small_snapshot(day):
    """実物の材料から、行が読む最小のスナップショット (`profile_res_60` と `history`) を組む。"""
    m = material(day)
    history = {res: {"interval_secs": h["interval_secs"], "causes": ["dns"], "keys": ["t", "errors_by_cause"],
                     "samples": [[h["t0"] + h["interval_secs"] * i, [v]] for i, v in enumerate(h["dns"])]}
               for res, h in m["history"].items()}
    return {"profile_res_60": m["profile"], "history": history}


def t43(c, **th):
    return sc._t43_conn_split(c, dict(sc.T43_TH, **th))


class Criteria43ConnSplit(unittest.TestCase):
    """`--criteria T43` (T43.2): `conn` 役の CPU を、`conn_split` で直に出した値段で前の版と比べる。"""

    T0 = 1_800_000_000  # 時間の境目

    def profile(self, hours=24, req=30, rq=1500, rl=6000, idle=12000, relay_ms=60_000, ruler=6000,
                source="schedstat", split=True, later=None):
        """`/profile?res=60` の作り物。1 分あたり: 要求 `req` 本、`conn_split` の要求・中継・空き `rq`・`rl`・`idle` us、
        閉じたトンネルの中継 `relay_ms` ms、`history` 役 (物差し) `ruler` us (標本 60 = 1 秒あたり `ruler / 60` us)。
        `later` は `(時間, 倍)` で、その時間から後の `conn_split` を倍にする (1 枚の中のぶれを作る)。"""
        rows = []
        for i in range(int(hours * 60)):
            k = later[1] if later and i >= later[0] * 60 else 1.0
            cs = [rq * k, rl * k, idle * k]
            row = [self.T0 + 60 * i, req, sum(cs) + 20_000, [[req, relay_ms]], [[sum(cs), 600], [ruler, 60]]]
            rows.append(row + [cs] if split else row)
        keys = ["t", "requests", "cpu_us", "connect", "threads"] + (["conn_split"] if split else [])
        p = {"interval_secs": 60, "stages": {"connect": ["relay"]}, "roles": ["conn", "history"], "keys": keys,
             "samples": rows}
        if source is not None:
            p["cpu_source"] = source
        return p

    def snap(self, p, fails_per_hour=180, hours=None):
        """`/profile?res=60` を付けたスナップショット。`/history?res=3600` は窓を覆い、名前解決の失敗は 1 時間 `fails_per_hour` 本。"""
        hours = hours or len(p["samples"]) // 60
        h = {"interval_secs": 3600, "causes": ["dns"], "keys": ["t", "errors_by_cause"],
             "samples": [[self.T0 + 3600 * i, [fails_per_hour]] for i in range(hours)]}
        return {"profile_res_60": p, "history": {"3600": h}}

    def pair(self, before=None, after=None, **kw):
        return {"a": self.snap(self.profile(**(before or {}))), "b": self.snap(self.profile(**(after or {})), **kw)}

    def test_T43_replaces_only_the_fifth_row_of_T41(self):
        t41, t43_rules = sd.RULES["T41"], sd.RULES["T43"]
        self.assertEqual(len(t43_rules), 27)
        self.assertEqual([i for i in range(27) if t41[i] is not t43_rules[i]], [4])
        self.assertIs(t43_rules[4], sc._t43_conn_split)
        self.assertIs(t41[4], sc._t41_conn_priced)
        self.assertEqual(sc.RULES["T43"], rules.replaced(sc.RULES["T41"], rules.T43_REPLACED))
        self.assertEqual(sorted(rules.T43_REPLACED), [5])
        # 閾は T41 に帯の上の端を 1 つ足しただけ (下の端は T36 からの `conn_per_resolved_factor`)
        self.assertEqual(sc.T43_TH, dict(sc.T41_TH, conn_split_band_max=1.3))
        self.assertEqual(sc.T43_TH["conn_per_resolved_factor"], 1.1)
        self.assertEqual(sc.criteria_name("T43"), "T43")
        self.assertIn("T43", sc.INTRO)
        self.assertIn("T43", sd.CRITERIA)

    def test_the_same_prices_are_met_at_1_000(self):
        row = t43(self.pair())
        self.assertEqual(row[3], sd.MET, row)
        # 要求 1 本 = 1,500 × 60 ÷ (1,800 − 180)、中継 1 秒 = 6,000 ÷ 60、空き 1 秒 = 12,000 ÷ 60
        self.assertTrue(row[2].startswith(
            "**1.000** 倍 (前の機械の値段に直した。前の仕事で 1.00・後の仕事で 1.00)。値段: 要求 1 本 55.6 → 55.6 us (1.00 倍)・"
            "中継 1 秒 100.0 → 100.0 us (1.00 倍)・空き 1 秒 200.0 → 200.0 us (1.00 倍)。仕事: 名前解決に成功した要求 38,880 → 38,880 本、"
            "中継 86,400 → 86,400 秒、窓 24.0 → 24.0 時間。1 枚の中のぶれ (前と後の 1 枚をそれぞれ前半と後半・1 時間おきに値付けし合った比) は"
            "最大 1.00 倍。表示だけ: T41 の読み方 (回帰で値付けし合う) "), row[2])
        self.assertIn("前: `--profile` 24.0 時間、要求 43,200 本のうち名前解決の失敗 4,320 本、`conn_split` 要求 2.16・中継 8.64・空き 17.28 秒",
                      row[4])

    def test_more_requests_and_tunnels_at_the_same_prices_are_met(self):
        # 量が増えても値段が同じなら 1.00 倍。空きは秒で割るので、量で動かない
        row = t43(self.pair(after={"req": 60, "rq": 3000, "rl": 12000, "relay_ms": 120_000}, fails_per_hour=360))
        self.assertEqual(row[3], sd.MET, row)
        self.assertTrue(row[2].startswith("**1.000** 倍"), row[2])
        self.assertIn("仕事: 名前解決に成功した要求 38,880 → 77,760 本、中継 86,400 → 172,800 秒", row[2])

    def test_the_three_steps_of_the_verdict(self):
        # 3 つの値段が同じ倍なら、その倍がそのまま比になる (前の仕事で・後の仕事で も同じ)
        for k, verdict in ((1.09, sd.MET), (1.1, sd.UNKNOWN), (1.3, sd.UNKNOWN), (1.31, sd.MISSED)):
            with self.subTest(k=k):
                row = t43(self.pair(after={"rq": 1500 * k, "rl": 6000 * k, "idle": 12000 * k}))
                self.assertEqual(row[3], verdict, row)
                self.assertTrue(row[2].startswith(f"**{k:.3f}** 倍"), row[2])
        inside = t43(self.pair(after={"rq": 1800, "rl": 7200, "idle": 14400}))
        self.assertTrue(inside[4].startswith("直に出した値段で値付けし合った比 1.200 倍は 1.1 倍以上だが、同じ版の日ごとのぶれの帯 "
                                             "(1.1〜1.3 倍。T43.2) の内。" + sc.SPLIT_DAY_EVIDENCE), inside[4])
        missed = t43(self.pair(after={"rq": 2250, "rl": 9000, "idle": 18000}))
        self.assertEqual(missed[3], sd.MISSED)
        self.assertTrue(missed[4].startswith("直に出した値段で値付けし合った比 1.500 倍は、同じ版の日ごとのぶれの帯 (1.1〜1.3 倍。T43.2) も、"
                                             "1 枚の中のぶれ (最大 1.00 倍) も越えている。"), missed[4])

    def test_one_price_weighs_by_its_share_of_the_work(self):
        # 要求 1 本の値段だけ 2 倍: 要求の分は conn_split の 1,500 / 19,500 なので、比は 1 + 1,500 / 19,500 = 1.077 倍
        row = t43(self.pair(after={"rq": 3000}))
        self.assertEqual(row[3], sd.MET, row)
        self.assertTrue(row[2].startswith("**1.077** 倍"), row[2])
        self.assertIn("要求 1 本 55.6 → 111.1 us (2.00 倍)・中継 1 秒 100.0 → 100.0 us (1.00 倍)", row[2])
        # 中継 1 秒の値段が 1.5 倍なら 1 + 0.5 × 6,000 / 19,500 = 1.154 倍で、帯の内
        self.assertTrue(t43(self.pair(after={"rl": 9000}))[2].startswith("**1.154** 倍"))

    def test_the_machine_ruler_divides_before_comparing(self):
        # 3 つの値段も物差しも 1.5 倍: 機械が遅くなった形で、前の機械の値段に直すと 1.00 倍
        row = t43(self.pair(after={"rq": 2250, "rl": 9000, "idle": 18000, "ruler": 9000}))
        self.assertEqual(row[3], sd.MET, row)
        self.assertTrue(row[2].startswith("**1.000** 倍"), row[2])
        self.assertIn("機械の速さの物差し (`history` 役の CPU ÷ その役の標本の数) は前 100.0 → 後 150.0 us/秒 (1.50 倍)", row[4])

    def test_beyond_the_band_but_inside_the_spread_of_one_sheet_cannot_be_judged(self):
        # 後の 1 枚の後半だけ値段が 2 倍 (平均 1.5 倍): 前半と後半を値付けし合うと 2.00 倍で、1.5 倍はその内
        row = t43(self.pair(after={"later": (12, 2.0)}))
        self.assertEqual(row[3], sd.UNKNOWN, row)
        self.assertTrue(row[2].startswith("**1.500** 倍"), row[2])
        self.assertIn("1 枚の中のぶれ (前と後の 1 枚をそれぞれ前半と後半・1 時間おきに値付けし合った比) は最大 2.00 倍。", row[2])
        self.assertTrue(row[4].startswith("直に出した値段で値付けし合った比 1.500 倍は同じ版の日ごとのぶれの帯 (1.1〜1.3 倍) を越えているが、"
                                          "1 枚の中のぶれ (最大 2.00 倍) の内なので届かずにしない。"), row[4])

    def test_split_index_prices_the_work_of_both_sides(self):
        b = {"us": [100, 300, 600], "work": [10, 3, 6]}
        a = {"us": [400, 300, 600], "work": [20, 3, 6]}
        g, on_b, on_a, pb, pa = sc.split_index(b, a)
        self.assertEqual((pb, pa), ([10, 100, 100], [20, 100, 100]))
        # 前の仕事を後の値段で: (200 + 300 + 600) / 1,000、後の仕事を前の値段で: 1,300 / (200 + 300 + 600)
        self.assertAlmostEqual(on_b, 1.1)
        self.assertAlmostEqual(on_a, 1300 / 1100)
        self.assertAlmostEqual(g, math.sqrt(1.1 * 1300 / 1100))
        # 仕事も CPU も 0 の値段 (中継が無い日) は外す。CPU があるのに仕事が 0 なら値段が出ない
        self.assertAlmostEqual(sc.split_index({"us": [100, 0, 600], "work": [10, 0, 6]},
                                              {"us": [200, 0, 600], "work": [10, 0, 6]})[0], math.sqrt(800 / 700 * 800 / 700))
        self.assertIsNone(sc.split_index({"us": [100, 50, 600], "work": [10, 0, 6]}, {"us": [100, 50, 600], "work": [10, 1, 6]}))

    def test_a_side_not_counted_by_schedstat_cannot_be_judged_and_shows_T41_for_reference(self):
        for before, after, why in (("stat", "schedstat", "前の `/profile` の `cpu_source` が `\"stat\"`"),
                                   ("schedstat", None, "後の `/profile` の `cpu_source` が `\"stat\"` (欄が無ければ stat)")):
            with self.subTest(before=before, after=after):
                c = self.pair(before={"source": before}, after={"source": after})
                row = t43(c)
                self.assertEqual(row[3], sd.UNKNOWN, row)
                self.assertTrue(row[4].startswith(why), row[4])
                self.assertIn("数字は T41 の読み方 (要求と中継の時間の回帰で値付けし合う) の参考 (T41 の行は「判定できず」)。", row[4])
                old = sc._t41_conn_priced(c, sc.T41_TH)
                self.assertEqual(row[2], "参考 (T41 の読み方): " + old[2].replace("参考: ", "", 1))

    def test_without_conn_split_it_cannot_be_judged(self):
        c = self.pair(after={"split": False})
        row = t43(c)
        self.assertEqual(row[3], sd.UNKNOWN, row)
        self.assertTrue(row[4].startswith("後の `/profile` に `conn_split` が無い。"), row[4])
        self.assertTrue(row[2].startswith("参考 (T41 の読み方): "), row[2])

    def test_a_window_not_covered_by_the_history_cannot_be_judged(self):
        # 後の `/history` が窓の頭の 12 時間しか無い: 名前解決の失敗を残りの 12 時間は 0 本と数えてしまうので、比を出さない (T40.5)
        c = {"a": self.snap(self.profile()), "b": self.snap(self.profile(), hours=12)}
        row = t43(c)
        self.assertEqual(row[3], sd.UNKNOWN, row)
        self.assertEqual(row[2], "—")
        self.assertEqual(row[4], sc.window_mismatch(c, sc.T43_TH))
        self.assertTrue(row[4].startswith("材料の窓が合っていない (T40.5): 後の `/profile?res=60` の窓"), row[4])

    def test_a_short_profile_cannot_be_judged(self):
        row = t43({"a": self.snap(self.profile(hours=6)), "b": self.snap(self.profile())})
        self.assertEqual((row[2], row[3]), ("—", sd.UNKNOWN))
        self.assertIn("前の `/profile` が 6.0 時間", row[4])

    def test_the_intro_and_the_row_say_the_same_evidence(self):
        intro = sc.INTRO["T43"]
        self.assertIn("直したのは 5 行目の `conn` 役の CPU だけです (T43.2)。", intro)
        self.assertIn(sc.SPLIT_DAY_EVIDENCE, intro)
        self.assertIn(sc.SPLIT_IDLE_EVIDENCE, intro)
        self.assertIn("ほかの 26 行は T41 と同じです。", intro)
        row = t43(self.pair())
        self.assertTrue(row[4].endswith(sc.SPLIT_IDLE_EVIDENCE + "ので、空きは時間で払う分として秒で割る"), row[4])

    def test_the_other_26_rows_are_the_same_as_T41(self):
        d41 = build([A, B, "--criteria", "T41", "--no-dns"])["criteria"]
        d43 = build([A, B, "--criteria", "T43", "--no-dns"])["criteria"]
        self.assertEqual((d41["name"], d43["name"]), ("T41", "T43"))
        self.assertEqual(len(d43["rows"]), 27)
        self.assertEqual([i for i in range(27) if d41["rows"][i] != d43["rows"][i]], [4])
        # 架空の 2 枚は `/profile?res=60` を渡していないので、5 行目は T41 と同じ理由で判定できず
        self.assertEqual(d43["rows"][4][2:], d41["rows"][4][2:])
        self.assertEqual(d43["tally"], d41["tally"])
        out = run([A, B, "--criteria", "T43", "--no-dns"])
        self.assertIn("## 9. 完了の定義に対する判定 (`--criteria T43`)\n\n" + sc.INTRO["T43"] + "\n\n| 完了の定義 |", out)


class ConnSplitOfTheDeployed(unittest.TestCase):
    """0.41.2 の 2 日・0.42.0 の 1 日・0.43.1 の 2 日の実物の材料 (`deployed-<日付>-conn_split.json`) で、行が出す数字と根拠 (T43.2・T44.10)。"""

    @classmethod
    def setUpClass(cls):
        cls.snaps = {day: small_snapshot(day) for day in DAYS}

    def c(self, before, after):
        return {"a": self.snaps[before], "b": self.snaps[after]}

    def test_the_material_holds_only_counts_and_three_plain_strings(self):
        for day, stamp in DAYS.items():
            with self.subTest(day=day):
                m = material(day)
                self.assertEqual(sorted(m), ["history", "profile", "snapshot", "version", "what"])
                self.assertEqual((m["what"], m["snapshot"], m["version"]), (MATERIAL_WHAT, stamp[:18], VERSIONS[day]))
                p = m["profile"]
                self.assertEqual(sorted(p), ["conn_split", "cpu_source", "interval_secs", "keys", "roles", "samples", "stages"])
                self.assertEqual((p["cpu_source"], p["roles"], p["stages"], p["conn_split"]),
                                 ("schedstat", ["conn", "history"], {"connect": ["relay"]}, ["request", "relay", "idle"]))
                self.assertEqual(p["keys"], ["t", "requests", "cpu_us", "connect", "threads", "conn_split"])
                self.assertEqual(len(p["samples"]), 725 if day == "2026-12-07" else 1440)

                def numbers(x):
                    return all(numbers(y) for y in x) if isinstance(x, list) else isinstance(x, (int, float))
                self.assertTrue(all(numbers(r) for r in p["samples"]))
                self.assertEqual(sorted(m["history"]), ["3600", "60"])
                self.assertTrue(all(sorted(h) == ["dns", "interval_secs", "t0"] and numbers(h["dns"]) for h in m["history"].values()))

    def test_the_closeout_of_0_42_0_is_met(self):
        row = t43(self.c("2026-12-09", "2026-12-11"))
        self.assertEqual(row[3], sd.MET, row)
        self.assertTrue(row[2].startswith(
            "**1.020** 倍 (前の機械の値段に直した。前の仕事で 1.02・後の仕事で 1.03)。値段: 要求 1 本 50.8 → 45.2 us (0.89 倍)・"
            "中継 1 秒 138.5 → 146.5 us (1.06 倍)・空き 1 秒 241.9 → 235.7 us (0.97 倍)。仕事: 名前解決に成功した要求 45,626 → 40,684 本、"
            "中継 197,225 → 294,631 秒、窓 24.0 → 24.0 時間。1 枚の中のぶれ (前と後の 1 枚をそれぞれ前半と後半・1 時間おきに値付けし合った比) は"
            "最大 1.23 倍。表示だけ: T41 の読み方 (回帰で値付けし合う) 1.167 倍 (判定できず)、値段 (要求 1 本 + 中継 1 秒) "
            "前 724 + 80.5 us (決定係数 0.96)、後 727 + 129.9 us (0.58)"), row[2])
        self.assertIn("機械の速さの物差し (`history` 役の CPU ÷ その役の標本の数) は前 98.7 → 後 105.0 us/秒 (1.06 倍)", row[4])
        # 同じ材料の T41 の行は 1.167 倍の判定できず (0.42.0 の締めで出たもの)
        old = sc._t41_conn_priced(self.c("2026-12-09", "2026-12-11"), sc.T41_TH)
        self.assertEqual(old[3], sd.UNKNOWN)
        self.assertTrue(old[2].startswith("**1.167** 倍"), old[2])

    def test_the_two_days_of_the_same_version_are_the_evidence_of_the_band(self):
        # 同じ版 0.41.2 の別の日 (12-07 の停止の前の 12 時間と 12-09 の停止の前の 24 時間): 0.79 倍、入れ替えると 1.26 倍で帯の内。
        # T41 の読み方は 0.58 倍・1.71 倍で、入れ替えた向きは届かず
        rows = {(b, a): t43(self.c(b, a)) for b, a in (("2026-12-07", "2026-12-09"), ("2026-12-09", "2026-12-07"))}
        got = {k: (float(r[2][2:7]), r[3]) for k, r in rows.items()}
        self.assertEqual(got, {("2026-12-07", "2026-12-09"): (0.793, sd.MET), ("2026-12-09", "2026-12-07"): (1.262, sd.UNKNOWN)})
        old = {k: sc._t41_conn_priced(self.c(*k), sc.T41_TH) for k in rows}
        self.assertEqual({k: (float(r[2][2:7]), r[3]) for k, r in old.items()},
                         {("2026-12-07", "2026-12-09"): (0.584, sd.MET), ("2026-12-09", "2026-12-07"): (1.712, sd.MISSED)})
        self.assertIn("を比べると 0.79 倍、前と後を入れ替えると 1.26 倍だった (T41 の読み方では 0.58 倍・1.71 倍)。", sc.SPLIT_DAY_EVIDENCE)
        # 帯の上の端 1.3 倍は、同じ版の別の日の外れ 1.26 倍の外
        self.assertGreater(sc.T43_TH["conn_split_band_max"], 1.262)

    def test_the_two_days_of_0_43_1_are_met_in_both_directions(self):
        # T44.10: 同じ版 0.43.1 の連続する 2 日 (12-12 と 12-13 の各 24 時間): Day1→Day2 は 0.961 倍、
        # Day2→Day1 は 1.041 倍で、どちら向きも 1.1 倍未満の「満たした」
        rows = {(b, a): t43(self.c(b, a)) for b, a in (("2026-12-12", "2026-12-13"), ("2026-12-13", "2026-12-12"))}
        got = {k: (float(r[2][2:7]), r[3]) for k, r in rows.items()}
        self.assertEqual(got, {("2026-12-12", "2026-12-13"): (0.961, sd.MET),
                               ("2026-12-13", "2026-12-12"): (1.041, sd.MET)})

    def test_the_idle_share_is_steady_per_second_and_not_per_request(self):
        per_sec, per_req = {}, {}
        for day, s in self.snaps.items():
            p = s["profile_res_60"]
            w = sc.split_work(sc.split_rows(p)[0], s, 60)
            per_sec[day] = w["us"][2] / w["work"][2]
            per_req[day] = w["us"][2] / w["work"][0]
        self.assertEqual({d: round(v) for d, v in per_sec.items()},
                         {"2026-12-07": 254, "2026-12-09": 242, "2026-12-11": 251, "2026-12-12": 231, "2026-12-13": 204})
        self.assertEqual({d: round(v) for d, v in per_req.items()},
                         {"2026-12-07": 880, "2026-12-09": 458, "2026-12-11": 532, "2026-12-12": 507, "2026-12-13": 587})
        self.assertIn("1 秒あたり 236〜254 us とそろい", sc.SPLIT_IDLE_EVIDENCE)
        self.assertIn("名前解決に成功した要求 1 本あたりでは 452〜880 us", sc.SPLIT_IDLE_EVIDENCE)

    def test_the_spread_of_one_sheet(self):
        # 1 枚を前半と後半・1 時間おきに割った比。1 枚の中のぶれの内の判定できずは、このいちばん大きい外れで決まる
        got = {day: [round(x, 3) for x in sc.split_spread(sc.split_rows(s["profile_res_60"])[0], s, 60)]
               for day, s in self.snaps.items()}
        self.assertEqual(got, {"2026-12-07": [0.784, 1.029], "2026-12-09": [0.874, 0.811], "2026-12-11": [1.095, 1.117],
                               "2026-12-12": [1.051, 1.073], "2026-12-13": [1.172, 1.115]})


REAL = {day: (os.path.join(DEPLOYED, "tokyo", stamp + "-snapshot.json"),
              os.path.join(DEPLOYED, "tokyo", stamp + "-profile_res_60.json")) for day, stamp in DAYS.items()}


@unittest.skipUnless(all(os.path.isfile(p) for pair in REAL.values() for p in pair), "tokyo の実データが無い")
class DeployedConnSplit(unittest.TestCase):
    """手元に実物のスナップショットと `/profile?res=60` があるときだけ回る: 最小の形と実物で、行が 1 文字も違わない。"""

    @classmethod
    def setUpClass(cls):
        cls.real = {day: dict(sd.load_source(snap, False), profile_res_60=read(profile))
                    for day, (snap, profile) in REAL.items()}
        cls.small = {day: small_snapshot(day) for day in DAYS}

    def test_the_rows_from_the_small_material_are_the_rows_from_the_real_snapshots(self):
        for b, a in (("2026-12-09", "2026-12-11"), ("2026-12-07", "2026-12-09"), ("2026-12-09", "2026-12-07"),
                     ("2026-12-12", "2026-12-13"), ("2026-12-13", "2026-12-12")):
            with self.subTest(before=b, after=a):
                real = {"a": self.real[b], "b": self.real[a]}
                small = {"a": self.small[b], "b": self.small[a]}
                self.assertEqual(t43(small), t43(real))
                self.assertEqual(sc._t41_conn_priced(small, sc.T41_TH), sc._t41_conn_priced(real, sc.T41_TH))

    def test_the_tool_prints_the_same_row_for_the_closeout(self):
        b, a = REAL["2026-12-09"], REAL["2026-12-11"]
        d = build([b[0], a[0], "--criteria", "T43", "--no-dns", "--profile-before", b[1], "--profile", a[1]])["criteria"]
        self.assertEqual(tuple(d["rows"][4]), t43({"a": self.small["2026-12-09"], "b": self.small["2026-12-11"]}))
        self.assertEqual(d["rows"][4][3], sd.MET)


if __name__ == "__main__":
    unittest.main()


class TestT45RelayBytesNote(unittest.TestCase):
    """T45.3: 判定表 T43 の 5 行目の表示だけ備考に転送量と中継 CPU/MiB が出る。"""

    def test_window_bytes_and_relay_bytes_text(self):
        from criteria.t43 import relay_bytes_text, window_bytes

        snap = {
            "history": {
                "60": {
                    "keys": ["t", "bytes"],
                    "samples": [
                        [1000, 10 * 1024 * 1024],
                        [1060, 20 * 1024 * 1024],
                    ],
                }
            }
        }
        rows = [(1000, 1, [0, 0, 0], 1.0), (1060, 1, [0, 0, 0], 1.0)]
        got = window_bytes(snap, rows, 60)
        self.assertEqual(got, 30 * 1024 * 1024)
        # bytes 欄が無い古い材料では None を返し備考を省く
        self.assertIsNone(window_bytes({"history": {"60": {"keys": ["t"], "samples": [[1000]]}}}, rows, 60))
        self.assertEqual(relay_bytes_text(None, got, 1000, 1000, 1.0), "")

        # 転送量 3 倍・中継 CPU 1.5 倍なら us/MiB は 0.50 倍と出る
        txt = relay_bytes_text(10 * 1024 * 1024, 30 * 1024 * 1024, 10_000, 15_000, 1.0)
        self.assertIn("転送量", txt)
        self.assertIn("3.00 倍", txt)
        self.assertIn("us/MiB", txt)
        self.assertIn("0.50 倍", txt)
