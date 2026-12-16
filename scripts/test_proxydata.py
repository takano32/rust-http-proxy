#!/usr/bin/env python3
"""`scripts/proxydata.py` の境界単体試験 (T45.79)。

`snapshot-diff.py`・`snapshot-summary.py`・`status-diff.py` が共有する基礎関数
(`quantile_ms()`・`group_by_domain()`・`host_rotation()`・`pad_causes()`・
`causes_text()`・`fmt_bytes()`・`schema_of()`・`etld1()` 等) の境界ケースを直接検証する。
依存は Python 3 の標準ライブラリだけ。
"""

import io
import unittest

import proxydata as pd


def _host_row(
    key,
    *,
    requests=10,
    timed=10,
    avg_ms=20.0,
    avg_err=0.1,
    bytes_=1000,
    errors=0,
    p50_ms=15.0,
    p95_ms=40.0,
    max_ms=50.0,
    dns_ms_sum=5.0,
    dns_misses=1,
    connect_ms_sum=30.0,
    errors_by_cause=None,
    aaaa=None,
    include_aaaa=True,
):
    row = {
        "key": key,
        "name": pd.host_name(key),
        "connect": key.startswith(pd.CONNECT),
        "requests": requests,
        "timed": timed,
        "avg_ms": avg_ms,
        "avg_err": avg_err,
        "bytes": bytes_,
        "errors": errors,
        "p50_ms": p50_ms,
        "p95_ms": p95_ms,
        "max_ms": max_ms,
        "dns_ms_sum": dns_ms_sum,
        "dns_misses": dns_misses,
        "connect_ms_sum": connect_ms_sum,
        "errors_by_cause": errors_by_cause if errors_by_cause is not None else [0] * 10,
    }
    if include_aaaa:
        row["aaaa"] = aaaa
    return row


class SchemaAndSnapshotTest(unittest.TestCase):
    """`schema_of()`・`warn_newer()`・`is_snapshot()`・`unwrap()`・時刻変換の境界を確かめる。"""

    def test_schema_of_boundaries(self):
        self.assertEqual(pd.schema_of({}), 0)
        self.assertEqual(pd.schema_of({"schema": 1}), 1)
        self.assertEqual(pd.schema_of({"schema": 3}), 3)
        self.assertEqual(pd.schema_of({"schema": True}), 0)
        self.assertEqual(pd.schema_of({"schema": False}), 0)
        self.assertEqual(pd.schema_of({"schema": "1"}), 0)
        self.assertEqual(pd.schema_of(None), 0)
        self.assertEqual(pd.schema_of([1, 2]), 0)

    def test_warn_newer(self):
        buf = io.StringIO()
        self.assertEqual(pd.warn_newer({"schema": pd.SCHEMA}, "snap.json", out=buf), pd.SCHEMA)
        self.assertEqual(buf.getvalue(), "")

        buf2 = io.StringIO()
        self.assertEqual(pd.warn_newer({"schema": pd.SCHEMA + 1}, "snap.json", out=buf2), pd.SCHEMA + 1)
        self.assertIn("注意: snap.json は版", buf2.getvalue())

    def test_is_snapshot_and_unwrap(self):
        # 版 1: parts が list なら True
        self.assertTrue(pd.is_snapshot({"schema": 1, "parts": ["status", "hosts"]}))
        self.assertFalse(pd.is_snapshot({"schema": 1, "parts": "hosts"}))
        # 版 0: parts があり hosts が dict なら True (/status は hosts が list なので False)
        self.assertTrue(pd.is_snapshot({"parts": ["hosts"], "hosts": {"hosts": []}}))
        self.assertFalse(pd.is_snapshot({"parts": ["hosts"], "hosts": []}))
        self.assertFalse(pd.is_snapshot(None))

        snap = {
            "schema": 1,
            "parts": ["hosts"],
            "uptime_secs": 3600,
            "taken_at": 1_700_000_000,
            "hosts": {"hosts": [{"host": "connect://a.example:443"}], "total_requests": 42},
        }
        inner = pd.unwrap(snap)
        self.assertEqual(pd.up(inner), 3600)
        self.assertEqual(pd.reqs(inner), 42)
        self.assertEqual(inner["snapshot_taken_at"], 1_700_000_000)
        # 非スナップショットはそのまま返す
        raw = {"hosts": [], "uptime_secs": 10}
        self.assertIs(pd.unwrap(raw), raw)

    def test_taken_at_from_name_and_utc_stamp(self):
        t_min = pd.taken_at_from_name("/tmp/2026-09-16T0106Z-status.json")
        self.assertEqual(pd.utc_stamp(t_min), "2026-09-16 01:06:00Z")
        t_sec = pd.taken_at_from_name("2026-10-24T184027Z-snapshot.json")
        self.assertEqual(pd.utc_stamp(t_sec), "2026-10-24 18:40:27Z")
        self.assertEqual(pd.taken_at_from_name("no-timestamp.json"), 0)


