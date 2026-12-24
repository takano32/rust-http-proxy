#!/usr/bin/env python3
"""`scripts/snapshot-summary.py` (T14.4) の単体テスト。

    python3 -m unittest discover -s scripts        # リポジトリの根から

入力は `snapshot-diff.py` の試験と同じ**架空の**スナップショット 2 枚
(`testdata/snapshot-a.json` / `snapshot-b.json`) と、その場で書き換えた写し。
**本物のスナップショット (利用者の閲覧先が並ぶ) は入れない**。
"""

import contextlib
import io
import json
import os
import tempfile
import unittest

import _testing

HERE = os.path.dirname(os.path.abspath(__file__))
DATA = os.path.join(HERE, "testdata")


ss = _testing.load("snapshot_summary", "snapshot-summary.py")

A = os.path.join(DATA, "snapshot-a.json")
B = os.path.join(DATA, "snapshot-b.json")


def read(path):
    with open(path, encoding="utf-8") as f:
        return json.load(f)


def rebuilt(snap):
    """`.rrd` を作り直した後の 1 枚にする (`other` の通算を前の 100 の半分未満に落とす。T39.4)。"""
    for h in snap["hosts"]["hosts"]:
        if h["host"] == "other":
            h["requests"] = 10
    return snap


def run(argv):
    """Markdown を文字列で受け取る。"""
    return _testing.run_main(ss, argv)


@contextlib.contextmanager
def written(**snaps):
    """書き換えたスナップショットを一時ディレクトリに置いて、そのパスを返す。"""
    with tempfile.TemporaryDirectory() as tmp:
        paths = {}
        for name, body in snaps.items():
            paths[name] = os.path.join(tmp, name + ".json")
            with open(paths[name], "w", encoding="utf-8") as f:
                json.dump(body, f)
        yield paths


class Errors(unittest.TestCase):
    """要点の「エラー」の行 (T14.99 で負の数が出た所)。"""

    def test_the_difference_is_matched_by_host_key(self):
        # beta 3 → 6、delta 1 → 3 で +5 (原因 dns +2・reset +2・tls +1)
        md = run([B, "--prev", A])
        self.assertIn("- エラー: 5 件 (`/hosts` をホストの鍵で突き合わせた差分)"
                      " / 原因 dns 2 reset 2 tls 1 / 個票 3 件", md)

    def test_without_prev_it_is_the_total_of_the_newer_table(self):
        md = run([B])
        self.assertIn("- エラー: 9 件 (`/hosts` の合計) / 原因 dns 4 refused 1 timeout 1"
                      " reset 2 tls 1 / 個票 3 件", md)

    def test_a_host_that_dropped_out_of_a_truncated_table_is_not_subtracted(self):
        """**表ごとの合計を引くと負になる**のが T14.99 で見つかった不具合。

        後の `/hosts` から消えたホストのぶん (ここでは 9 件) が、そのまま合計から
        引かれて「エラー −4 件 / 原因 dns −7」のような数になっていた。
        """
        a, b = read(A), read(B)
        a["hosts"]["hosts"].append({
            "host": "connect://vanished.example.jp:443", "requests": 10, "timed": 10,
            "avg_ms": 5.0, "p50_ms": 5.0, "p95_ms": 5.0, "max_ms": 9, "bytes": 0,
            "dns_misses": 0, "dns_ms_sum": 0.0, "connect_ms_sum": 0.0,
            "errors": 9, "errors_by_cause": [9, 0, 0, 0, 0, 0, 0, 0]})
        for snap, shown in ((a, 7), (b, 6)):
            snap["hosts"].update(truncated=True, count=1000, shown=shown)
        with written(a=a, b=b) as paths:
            md = run([paths["b"], "--prev", paths["a"]])
        self.assertIn("- エラー: 5 件 (`/hosts` をホストの鍵で突き合わせた差分)", md)
        self.assertNotIn("- エラー: -4 件", md)
        # 消えたのは足した 1 件と、もともと B に無い `old.example.jp` (エラー 0) の 2 件
        self.assertIn("消えたホスト 2 件 (通算のエラー 9 件) は差分から外した", md)
        self.assertIn("`/hosts` は **256 KiB で切れている** (7/1,000 件、6/1,000 件)", md)

    def test_a_rebuilt_rrd_says_it_cannot_subtract(self):
        """ホスト 1 件の通算が**減って**いて `other` も減っていたら `.rrd` の作り直し (引き算しない)。"""
        b = rebuilt(read(B))
        b["hosts"]["hosts"][1]["errors"] = 1          # 前 (3) より小さい
        with written(b=b) as paths:
            md = run([paths["b"], "--prev", A])
        self.assertIn("- エラー: **引き算できない** (1 ホストで `/hosts` の通算が減っている", md)

    def test_a_rotating_table_leaves_out_only_the_readded_host(self):
        """`other` が減っていなければ、減ったホストは満杯の表から捨てて入れ直した行 (T39.4)。

        0.38.10 の締めでは `hosts_evicted` 1,430 回の間に 2 ホストのエラーの通算が減り、
        差分ごと「引き算できない」になっていた。
        """
        b = read(B)
        b["hosts"]["hosts"][1]["errors"] = 1          # 前 (3) より小さい
        with written(b=b) as paths:
            md = run([paths["b"], "--prev", A])
        self.assertNotIn("引き算できない", md)
        self.assertIn("  - 満杯の表から捨てられてから入れ直したホスト 1 件 (通算のエラーが"
                      "前より減った行) は差分から外した (作り直しではない。T39.4)", md)

    def test_the_records_have_a_readable_time(self):
        """`snapshot-diff.py` の「エラーの原因別」と同じ綴りにする (epoch のままだと時間帯が読めない)。"""
        md = run([B, "--prev", A])
        self.assertIn("  - `2026-09-10 14:20:00Z` connect", md)
        self.assertNotIn("`1789050000`", md)


def with_repeats(snap, index, repeats, last_at):
    """`/errors` の 1 行を「まとめた行」(T20.3) にした写しを返す (ほかの行は欄なしのまま)。"""
    out = json.loads(json.dumps(snap))
    row = out["errors"]["errors"][index]
    row["repeats"] = repeats
    row["last_at"] = last_at
    return out


class Repeats(unittest.TestCase):
    """同じ失敗を 1 行にまとめた個票 (T20.3。`repeats` と `last_at`) の数え方と表示。"""

    def test_the_count_adds_the_repeats_and_shows_the_rows(self):
        # 3 行のうち 1 行が 1,000 回ぶん → 1,002 件 (3 行)
        with written(b=with_repeats(read(B), 0, 1000, 1789080000)) as paths:
            md = run([paths["b"], "--prev", A])
        self.assertIn(" / 原因 dns 2 reset 2 tls 1 / 個票 1,002 件 (3 行)\n", md)

    def test_a_merged_row_shows_the_times_and_the_last_time(self):
        with written(b=with_repeats(read(B), 0, 1000, 1789080000)) as paths:
            md = run([paths["b"], "--prev", A])
        self.assertIn("  - `2026-09-10 14:20:00Z` connect beta.example.jp:443 → 502"
                      " (dns、dns 2000 ms / connect 0 ms、from 192.0.2.10)"
                      " ×1,000 (最後 `2026-09-10 22:40:00Z`)\n", md)
        # まとめていない行には何も付かない
        self.assertIn("from 198.51.100.7)\n", md)
        self.assertEqual(md.count(") ×"), 1)

    def test_a_snapshot_without_the_field_reads_as_one_each(self):
        """`repeats` の無い版 (`0.18.0` まで) の出力は 1 文字も変わらない。"""
        md = run([B, "--prev", A])
        self.assertIn(" / 個票 3 件\n", md)
        self.assertNotIn("行)", md)
        self.assertNotIn(") ×", md)

    def test_one_and_broken_values_are_one(self):
        for bad in (1, 0, -3, None, "7", 2.5, True):
            self.assertEqual(ss.repeats({"repeats": bad}), 1, bad)
        self.assertEqual(ss.repeats({}), 1)
        self.assertEqual(ss.repeats({"repeats": 2}), 2)
        b = read(B)
        for row in b["errors"]["errors"]:
            row["repeats"], row["last_at"] = 1, row["at"]
        with written(b=b) as paths:
            # 大きさの行 (T29.16) は書き直したファイルのバイト数なので外して比べる
            def body(md):
                return "".join(line for line in md.splitlines(True) if not line.startswith("- 大きさ: "))
            self.assertEqual(body(run([paths["b"], "--prev", A])), body(run([B, "--prev", A])))

    def test_the_rebuilt_rrd_line_counts_the_same_way(self):
        b = rebuilt(with_repeats(read(B), 1, 40, 1789070000))
        b["hosts"]["hosts"][1]["errors"] = 1          # 前 (3) より小さい
        with written(b=b) as paths:
            md = run([paths["b"], "--prev", A])
        self.assertIn("`scripts/snapshot-diff.py` の「エラーの原因別」を見ること) / 個票 42 件 (3 行)\n", md)


