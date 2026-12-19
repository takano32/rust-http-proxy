#!/usr/bin/env python3
"""`scripts/collect_follow.py` の単体試験 (T45.77・T45.78)。

`--closeout` の前スナップショット選定 (`pick()`)、無言再起動の切り分け (`restart_kind()`・`later_period()`)、
前の `/profile?res=60` 選定 (`profile_hours()`・`local_long_profile()`・`choose_profile_before()`)、
およびページネーション連結 (`follow_join()`・`profile_join()`) の境界動作を直接検証する。
依存は Python 3 の標準ライブラリだけ。
"""

import contextlib
import io
import json
import os
import tempfile
import unittest
from unittest import mock

import collect_follow as cf


def _write_json(path, obj):
    with open(path, "w", encoding="utf-8") as f:
        json.dump(obj, f)


def _snapshot(ver=None, *, build=None, boot_id=None, pid=None, taken_at=None, uptime_secs=None):
    status = {}
    if ver is not None:
        status["version"] = ver
    if build is not None:
        status["build"] = build
    if boot_id is not None or pid is not None:
        boot = {}
        if boot_id is not None:
            boot["id"] = boot_id
        if pid is not None:
            boot["pid"] = pid
        status["boot"] = boot
    if uptime_secs is not None:
        status["uptime_secs"] = uptime_secs
    doc = {"status": status}
    if taken_at is not None:
        doc["taken_at"] = taken_at
    return doc


def _profile_doc(count, *, interval=60, start_t=1_700_000_000, step=60, keys=None, dict_key=None):
    if dict_key is not None:
        samples = [{dict_key: start_t + step * i, "requests": 10} for i in range(count)]
        doc = {"interval_secs": interval, "samples": samples}
        if keys is not None:
            doc["keys"] = keys
        return doc
    samples = [[start_t + step * i, 10, 500] for i in range(count)]
    doc = {"interval_secs": interval, "samples": samples}
    if keys is None:
        doc["keys"] = ["t", "requests", "cpu_us"]
    elif keys is not False:
        doc["keys"] = keys
    return doc


def _run_cmd(func, argv, *, stdin_text=None, env=None):
    out = io.StringIO()
    env_patch = mock.patch.dict(os.environ, env, clear=False) if env is not None else contextlib.nullcontext()
    stdin_patch = mock.patch("sys.stdin", io.StringIO(stdin_text)) if stdin_text is not None else contextlib.nullcontext()
    with env_patch, stdin_patch, contextlib.redirect_stdout(out):
        rc = func(argv)
    return rc, out.getvalue()


class StatusVersionAndSnapshotListTest(unittest.TestCase):
    """`status_version()` と `snapshot_list()` の入出力を確かめる。"""

    def test_status_version(self):
        _, out = _run_cmd(cf.status_version, ["status-version"], stdin_text='{"version": "0.45.2+abc"}')
        self.assertEqual(out, "0.45.2+abc\n")

        _, out = _run_cmd(cf.status_version, ["status-version"], stdin_text='{"version": 123}')
        self.assertEqual(out, "\n")

        _, out = _run_cmd(cf.status_version, ["status-version"], stdin_text="not-json")
        self.assertEqual(out, "\n")

    def test_snapshot_list_filters_shapes(self):
        payload = {
            "files": [
                {"date": "2026-12-15", "bytes": 1200},
                {"date": "../bad", "bytes": 99},
            ],
            "moments": [
                {"name": "2026-12-15T100000Z-start", "bytes": 300},
                {"name": "2026-12-15T220000Z-shutdown", "bytes": 400},
                {"name": "2026-12-15T220000Z-shutdown-profile", "bytes": 500},
                {"name": "2026-12-15T220000Z-weird", "bytes": 600},
            ],
        }
        _, out = _run_cmd(cf.snapshot_list, ["snapshot-list"], stdin_text=json.dumps(payload))
        self.assertEqual(
            out.splitlines(),
            [
                "2026-12-15 1200 2026-12-15T000000Z-snapshot.json",
                "2026-12-15T100000Z-start 300 2026-12-15T100000Z-start-snapshot.json",
                "2026-12-15T220000Z-shutdown 400 2026-12-15T220000Z-shutdown-snapshot.json",
                "2026-12-15T220000Z-shutdown-profile 500 2026-12-15T220000Z-shutdown-profile_res_60.json",
            ],
        )

    def test_snapshot_list_rejects_non_json(self):
        with self.assertRaises(SystemExit):
            _run_cmd(cf.snapshot_list, ["snapshot-list"], stdin_text="{broken")


