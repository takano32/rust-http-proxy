#!/usr/bin/env python3
"""判定表 T41 の試験。

    python3 -m unittest discover -s scripts        # リポジトリの根から
    cd scripts && python3 -m unittest              # scripts の中から

作り物は `scripts/_criteria_testing.py` にある (T38.6)。判定表 T41 が T40 から直した行と、試験の組:

    Criteria41IdleTimed       25 行目 (暇なときの費用) を、時間で決まる裏の役割だけで読むこと (T41.0)。作り物
    IdleCostOfTheDeployed     同じ版の 2 日と 0.40.0 の締めの実物の材料で、同じ行が出す数字と、役割の分け方の根拠
    DeployedIdleCost          手元に実物があるときだけ回る

**実物の材料** (いつも回る) は `scripts/testdata/` の 3 つ:

    deployed-2026-11-24-profile_res_60.anon.json   0.39.13 の `/profile?res=60` の 24 時間 (T40.4 で入れた匿名の写し)
    deployed-2026-11-26-profile_res_60.anon.json   0.39.13 のもう 1 日 (T40.1 で入れた匿名の写し)。0.40.0 の締めの「前」
    deployed-2026-11-28-profile_hourly.json        0.40.0 の締めの「後」の `/profile?res=60` (2026-11-28、1,440 標本) を、
                                                   窓の頭から 1 時間ずつ 24 に束ねたもの (T41.0)

暇なときの費用の行は、`/profile` の役割ごとの `cpu_us`・標本の数・要求の数・全体の `cpu_us` を、窓の全体で足してから読む
(足す前の 1 分ごとの並びは使わない)。それで 0.40.0 の締めの「後」は、1 時間ずつ束ねた和 (`interval_secs` 3600 の 24 標本。
窓の長さは 1,440 × 60 秒と同じ 86,400 秒) だけを入れた。役割ごとは `[cpu_us, 標本の数]` の 2 つで、状態の内訳・
`threads_top` (スレッドの名前)・段の時間は入れていない。ほかに入っているのは、説明 (`what`)・元のスナップショットの時刻
(`snapshot`)・版 (`version`) の 3 つの文字列だけ。手元に実物の `/profile?res=60` (リポジトリの `status/`。リポジトリには入れない)
があれば、`DeployedIdleCost` が、束ねた写しと実物で行が 1 文字も違わないことを見る。
"""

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
# 0.40.0 の締めの「後」の `/profile?res=60` を 1 時間ずつ束ねた写し (T41.0)
HOURLY_1128 = os.path.join(DATA, "deployed-2026-11-28-profile_hourly.json")
HOURLY_WHAT = ("`/profile?res=60` の 24 時間ぶん (1,440 標本) を、1 時間ずつ束ねて、役割ごとの `cpu_us` と標本の数・要求の数・"
               "全体の `cpu_us` だけを残したもの (T41.0)。中身と使い方は `scripts/test_snapshot_criteria_t41.py` の頭に書いてある")
ROLES = ["accept", "conn", "idle-watch", "dns-refresh", "history", "persist", "cache-probe", "profile-sample", "other"]


def day_profile(day):
    """0.39.13 のその日の `/profile?res=60` の匿名の写し (T40.1・T40.4 で入れたもの)。"""
    return read(os.path.join(DATA, "deployed-%s-profile_res_60.anon.json" % day))


def c_of(pa, pb):
    """`/profile?res=60` だけを付けた最小のスナップショット 2 枚 (暇なときの費用の行はスナップショットの側を読まない)。"""
    return {"a": {"profile_res_60": pa}, "b": {"profile_res_60": pb}}


def t41(c):
    return sc._t41_idle_cost(c, sc.T41_TH)


def t36(c):
    return sc._t36_idle_cost(c, sc.T40_TH)