class HostNameAndEtld1Test(unittest.TestCase):
    """`host_name()` と `etld1()` の境界を確かめる。"""

    def test_host_name(self):
        self.assertEqual(pd.host_name("connect://www.example.com:443"), "www.example.com")
        self.assertEqual(pd.host_name("http://example.com:80"), "example.com")
        self.assertEqual(pd.host_name("connect://[2001:db8::1]:443"), "2001:db8::1")
        self.assertEqual(pd.host_name("other"), "other")

    def test_etld1(self):
        self.assertEqual(pd.etld1("img.dlsite.jp"), "dlsite.jp")
        self.assertEqual(pd.etld1("a.b.example.io"), "example.io")
        self.assertEqual(pd.etld1("www.dmm.co.jp"), "dmm.co.jp")
        self.assertEqual(pd.etld1("SUB.EXAMPLE.CO.UK."), "example.co.uk")
        self.assertEqual(pd.etld1("co.jp"), "co.jp")
        self.assertEqual(pd.etld1("192.0.2.1"), "192.0.2.1")
        self.assertEqual(pd.etld1("2001:db8::1"), "2001:db8::1")
        self.assertEqual(pd.etld1("localhost"), "localhost")
        self.assertEqual(pd.etld1("other"), "other")
        self.assertEqual(pd.etld1(""), "")
        self.assertEqual(pd.etld1("   "), "   ")
        self.assertEqual(pd.etld1("a..b"), "a..b")