class PickTest(unittest.TestCase):
    """`pick()` の同系列スキップ・フォールバック・旧形式・`CLOSEOUT_PICK` 書き出しを確かめる。"""

    def test_skips_same_series_shutdown_and_picks_first_start_after_before(self):
        with tempfile.TemporaryDirectory() as tmp:
            pick_file = os.path.join(tmp, "pick.env")
            files = {
                "2026-12-14T000000Z-shutdown-snapshot.json": _snapshot("0.44.10+aaa", boot_id="b0", pid=10),
                "2026-12-15T000000Z-shutdown-snapshot.json": _snapshot("0.44.12+bbb", boot_id="b1", pid=11),
                "2026-12-15T010000Z-start-snapshot.json": _snapshot("0.45.0+ccc", boot_id="b1", pid=12),
                "2026-12-15T060000Z-shutdown-snapshot.json": _snapshot("0.45.0+ccc", boot_id="b1", pid=12),
                "2026-12-15T070000Z-start-snapshot.json": _snapshot(
                    "0.45.2+ddd", build="ddd", boot_id="b1", pid=13, taken_at=1_765_782_060, uptime_secs=60
                ),
                "2026-12-15T120000Z-shutdown-snapshot.json": _snapshot("0.45.2+ddd", boot_id="b1", pid=13),
                "2026-12-15T120100Z-start-snapshot.json": _snapshot(
                    "0.45.2+ddd", build="ddd", boot_id="b2", pid=20, taken_at=1_765_800_120, uptime_secs=60
                ),
            }
            for name, doc in files.items():
                _write_json(os.path.join(tmp, name), doc)

            env = {
                "CURRENT_VERSION": "0.45.2+ddd",
                "CLOSEOUT_PICK": pick_file,
                "PROFILE_BEFORE": "",
                "CURRENT_STATUS": "",
            }
            _, out = _run_cmd(cf.pick, ["pick", tmp], env=env)

            self.assertIn("2026-12-15T000000Z-shutdown-snapshot.json` shutdown `0.44.12+bbb`", out)
            self.assertIn("**前 (BEFORE)**", out)
            self.assertIn("2026-12-15T070000Z-start-snapshot.json` start `0.45.2+ddd`", out)
            self.assertIn("**0 時間 (ZERO)**", out)
            self.assertIn("いまと同じ系列 0.45 の途中の版", out)
            self.assertIn("いまの版の停止", out)
            self.assertIn("いまの版の 2 回目以降の起動", out)

            with open(pick_file, encoding="utf-8") as f:
                pick_text = f.read()
            self.assertIn("BEFORE=" + os.path.join(tmp, "2026-12-15T000000Z-shutdown-snapshot.json"), pick_text)
            self.assertIn("ZERO=" + os.path.join(tmp, "2026-12-15T070000Z-start-snapshot.json"), pick_text)
            self.assertIn("窓の途中の起動 1 回", pick_text)
            self.assertIn("ホストの再起動 (`boot.id` が `b2` に変わった", pick_text)

    def test_falls_back_to_different_patch_in_same_series(self):
        with tempfile.TemporaryDirectory() as tmp:
            pick_file = os.path.join(tmp, "pick.env")
            _write_json(os.path.join(tmp, "2026-12-15T000000Z-shutdown-snapshot.json"), _snapshot("0.45.1+aaa"))
            _write_json(os.path.join(tmp, "2026-12-15T000100Z-start-snapshot.json"), _snapshot("0.45.2+bbb"))

            env = {
                "CURRENT_VERSION": "0.45.2+bbb",
                "CLOSEOUT_PICK": pick_file,
                "PROFILE_BEFORE": "",
                "CURRENT_STATUS": "",
            }
            _, out = _run_cmd(cf.pick, ["pick", tmp], env=env)
            self.assertIn("系列 0.45 の違う停止が無いので、版の違う最後の停止", out)
            with open(pick_file, encoding="utf-8") as f:
                pick_text = f.read()
            self.assertIn("BEFORE=" + os.path.join(tmp, "2026-12-15T000000Z-shutdown-snapshot.json"), pick_text)
            self.assertIn("ZERO=" + os.path.join(tmp, "2026-12-15T000100Z-start-snapshot.json"), pick_text)

    def test_legacy_snapshots_without_versions_fallback_by_time(self):
        with tempfile.TemporaryDirectory() as tmp:
            pick_file = os.path.join(tmp, "pick.env")
            _write_json(os.path.join(tmp, "2026-12-14T000000Z-shutdown-snapshot.json"), {})
            _write_json(os.path.join(tmp, "2026-12-15T000000Z-shutdown-snapshot.json"), {})
            _write_json(os.path.join(tmp, "2026-12-15T010000Z-start-snapshot.json"), {})

            env = {"CURRENT_VERSION": "", "CLOSEOUT_PICK": pick_file, "PROFILE_BEFORE": "", "CURRENT_STATUS": ""}
            _, out = _run_cmd(cf.pick, ["pick", tmp], env=env)
            self.assertIn("BEFORE=" + os.path.join(tmp, "2026-12-15T000000Z-shutdown-snapshot.json"), out)
            self.assertIn("ZERO=" + os.path.join(tmp, "2026-12-15T010000Z-start-snapshot.json"), out)

    def test_selects_post_reboot_start_matching_current_boot_id(self):
        with tempfile.TemporaryDirectory() as tmp:
            pick_file = os.path.join(tmp, "pick.env")
            status_file = os.path.join(tmp, "current-status.json")
            _write_json(os.path.join(tmp, "2026-12-17T150000Z-shutdown-snapshot.json"), _snapshot("0.45.81+aaa", boot_id="b1", pid=10))
            _write_json(os.path.join(tmp, "2026-12-17T154437Z-start-snapshot.json"), _snapshot("0.46.82+bbb", boot_id="b1", pid=20))
            _write_json(os.path.join(tmp, "2026-12-17T221835Z-start-snapshot.json"), _snapshot("0.46.82+bbb", boot_id="b2", pid=30))
            _write_json(status_file, {"uptime_secs": 43600, "boot": {"id": "b2", "pid": 30}})

            env = {
                "CURRENT_VERSION": "0.46.82+bbb",
                "CLOSEOUT_PICK": pick_file,
                "PROFILE_BEFORE": "",
                "CURRENT_STATUS": status_file,
                "ZERO_CURRENT_BOOT": "1",
            }
            _, out = _run_cmd(cf.pick, ["pick", tmp], env=env)
            self.assertIn("ホスト再起動前の起動 (現在の boot.id と異なる)", out)
            with open(pick_file, encoding="utf-8") as f:
                pick_text = f.read()
            self.assertIn("BEFORE=" + os.path.join(tmp, "2026-12-17T150000Z-shutdown-snapshot.json"), pick_text)
            self.assertIn("ZERO=" + os.path.join(tmp, "2026-12-17T221835Z-start-snapshot.json"), pick_text)


    def test_skips_short_shutdown_when_before_min_hours_set(self):
        with tempfile.TemporaryDirectory() as tmp:
            pick_file = os.path.join(tmp, "pick.env")
            files = {
                "2026-12-18T115433Z-shutdown-snapshot.json": _snapshot(
                    "0.46.82+aaa", boot_id="boot-1", pid=10, taken_at=1797594873, uptime_secs=43683
                ),
                "2026-12-18T123809Z-shutdown-snapshot.json": _snapshot(
                    "0.46.82+aaa", boot_id="boot-1", pid=11, taken_at=1797597489, uptime_secs=2540
                ),
                "2026-12-18T123957Z-start-snapshot.json": _snapshot(
                    "0.47.5+bbb", boot_id="boot-1", pid=12, taken_at=1797597597, uptime_secs=60
                ),
            }
            for name, obj in files.items():
                _write_json(os.path.join(tmp, name), obj)
            _, out = _run_cmd(
                cf.pick,
                ["pick", tmp],
                env={
                    "CURRENT_VERSION": "0.47.5+bbb",
                    "BEFORE_MIN_HOURS": "3",
                    "CLOSEOUT_PICK": pick_file,
                },
            )
            self.assertIn("T48.3", out)
            with open(pick_file, encoding="utf-8") as fh:
                picked = fh.read()
            self.assertIn("2026-12-18T115433Z-shutdown-snapshot.json", picked)