class Criteria41IdleTimed(unittest.TestCase):
    """`--criteria T41` (T41.0): 暇なときの費用を、時間で決まる裏の役割 (`history`・`persist`・`cache-probe`・`other`) だけで読む。"""

    T0 = 1_800_000_000

    def profile(self, timed=1.0, rest=1.0, volume=1.0, hours=24, roles=ROLES, extra=None):
        """`/profile?res=60` の作り物。1 分あたりの役割ごとの CPU (us): `history` 6,000 × `timed`、ほかの時間で決まる役割
        (`persist` 800・`cache-probe` 3,000・`other` 1,500) × `timed` × `rest`、量で動く役割 (`idle-watch` 2,000・`dns-refresh`
        1,000・`profile-sample` 5,000) と役割に振れない分 (10,000) × `volume`、`conn` 3,000 × `volume`・`accept` 500。
        物差し (`history` の us/秒) は 100 × `timed`。`extra` は `{役割: 1 分の us}` で足す役割 (表に無い役割)。"""
        base = {"accept": 500, "conn": 3000 * volume, "idle-watch": 2000 * volume, "dns-refresh": 1000 * volume,
                "history": 6000 * timed, "persist": 800 * timed * rest, "cache-probe": 3000 * timed * rest,
                "profile-sample": 5000 * volume, "other": 1500 * timed * rest}
        base.update(extra or {})
        names = list(roles) + [r for r in (extra or {}) if r not in roles]
        rows = []
        for i in range(int(hours * 60)):
            threads = [[base[r], 60, []] for r in names]
            cpu = sum(base[r] for r in names) + 10000 * volume
            rows.append([self.T0 + 60 * i, round(30 * volume), cpu, threads])
        return {"interval_secs": 60, "keys": ["t", "requests", "cpu_us", "threads"], "roles": names, "samples": rows}

    def test_T41_replaces_only_the_idle_cost_row_of_T40(self):
        t40, t41_rules = sd.RULES["T40"], sd.RULES["T41"]
        self.assertEqual(len(t40), len(t41_rules))
        self.assertEqual([i for i in range(len(t40)) if t40[i] is not t41_rules[i]], [24])
        self.assertIs(t41_rules[24], sc._t41_idle_cost)
        self.assertIs(t40[24], sc._t36_idle_cost)
        # 差し替えは `replaced` の形で 1 か所にまとめてある (あとから行を足すときは、この辞書に 1 行足す)
        self.assertEqual(sc.RULES["T41"], rules.replaced(sc.RULES["T40"], rules.T41_REPLACED))
        self.assertEqual(sc.T41_TH, sc.T40_TH)
        self.assertEqual(sc.T41_TH["idle_cost_factor"], 1.1)
        self.assertEqual(sc.criteria_name("T41"), "T41")
        self.assertIn("T41", sc.INTRO)
        self.assertIn("T41", sd.CRITERIA)

    def test_the_roles_are_split_into_timed_and_volume_and_conn(self):
        self.assertEqual(sc.TIMED_ROLES, ("history", "persist", "cache-probe", "other"))
        self.assertEqual(sc.VOLUME_ROLES, ("idle-watch", "dns-refresh", "profile-sample"))
        # 本体の役割の表 (`crates/metrics-profile/src/profile/threads.rs` の `ROLES`) の 9 つが、どれか 1 つに入る
        self.assertEqual(sorted(sc.TIMED_ROLES + sc.VOLUME_ROLES + ("conn", "accept")), sorted(ROLES))

    def test_volume_doubled_is_met_though_the_T36_row_is_missed(self):
        c = c_of(self.profile(), self.profile(volume=2.0))
        row = t41(c)
        self.assertEqual(row[3], sd.MET, row)
        self.assertTrue(row[2].startswith("**188 → 188** us/秒 (前の機械の値段に直した。**1.00** 倍)。"), row[2])
        self.assertIn("量で動く分 (割る前): `idle-watch` 33 → 67 (2.00 倍)・`dns-refresh` 17 → 33 (2.00 倍)・"
                      "`profile-sample` 83 → 167 (2.00 倍)・役割に振れない分 167 → 333 (2.00 倍) us/秒。", row[2])
        self.assertIn("要求 1,800 → 3,600 (2.00 倍) 本/時", row[2])
        # 同じ材料を T36 の行で読むと、量で動く分が混ざって届かず
        old = t36(c)
        self.assertEqual(old[3], sd.MISSED, old)
        self.assertIn("T36 の読み方 (全体 − `conn` − `accept`) は物差しで割って 488 → 788 us/秒 (1.61 倍)", row[2])
        self.assertTrue(old[2].startswith("**488 → 788** us/秒"), old[2])

    def test_a_rise_of_the_timed_roles_is_missed(self):
        # `history` (物差し) は同じで、ほかの時間で決まる役割が 1.3 倍: 100 + 88.3 → 100 + 114.8 = 1.14 倍
        row = t41(c_of(self.profile(), self.profile(rest=1.3)))
        self.assertEqual(row[3], sd.MISSED, row)
        self.assertTrue(row[2].startswith("**188 → 215** us/秒 (前の機械の値段に直した。**1.14** 倍)。"), row[2])
        self.assertIn("(`history` 100 → 100 (1.00 倍)・`persist` 13 → 17 (1.30 倍)・`cache-probe` 50 → 65 (1.30 倍)・"
                      "`other` 25 → 32 (1.30 倍))", row[2])

    def test_the_limit_is_under_1_1_times(self):
        # 時間で決まる役割の和が 1.1 倍ちょうどなら届かず、その少し下なら満たした (物差しは同じ。和は 100 + 88.33 × `rest`)
        just = 1 + 0.1 * (100 + 88.3333333) / 88.3333333
        self.assertEqual(t41(c_of(self.profile(), self.profile(rest=just + 1e-6)))[3], sd.MISSED)
        self.assertEqual(t41(c_of(self.profile(), self.profile(rest=just - 1e-3)))[3], sd.MET)

    def test_the_machine_ruler_divides_before_comparing(self):
        # 時間で決まる役割が `history` (物差し) ごと 1.2 倍: 機械が遅くなった形で、前の機械の値段に直すと 1.00 倍
        row = t41(c_of(self.profile(), self.profile(timed=1.2)))
        self.assertEqual(row[3], sd.MET, row)
        self.assertTrue(row[2].startswith("**188 → 188** us/秒 (前の機械の値段に直した。**1.00** 倍)。表示だけ: 割る前 "
                                          "188 → 226 (1.20 倍) us/秒"), row[2])
        self.assertIn("機械の速さの物差し (`history` 役の CPU ÷ その役の標本の数) は前 100.0 → 後 120.0 us/秒 (1.20 倍)", row[4])

    def test_a_role_missing_from_the_table_is_shown_but_not_judged(self):
        # 本体が役割を足したとき (T41.2 など): 表に無い役割は量で動く分の側に表示だけ
        row = t41(c_of(self.profile(), self.profile(extra={"new-role": 60000})))
        self.assertEqual(row[3], sd.MET, row)
        self.assertIn("・表に無い役割 0 → 1,000", row[2])
        self.assertNotIn("表に無い役割", t41(c_of(self.profile(), self.profile()))[2])

    def test_without_a_timed_role_it_cannot_be_judged(self):
        roles = [r for r in ROLES if r != "persist"]
        row = t41(c_of(self.profile(), self.profile(roles=roles)))
        self.assertEqual(row[3], sd.UNKNOWN)
        self.assertEqual(row[2], "—")
        self.assertEqual(row[4], "後の `/profile` に `threads`・`requests`・`cpu_us` か、時間で決まる役割 "
                                 "(`history`・`persist`・`cache-probe`・`other`) が無い")

    def test_a_short_profile_is_the_reason_of_the_T36_row(self):
        c = c_of(self.profile(hours=6), self.profile())
        row = t41(c)
        self.assertEqual(row[3], sd.UNKNOWN)
        self.assertEqual(row[4], t36(c)[4])
        self.assertIn("前の `/profile` が 6.0 時間", row[4])

    def test_the_intro_and_the_row_say_the_same_evidence(self):
        intro = sc.INTRO["T41"]
        self.assertIn("直したのは 1 行です (T41.0)。", intro)
        self.assertIn(sc.role_evidence_text(), intro)
        self.assertIn("ほかの 26 行は T40 と同じです。", intro)
        row = t41(c_of(self.profile(), self.profile()))
        self.assertTrue(row[4].endswith("。役割の分け方: " + sc.role_evidence_text()), row[4])
        self.assertIn("どの日も 0.5 未満の役割を時間で決まる役割にした (3 日のうちいちばん大きい相関は `history` 0.31・"
                      "`persist` 0.18・`cache-probe` 0.36・`other` 0.08。量で動く分は `idle-watch` 0.84・`dns-refresh` 0.86・"
                      "`profile-sample` 0.81・役割に振れない分 0.89)", sc.role_evidence_text())

    def test_the_other_26_rows_are_the_same_as_T40(self):
        d40 = build([A, B, "--criteria", "T40", "--no-dns"])["criteria"]
        d41 = build([A, B, "--criteria", "T41", "--no-dns"])["criteria"]
        self.assertEqual((d40["name"], d41["name"]), ("T40", "T41"))
        self.assertEqual(len(d41["rows"]), 27)
        self.assertEqual([i for i in range(27) if d40["rows"][i] != d41["rows"][i]], [24])
        # 架空の 2 枚は `/profile?res=60` を渡していないので、25 行目は T40 と同じ理由で判定できず
        self.assertEqual(d41["rows"][24][2:], d40["rows"][24][2:])
        self.assertEqual(d41["tally"], d40["tally"])
        out = run([A, B, "--criteria", "T41", "--no-dns"])
        self.assertIn("## 9. 完了の定義に対する判定 (`--criteria T41`)\n\n" + sc.INTRO["T41"] + "\n\n| 完了の定義 |", out)