class RepeatsInTheDiff(unittest.TestCase):
    """`snapshot-diff.py` の「エラーの原因別」も同じ数え方をする (T20.3)。

    `test_snapshot_diff.py` は 2,000 行の目安の手前なので、こちらに置いてある。
    """

    @classmethod
    def setUpClass(cls):
        cls.sd = _testing.load("snapshot_diff_for_repeats", "snapshot-diff.py")

    def diff(self, b):
        out = io.StringIO()
        with written(b=b) as paths, contextlib.redirect_stdout(out):
            self.sd.main([A, paths["b"]])
            # 見出しに一時ファイルの場所が入るので、比べられるように名前だけにする
            return out.getvalue().replace(paths["b"], "b.json")

    def test_the_window_count_and_the_causes_add_the_repeats(self):
        md = self.diff(with_repeats(read(B), 0, 1000, 1789080000))
        self.assertIn("- `/errors` の個票: 窓の中 **1,001 件** (2 行) (雪像には 3 行)"
                      " / 原因 dns 1000、reset 1\n", md)
        self.assertIn("from 192.0.2.10) ×1,000 (最後 `2026-09-10 22:40:00Z`)\n", md)

    def test_a_row_that_started_before_the_window_is_kept_when_it_still_repeats(self):
        # 3 行目は A を取る前 (1788990000) にできた行。最後の 1 回が窓の中なら入れる
        md = self.diff(with_repeats(read(B), 2, 50, 1789000100))
        self.assertIn("窓の中 **52 件** (3 行) (雪像には 3 行) / 原因 dns 51、reset 1\n", md)
        self.assertIn("`2026-09-09 21:40:00Z` connect beta.example.jp:443", md)
        # 最後の 1 回も窓より前なら、今までどおり落とす
        md = self.diff(with_repeats(read(B), 2, 50, 1788999000))
        self.assertIn("窓の中 **2 件** (雪像には 3 件) / 原因 dns 1、reset 1\n", md)

    def test_a_snapshot_without_the_field_prints_as_before(self):
        plain = self.diff(read(B))
        self.assertIn("- `/errors` の個票: 窓の中 **2 件** (雪像には 3 件) / 原因 dns 1、reset 1\n",
                      plain)
        self.assertNotIn(") ×", plain)
        b = read(B)
        for row in b["errors"]["errors"]:
            row["repeats"], row["last_at"] = 1, row["at"]
        self.assertEqual(self.diff(b), plain)


class Restart(unittest.TestCase):
    """再起動をまたいだら `/status` の通算は引き算しない (T14.99)。"""

    def pair(self, same_version):
        """後のスナップショット (`/status` の通算 1,200 件) と、その 24 時間前のスナップショット。"""
        b = read(B)
        b["status"].update(uptime_secs=43200, total_requests=1200)
        b["uptime_secs"] = 43200
        a = read(B)
        a["taken_at"] = b["taken_at"] - 86400
        if same_version:
            # 24 時間ぶん `uptime_secs` が伸びていれば再起動していない
            a["status"].update(uptime_secs=200000 - 86400, total_requests=200)
            b["status"].update(uptime_secs=200000)
            b["uptime_secs"] = 200000
        else:
            # 版が違えば再起動 (`uptime_secs` は 61 秒 → 43,200 秒で**減っていない**)
            a["version"] = a["status"]["version"] = "0.1.0+aaaaaaa"
            a["status"].update(uptime_secs=61, total_requests=11)
        a["status"]["dns"].update(misses=1, miss_ms_sum=10.0, refreshes=0)
        b["status"]["dns"].update(misses=484, miss_ms_sum=7900.0, refreshes=9223)
        return a, b

    def test_a_restart_that_only_shows_in_the_version_is_caught(self):
        """`uptime_secs` の大小だけだと、**再起動の直後に取った**スナップショットを見落とす。"""
        a, b = self.pair(same_version=False)
        with written(a=a, b=b) as paths:
            md = run([paths["b"], "--prev", paths["a"]])
        self.assertIn("**再起動をまたいでいる**", md)
        self.assertIn("は「起動から」の値**", md)
        self.assertIn("| 要求 | 1,200 ", md)              # 1,200 − 11 にしない
        # 484 − 1 にしない。閾 0.15 と読み違えないよう 1 要求あたりは 3 桁
        self.assertIn("| ミス | 484 (0.403 /要求) |", md)
        self.assertIn("| 表 / warm / 引き直し | 12 / 3 / 9,223 |", md)

    def test_without_a_restart_the_totals_are_still_subtracted(self):
        a, b = self.pair(same_version=True)
        with written(a=a, b=b) as paths:
            md = run([paths["b"], "--prev", paths["a"]])
        self.assertNotIn("再起動をまたいでいる", md)
        self.assertIn("| 要求 | 1,000 ", md)              # 1,200 − 200
        self.assertIn("| ミス | 483 ", md)                # 484 − 1


class Truncated(unittest.TestCase):
    """256 KiB で切れた部を先頭で知らせる (T14.99)。"""

    def test_the_truncated_parts_are_listed(self):
        b = read(B)
        b["hosts"].update(truncated=True, count=1000, shown=6)
        # `profile` は T15.0 の fixture で `parts` に入ったので、ここでは切れた形に差し替える
        b["profile"] = {"samples": [], "count": 720, "shown": 456, "truncated": True}
        with written(b=b) as paths:
            md = run([paths["b"]])
        self.assertIn("- **応答が 256 KiB で切れている部**: `hosts` (6/1,000 件)、"
                      "`profile` (456/720 件)", md)

    def test_a_nested_part_name_is_followed(self):
        """`parts` の名前は `history.5` のような入れ子もある。"""
        b = read(B)
        b["history"]["5"].update(truncated=True, count=4320, shown=2000)
        with written(b=b) as paths:
            md = run([paths["b"]])
        self.assertIn("`history.5` (2,000/4,320 件)", md)

    def test_nothing_is_printed_when_no_part_is_cut(self):
        self.assertNotIn("応答が 256 KiB で切れている部", run([B]))

    def test_the_dropped_line_names_the_limit_of_the_snapshot(self):
        """落とした部の行は、その 1 枚の `limit_bytes` を書く (T39.8 で `/snapshot` も 6 MiB になった)。"""
        b = read(B)
        b["limit_bytes"] = 6 * 1024 * 1024
        b["dropped"] = ["recent"]
        with written(b=b) as paths:
            md = run([paths["b"]])
        self.assertIn("- **上限 6,291,456 B を越えたので落とした部分**: recent", md)


class Recent(unittest.TestCase):
    """個票の「そろっている窓」(T14.99)。"""

    def snapshot(self, truncated):
        b = read(B)
        b["dropped"] = []
        # 3 本: 取得の 2 時間前に開いて 1 時間前に閉じた 1 本と、直前の 2 本
        b["recent"] = {
            "recent": [
                {"id": 3, "at": b["taken_at"] - 7200, "secs": 3600, "reason": "server_eof",
                 "kind": "connect", "client": "192.0.2.10", "target": "alpha.example.jp:443",
                 "up": 1024, "down": 2048, "ms": {"connect": 5, "dns": 1}},
                {"id": 4, "at": b["taken_at"] - 600, "secs": 60, "reason": "client_eof",
                 "kind": "connect", "client": "192.0.2.10", "target": "beta.example.jp:443",
                 "up": 10, "down": 20, "ms": {"connect": 7, "dns": 0}},
                {"id": 5, "at": b["taken_at"] - 300, "secs": 30, "reason": "client_eof",
                 "kind": "connect", "client": "192.0.2.10", "target": "beta.example.jp:443",
                 "up": 10, "down": 20, "ms": {"connect": 9, "dns": 0}},
            ],
            "count": 3, "shown": 3, "recorded": 900, "truncated": truncated}
        return b

    def test_the_window_starts_at_the_earliest_close_not_the_earliest_open(self):
        with written(b=self.snapshot(True)) as paths:
            md = run([paths["b"]])
        # 最小の `at` は 22:26:40Z だが、そろっているのは最小の `at + secs` から
        self.assertIn("  - そろっている窓: 2026-09-10 23:26:40Z → 2026-09-11 00:26:40Z"
                      " (`min(at + secs)` から取得まで)", md)
        self.assertIn("**これより前に閉じた接続は応答から落ちている**", md)

    def test_a_complete_answer_has_no_caveat(self):
        with written(b=self.snapshot(False)) as paths:
            md = run([paths["b"]])
        self.assertIn("  - そろっている窓: 2026-09-10 23:26:40Z", md)
        self.assertNotIn("応答から落ちている", md)