class GroupByDomainAndRowOfTest(unittest.TestCase):
    """`group_by_domain()`・`row_of()`・`is_folded()` の集約仕様を確かめる。"""

    def test_group_by_domain_aggregates_and_separates_kind_and_tld(self):
        rows = [
            _host_row(
                "connect://img.dlsite.jp:443",
                requests=30,
                timed=10,
                avg_ms=10.0,
                avg_err=0.1,
                bytes_=300,
                errors=1,
                p50_ms=8.0,
                p95_ms=20.0,
                max_ms=25.0,
                errors_by_cause=[1, 0, 0, 0, 0, 0, 0, 0, 1, 0],
                aaaa=True,
            ),
            _host_row(
                "connect://www.dlsite.jp:443",
                requests=50,
                timed=30,
                avg_ms=30.0,
                avg_err=0.3,
                bytes_=700,
                errors=2,
                p50_ms=25.0,
                p95_ms=60.0,
                max_ms=80.0,
                errors_by_cause=[0, 2, 0, 0, 0, 0, 0, 0, 0, 0],
                aaaa=True,
            ),
            # 同じドメインだが forward なので別行
            _host_row(
                "http://www.dlsite.jp:80",
                requests=5,
                timed=5,
                avg_ms=12.0,
                p50_ms=11.0,
                p95_ms=19.0,
                max_ms=22.0,
                aaaa=False,
            ),
            # 異なる TLD なので別行
            _host_row("connect://www.dlsite.com:443", requests=20, timed=0, avg_ms=None, avg_err=None, max_ms=None, aaaa=False),
            # 3 ラベル公開接尾辞 (co.jp) + AAAA 混在 -> None
            _host_row("connect://a.dmm.co.jp:443", requests=10, timed=5, avg_ms=10.0, aaaa=True),
            _host_row("connect://b.dmm.co.jp:443", requests=15, timed=5, avg_ms=20.0, aaaa=False),
        ]
        grouped = pd.group_by_domain(rows)
        by_key = {(r["connect"], r["name"]): r for r in grouped}

        # connect dlsite.jp: 2 ホスト集約
        c_jp = by_key[(True, "dlsite.jp")]
        self.assertEqual(c_jp["hosts"], 2)
        self.assertEqual(c_jp["names"], ["www.dlsite.jp", "img.dlsite.jp"])
        self.assertEqual(c_jp["key"], "connect://dlsite.jp")
        self.assertEqual(c_jp["requests"], 80)
        self.assertEqual(c_jp["timed"], 40)
        self.assertAlmostEqual(c_jp["avg_ms"], (10.0 * 10 + 30.0 * 30) / 40)
        self.assertAlmostEqual(c_jp["avg_err"], (0.1 * 10 + 0.3 * 30) / 40)
        self.assertIsNone(c_jp["p50_ms"])
        self.assertIsNone(c_jp["p95_ms"])
        self.assertEqual(c_jp["max_ms"], 80.0)
        self.assertEqual(c_jp["errors_by_cause"], [1, 2, 0, 0, 0, 0, 0, 0, 1, 0])
        self.assertTrue(c_jp["aaaa"])

        # forward dlsite.jp: 単一ホストなので p50/p95 と元 key を維持
        f_jp = by_key[(False, "dlsite.jp")]
        self.assertEqual(f_jp["hosts"], 1)
        self.assertEqual(f_jp["key"], "http://www.dlsite.jp:80")
        self.assertEqual(f_jp["p50_ms"], 11.0)
        self.assertEqual(f_jp["p95_ms"], 19.0)
        self.assertFalse(f_jp["aaaa"])

        # timed=0 のみ -> avg_ms/avg_err/max_ms は None
        c_com = by_key[(True, "dlsite.com")]
        self.assertIsNone(c_com["avg_ms"])
        self.assertIsNone(c_com["avg_err"])
        self.assertIsNone(c_com["max_ms"])

        # co.jp 集約 + AAAA 混在 -> None
        c_dmm = by_key[(True, "dmm.co.jp")]
        self.assertEqual(c_dmm["hosts"], 2)
        self.assertIsNone(c_dmm["aaaa"])

    def test_row_of_and_is_folded(self):
        a = {"requests": 10, "timed": 10, "avg_ms": 10.0, "bytes": 100, "errors": 1, "errors_by_cause": [1]}
        b = {
            "requests": 30,
            "timed": 30,
            "avg_ms": 20.0,
            "bytes": 500,
            "errors": 3,
            "dns_ms_sum": 15.0,
            "dns_misses": 3,
            "connect_ms_sum": 40.0,
            "errors_by_cause": [3],
        }
        diff = pd.row_of("connect://example.com:443", a, b)
        self.assertEqual(diff["requests"], 20)
        self.assertEqual(diff["timed"], 20)
        self.assertAlmostEqual(diff["avg_ms"], (20.0 * 30 - 10.0 * 10) / 20)
        self.assertAlmostEqual(diff["avg_err"], 0.05 * (30 + 10) / 20)
        self.assertAlmostEqual(pd.per_miss(diff), 5.0)
        self.assertAlmostEqual(pd.per_conn(diff), 2.0)

        # 差分 timed == 0 -> avg_ms / avg_err は None
        no_new = pd.row_of("other", a, a)
        self.assertIsNone(no_new["avg_ms"])
        self.assertIsNone(no_new["avg_err"])
        self.assertIsNone(pd.per_miss(no_new))
        self.assertIsNone(pd.per_conn(no_new))
        self.assertTrue(pd.is_folded(no_new))
        self.assertFalse(pd.is_folded(diff))


class HostRotationTest(unittest.TestCase):
    """`host_rotation()` の満杯回転と作り直し判定の境界を確かめる。"""

    def test_rotation_and_reset_boundaries(self):
        # 少し減っても半分以上なら作り直しではない (0.38.10 実測と同型)
        res = pd.host_rotation([{"host": "other", "requests": 600_539}], [{"host": "other", "requests": 599_182}])
        self.assertEqual(res, {"rotates": True, "reset": False, "other": (600_539, 599_182)})

        # ちょうど半分 (b * 2 == a) は作り直しではない、半分未満 (b * 2 < a) は作り直し
        self.assertFalse(pd.host_rotation([{"host": "other", "requests": 100}], [{"host": "other", "requests": 50}])["reset"])
        self.assertTrue(pd.host_rotation([{"host": "other", "requests": 100}], [{"host": "other", "requests": 49}])["reset"])

        # other が片方に無ければ reset は None、evicted > 0 なら rotates は True
        res_evict = pd.host_rotation([], [], b_evicted=5)
        self.assertEqual(res_evict, {"rotates": True, "reset": None, "other": (None, None)})

        res_none = pd.host_rotation([], [], b_evicted=0)
        self.assertEqual(res_none, {"rotates": False, "reset": None, "other": (None, None)})