def hourly_groups(p):
    """`/profile?res=60` (か、1 時間ずつ束ねた写し) を、窓の頭から 1 時間ずつ束ねる。

    返すのは 1 時間ごとの `{"req": 要求, "conn_samples": conn 役の標本, 役割: cpu_us, "unassigned": 全体 − 役割の和}`。
    """
    keys, roles = p["keys"], p["roles"]
    ti, qi, ci = keys.index("threads"), keys.index("requests"), keys.index("cpu_us")
    t0 = p["samples"][0][0]
    out = {}
    for r in p["samples"]:
        d = out.setdefault((r[0] - t0) // 3600, dict({"req": 0, "cpu": 0, "conn_samples": 0}, **{x: 0 for x in roles}))
        d["req"] += r[qi]
        d["cpu"] += r[ci]
        for i, role in enumerate(roles):
            t = r[ti][i] if i < len(r[ti]) else None
            if isinstance(t, list) and len(t) >= 2:
                d[role] += t[0] or 0
                if role == "conn":
                    d["conn_samples"] += t[1] or 0
    hours = [out[k] for k in sorted(out)]
    for d in hours:
        d["unassigned"] = d["cpu"] - sum(d[x] for x in roles)
    return hours


def corr(x, y):
    mx, my = sum(x) / len(x), sum(y) / len(y)
    sx = math.sqrt(sum((a - mx) ** 2 for a in x))
    sy = math.sqrt(sum((b - my) ** 2 for b in y))
    return sum((a - mx) * (b - my) for a, b in zip(x, y)) / (sx * sy)


class IdleCostOfTheDeployed(unittest.TestCase):
    """実物の材料 (このファイルの頭の 3 つ) で、25 行目が出す数字と、役割の分け方の根拠。

    - 同じ版 0.39.13 の 2 日 … 0.98 倍、前と後を入れ替えると 1.02 倍。どちらも満たした (T36 の行は 1.00 倍)。
    - 0.40.0 の締め (前 = 0.39.13 の 2026-11-26、後 = 0.40.0 の 2026-11-28) … 1.03 倍で満たした。T36 の行は 1.13 倍の届かず
      (T40.99 の結果の 548 → 618 us/秒)。
    """

    @classmethod
    def setUpClass(cls):
        cls.p = {"2026-11-24": day_profile("2026-11-24"), "2026-11-26": day_profile("2026-11-26"), "2026-11-28": read(HOURLY_1128)}

    def pair(self, before, after):
        return c_of(self.p[before], self.p[after])

    def test_the_hourly_material_holds_only_counts_and_three_plain_strings(self):
        doc = self.p["2026-11-28"]
        self.assertEqual(set(doc), {"what", "snapshot", "version", "interval_secs", "roles", "keys", "samples"})
        self.assertEqual((doc["what"], doc["snapshot"], doc["version"]), (HOURLY_WHAT, "2026-11-28T101209Z", "0.40.0+71301a2d"))
        self.assertEqual(doc["roles"], ROLES)
        self.assertEqual(doc["keys"], ["t", "requests", "cpu_us", "threads"])
        self.assertEqual(doc["interval_secs"], 3600)
        self.assertEqual(len(doc["samples"]), 24)
        for i, row in enumerate(doc["samples"]):
            self.assertEqual(row[0], doc["samples"][0][0] + 3600 * i)
            self.assertTrue(all(isinstance(x, int) for x in row[:3]), row)
            self.assertEqual(len(row[3]), len(ROLES))
            self.assertTrue(all(len(t) == 2 and all(isinstance(x, int) for x in t) for t in row[3]), row)
        # 1 分ごとの `history` 役の標本の和 (物差しの分母) は 24 時間の秒と同じ
        hi = ROLES.index("history")
        self.assertEqual(sum(r[3][hi][1] for r in doc["samples"]), 86330)
        self.assertEqual(sum(r[1] for r in doc["samples"]), 27859)

    def test_the_two_days_of_the_same_version_are_met_both_ways(self):
        old, new = "2026-11-24", "2026-11-26"
        fwd, back = t41(self.pair(old, new)), t41(self.pair(new, old))
        self.assertEqual((fwd[3], back[3]), (sd.MET, sd.MET))
        self.assertTrue(fwd[2].startswith("**203 → 200** us/秒 (前の機械の値段に直した。**0.98** 倍)。"), fwd[2])
        self.assertTrue(back[2].startswith("**199 → 203** us/秒 (前の機械の値段に直した。**1.02** 倍)。"), back[2])
        # 量で動く分は同じ版でも日で動く (`idle-watch` 0.78 倍・`dns-refresh` 1.25 倍)
        self.assertIn("量で動く分 (割る前): `idle-watch` 56 → 44 (0.78 倍)・`dns-refresh` 24 → 30 (1.25 倍)・"
                      "`profile-sample` 94 → 97 (1.03 倍)・役割に振れない分 171 → 178 (1.04 倍) us/秒。", fwd[2])
        self.assertIn("T36 の読み方 (全体 − `conn` − `accept`) は物差しで割って 548 → 550 us/秒 (1.00 倍)", fwd[2])

    def test_the_closeout_of_0_40_0_is_met_and_the_T36_row_was_missed(self):
        c = self.pair("2026-11-26", "2026-11-28")
        row, old = t41(c), t36(c)
        self.assertEqual((row[3], old[3]), (sd.MET, sd.MISSED))
        self.assertTrue(row[2].startswith("**199 → 205** us/秒 (前の機械の値段に直した。**1.03** 倍)。表示だけ: 割る前 "
                                          "199 → 203 (1.02 倍) us/秒 (`history` 100 → 99 (0.99 倍)・`persist` 14 → 14 (1.02 倍)・"
                                          "`cache-probe` 57 → 59 (1.03 倍)・`other` 28 → 30 (1.10 倍))。"), row[2])
        self.assertIn("量で動く分 (割る前): `idle-watch` 44 → 63 (1.43 倍)・`dns-refresh` 30 → 32 (1.07 倍)・"
                      "`profile-sample` 97 → 104 (1.08 倍)・役割に振れない分 178 → 209 (1.17 倍) us/秒。", row[2])
        self.assertIn("T36 の読み方 (全体 − `conn` − `accept`) は物差しで割って 548 → 618 us/秒 (1.13 倍)。"
                      "要求 747 → 1,161 (1.55 倍) 本/時", row[2])
        # T36 の行 (T40 までの 25 行目) は、T40.99 の結果の数字のまま
        self.assertTrue(old[2].startswith("**548 → 618** us/秒 (前の機械の値段に直した。**1.13** 倍)。"), old[2])

    def test_the_correlations_in_the_row_are_these_three_days(self):
        # 役割の分け方の根拠 (`ROLE_CORRELATION`) は、3 日の材料を窓の頭から 1 時間ずつ束ねた相関のいちばん大きい値
        days = [hourly_groups(self.p[d]) for d in ("2026-11-24", "2026-11-26", "2026-11-28")]
        self.assertEqual([len(h) for h in days], [24, 24, 24])
        got = {}
        for role in sc.TIMED_ROLES + sc.VOLUME_ROLES + ("unassigned",):
            got[role] = round(max(corr([h[role] for h in hs], [h[k] for h in hs])
                                  for hs in days for k in ("req", "conn_samples")), 2)
        self.assertEqual(got, sc.ROLE_CORRELATION)
        line = sc.ROLE_CORRELATION_LINE
        self.assertTrue(all(got[r] < line for r in sc.TIMED_ROLES), got)
        self.assertTrue(all(got[r] >= line for r in sc.VOLUME_ROLES + ("unassigned",)), got)


REAL_1128 = os.path.join(DEPLOYED, "tokyo", "2026-11-28T101209Z-profile_res_60.json")


@unittest.skipUnless(os.path.isfile(REAL_1128), "tokyo の実データが無い")
class DeployedIdleCost(unittest.TestCase):
    """手元に実物の `/profile?res=60` があるときだけ回る: 1 時間ずつ束ねた写しと実物で、行が 1 文字も違わない。"""

    def test_the_hourly_material_gives_the_same_row_as_the_real_profile(self):
        before = day_profile("2026-11-26")
        real, small = read(REAL_1128), read(HOURLY_1128)
        for rule, th in ((sc._t41_idle_cost, sc.T41_TH), (sc._t36_idle_cost, sc.T40_TH)):
            self.assertEqual(rule(c_of(before, small), th), rule(c_of(before, real), th))
        self.assertEqual(len(real["samples"]), 1440)


if __name__ == "__main__":
    unittest.main()