class Cpu(unittest.TestCase):
    """CPU の表 (`/profile` + `kernel.cgroup_cpu`。T15.0)。"""

    def test_the_cores_are_printed_with_three_digits(self):
        """**1 桁だと 0.006 コアも 0.04 コアも「0.0」に潰れる** (張り付きが読めない)。"""
        md = run([B])
        self.assertIn("| 使用 | 0.006 コア / 割り当て 2.0 コア の **0.3%**"
                      " (`/profile` 3 標本 × 60 秒) |", md)

    def test_the_throttled_share_is_a_ratio_not_a_count(self):
        """「41 回絞られた」だけでは 41/8,123 なのか 41/41 なのか決まらない (T15.0)。"""
        self.assertIn("| 絞られた周期 | **0.5%** (41/8,123)、起動から 0.8% (30/4,000) |",
                      run([B]))

    def test_without_nr_periods_the_ratio_is_not_printed(self):
        b = read(B)
        del b["status"]["kernel"]["cgroup_cpu"]["nr_periods"]
        with written(b=b) as paths:
            md = run([paths["b"]])
        self.assertIn("**この版に分母 `nr_periods` が無い**ので割合は出せない", md)
        self.assertNotIn("| 絞られた周期 | **", md)

    def test_the_top_threads_are_summed_over_the_window(self):
        """上位スレッドは**窓ごとに出る**ので、tid で足してから並べ直す。"""
        md = run([B])
        self.assertIn("| 上位スレッド | `conn-7` (tid 41、conn、540 ms、走行 126 標本)、"
                      "`conn-3` (tid 39、conn、180 ms、走行 36 標本)", md)

    def test_the_run_delay_is_per_role_and_sorted(self):
        self.assertIn("| 走れずに待った (`run_delay_us`) | conn 45.0 ms、", run([B]))

    def test_a_kernel_without_schedstat_has_no_run_delay_row(self):
        b = read(B)
        for row in b["profile"]["samples"]:
            row[9] = None
        with written(b=b) as paths:
            md = run([paths["b"]])
        self.assertIn("| 上位スレッド |", md)
        self.assertNotIn("run_delay_us", md)

    def test_the_user_and_kernel_split_is_one_row(self):
        """T16.0: コンテナ (cgroup の起動から)・プロセス・役割の上位 3 つを「ユーザー / カーネル」で。"""
        b = read(B)
        p = b["profile"]
        p["keys"] = p["keys"] + ["user_us", "cpu_user_us"]
        # プロセスの CPU 1,080 ms のうち 3 割がユーザー空間。役割も 3 割 (conn / history / accept)
        for row, user in zip(p["samples"], (108000, 102000, 114000)):
            role_user = [300, 72000, 0, 0, 2700, 0, 0, 0, 0]
            row.extend([role_user, user])
        since = b["status"]["kernel"]["cgroup_cpu"]["since_start"]
        since.update(usage_usec=4_000_000, user_usec=1_200_000, system_usec=2_800_000)
        with written(b=b) as paths:
            md = run([paths["b"]])
        self.assertIn("| ユーザー / カーネル | コンテナ (起動から) 1.2 / 2.8 秒 (ユーザー **30.0%**)。"
                      "プロセス 324 / 756 ms (ユーザー **30.0%**)。"
                      "役割の上位 conn 216 / 504 ms、history 8 / 19 ms、accept 1 / 3 ms |", md)

    def test_a_snapshot_without_the_split_has_no_user_kernel_row(self):
        """T16.0 より前の版 (`user_us` も `user_usec` も無い) では行ごと出さない。"""
        md = run([B])
        self.assertIn("| 使用 |", md)
        self.assertNotIn("| ユーザー / カーネル |", md)

    def test_a_snapshot_without_profile_or_kernel_has_no_cpu_table(self):
        """古いスナップショット (A) には `/profile` も `kernel` も無いので表ごと出さない。"""
        self.assertNotIn("| CPU | 値 |", run([A]))

    def test_the_kernel_alone_is_enough_for_the_throttling_row(self):
        b = read(B)
        del b["profile"]
        b["parts"].remove("profile")
        with written(b=b) as paths:
            md = run([paths["b"]])
        self.assertIn("| 絞られた周期 |", md)
        self.assertNotIn("| 使用 |", md)


# T40.1 の材料: 0.39.13 の 24 時間ぶんの `/profile?res=60` (1,440 標本。`conn_split` のある版) の匿名の写しと、
# `conn_split` の無い版の同じ口 (T17.16 の 2026-09-26)。
# **1126 の写しは無ければ飛ばさずに落とす** (0.40.0 の締めの「前」の CPU の材料でもある。`collect-deployed.sh` の `PROFILE_BEFORE`)
PROFILE_1126 = os.path.join(DATA, "deployed-2026-11-26-profile_res_60.anon.json")
PROFILE_0926 = os.path.join(DATA, "deployed-2026-09-26-profile_res_60.anon.json")


def with_conn_split(snap, splits=((30000, 150000, 60000), (20000, 140000, 70000), (40000, 160000, 50000))):
    """`/profile` の部に `conn_split` (T39.11。頭の名前と、標本の末尾の `[request, relay, idle]` の us) を足した写し。

    既定の 3 行は、B の 3 標本の `conn` 役の CPU (240 / 230 / 250 ms) をそれぞれ 3 つに分けたもの。
    """
    out = json.loads(json.dumps(snap))
    p = out["profile"]
    p["conn_split"] = ["request", "relay", "idle"]
    p["keys"] = p["keys"] + ["conn_split"]
    for row, split in zip(p["samples"], splits):
        row.append(list(split))
    return out


