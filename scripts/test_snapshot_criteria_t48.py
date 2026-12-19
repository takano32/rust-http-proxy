#!/usr/bin/env python3
"""`scripts/criteria/t48.py` (T48.1) の単体試験。"""

import unittest

from criteria.common import MET, MISSED
from criteria.rules import CRITERIA, RULES
from criteria.t48 import _t48_conn_split, req_idle_work


def _make_profile(n_samples, req_per_min, split_per_min, hist_us, relay_ms_per_min, interval=60):
    t0 = 1_797_500_000
    samples = []
    for i in range(n_samples):
        t = t0 + i * interval
        samples.append([
            t,
            req_per_min,
            0,
            [[0, relay_ms_per_min, 0]],  # connect stages: [count, sum_ms, max_ms]
            [0, hist_us],                # role_cpu? unused by split_rows
            split_per_min,               # conn_split: [request, relay, idle]
            [[0, 0]],                    # threads placeholder
        ])
    return {
        "cpu_source": "schedstat",
        "interval_secs": interval,
        "keys": ["t", "requests", "cpu_us", "connect", "dummy", "conn_split", "threads"],
        "stages": {"connect": ["relay"]},
        "roles": ["accept", "conn", "idle-watch", "dns-refresh", "history", "persist", "cache-probe", "profile-sample", "other"],
        "samples": samples,
    }


class T48ReqIdleWorkTest(unittest.TestCase):
    def test_req_idle_work_computes_mib_and_resolved(self):
        w = {"us": [1000, 2000, 3000], "work": [100, 50.0, 3600], "req": 110, "fail": 10}
        out = req_idle_work(w, 10 * 1024 * 1024)
        self.assertIsNotNone(out)
        self.assertEqual(out["work"][0], 100)
        self.assertAlmostEqual(out["work"][1], 10.0)
        self.assertEqual(out["work"][2], 100)

    def test_req_idle_work_none_when_zero_bytes_or_resolved(self):
        w = {"us": [1, 2, 3], "work": [0, 1.0, 60], "req": 0, "fail": 0}
        self.assertIsNone(req_idle_work(w, 1024))
        w2 = {"us": [1, 2, 3], "work": [10, 1.0, 60], "req": 10, "fail": 0}
        self.assertIsNone(req_idle_work(w2, 0))


class T48RulesRegistrationTest(unittest.TestCase):
    def test_t48_registered_with_same_length_as_t46(self):
        self.assertIn("T48", RULES)
        self.assertIn("T48", CRITERIA)
        self.assertEqual(len(RULES["T48"]), len(RULES["T46"]))
        self.assertIs(RULES["T48"][4], _t48_conn_split)
        # Ensure T46 itself is untouched
        self.assertIsNot(RULES["T46"][4], _t48_conn_split)


if __name__ == "__main__":
    unittest.main()