class RestartKindAndLaterPeriodTest(unittest.TestCase):
    """`restart_kind()` と `later_period()` の無言再起動切り分けを確かめる。"""

    def test_restart_kind_variants(self):
        prev_shut = {"kind": "shutdown", "boot": "boot-a", "pid": 10}
        prev_start = {"kind": "start", "boot": "boot-a", "pid": 10}

        # 停止あり + ホスト再起動
        self.assertEqual(
            cf.restart_kind(prev_shut, {"kind": "start", "boot": "boot-b", "pid": 20}),
            "ホストの再起動 (`boot.id` が `boot-b` に変わった、pid 20)",
        )
        # 停止あり + プロセス再起動
        self.assertEqual(
            cf.restart_kind(prev_shut, {"kind": "start", "boot": "boot-a", "pid": 21}),
            "プロセスだけの再起動 (`boot.id` は同じ `boot-a`、pid 21)",
        )
        # 停止なし (無言再起動: 前の 1 枚が start)
        self.assertEqual(
            cf.restart_kind(prev_start, {"kind": "start", "boot": "boot-a", "pid": 22}),
            "プロセスだけの再起動 (`boot.id` は同じ `boot-a`、pid 22。停止の 1 枚なし)",
        )
        # 停止なし + boot.id 不明
        self.assertEqual(
            cf.restart_kind(None, {"kind": "start", "boot": None, "pid": None}),
            "再起動 (`boot.id` が読めず、ホストかプロセスだけかは分からない。停止の 1 枚なし)",
        )

    def test_later_period_detects_silent_restart_in_current_status(self):
        zero = {"at": "2026-12-15T000000Z", "kind": "start", "ver": "0.45.2", "boot": "boot-a", "pid": 100}
        ms = [zero]
        with tempfile.TemporaryDirectory() as tmp:
            status_path = os.path.join(tmp, "status.json")
            _write_json(status_path, {"uptime_secs": 7200, "boot": {"id": "boot-a", "pid": 999}})
            with mock.patch.dict(os.environ, {"CURRENT_STATUS": status_path}, clear=False):
                text = cf.later_period(ms, zero, lambda m: "2026-12-15T00:00:00Z")
        self.assertIn("窓の途中の起動なし", text)
        self.assertIn("起動の 1 枚の無い再起動がある", text)
        self.assertIn("2.0 時間", text)