class ConnSplit(unittest.TestCase):
    """CPU の表の末尾の `conn` 役の内訳の行 (`/profile` の `conn_split`。T40.1)。表示だけで、判定には使わない。"""

    HEAD = "| `conn` 役の内訳 (`conn_split`) | "
    NOTE = " (**ぶれが大きいので判定には使わない**: 同じ版の 24 時間 2 つで 2 倍違った。T40.1) |"

    def row(self, md):
        rows = [x for x in md.splitlines() if x.startswith(self.HEAD)]
        self.assertEqual(len(rows), 1, md)
        return rows[0]

    def test_the_24_hours_of_0_39_13_come_from_the_profile_file(self):
        """材料は `--profile` (24 時間ぶんの `/profile?res=60`) があればそちら。どちらを使ったかと窓の長さを書く。

        数字は 0.39.13 の 2026-11-26 の 24 時間 (要求 0.59 秒・中継 9.09 秒・空き 5.96 秒、要求 17,932 本)。
        同じ版の 2 日前の 24 時間は 要求 1.12 秒 ÷ 17,089 本 = 65.5 us/要求 で、us/要求 は 2 倍ぶれた (合計は
        16.55 → 15.64 秒)。だから行に「判定には使わない」と書く。
        """
        md = run([B, "--profile", PROFILE_1126])
        row = self.row(md)
        self.assertEqual(row, self.HEAD + "要求 0.59 秒 (3.8%)・中継 9.09 秒 (58.1%)・空き 5.96 秒 (38.1%)、"
                         "計 15.64 秒 (`--profile` の `/profile?res=60` 1,440 標本 × 60 秒 = 24.0 時間)。"
                         "要求の分 ÷ 窓の要求 17,932 本 = 32.9 us/要求" + self.NOTE)
        # CPU の表のいちばん下 (「走れずに待った」の次で、表はそこで終わる)。ほかの行は `--profile` で変わらない
        lines = md.splitlines()
        at = lines.index(row)
        self.assertTrue(lines[at - 1].startswith("| 走れずに待った (`run_delay_us`) | "), lines[at - 1])
        self.assertEqual(lines[at + 1], "")
        self.assertEqual(lines[:at] + lines[at + 1:], run([B]).splitlines())

    def test_the_split_of_the_fixture_adds_up_to_the_conn_role(self):
        """`conn_split` の 3 つの和は `threads` の `conn` の `cpu_us` と同じ (S22)。写しの 24 時間は 15.64 秒。"""
        p = read(PROFILE_1126)
        got = ss.conn_split_totals(p)
        self.assertEqual(got, {"names": ["request", "relay", "idle"], "us": [590000, 9090000, 5960000],
                               "requests": 17932, "samples": 1440, "interval_secs": 60, "secs": 86400})
        ti, ri = p["keys"].index("threads"), p["roles"].index("conn")
        conn = sum(row[ti][ri][0] for row in p["samples"] if row[ti] and row[ti][ri])
        self.assertEqual(sum(got["us"]), conn)

    def test_without_the_profile_file_the_part_of_the_snapshot_is_used(self):
        with written(b=with_conn_split(read(B))) as paths:
            md = run([paths["b"]])
        self.assertEqual(self.row(md), self.HEAD + "要求 0.09 秒 (12.5%)・中継 0.45 秒 (62.5%)・空き 0.18 秒 (25.0%)、"
                         "計 0.72 秒 (スナップショットの `/profile` の部 3 標本 × 60 秒 = 3.0 分)。"
                         "要求の分 ÷ 窓の要求 9 本 = 10,000.0 us/要求" + self.NOTE)

    def test_the_way_the_cpu_was_counted_is_written_when_the_profile_says_it(self):
        """頭の `cpu_source` (T41.2) があれば、役割ごとの CPU の数え方を窓の長さの後ろに書く。無い版は何も足さない。"""
        b = with_conn_split(read(B))
        for source, label in (("schedstat", "`schedstat` の ns (T41.2)"), ("stat", "`stat` の 10 ms の tick")):
            b["profile"]["cpu_source"] = source
            with written(b=b) as paths:
                md = run([paths["b"]])
            self.assertIn("= 3.0 分)。数え方は " + label + "。要求の分 ÷ 窓の要求 9 本", self.row(md))

    def test_a_version_without_the_split_has_no_row(self):
        """`conn_split` の無い版 (0.39.11 より前) では行ごと出さない。`--profile` を渡しても、そこにも無ければ同じ。"""
        md = run([B])
        self.assertIn("| 走れずに待った (`run_delay_us`) | ", md)
        self.assertNotIn("conn_split", md)
        self.assertEqual(run([B, "--profile", PROFILE_0926]), md)

    def test_a_profile_file_without_the_split_falls_back_to_the_snapshot(self):
        with written(b=with_conn_split(read(B))) as paths:
            md = run([paths["b"], "--profile", PROFILE_0926])
        self.assertIn("計 0.72 秒 (スナップショットの `/profile` の部 3 標本 × 60 秒 = 3.0 分)。", self.row(md))

    def test_a_window_without_requests_has_no_per_request_figure(self):
        b = with_conn_split(read(B))
        for row in b["profile"]["samples"]:
            row[b["profile"]["keys"].index("requests")] = 0
        with written(b=b) as paths:
            row = self.row(run([paths["b"]]))
        self.assertTrue(row.endswith("= 3.0 分)。窓の要求が 0 本なので us/要求 は出さない |"), row)

    def test_a_window_without_cpu_has_no_shares(self):
        """標本取りを止めた設定 (`PROXY_PROFILE_SAMPLE_MS=0`) では `conn_split` は 0 (S22)。割合は出さない (0 で割らない)。"""
        with written(b=with_conn_split(read(B), [(0, 0, 0)] * 3)) as paths:
            row = self.row(run([paths["b"]]))
        self.assertIn(self.HEAD + "要求 0.00 秒・中継 0.00 秒・空き 0.00 秒、計 0.00 秒 (スナップショットの `/profile` の部 ", row)
        self.assertIn("要求の分 ÷ 窓の要求 9 本 = 0.0 us/要求", row)

    def test_the_row_alone_is_enough_for_the_table(self):
        """スナップショットに `/profile` も `kernel` も無くても (A)、`--profile` に内訳があれば表はその 1 行で出す。"""
        self.assertNotIn("| CPU | 値 |", run([A]))
        lines = run([A, "--profile", PROFILE_1126]).splitlines()
        at = lines.index("| CPU | 値 |")
        self.assertEqual(lines[at + 1], "|---|---|")
        self.assertTrue(lines[at + 2].startswith(self.HEAD + "要求 0.59 秒 (3.8%)・"), lines[at + 2])
        self.assertEqual(lines[at + 3], "")

    def test_the_columns_are_found_by_name(self):
        """位置ではなく `keys` と頭の `conn_split` の名前で引く。知らない名前はそのまま出す。"""
        p = {"interval_secs": 5, "conn_split": ["idle", "request", "later"],
             "keys": ["conn_split", "t", "requests"],
             "samples": [[[100, 300, 50], 10, 2], [[0, 700, 50], 15, 3], [0, 20, 9], [None]]}
        got = ss.conn_split_totals(p)
        # 内訳の入っていない標本 (列が `0` や `null`) は、要求の数にも窓の長さにも数えない
        self.assertEqual((got["us"], got["requests"], got["samples"], got["secs"]), ([100, 1000, 100], 5, 2, 10))
        row = ss.conn_split_line({}, p)
        self.assertIn("空き 0.00 秒 (8.3%)・要求 0.00 秒 (83.3%)・later 0.00 秒 (8.3%)、計 0.00 秒 ", row)
        self.assertIn(" 2 標本 × 5 秒 = 0.2 分)。要求の分 ÷ 窓の要求 5 本 = 200.0 us/要求", row)

    def test_missing_pieces_give_no_totals(self):
        base = {"interval_secs": 60, "conn_split": ["request", "relay", "idle"],
                "keys": ["t", "requests", "conn_split"], "samples": [[1, 2, [3, 4, 5]]]}
        self.assertEqual(ss.conn_split_totals(base)["us"], [3, 4, 5])
        for broken in ({**base, "conn_split": None}, {**base, "keys": ["t", "requests"]},
                       {**base, "samples": []}, {**base, "samples": [[1, 2]]}, {}, None, []):
            self.assertIsNone(ss.conn_split_totals(broken), broken)
        self.assertIsNone(ss.conn_split_line({}, None))

    def test_the_span_is_in_hours_or_minutes(self):
        self.assertEqual([ss.span_text(s) for s in (86400, 3600, 3599, 180, 0)],
                         ["24.0 時間", "1.0 時間", "60.0 分", "3.0 分", "0.0 分"])


class MissKinds(unittest.TestCase):
    """名前解決のミスの種類別と引き直しの様子 (T15.0)。"""

    def test_the_kinds_are_printed_in_the_order_of_the_json(self):
        self.assertIn("| ミスの種類別 (起動から) | cold 12 / expired 24 / warm_stale 3"
                      " / negative 1 |", run([B]))

    def test_the_refresh_failures_and_the_late_ones_are_printed(self):
        self.assertIn("| 引き直しの失敗 / 遅れ / 最大 (起動から) | 2 回 / 1 回 / 260.0 ms |",
                      run([B]))

    def test_an_old_snapshot_has_neither_row(self):
        md = run([A])
        self.assertNotIn("ミスの種類別", md)
        self.assertNotIn("引き直しの失敗", md)


