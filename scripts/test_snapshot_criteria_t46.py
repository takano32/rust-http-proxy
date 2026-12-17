#!/usr/bin/env python3
"""判定表 T46 (T46.17・T46.18) の単体試験。

    python3 -m unittest scripts/test_snapshot_criteria_t46.py
"""

import os
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from _criteria_testing import read, sc, sd  # noqa: E402
import criteria.rules as rules  # noqa: E402

DATA = os.path.join(os.path.dirname(os.path.abspath(__file__)), "testdata")


def load_24h_bytes_snapshot(day):
    """T46.18 の 24 時間×2 日 同一版 schedstat 匿名データから最小スナップショットを組む。"""
    m = read(os.path.join(DATA, f"deployed-{day}-conn_split_bytes.json"))
    history = {}
    for res, h in m["history"].items():
        history[res] = {
            "interval_secs": h["interval_secs"],
            "causes": ["dns"],
            "keys": ["t", "errors_by_cause", "bytes"],
            "samples": [
                [h["t0"] + h["interval_secs"] * i, [d], b]
                for i, (d, b) in enumerate(zip(h["dns"], h["bytes"]))
            ],
        }
    return {
        "version": m["version"],
        "profile_res_60": m["profile"],
        "history": history,
    }


class Criteria46Test(unittest.TestCase):
    T0 = 1_800_000_000

    def _profile(
        self,
        hours=24,
        req=30,
        rq=1500,
        rl=6000,
        idle=12000,
        relay_ms=60_000,
        hist_us=6000,
        persist_us=840,
        probe_us=3600,
        other_us=2400,
        source="schedstat",
    ):
        rows = []
        for i in range(int(hours * 60)):
            cs = [rq, rl, idle]
            conn_total = sum(cs)
            total_cpu = conn_total + hist_us + persist_us + probe_us + other_us + 2000
            threads = [
                [conn_total, 600],
                [hist_us, 60],
                [persist_us, 60],
                [probe_us, 60],
                [other_us, 60],
            ]
            rows.append([self.T0 + 60 * i, req, total_cpu, [[req, relay_ms]], threads, cs])
        return {
            "interval_secs": 60,
            "cpu_source": source,
            "stages": {"connect": ["relay"]},
            "roles": ["conn", "history", "persist", "cache-probe", "other"],
            "keys": ["t", "requests", "cpu_us", "connect", "threads", "conn_split"],
            "samples": rows,
        }

    def _snap(self, profile, version="0.45.81+abc", fails_per_hour=180, bytes_per_hour=10 * (1 << 30)):
        hours = len(profile["samples"]) // 60
        h3600 = {
            "interval_secs": 3600,
            "causes": ["dns"],
            "keys": ["t", "errors_by_cause", "bytes"],
            "samples": [[self.T0 + 3600 * i, [fails_per_hour], bytes_per_hour] for i in range(hours)],
        }
        return {"version": version, "profile_res_60": profile, "history": {"3600": h3600}}

    def test_t46_replaces_only_rows_5_25_27_of_t43(self):
        t43, t46 = sd.RULES["T43"], sd.RULES["T46"]
        self.assertEqual(len(t46), 27)
        self.assertEqual([i + 1 for i in range(27) if t43[i] is not t46[i]], [5, 25, 27])
        self.assertEqual(sc.RULES["T46"], rules.replaced(sc.RULES["T43"], rules.T46_REPLACED))
        self.assertIs(t46[4], sc._t46_conn_split)
        self.assertIs(t46[24], sc._t46_idle_cost)
        self.assertIs(t46[26], sc._t46_machine_speed)
        self.assertIn("T46", sc.INTRO)

    def test_t46_17_cross_t45_history_reduction_does_not_distort_conn_or_idle(self):
        # T45.5 で history 役が半分 (6000 -> 3000) に減った跨ぎ比較 (0.44.12 -> 0.45.81)
        a = self._snap(self._profile(hist_us=6000), version="0.44.12+137c5796")
        b = self._snap(self._profile(hist_us=3000), version="0.45.81+2e2372b9")
        c = {"a": a, "b": b}

        # T43 では物差しが 2.00 倍に膨らみ、conn も idle も誤って MISSED になる
        _, _, _, v43_conn, _ = sc._t43_conn_split(c, sc.T43_TH)
        _, _, _, v43_idle, _ = sc._t41_idle_cost(c, sc.T43_TH)
        self.assertEqual(v43_conn, sc.MISSED)
        self.assertEqual(v43_idle, sc.MISSED)

        # T46 では T45.5 跨ぎ保護が効いて scale=1.00 となり、両方 MET になる
        _, _, shown46_conn, v46_conn, src46_conn = sc._t46_conn_split(c, sc.T46_TH)
        _, _, shown46_idle, v46_idle, _ = sc._t46_idle_cost(c, sc.T46_TH)
        _, _, shown46_spd, v46_spd, _ = sc._t46_machine_speed(c, sc.T46_TH)
        self.assertEqual(v46_conn, sc.MET)
        self.assertEqual(v46_idle, sc.MET)
        self.assertEqual(v46_spd, sc.SHOWN)
        self.assertIn("物差し 1.00 固定", shown46_conn)
        self.assertIn("T46.17", src46_conn)
        self.assertIn("物差し 1.00 固定", shown46_idle)
        self.assertIn("保護発動", shown46_spd)

    def test_t46_17_divergent_history_drop_without_version_cutover_is_guarded(self):
        # 同世代版でも history だけ半分、他裏役割は不変なら単独変動として 1.00 固定
        a = self._snap(self._profile(hist_us=6000), version="0.46.0+aaa")
        b = self._snap(self._profile(hist_us=3000), version="0.46.1+bbb")
        info, why = sc.t46_machine_scale({"a": a, "b": b}, sc.T46_TH)
        self.assertIsNone(why)
        self.assertTrue(info["guarded"])
        self.assertEqual(info["scale"], 1.0)

    def test_t46_17_uniform_machine_speedup_still_scales_normally(self):
        # 機械自体が 2 倍速くなり全役割が揃って半分になった場合は通常どおり物差し補正が効く
        a = self._snap(
            self._profile(hist_us=6000, persist_us=840, probe_us=3600, other_us=2400),
            version="0.46.0+aaa",
        )
        b = self._snap(
            self._profile(hist_us=3000, persist_us=420, probe_us=1800, other_us=1200),
            version="0.46.1+bbb",
        )
        info, why = sc.t46_machine_scale({"a": a, "b": b}, sc.T46_TH)
        self.assertIsNone(why)
        self.assertFalse(info["guarded"])
        self.assertAlmostEqual(info["scale"], 2.0, places=3)

    def test_t46_18_high_transfer_volume_day_passes_via_us_per_mib(self):
        # T44.99 相当: 転送量が 3.0 倍になり中継 CPU が 2.4 倍 (中継秒は同じ) -> 秒単価は 2.4 倍だが us/MiB は 0.8 倍
        a = self._snap(self._profile(rl=6000, relay_ms=60_000), version="0.46.0+a", bytes_per_hour=10 * (1 << 30))
        b = self._snap(self._profile(rl=14400, relay_ms=60_000), version="0.46.1+b", bytes_per_hour=30 * (1 << 30))
        c = {"a": a, "b": b}

        _, _, _, v43, _ = sc._t43_conn_split(c, sc.T43_TH)
        self.assertEqual(v43, sc.MISSED)

        _, _, shown46, v46, _ = sc._t46_conn_split(c, sc.T46_TH)
        self.assertEqual(v46, sc.MET)
        self.assertIn("採用: 転送 MiB", shown46)
        self.assertIn("us/MiB", shown46)

    def test_t46_18_true_cpu_regression_misses_on_both_sec_and_mib(self):
        # 転送量も中継秒も同じまま CPU が 2 倍に劣化 -> 両ベースとも 2.0 倍で MISSED
        a = self._snap(self._profile(rq=1500, rl=6000, idle=12000), version="0.46.0+a", bytes_per_hour=10 * (1 << 30))
        b = self._snap(self._profile(rq=3000, rl=12000, idle=24000), version="0.46.1+b", bytes_per_hour=10 * (1 << 30))
        _, _, _, v46, _ = sc._t46_conn_split({"a": a, "b": b}, sc.T46_TH)
        self.assertEqual(v46, sc.MISSED)

    def test_t46_18_same_version_24h_x_2days_anonymized_schedstat_within_1_3x_band(self):
        # 0.43.1+ca688cb8 の連続 24 時間×2 日 (2026-12-12 と 2026-12-13。転送量 743 GB -> 1,772 GB)
        # 順方向・逆方向とも T46 の 1.3 倍帯内に収まり MISSED にならないことを検証する
        d1 = load_24h_bytes_snapshot("2026-12-12")
        d2 = load_24h_bytes_snapshot("2026-12-13")
        for direction, a, b in (("forward", d1, d2), ("reverse", d2, d1)):
            with self.subTest(direction=direction):
                _, _, shown, verdict, _ = sc._t46_conn_split({"a": a, "b": b}, sc.T46_TH)
                self.assertIn(verdict, (sc.MET, sc.UNKNOWN), f"{direction}: {shown}")
                self.assertNotEqual(verdict, sc.MISSED, f"{direction}: {shown}")
                self.assertIn("転送 MiB ベース", shown)


if __name__ == "__main__":
    unittest.main()