class ProfileHoursAndChooseProfileBeforeTest(unittest.TestCase):
    """T45.77 の 12 時間閾値ジッタ耐性・実時間計測と `choose_profile_before()` の優先順位を確かめる。"""

    def test_profile_hours_count_and_wall_clock_span(self):
        with tempfile.TemporaryDirectory() as tmp:
            # 12 時間ちょうど (720 標本)
            p720 = os.path.join(tmp, "p720.json")
            _write_json(p720, _profile_doc(720))
            self.assertAlmostEqual(cf.profile_hours(p720), 12.0, places=4)

            # ジッタで 715 標本 (連続) -> 約 11.92 時間 (>= 11.5)
            p715 = os.path.join(tmp, "p715.json")
            _write_json(p715, _profile_doc(715))
            self.assertAlmostEqual(cf.profile_hours(p715), 715 * 60 / 3600, places=4)
            self.assertGreaterEqual(cf.profile_hours(p715), cf.PROFILE_MIN_HOURS)

            # 途中に 5 標本欠損して 715 本だが先頭〜末尾の実時間は 12.0 時間
            p_gap = os.path.join(tmp, "p_gap.json")
            doc = _profile_doc(720)
            del doc["samples"][100:105]
            _write_json(p_gap, doc)
            self.assertAlmostEqual(cf.profile_hours(p_gap), 12.0, places=4)

            # 辞書形式 (`at` 鍵) でも実時間スパンを計測できる
            p_at = os.path.join(tmp, "p_at.json")
            at_doc = _profile_doc(720, dict_key="at")
            del at_doc["samples"][50:53]
            _write_json(p_at, at_doc)
            self.assertAlmostEqual(cf.profile_hours(p_at), 12.0, places=4)

            # 長期停止を挟んだ 2 標本 (12 時間離れていても標本数が極端に疎) は 12 時間にしない
            p_sparse = os.path.join(tmp, "p_sparse.json")
            _write_json(
                p_sparse,
                {
                    "interval_secs": 60,
                    "keys": ["t", "requests"],
                    "samples": [[1_700_000_000, 1], [1_700_043_200, 1]],
                },
            )
            self.assertLess(cf.profile_hours(p_sparse), 0.1)

            # 空・壊れた JSON・存在しないファイル
            p_empty = os.path.join(tmp, "empty.json")
            _write_json(p_empty, _profile_doc(0))
            self.assertEqual(cf.profile_hours(p_empty), 0.0)

            p_bad = os.path.join(tmp, "bad.json")
            with open(p_bad, "w", encoding="utf-8") as f:
                f.write("{broken")
            self.assertIsNone(cf.profile_hours(p_bad))
            self.assertIsNone(cf.profile_hours(os.path.join(tmp, "missing.json")))

    def test_choose_profile_before_accepts_715_to_720_jitter_samples(self):
        for count in (715, 718, 720):
            with self.subTest(count=count), tempfile.TemporaryDirectory() as tmp:
                before = os.path.join(tmp, "2026-12-15T120000Z-shutdown-snapshot.json")
                side = os.path.join(tmp, "2026-12-15T120000Z-shutdown-profile_res_60.json")
                older_snap = os.path.join(tmp, "2026-12-14T120000Z-snapshot.json")
                older_prof = os.path.join(tmp, "2026-12-14T120000Z-profile_res_60.json")
                _write_json(before, _snapshot("0.44.12+aaa"))
                _write_json(side, _profile_doc(count))
                _write_json(older_snap, _snapshot("0.44.12+aaa"))
                _write_json(older_prof, _profile_doc(1440))

                picked, note = cf.choose_profile_before(before, tmp)
                self.assertEqual(picked, side)
                self.assertIn("前の停止の隣の `/profile?res=60`", note)

    def test_choose_profile_before_rejects_short_side_and_falls_back_in_priority_order(self):
        # 1) 停止の隣が 3 時間 (180 標本) -> 同じ版のローカル長尺 (12 時間枠) へフォールバック
        with tempfile.TemporaryDirectory() as tmp:
            before = os.path.join(tmp, "2026-12-15T120000Z-shutdown-snapshot.json")
            side = os.path.join(tmp, "2026-12-15T120000Z-shutdown-profile_res_60.json")
            same_ver_snap = os.path.join(tmp, "2026-12-15T000000Z-snapshot.json")
            same_ver_prof = os.path.join(tmp, "2026-12-15T000000Z-profile_res_60.json")
            other_ver_snap = os.path.join(tmp, "2026-12-15T060000Z-snapshot.json")
            other_ver_prof = os.path.join(tmp, "2026-12-15T060000Z-profile_res_60.json")

            _write_json(before, _snapshot("0.44.12+aaa"))
            _write_json(side, _profile_doc(180))  # 3.0 時間
            _write_json(same_ver_snap, _snapshot("0.44.12+aaa"))
            _write_json(same_ver_prof, _profile_doc(716))  # 11.9 時間 (ジッタ許容内)
            _write_json(other_ver_snap, _snapshot("0.45.0+bbb"))
            _write_json(other_ver_prof, _profile_doc(1440))  # 違う版なので飛ばす

            picked, note = cf.choose_profile_before(before, tmp)
            self.assertEqual(picked, same_ver_prof)
            self.assertIn("手元の前の版の 12 時間以上の最後", note)
            self.assertIn("3.0 時間しか無い", note)

        # 2) ローカルに長尺が無いときは、短くても停止の隣を返す
        with tempfile.TemporaryDirectory() as tmp:
            before = os.path.join(tmp, "2026-12-15T120000Z-shutdown-snapshot.json")
            side = os.path.join(tmp, "2026-12-15T120000Z-shutdown-profile_res_60.json")
            _write_json(before, _snapshot("0.44.12+aaa"))
            _write_json(side, _profile_doc(180))

            picked, note = cf.choose_profile_before(before, tmp)
            self.assertEqual(picked, side)
            self.assertIn("3.0 時間で 12 時間に満たない", note)

        # 3) 停止の隣もローカルも無いときは None
        with tempfile.TemporaryDirectory() as tmp:
            before = os.path.join(tmp, "2026-12-15T120000Z-shutdown-snapshot.json")
            _write_json(before, _snapshot("0.44.12+aaa"))

            picked, note = cf.choose_profile_before(before, tmp)
            self.assertIsNone(picked)
            self.assertIn("無い", note)