class Wait(unittest.TestCase):
    """利用者が待つ時間の行 (`/history` の `waits`。T15.0)。"""

    def test_the_row_uses_the_waits_column_for_the_count(self):
        # 直近 1 日 (res=60) の 1 標本: 3 本・合計 27 ms・[5,10) ms のバケツ
        self.assertIn("| 利用者が待つ `wait` (直近 1 日) | 3 本 | 9.0 ms | 7.5 / 9.8 ms | 12 ms |",
                      run([B]))

    def test_an_old_snapshot_says_the_column_is_missing(self):
        """**「0 本」と書くと「誰も待っていない」と読まれる**ので、列の有無は分けて書く。

        部は入っているのに列だけ無い = **その版が測っていない**。
        """
        b = read(B)
        h = b["history"]["60"]
        i = h["keys"].index("waits")
        del h["keys"][i:i + 4]                       # `waits` から `wait_buckets` までの 4 列
        for row in h["samples"]:
            del row[i:i + 4]
        with written(b=b) as paths:
            md = run([paths["b"]])
        self.assertIn("| 利用者が待つ `wait` (直近 1 日) | (このスナップショットにその列は無い) |", md)

    def test_a_dropped_part_is_not_a_missing_column(self):
        """`history.5` は `/snapshot` の `DROP_ORDER` に入っていて**落ちることがある**。

        落ちたときに「その列は無い」と書くと「この版は connect を測っていない」と
        読まれる (T15.0 のレビュー)。
        """
        b = read(B)
        del b["history"]["5"]
        b["parts"] = [p for p in b["parts"] if p != "history.5"]
        b["dropped"] = (b.get("dropped") or []) + ["history.5"]
        with written(b=b) as paths:
            md = run([paths["b"]])
        self.assertIn("| CONNECT 確立 (直近 1 時間) | (この部はスナップショットに入っていない) |", md)
        # 部が丸ごと無い A も同じ (`history.60` がそもそも入っていない)
        self.assertIn("| 利用者が待つ `wait` (直近 1 日) | (この部はスナップショットに入っていない) |", run([A]))

    def test_a_real_zero_is_still_zero(self):
        b = read(B)
        h = b["history"]["60"]
        i = h["keys"].index("waits")
        for row in h["samples"]:
            row[i] = 0
            row[i + 3] = [0] * 13
        with written(b=b) as paths:
            md = run([paths["b"]])
        self.assertIn("| 利用者が待つ `wait` (直近 1 日) | 0 本 |", md)


class StuckTunnels(unittest.TestCase):
    """動かないトンネル (`idle_secs` ≥ 300 秒。T15.0)。"""

    def test_only_the_tunnels_over_the_threshold_are_listed(self):
        """預かり中の 280 秒の 1 本は閾の下なので入らない。"""
        md = run([B])
        self.assertIn("  - **動かないトンネル (`idle_secs` ≥ 300 秒)**: 2 本"
                      " (半閉じ 2 本、`spins` の合計 3,050,000)", md)
        self.assertNotIn("zeta.example.jp", md)

    def test_the_evidence_is_on_one_line(self):
        self.assertIn("    - `alpha.example.jp:443` idle 98,800 秒 / 齢 99,000 秒 / 8.9 KiB"
                      " / 0 bps / tid 41 / spins 1,840,000 / 半閉じ client 98,800 秒"
                      " / revents client=`HUP|ERR`", run([B]))

    def test_a_default_row_prints_without_the_new_fields(self):
        """`/connections` は**既定のままの欄を 1 バイトも出さない**ので「無ければ既定値」。"""
        b = read(B)
        b["connections"]["connections"] = [
            {"id": 1, "client": "192.0.2.10", "target": "alpha.example.jp:443",
             "kind": "connect", "state": "relaying", "age_secs": 900, "bytes": 10,
             "fds": 2, "rate_bps": 0, "idle_secs": 800}]
        with written(b=b) as paths:
            md = run([paths["b"]])
        self.assertIn("    - `alpha.example.jp:443` idle 800 秒 / 齢 900 秒 / 10 B / 0 bps\n", md)
        self.assertIn("(半閉じ 0 本、`spins` の合計 0)", md)

    def test_nothing_is_printed_when_no_tunnel_is_stuck(self):
        b = read(B)
        for c in b["connections"]["connections"]:
            c.pop("idle_secs", None)
        with written(b=b) as paths:
            md = run([paths["b"]])
        self.assertIn("- いまの接続 (`/connections`): 5 本", md)
        self.assertNotIn("動かないトンネル", md)


class StatusBefore(unittest.TestCase):
    """RSS だけはスナップショットの**前**に取った `/status` を使う (T15.0)。"""

    def test_the_rss_comes_from_the_status_taken_before_the_snapshot(self):
        # スナップショットを配ること自体が RSS を約 1.0 MB 押し上げるので、スナップショットの中の 20.0 MiB とは違う値
        st = {"status": "ok", "cache": {"system": {"process_rss_bytes": 19 << 20}}}
        with written(before=st) as paths:
            md = run([B, "--status-before", paths["before"]])
        self.assertIn("| RSS | 19.0 MiB (**RSS はスナップショットの前に取った `/status` の値**) |", md)

    def test_without_the_option_the_rss_is_the_one_in_the_snapshot(self):
        self.assertIn("| RSS | 20.0 MiB |\n", run([B]))

    def test_a_status_without_rss_falls_back_to_the_snapshot(self):
        with written(before={"status": "ok"}) as paths:
            md = run([B, "--status-before", paths["before"]])
        self.assertIn("| RSS | 20.0 MiB |\n", md)


class Anomalies(unittest.TestCase):
    """`/events` の anomaly の種類別 件/時 (T17.0c)。B は起動から 12 時間 (起動 1789043200)。"""

    def snapshot(self, extra):
        b = read(B)
        b["events"]["events"] = extra + b["events"]["events"]
        return b

    def test_the_kinds_are_counted_per_hour_since_the_start(self):
        """`cleared:` と、起動より前 (状態ファイルから読み戻した前の版) の 1 件は数えない。"""
        t = read(B)["taken_at"]
        ev = [{"at": t - 100, "kind": "anomaly", "text": "cleared: dns_slow after 5m (…)"},
              {"at": t - 400, "kind": "anomaly", "text": "dns_slow: dns miss avg 400 ms over 5m (1 misses)"},
              {"at": t - 3600, "kind": "anomaly", "text": "dns_slow: dns miss avg 300 ms over 5m (1 misses)"},
              {"at": t - 7200, "kind": "anomaly", "text": "connect_p95: connect p95 105 ms over 5m"},
              {"at": t - 7000, "kind": "anomaly", "text": "cleared: connect_p95 after 6m (…)"},
              {"at": t - 40000, "kind": "anomaly", "text": "dns_slow: dns miss avg 250 ms over 5m"},
              # 起動 (t − 43,200) より前
              {"at": t - 50000, "kind": "anomaly", "text": "dns_slow: from the previous version"},
              {"at": t - 500, "kind": "new_client", "text": "new_client: 192.0.2.99 first seen (…)"}]
        with written(b=self.snapshot(ev)) as paths:
            md = run([paths["b"]])
        self.assertIn("| `/events` の anomaly (起動から 12.0 時間) | 件 | 件/時 |\n|---|---|---|\n"
                      "| `dns_slow` | 3 | 0.250 |\n| `connect_p95` | 1 | 0.083 |\n", md)
        self.assertIn("- 収まった (`cleared:`) 2 件は数えない。起動より前の 1 件"
                      " (状態ファイルから読み戻した前の版のぶん) は外した\n", md)
        self.assertNotIn("落ちているかもしれない", md)

    def test_no_anomaly_since_the_start_is_a_zero_row(self):
        md = run([B])
        self.assertIn("| (起動から 1 件も立っていない) | 0 | — |", md)

    def test_a_full_ring_says_the_start_may_be_missing(self):
        t = read(B)["taken_at"]
        b = self.snapshot([{"at": t - 60, "kind": "anomaly", "text": "active_high: 200 of 240"}])
        # 起動 (1789043200) より前の出来事 (前の起動の `start`) は落ちた形にする
        b["events"]["events"] = [e for e in b["events"]["events"] if e["at"] >= t - b["uptime_secs"]]
        b["events"]["capacity"] = 2
        with written(b=b) as paths:
            md = run([paths["b"]])
        self.assertIn("**リングが満杯か応答が切れているので、起動直後のぶんが落ちているかもしれない**"
                      " (残っている最古は 2026-09-11 00:25:40Z)", md)

    def test_a_full_ring_that_still_holds_older_events_does_not_warn(self):
        # T32.31: 起動より前の出来事が 1 件でも残っていれば (ここでは前の起動の `start`)、起動からのぶんは
        # 落ちていない (0.30.4 のスナップショットは起動より前の 308 件と起動の `start` が残っているのに警告していた)
        t = read(B)["taken_at"]
        b = self.snapshot([{"at": t - 60, "kind": "anomaly", "text": "active_high: 200 of 240"}])
        b["events"]["capacity"] = 3
        with written(b=b) as paths:
            md = run([paths["b"]])
        self.assertNotIn("落ちているかもしれない", md)
        # 応答そのものが切れていれば今までどおり警告する
        b["events"]["truncated"] = True
        with written(b=b) as paths:
            md = run([paths["b"]])
        self.assertIn("落ちているかもしれない", md)

    def test_an_old_snapshot_has_no_table(self):
        self.assertNotIn("`/events` の anomaly", run([A]))