class CausesAndFormattingTest(unittest.TestCase):
    """`pad_causes()`・`causes_text()`・`fmt_bytes()`・`cell()`・`fmt_ms()`・`median()` を確かめる。"""

    def test_pad_causes_and_causes_text(self):
        self.assertEqual(pd.pad_causes({}), [0] * 10)
        self.assertEqual(pd.pad_causes({"errors_by_cause": [1, 2, 3, 4, 5, 6, 7, 8]}), [1, 2, 3, 4, 5, 6, 7, 8, 0, 0])
        self.assertEqual(pd.pad_causes({"errors_by_cause": list(range(15))}), list(range(10)))

        # 全部 0
        self.assertEqual(pd.causes_text([0] * 10), "—")
        # 8 要素の旧形式: dns 合計をそのまま出す
        self.assertEqual(pd.causes_text([80, 0, 5, 0, 0, 0, 0, 0]), "dns 80 unreachable 5")
        # 10 要素で内訳あり: dns の代わりに nxdomain / dns_temp を出す
        self.assertEqual(pd.causes_text([80, 2, 0, 0, 0, 0, 0, 0, 50, 30]), "nxdomain 50 dns_temp 30 refused 2")

    def test_fmt_bytes(self):
        self.assertEqual(pd.fmt_bytes(0), "0 B")
        self.assertEqual(pd.fmt_bytes(1023), "1023 B")
        self.assertEqual(pd.fmt_bytes(1024), "1.0 KiB")
        self.assertEqual(pd.fmt_bytes(1024 * 1024), "1.0 MiB")
        self.assertEqual(pd.fmt_bytes(1024 ** 3), "1.0 GiB")
        self.assertEqual(pd.fmt_bytes(-2048), "-2.0 KiB")

    def test_cell_fmt_ms_median(self):
        self.assertEqual(pd.cell("有", 4), "  有")
        self.assertEqual(pd.cell("abc", 2), "abc")
        self.assertEqual(pd.fmt_ms(None), "—")
        self.assertEqual(pd.fmt_ms(12.34), "12.3")
        self.assertIsNone(pd.median([]))
        self.assertEqual(pd.median([10, 30, 20]), 20)
        self.assertEqual(pd.median([10, 20]), 15.0)


class QuantileMsTest(unittest.TestCase):
    """`quantile_ms()` の空・単一・端数補間・頭打ち境界を確かめる。"""

    BOUNDS = [10, 20, 50, 100]

    def test_empty_and_zero_count(self):
        self.assertIsNone(pd.quantile_ms([], 0, 0, 0.5, self.BOUNDS))
        self.assertIsNone(pd.quantile_ms([0, 0], 0, 10, 0.5, self.BOUNDS))
        self.assertIsNone(pd.quantile_ms([], 5, 10, 0.5, self.BOUNDS))

    def test_single_sample_and_top_clamp(self):
        # 1 件目が最初のバケツ [0, 10] -> 線形補間は 10.0、top=7.5 で頭打ち
        self.assertAlmostEqual(pd.quantile_ms([1, 0, 0, 0, 0], 1, 7.5, 0.5, self.BOUNDS), 7.5)
        # 1 件目が 2 番目のバケツ [10, 20] -> 20.0 (top=25.0 なのでそのまま)
        self.assertAlmostEqual(pd.quantile_ms([0, 1, 0, 0, 0], 1, 25.0, 0.5, self.BOUNDS), 20.0)

    def test_fractional_interpolation_across_buckets(self):
        # 計 10 件: [0,10]=2 件, [10,20]=4 件, [20,50]=3 件, [50,100]=0 件, [100,top]=1 件
        buckets = [2, 4, 3, 0, 1]
        # q=0.5 -> rank=5.0。2 件目を通過し 2 番目バケツ [10,20] の (5-2)/4 = 0.75 -> 17.5
        self.assertAlmostEqual(pd.quantile_ms(buckets, 10, 140.0, 0.5, self.BOUNDS), 17.5)
        # q=0.95 -> rank=9.5。9 件目を通過し最終バケツ [100,140] の (9.5-9)/1 = 0.5 -> 120.0
        self.assertAlmostEqual(pd.quantile_ms(buckets, 10, 140.0, 0.95, self.BOUNDS), 120.0)
        # q=0.0 -> rank は最小 1.0 にクランプ ([0,10] の 1/2 -> 5.0)
        self.assertAlmostEqual(pd.quantile_ms(buckets, 10, 140.0, 0.0, self.BOUNDS), 5.0)
        # q=1.5 -> q は 1.0 にクランプ -> rank=10.0 -> 140.0
        self.assertAlmostEqual(pd.quantile_ms(buckets, 10, 140.0, 1.5, self.BOUNDS), 140.0)

    def test_buckets_sum_less_than_count_returns_top(self):
        self.assertEqual(pd.quantile_ms([1, 1], 10, 88.0, 0.9, self.BOUNDS), 88.0)


if __name__ == "__main__":
    unittest.main()