class FollowAndProfileJoinTest(unittest.TestCase):
    """ページネーション連結 (`follow_plan`・`follow_join`・`profile_join`) の重複排除と `truncated` 更新を確かめる。"""

    def test_follow_plan_and_next_offset(self):
        with tempfile.TemporaryDirectory() as tmp:
            snap = os.path.join(tmp, "snap.json")
            _write_json(
                snap,
                {
                    "recent": {"truncated": True, "next_offset": 2000, "recent": [{"id": 1}]},
                    "hosts": {"truncated": True, "next_offset": None, "hosts": [{"host": "a"}]},
                    "dns": {"truncated": False, "next_offset": None, "entries": []},
                },
            )
            _, out = _run_cmd(cf.follow_plan, ["follow-plan", snap])
            self.assertEqual(
                out.splitlines(),
                [
                    "+ recent /recent?n=2000&offset= 2000 1",
                    "- hosts この版のプロキシに offset= がありません",
                ],
            )
            _, off = _run_cmd(cf.next_offset, ["next-offset", snap])
            self.assertEqual(off, "null\n")

    def test_follow_join_deduplicates_and_updates_truncated(self):
        with tempfile.TemporaryDirectory() as tmp:
            out_path = os.path.join(tmp, "snap.json")
            rec_p1 = os.path.join(tmp, "recent-1.json")
            prof_p1 = os.path.join(tmp, "profile-1.json")
            prof_p2 = os.path.join(tmp, "profile-2.json")
            hosts_p1 = os.path.join(tmp, "hosts-1.json")

            _write_json(
                out_path,
                {
                    "recent": {
                        "recent": [{"id": 10}, {"id": 9}],
                        "count": 2,
                        "shown": 2,
                        "matched": 4,
                        "truncated": True,
                        "next_offset": 2,
                    },
                    "profile": {
                        "samples": [[300, 1], [360, 2]],
                        "count": 5,
                        "shown": 2,
                        "truncated": True,
                        "next_offset": 2,
                    },
                    "hosts": {
                        "hosts": [{"host": "a.example"}],
                        "count": 3,
                        "shown": 1,
                        "truncated": True,
                        "next_offset": 1,
                    },
                },
            )
            # recent: id=9 が重複、末尾で完結 (next_offset=None)
            _write_json(rec_p1, {"recent": [{"id": 9}, {"id": 8}, {"id": 7}], "next_offset": None})
            # profile: 後の頁ほど古いので前に繋ぐ。t=300 が重複、next_offset=None で完結
            _write_json(prof_p1, {"samples": [[180, 1], [240, 1], [300, 1]], "next_offset": 4})
            _write_json(prof_p2, {"samples": [[120, 1]], "next_offset": None})
            # hosts: max_pages で打ち切り、next_offset=2 を残す
            _write_json(hosts_p1, {"hosts": [{"host": "a.example"}, {"host": "b.example"}], "next_offset": 2})

            _, note = _run_cmd(
                cf.follow_join,
                [
                    "follow-join",
                    out_path,
                    "1500",
                    "800",
                    "5",
                    "30",
                    "@recent:done",
                    rec_p1,
                    "@profile:done",
                    prof_p1,
                    prof_p2,
                    "@hosts:max_pages",
                    hosts_p1,
                ],
            )
            self.assertIn("頁の重なり 1 件を落とした", note)
            self.assertIn("MAX_PAGES=5", note)

            with open(out_path, encoding="utf-8") as f:
                merged = json.load(f)

            self.assertEqual([r["id"] for r in merged["recent"]["recent"]], [10, 9, 8, 7])
            self.assertEqual(merged["recent"]["shown"], 4)
            self.assertEqual(merged["recent"]["count"], 4)
            self.assertFalse(merged["recent"]["truncated"])
            self.assertIsNone(merged["recent"]["next_offset"])

            # profile は古い順に先頭へ繋がる
            self.assertEqual([s[0] for s in merged["profile"]["samples"]], [120, 180, 240, 300, 360])
            self.assertEqual(merged["profile"]["shown"], 5)
            self.assertFalse(merged["profile"]["truncated"])

            # hosts は途中で止めたので truncated=True のまま
            self.assertEqual([h["host"] for h in merged["hosts"]["hosts"]], ["a.example", "b.example"])
            self.assertTrue(merged["hosts"]["truncated"])
            self.assertEqual(merged["hosts"]["next_offset"], 2)
            self.assertEqual(merged["joined"]["parts"], ["recent", "profile", "hosts"])
            self.assertGreater(merged["joined"]["served_bytes"], 0)

    def test_profile_join_deduplicates_oldest_first_and_tracks_truncated(self):
        with tempfile.TemporaryDirectory() as tmp:
            out_path = os.path.join(tmp, "out.json")
            p0 = os.path.join(tmp, "p0.json")
            p1 = os.path.join(tmp, "p1.json")
            _write_json(p0, {"keys": ["t", "requests"], "count": 4, "samples": [[240, 2], [300, 3]], "next_offset": 2})
            _write_json(p1, {"keys": ["t", "requests"], "count": 4, "samples": [[120, 1], [180, 1], [240, 2]], "next_offset": None})

            _, note = _run_cmd(cf.profile_join, ["profile-join", out_path, p0, p1])
            self.assertIn("2 枚を繋いだ (4 / 4 標本、truncated=false)", note)

            with open(out_path, encoding="utf-8") as f:
                joined = json.load(f)
            self.assertEqual([s[0] for s in joined["samples"]], [120, 180, 240, 300])
            self.assertEqual(joined["shown"], 4)
            self.assertFalse(joined["truncated"])
            self.assertIsNone(joined["next_offset"])

            # 続きが残る場合は truncated=True
            p2 = os.path.join(tmp, "p2.json")
            _write_json(p2, {"keys": ["t", "requests"], "count": 6, "samples": [[180, 1]], "next_offset": 3})
            _, note2 = _run_cmd(cf.profile_join, ["profile-join", out_path, p0, p2])
            self.assertIn("truncated=true", note2)
            with open(out_path, encoding="utf-8") as f:
                joined2 = json.load(f)
            self.assertTrue(joined2["truncated"])
            self.assertEqual(joined2["next_offset"], 3)


class DashboardAndMainTest(unittest.TestCase):
    """`dashboard_inputs()` と `main()` の異常系を確かめる。"""

    def test_dashboard_inputs(self):
        with tempfile.TemporaryDirectory() as tmp:
            snap = os.path.join(tmp, "snap.json")
            hist_out = os.path.join(tmp, "hist.json")
            stat_out = os.path.join(tmp, "stat.json")
            _write_json(snap, {"history": {"5": {"buckets": [1, 2]}}, "status": {"version": "0.45.2"}})
            cf.dashboard_inputs(["dashboard-inputs", snap, hist_out, stat_out])
            with open(hist_out, encoding="utf-8") as f:
                self.assertEqual(json.load(f), {"buckets": [1, 2]})
            with open(stat_out, encoding="utf-8") as f:
                self.assertEqual(json.load(f), {"version": "0.45.2"})

    def test_main_rejects_unknown_command(self):
        with self.assertRaises(SystemExit):
            cf.main(["no-such-cmd"])


if __name__ == "__main__":
    unittest.main()