T3199 = os.path.join(os.path.dirname(HERE), "status", "tokyo", "2026-10-31T063104Z-snapshot.json")


@unittest.skipUnless(os.path.isfile(T3199), "tokyo の実データが無い (status/tokyo/ の T31.99 の 1 枚)")
class Deployed3231(unittest.TestCase):
    """T32.31: 0.30.4 の 48.3 時間の 1 枚は、リングが満杯でも起動より前の 308 件が残っているので警告しない。"""

    def test_t3199_events_note(self):
        md = run([T3199])
        self.assertIn("起動より前の 308 件 (状態ファイルから読み戻した前の版のぶん) は外した", md)
        self.assertNotIn("起動直後のぶんが落ちているかもしれない", md)


class ClientWatch(unittest.TestCase):
    """接続元の見張り (T17.0c)。**IP と名前はそのまま出す** (要約は手元に置くもの)。"""

    def test_a_client_missing_from_the_older_snapshot_is_new(self):
        md = run([B, "--prev", A])
        self.assertIn("「新」は 前回の取得 (2026-09-10 00:26:40Z) より後に初めて見た", md)
        # 198.51.100.7 は A に居ない。192.0.2.10 は 5,000 − 4,800 = 200 要求
        self.assertIn("| `198.51.100.7` **新** | 300 | 3 | 0 / — | 0 / — | 2026-09-10 14:20:00Z"
                      " | 2026-09-11 00:20:00Z | Mozilla/5.0 (fictional) |", md)
        # B は `/recent` を部ごと落としているので「窓」は `—` (0 本と書かない)。
        # B の 192.0.2.10 の行には `nonstandard_ports` が無い (古い版の形) ので起動からも `—`
        self.assertIn("| `192.0.2.10` | 200 | 42 | 0 / — | — / — |", md)
        self.assertIn("  - `/recent` はこのスナップショットに入っていない", md)
        self.assertIn("  - 新しく現れた接続元: 1 件: `198.51.100.7` (300 要求)", md)

    def test_without_prev_new_means_first_seen_after_the_start(self):
        """起動 (1789043200) より後に初めて見たのは 198.51.100.7 だけ。"""
        md = run([B])
        self.assertIn("「新」は 起動 (2026-09-10 12:26:40Z) より後に初めて見た", md)
        self.assertIn("| `198.51.100.7` **新** | 300 |", md)
        self.assertIn("| `192.0.2.10` | 5,000 |", md)

    def test_literal_targets_and_odd_ports_are_counted(self):
        """`/clients` の通算と、`/recent` の窓の中 (IPv6 の `[addr]:port` も IP リテラル)。"""
        b = read(B)
        b["clients"]["clients"][0].update(literal_targets=4, nonstandard_ports=2)
        t = b["taken_at"]
        rec = [("connect", "203.0.113.5:8443"),     # リテラル + 非標準
               ("connect", "[2001:db8::1]:443"),    # リテラル
               ("connect", "gamma.example.jp:22"),  # 非標準
               ("http", "delta.example.jp:8080"),   # forward は数えない (CONNECT だけ)
               ("connect", "alpha.example.jp:443")]
        b["recent"] = {"recent": [
            {"id": i, "at": t - 100 + i, "secs": 1, "reason": "client_eof", "kind": k,
             "client": "192.0.2.10", "target": tgt, "up": 0, "down": 0, "ms": {}}
            for i, (k, tgt) in enumerate(rec)], "count": 5, "shown": 5, "recorded": 5}
        b["parts"].append("recent")
        with written(b=b) as paths:
            md = run([paths["b"]])
        self.assertIn("| `192.0.2.10` | 5,000 | 42 | 4 / 2 | 2 / 2 |", md)
        self.assertIn("IP リテラル宛て 2 本、443・80 以外の CONNECT 2 本", md)
        self.assertNotIn("**このスナップショットは切れている**", md)

    def test_new_client_events_and_endpoint_only_readers_are_listed(self):
        b = read(B)
        t = b["taken_at"]
        b["events"]["events"] = [
            {"at": t - 60, "kind": "new_client",
             "text": "new_client: 198.51.100.7 first seen (1 req, first target port 443 (name), no agent)"},
            {"at": t - 90000, "kind": "new_client",
             "text": "new_client: 203.0.113.9 first seen (1 req, first target port 80 (literal), no agent)"},
        ] + b["events"]["events"]
        b["status"]["readers"] = [
            {"client": "192.0.2.10", "count": 9, "last_at": t - 5, "last_path": "/status"},
            {"client": "203.0.113.77", "count": 2, "last_at": t - 30, "last_path": "/"}]
        with written(b=b) as paths:
            md = run([paths["b"]])
        self.assertIn("  - `/events` の `new_client`: リングに 2 件 (うち 起動より後 1 件)。新しい順に:\n"
                      "    - `2026-09-11 00:25:40Z` new_client: 198.51.100.7 first seen", md)
        self.assertIn("    - `2026-09-09 23:26:40Z` (窓の外) new_client: 203.0.113.9", md)
        # プロキシとして使っている 192.0.2.10 は出さない
        self.assertIn("走査が `GET /` で来るとここにだけ残る): `203.0.113.77` 2 回"
                      " (最後 `/` 2026-09-11 00:26:10Z)\n", md)

    def test_the_host_and_port_are_split(self):
        self.assertEqual(ss.target_host_port("alpha.example.jp:443"), ("alpha.example.jp", 443))
        self.assertEqual(ss.target_host_port("[2001:db8::1]:8443"), ("2001:db8::1", 8443))
        self.assertEqual(ss.target_host_port("http://192.0.2.1:8080/x"), ("192.0.2.1", 8080))
        self.assertEqual(ss.target_host_port("noport"), ("noport", None))
        self.assertTrue(ss.is_ip_literal("2001:db8::1"))
        self.assertFalse(ss.is_ip_literal("alpha.example.jp"))

    def test_a_snapshot_without_clients_has_no_watch(self):
        b = read(B)
        del b["clients"]
        with written(b=b) as paths:
            self.assertNotIn("接続元の見張り", run([paths["b"]]))


class Bytes(unittest.TestCase):
    def test_the_unit_matches_the_divisor(self):
        """1,024 で割るなら KiB / MiB / GiB (`GB` / `MB` だと 2.4〜7.4% 小さく読める)。"""
        self.assertEqual(ss.fmt_bytes(1 << 20), "1.0 MiB")
        self.assertEqual(ss.fmt_bytes(1536), "1.5 KiB")
        self.assertEqual(ss.fmt_bytes(3 << 30), "3.0 GiB")
        self.assertEqual(ss.fmt_bytes(999), "999 B")
        self.assertIn("| 転送 | 42.0 MiB |", run([B, "--prev", A]))


class SilentRestarts(unittest.TestCase):
    """無言の再起動 (T23.2): **要点の頭に 1 行**。判定は `snapshot_criteria.silent_restarts()` と共通。

    2026-10-17 22:14:52Z のように `shutdown` を残さずに起動し直すと、heap の行が黙って
    「判定できず」になる (T22.99)。その 1 行が要点の頭に出ることを見る。
    """

    BOOT = ("version 0.22.6+000681e on port 60357 (profile default, cache on, timeout 30s, "
            "max conns 240)")
    STOP = "stop signal received; saving statistics"

    def snap(self, events, restored=0):
        """`testdata/snapshot-a.json` (events の部が無い) に、作った `/events` を載せる。"""
        a = read(A)
        a["events"] = {"events": events, "count": len(events), "kept": len(events),
                       "capacity": 512, "restored": restored, "truncated": False}
        return a

    def test_the_silent_restart_is_the_line_after_the_version(self):
        a = read(A)
        t = a["taken_at"] - a["uptime_secs"]        # いまの起動の時刻
        prev = t - 3 * 86400
        a = self.snap([{"at": prev, "kind": "start", "text": self.BOOT},
                       # 前の起動は `shutdown` を残さずに終わっている (落とされた)
                       {"at": prev + 600, "kind": "anomaly",
                        "text": "errors: 5 errors in 5m (threshold 5): dns 4, timeout 1"},
                       {"at": t - 60, "kind": "start", "text": self.BOOT}], restored=1)
        with written(a=a) as paths:
            lines = run([paths["a"]]).splitlines()
        self.assertTrue(lines[0].startswith("- 版 `0.1.0+aaaaaaa`"), lines[0])
        self.assertTrue(lines[1].startswith("- 無言の再起動: 1 回 ("), lines[1])
        self.assertIn(f"**{ss.stamp(t - 60)}** 版 `0.22.6+000681e`", lines[1])
        self.assertIn(f"前の起動は {(3 * 86400 - 60) / 3600:,.1f} 時間", lines[1])

    def test_zero_silent_restarts_is_one_line_with_what_was_checked(self):
        a = read(A)
        t = a["taken_at"] - a["uptime_secs"]
        a = self.snap([{"at": t - 3600, "kind": "start", "text": self.BOOT},
                       {"at": t - 3000, "kind": "shutdown", "text": self.STOP},
                       {"at": t - 2900, "kind": "start", "text": self.BOOT}])
        with written(a=a) as paths:
            lines = run([paths["a"]]).splitlines()
        self.assertEqual(lines[1], "- 無言の再起動: 0 件 (直前が `shutdown` の起動 1 件、"
                                   "窓の先頭など 1 件は判定できない)")

    def test_a_snapshot_without_events_says_it_cannot_be_judged(self):
        self.assertIn("- 無言の再起動: 判定できず (`/events` の部が無い)", run([A]))


ANON_0926 = os.path.join(DATA, "deployed-2026-09-26.anon.json")
ANON_0916 = os.path.join(DATA, "deployed-2026-09-16.anon.json")


@unittest.skipUnless(os.path.isfile(ANON_0926) and os.path.isfile(ANON_0916),
                     "匿名化した実データが無い")
class Anonymized(unittest.TestCase):
    """T17.16 の匿名化した実データ (2026-09-26、起動から 47.2 時間) で 1 枚の要約が組めること。

    **数字は T16.99 の `結果:` と同じ** (`dns_slow` 29 件 = 0.615 件/時)。名前は匿名化のあと
    (`host-NNNN.gNNNN.example` / `198.51.100.x` / `ua-NN`) しか出ない。
    """

    @classmethod
    def setUpClass(cls):
        cls.md = run([ANON_0926, "--prev", ANON_0916])

    def test_the_head_line(self):
        self.assertIn("- 版 `0.1.0+2e57626` / 起動から 47.2 時間", self.md)
        self.assertIn("**再起動をまたいでいる**", self.md)

    def test_the_anomaly_table_gives_the_numbers_of_t1699(self):
        self.assertIn("| `/events` の anomaly (起動から 47.2 時間) | 件 | 件/時 |\n|---|---|---|\n"
                      "| `dns_slow` | 29 | 0.615 |\n| `connect_p95` | 7 | 0.148 |\n", self.md)

    def test_only_anonymized_clients_and_agents_come_out(self):
        self.assertIn("| `198.51.100.1` | 226,089 |", self.md)
        self.assertIn("| ua-01 |", self.md)
        self.assertRegex(self.md, r"host-\d{4}\.g\d{4}\.example:443")



class SnapshotSize(unittest.TestCase):
    """T29.16: スナップショットの大きさと上限 (`limit_bytes`) に対する割合・部の `truncated` を頭に 1 行。90% 以上は警告。"""

    @staticmethod
    def snap(pad, limit=4 * 1024 * 1024, truncated=False):
        s = read(B)
        s["dropped"] = []
        s["limit_bytes"] = limit
        s["recent"] = {"recent": [], "count": 2000, "shown": 580, "truncated": truncated}
        s["pad"] = "x" * pad
        if "recent" not in (s.get("parts") or []):
            s["parts"] = (s.get("parts") or []) + ["recent"]
        return s

    def test_over_four_mib_is_warned(self):
        with written(b=self.snap(4 * 1024 * 1024 + 10)) as paths:
            md = run(["--size-check", paths["b"]])
        self.assertIn("**警告**: ", md)
        self.assertIn("上限 4,194,304 B の **100.", md)

    def test_a_snapshot_joined_by_the_tool_is_judged_by_what_the_proxy_served(self):
        # T29.99: 道具が `recent`・`hosts`・`dns`・`profile` の続きを繋いで 5,241,162 B になり、上限 4 MiB の
        # 125% と警告していた (T30.2)。プロキシが返した 1 枚の大きさで判定し、繋いだあとは表示だけ
        s = self.snap(5_241_162 - 20_000)
        s["joined"] = {"parts": ["recent", "hosts"], "served_bytes": 2_100_000}
        with written(b=s) as paths:
            text, warn = ss.size_report(paths["b"], ss.load(paths["b"]))
        self.assertFalse(warn, text)
        self.assertIn("プロキシが返した 1 枚 2,100,000 B = 上限 4,194,304 B の **50.1%**", text)
        self.assertIn("`recent`・`hosts` の続きを繋いだあとは", text)
        # プロキシが返した 1 枚が 90% 以上なら、繋いでいても警告する
        s["joined"]["served_bytes"] = 3_900_000
        with written(b=s) as paths:
            text, warn = ss.size_report(paths["b"], ss.load(paths["b"]))
        self.assertTrue(warn, text)

    def test_the_daily_of_2026_10_26_is_just_under_the_warning(self):
        # 0.28.48 の日次 `2026-10-26` は 3,692,328 B = 4 MiB の 88%。`recent` は 256 KiB で切れていない
        with written(b=self.snap(3_692_328 - 20_000)) as paths:
            text, warn = ss.size_report(paths["b"], ss.load(paths["b"]))
        self.assertFalse(warn, text)
        self.assertIn("上限 4,194,304 B の **8", text)

    def test_ninety_percent_and_truncated_parts(self):
        with written(b=self.snap(int(4 * 1024 * 1024 * 0.91), truncated=True)) as paths:
            md = run([paths["b"]])
        line = [x for x in md.splitlines() if x.startswith("- 大きさ: ")]
        self.assertEqual(len(line), 1, md)
        self.assertIn("**警告**", line[0])
        self.assertIn("部の `truncated`: `recent`", line[0])

    def test_the_daily_limit_of_six_mib_is_read_from_the_snapshot(self):
        # T29.16 からの日次は `limit_bytes` が 6 MiB。同じ 4.2 MB でも 67% で警告しない
        with written(b=self.snap(4 * 1024 * 1024 + 10, limit=6 * 1024 * 1024)) as paths:
            text, warn = ss.size_report(paths["b"], ss.load(paths["b"]))
        self.assertFalse(warn, text)
        self.assertIn("上限 6,291,456 B の **67.", text)

    def test_the_eight_mib_limit_of_t43_1_takes_the_tokyo_size_without_warning(self):
        # T43.1 で上限が 8 MiB になった。0.42.0 の `/snapshot` (2026-12-11) の 6,024,162 B は 6 MiB では
        # 95.8% で警告していたが、その 1 枚の `limit_bytes` で割るので 8 MiB の 1 枚は 71.8% で警告しない
        # (作り物は試験の 1 枚の部が 2 万 B ほど足されて 72.1%)
        with written(b=self.snap(6_024_162, limit=6 * 1024 * 1024)) as paths:
            text, warn = ss.size_report(paths["b"], ss.load(paths["b"]))
        self.assertTrue(warn, text)
        with written(b=self.snap(6_024_162, limit=8 * 1024 * 1024)) as paths:
            text, warn = ss.size_report(paths["b"], ss.load(paths["b"]))
        self.assertFalse(warn, text)
        self.assertIn("上限 8,388,608 B の **72.", text)


class HitRatio(unittest.TestCase):
    """T29.19: キャッシュの命中率に母数 (n=) を添え、1 日あたり 100 本未満なら率は「—」。"""

    def test_a_small_denominator_hides_the_ratio(self):
        # 0.28.48 の 24 時間: 命中 43 / ミス 37 = 母数 80
        text = ss.hit_ratio_text({"hits": 43, "misses": 37, "hit_ratio": 0.5375}, 86798)
        self.assertEqual(text, "— (n=80。1 日 100 本未満は率を出さない)")

    def test_a_large_denominator_shows_the_ratio_and_n(self):
        text = ss.hit_ratio_text({"hits": 300, "misses": 100, "hit_ratio": 0.75}, 86400)
        self.assertEqual(text, "0.75 (n=400)")

    def test_the_summary_line_carries_n(self):
        b = read(B)
        st = b["status"]
        st["uptime_secs"] = 86400
        st.setdefault("cache", {}).update({"hits": 43, "misses": 37, "hit_ratio": 0.5375})
        with written(b=b) as paths:
            md = run([paths["b"]])
        self.assertIn("| キャッシュ | 命中率 — (n=80。1 日 100 本未満は率を出さない)", md)

class CacheLimitAndCgroupMemory(unittest.TestCase):
    """T43.0 / T44.9: キャッシュ行の上限 (`limit_bytes`) と RSS 行の cgroup メモリ (`cgroup_unreclaimable_bytes` 等)。"""

    def test_cache_limit_bytes_is_shown_when_present(self):
        b = read(B)
        b["status"]["cache"]["memory"] = {"used_bytes": 1 << 20, "limit_bytes": 32 << 20}
        with written(b=b) as paths:
            md = run([paths["b"]])
        self.assertIn("| キャッシュ | 命中率 0.0 (使用 1.0 MiB / 上限 32.0 MiB) |", md)

    def test_cache_limit_bytes_is_omitted_on_older_snapshots(self):
        md = run([B])
        self.assertIn("| キャッシュ | 命中率 0.0 (使用 0 B) |", md)

    def test_cgroup_memory_with_unreclaimable_is_shown_on_rss_line(self):
        b = read(B)
        b["status"]["cache"]["system"].update({
            "cgroup_usage_bytes": 50 << 20,
            "cgroup_unreclaimable_bytes": 20 << 20,
            "cgroup_limit_bytes": 120 << 20,
        })
        with written(b=b) as paths:
            md = run([paths["b"]])
        self.assertIn("| RSS | 20.0 MiB、cgroup 50.0 MiB (回収不可 20.0 MiB) / 120.0 MiB |", md)

    def test_cgroup_memory_without_unreclaimable_falls_back_gracefully(self):
        b = read(B)
        b["status"]["cache"]["system"].update({
            "cgroup_usage_bytes": 50 << 20,
            "cgroup_limit_bytes": 120 << 20,
        })
        with written(b=b) as paths:
            md = run([paths["b"]])
        self.assertIn("| RSS | 20.0 MiB、cgroup 50.0 MiB / 120.0 MiB |", md)

    def test_status_before_cgroup_memory_is_preferred_with_rss(self):
        st = {
            "status": "ok",
            "cache": {
                "system": {
                    "process_rss_bytes": 19 << 20,
                    "cgroup_usage_bytes": 44 << 20,
                    "cgroup_unreclaimable_bytes": 21 << 20,
                    "cgroup_limit_bytes": 120 << 20,
                }
            },
        }
        with written(before=st) as paths:
            md = run([B, "--status-before", paths["before"]])
        self.assertIn(
            "| RSS | 19.0 MiB、cgroup 44.0 MiB (回収不可 21.0 MiB) / 120.0 MiB"
            " (**RSS はスナップショットの前に取った `/status` の値**) |",
            md,
        )




class EmergencyFlushExcerptTest(unittest.TestCase):
    """T46.25: 無言の再起動検知時に `.recent` 緊急フラッシュ (T45.73) 由来のメモリ内訳と直前ログを自動抜粋する。"""

    def _base_snapshot(self, t=1_790_000_000, silent=True, with_flush=True):
        a = read(A)
        a["taken_at"] = t
        a["status"]["uptime_secs"] = 60
        events = [
            {"at": t - 7200, "kind": "start", "text": "version 0.45.81+abc pid 10 boot boot-aaa"},
        ]
        if with_flush:
            events.append({
                "at": t - 75,
                "kind": "anomaly",
                "text": "emergency flush (cgroup 92%): rss=118.4MB heap=42.1MB cache=12.0MB",
            })
        if not silent:
            events.append({"at": t - 70, "kind": "shutdown", "text": "signal SIGTERM"})
        events.append({"at": t - 60, "kind": "start", "text": "version 0.45.81+abc pid 20 boot boot-aaa"})
        a["events"] = {"events": events, "count": len(events), "kept": len(events), "capacity": 512}
        a["log"] = {
            "lines": [
                {"at": t - 80, "level": "warn", "conn": 11, "msg": "origin timeout host=example.test"},
                {
                    "at": t - 65,
                    "level": "warn",
                    "conn": None,
                    "msg": "emergency flush (cgroup 92%): rss=118.4MB heap=42.1MB cache=12.0MB",
                },
                {"at": t - 62, "level": "error", "conn": 12, "msg": "allocator pressure before abrupt stop"},
                {"at": t - 10, "level": "info", "conn": None, "msg": "after restart normal line"},
            ],
            "count": 4,
            "kept": 4,
            "capacity": 256,
        }
        return a

    def test_silent_restart_displays_emergency_flush_and_pre_restart_logs(self):
        snap = self._base_snapshot(silent=True, with_flush=True)
        with written(a=snap) as paths:
            out = run([paths["a"]])
        self.assertIn("### 異常終了直前の退避 (.recent 緊急フラッシュ / T45.73)", out)
        self.assertIn("emergency flush (cgroup 92%): rss=118.4MB heap=42.1MB cache=12.0MB", out)
        self.assertIn("直前ログ末尾 (2 件):", out)
        self.assertIn("origin timeout host=example.test", out)
        self.assertIn("allocator pressure before abrupt stop", out)
        # 再起動後の通常ログは直前ログ末尾に混ぜない
        self.assertNotIn("after restart normal line", out)

    def test_graceful_restart_does_not_emit_emergency_flush_section(self):
        snap = self._base_snapshot(silent=False, with_flush=True)
        with written(a=snap) as paths:
            out = run([paths["a"]])
        self.assertNotIn("### 異常終了直前の退避", out)

    def test_stale_prior_boot_emergency_flush_is_excluded(self):
        snap = self._base_snapshot(silent=True, with_flush=False)
        t = snap["taken_at"]
        snap["events"]["events"].append({
            "at": t - 10800,
            "kind": "pressure",
            "text": "emergency flush (cgroup 85%): stale prior boot line",
        })
        snap["log"]["lines"] = [
            r for r in snap["log"]["lines"] if "emergency flush" not in r["msg"]
        ]
        with written(a=snap) as paths:
            out = run([paths["a"]])
        self.assertNotIn("stale prior boot line", out)
        self.assertNotIn("### 異常終了直前の退避", out)

    def test_silent_restart_without_emergency_flush_record_stays_quiet(self):
        snap = self._base_snapshot(silent=True, with_flush=False)
        snap["log"]["lines"] = [r for r in snap["log"]["lines"] if "emergency flush" not in r["msg"]]
        with written(a=snap) as paths:
            out = run([paths["a"]])
        self.assertIn("- 無言の再起動: 1 回 (", out)
        self.assertNotIn("### 異常終了直前の退避", out)




class LocalErrorBreakdownTest(unittest.TestCase):
    def test_local_error_breakdown_classifies_domain_and_ip_literal(self):
        b = read(B)
        b["errors"] = {
            "errors": [
                {"at": 1797869867, "kind": "connect", "target": "timesharevn.com:2083",
                 "cause": "local", "dns_ms": 0, "connect_ms": 0, "status": 403,
                 "client": "10.255.0.1", "repeats": 1},
                {"at": 1797869868, "kind": "connect", "target": "10.0.1.102:36719",
                 "cause": "local", "dns_ms": 0, "connect_ms": 0, "status": 403,
                 "client": "10.255.0.1", "repeats": 2},
                {"at": 1797869869, "kind": "connect", "target": "[::1]:443",
                 "cause": "local", "dns_ms": 0, "connect_ms": 0, "status": 403,
                 "client": "10.255.0.1", "repeats": 1},
            ],
            "count": 3, "kept": 3, "capacity": 500, "recorded": 4,
        }
        with written(b=b) as paths:
            md = run([paths["b"]])
        self.assertIn(
            "local 403 内訳: 4 件 (ドメイン解決 1 [非 Web ポート 1]・IP リテラル 3 [非 Web ポート 2])",
            md,
        )


if __name__ == "__main__":
    unittest.main()
