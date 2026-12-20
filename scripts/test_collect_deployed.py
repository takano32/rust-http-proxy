#!/usr/bin/env python3
"""`scripts/collect-deployed.sh` が `/profile?res=60` を `offset=` で追って 1 つに繋ぐ試験 (T17.0b) と、
スナップショットの隣に匿名化した写しを置く試験 (T17.16)、判定表の相手を `BEFORE` / `ZERO` で渡す試験 (T18.2)、
スナップショットの切れた `recent`・`hosts` を既定で追ってスナップショットに繋ぐ試験 (T22.5)、`--from-server` が締めの「前」と
「0 時間」を版で選び、`--closeout` が 1 回で取り寄せ・本番・前提まで出す試験 (T29.26)、「前」の `/profile?res=60` を
`PROFILE_BEFORE` で手で渡す試験と、繋いだ `/profile?res=60` を要点の `conn` 役の内訳の行に渡す試験 (T40.1)。

    python3 -m unittest discover -s scripts        # リポジトリの根から

手元のプロキシは標本を 60 秒に 1 本しか作らず、環も保存されないので、起動して数分では
1 枚 (256 KiB) に収まってしまい、続きを追う枝を通らない。そこで**プロキシの頁の切り方
(`Profile::rows_within_page` と `next_offset`) を写した偽のサーバー**を 127.0.0.1 に立てて回す。
標本の中身は架空 (時刻と詰め物だけ)。デプロイ先には行かない。`PROFILE_BEFORE` の試験の一部だけは、
`scripts/testdata/` に入れた 0.39.13 の `/profile?res=60` の匿名の写し (T40.1) を手で渡すファイルとして読む。

**この 1 本の試験は並べて回す** (T28.29。下の `load_tests`)。時間のほとんどは `collect-deployed.sh` を
起こす 82 回 (T40.4 の時点。1 回 0.6〜2 秒。中で `python3` と `curl` を合わせて 20 本ほど起こす) で、偽のサーバーを立てる
のは数 ms なので、使い回しても縮まない。試験どうしは偽のサーバー・一時ディレクトリ・環境変数の
写しをそれぞれ持ち、何も分け合わないので、`CPU の数` 本 (`COLLECT_TEST_JOBS` で変えられる。
`1` で今までどおり 1 本ずつ) を同時に回し、結果は元の順に流し直す (`-v` の並びも同じ)。
"""

import calendar
import json
import os
import shutil
import subprocess
import tempfile
import threading
import time
import unittest
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlparse

import _testing

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = os.path.join(HERE, "collect-deployed.sh")
SNAPSHOT = os.path.join(HERE, "testdata", "snapshot-a.json")
SNAPSHOT_B = os.path.join(HERE, "testdata", "snapshot-b.json")
# T40.1 で入れた 0.39.13 の 24 時間ぶんの `/profile?res=60` の匿名の写し。**リポジトリの根からの相対パス**
# (0.40.0 の締めで `PROFILE_BEFORE` に渡すときの書き方のまま) と、その長さ・標本の数・標本の時刻の端
PROFILE_1126 = "scripts/testdata/deployed-2026-11-26-profile_res_60.anon.json"
PROFILE_1126_NOTE = "24.0 時間、1,440 標本、標本は 2026-11-25 09:56Z 〜 2026-11-26 09:55Z"

# `collect-deployed.sh` が呼ぶ Python の部 (手で渡された `/profile?res=60` が使えるかの見方だけ、関数を直に試す)
cf = _testing.load("collect_follow", "collect_follow.py")

KEYS = ["t", "requests", "cpu_us", "threads", "pad"]

# プロキシの `MAX_BODY` (256 KiB) − `HEADER_ROOM` (4 KiB)
BUDGET = 256 * 1024 - 4096


class FakeProfile:
    """`/profile?res=60` の頁の切り方だけを写したもの。"""

    def __init__(self, count, pad=800, split=None):
        # 1 標本 ≈ 850 B (T16.99 の実測: 256 KiB に 308 標本)
        # 並びは `keys` のとおり: 時刻・要求・プロセスの CPU (us)・役割ごとの `[cpu_us, 標本, 状態]`・詰め物。
        # `split` (`[request, relay, idle]` の us) を渡すと、T39.11 の `conn_split` の列と頭の名前も付ける
        self.split = split
        self.samples = [[1_000_000 + 60 * i, 10, 2000, [0, [500, 60, 0]], "x" * pad] + ([list(split)] if split else [])
                        for i in range(count)]
        self.busy_once = set()  # この offset の 1 回目は `busy` で断る
        self.grow_after_first = False  # 1 枚目のあとに新しい標本を 1 本足す (頁の間の重なり)

    def page(self, offset):
        total = len(self.samples)
        rows, used, cut = [], 0, False
        for s in reversed(self.samples[: max(0, total - offset)]):
            row = json.dumps(s, separators=(",", ":"))
            if used + len(row) + 1 > BUDGET:
                cut = True
                break
            used += len(row) + 1
            rows.append(s)
        rows.reverse()
        shown = len(rows)
        nxt = offset + shown if offset + shown < total else None
        out = {
            "schema": 1,
            "interval_secs": 60,
            "roles": ["accept", "conn"],
            "keys": KEYS + (["conn_split"] if self.split else []),
            "samples": rows,
            "count": total,
            "shown": shown,
            "truncated": cut,
            "n": 1440,
            "offset": offset,
            "next_offset": nxt,
        }
        if self.split:
            out["conn_split"] = ["request", "relay", "idle"]
        return out


def serve(profile, snapshot=SNAPSHOT):
    with open(snapshot, "rb") as f:
        snapshot = f.read()

    class H(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def reply(self, code, body):
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            u = urlparse(self.path)
            if u.path == "/snapshot":
                return self.reply(200, snapshot)
            if u.path == "/profile":
                off = int(parse_qs(u.query).get("offset", ["0"])[0])
                if off in profile.busy_once:
                    profile.busy_once.discard(off)
                    return self.reply(503, b'{"schema":1,"error":"busy"}')
                body = json.dumps(profile.page(off)).encode()
                if off == 0 and profile.grow_after_first:
                    t = profile.samples[-1][0] + 60
                    profile.samples.append([t, 10, 2000, [0, [500, 60, 0]], "y" * 800])
                    profile.grow_after_first = False
                return self.reply(200, body)
            return self.reply(200, b'{"schema":1}')

    srv = ThreadingHTTPServer(("127.0.0.1", 0), H)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    return srv


class CollectProfileTest(unittest.TestCase):
    def run_collect(self, profile, prev=None, **env):
        srv = serve(profile)
        self.addCleanup(srv.server_close)
        self.addCleanup(srv.shutdown)
        d = tempfile.mkdtemp(prefix="t170b-")
        self.addCleanup(lambda: subprocess.run(["rm", "-rf", d]))
        # 前回のスナップショットとその隣の口 (`{名前: 中身}`) を先に置いておく
        for name, body in (prev or {}).items():
            with open(os.path.join(d, name), "w") as f:
                json.dump(body, f)
        e = dict(os.environ, PROBE="0", DASHBOARD="0", DIFF="0", CRITERIA="off",
                 COLLECT_STAMP="2026-01-01T000000Z")
        e.pop("PROFILE_BEFORE", None)   # 回す人の環境の `PROFILE_BEFORE` (T40.1) を前の材料にしない
        e.update(env)
        r = subprocess.run(
            [SCRIPT, "127.0.0.1:%d" % srv.server_address[1], d],
            env=e, capture_output=True, text=True, timeout=120,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        with open(os.path.join(d, "2026-01-01T000000Z-profile_res_60.json")) as f:
            return json.load(f), r.stdout

    def test_joins_all_pages(self):
        # 24 時間ぶん (1,440 標本) は 1 枚に約 300 本しか入らない → 5 枚を 1 つに
        p = FakeProfile(1440)
        self.assertTrue(p.page(0)["truncated"])
        got, out = self.run_collect(p)
        ts = [s[0] for s in got["samples"]]
        self.assertEqual(ts, [s[0] for s in p.samples])  # 古い順・欠けも重なりも無し
        self.assertFalse(got["truncated"])
        self.assertIsNone(got["next_offset"])
        self.assertEqual(got["shown"], 1440)
        self.assertEqual(got["keys"], KEYS)
        self.assertEqual(got["roles"], ["accept", "conn"])
        self.assertIn("5 枚を繋いだ (1440 / 1440 標本、truncated=false)", out)

    def test_single_page_untouched(self):
        # 1 枚に収まるときは取ったまま (追わない・書き直さない)
        p = FakeProfile(10)
        got, out = self.run_collect(p)
        self.assertEqual(got, p.page(0))
        self.assertNotIn("枚を繋いだ", out)

    def test_busy_retry_and_overlap(self):
        # 2 枚目の 1 回目は `busy` (503) → 1 秒おいて引き直す。1 枚目のあとに標本が 1 本
        # 増えると境目の 1 本が 2 枚に出るので `t` で落とす
        p = FakeProfile(700)
        first = p.page(0)
        p.busy_once.add(first["next_offset"])
        p.grow_after_first = True
        got, _ = self.run_collect(p)
        ts = [s[0] for s in got["samples"]]
        self.assertEqual(len(ts), len(set(ts)))
        self.assertEqual(ts, sorted(ts))
        self.assertEqual(ts[0], p.samples[0][0])
        self.assertEqual(ts[-1], first["samples"][-1][0])
        self.assertFalse(got["truncated"])

    def test_max_pages_leaves_rest(self):
        # `MAX_PAGES` (1 枚目を含む) で止めたら、残りを指したまま `truncated` を立てておく
        p = FakeProfile(1440)
        got, out = self.run_collect(p, MAX_PAGES="2")
        self.assertTrue(got["truncated"])
        self.assertIsNotNone(got["next_offset"])
        self.assertEqual(got["shown"], got["next_offset"])
        self.assertEqual(got["samples"][-1][0], p.samples[-1][0])
        self.assertIn("2 枚を繋いだ", out)

    def test_profile_passed_to_diff(self):
        # 繋いだ `-profile_res_60.json` は `snapshot-diff.py --profile` に、前回のスナップショットの隣の
        # 同じ時刻の `-profile_res_60.json` は `--profile-before` に渡る (phase17 の conn 役の行)
        p = FakeProfile(1440)
        before = FakeProfile(100).page(0)
        with open(SNAPSHOT) as f:
            snap = json.load(f)
        _, out = self.run_collect(p, prev={
            "2025-12-31T000000Z-snapshot.json": snap,
            "2025-12-31T000000Z-profile_res_60.json": before,
        }, DIFF="1", CRITERIA="phase17")
        self.assertIn("後: `--profile` 1440 標本 (24.0 時間", out)
        self.assertIn("前: `--profile` 100 標本", out)

    def test_profile_before_missing(self):
        # 前回の隣に `-profile_res_60.json` が無ければ `--profile-before` は渡さない
        p = FakeProfile(20)
        with open(SNAPSHOT) as f:
            snap = json.load(f)
        _, out = self.run_collect(p, prev={"2025-12-31T000000Z-snapshot.json": snap},
                                  DIFF="1", CRITERIA="phase17")
        self.assertIn("後: `--profile` 20 標本", out)
        self.assertNotIn("前: `--profile`", out)

    def test_the_summary_reads_the_conn_split_of_the_joined_profile(self):
        # T40.1: 繋いだ 24 時間ぶんの `-profile_res_60.json` は要点 (`snapshot-summary.py --profile`) にも渡り、CPU の表に
        # `conn` 役の内訳の行が出る (偽のサーバーのスナップショットには `/profile` の部が無いので、材料は `--profile` だけ)
        p = FakeProfile(1440, split=(100, 300, 100))
        got, out = self.run_collect(p)
        self.assertEqual(got["conn_split"], ["request", "relay", "idle"])    # 繋いでも頭の名前は残る
        self.assertEqual(got["keys"], KEYS + ["conn_split"])
        summary = out[out.index("## 要点"):out.index("## 前回との差分")]
        self.assertIn("| `conn` 役の内訳 (`conn_split`) | 要求 0.14 秒 (20.0%)・中継 0.43 秒 (60.0%)・空き 0.14 秒 (20.0%)、"
                      "計 0.72 秒 (`--profile` の `/profile?res=60` 1,440 標本 × 60 秒 = 24.0 時間)。"
                      "要求の分 ÷ 窓の要求 14,400 本 = 10.0 us/要求 (**ぶれが大きいので判定には使わない**", summary)
        # `conn_split` の無い版の `/profile?res=60` では、行は出ない
        _, out = self.run_collect(FakeProfile(10))
        self.assertIn("## 要点", out)
        self.assertNotIn("conn_split", out)


class CollectBeforeZeroTest(unittest.TestCase):
    """判定表の相手を `BEFORE`、0 時間のスナップショットを `ZERO` で渡す (T18.2)。

    既定の `CRITERIA` は T40 (T40.4)。下のテストは `criteria="phase18"` を名指しして回す
    (`BEFORE` / `ZERO` の受け渡しは定義に依らない)。

    偽のサーバーが返す「いまのスナップショット」は `testdata/snapshot-b.json` (版 `0.1.0+bbbbbbb`、起動から 12 時間、
    `memory` は `heap_used` 6.0 + `mmap` 8.0 MB)。保存先には前回のスナップショット (直前の 1 枚) を置いておく。
    """

    PREV = "2025-12-31T120000Z-snapshot.json"

    def setUp(self):
        with open(SNAPSHOT) as f:
            self.a = json.load(f)
        with open(SNAPSHOT_B) as f:
            self.b = json.load(f)

    def zero(self):
        """B と同じ起動の 2 分後の 1 枚 (`heap_used` 4.5 + `mmap` 8.0 MB)。"""
        up = 120
        return {"taken_at": self.b["taken_at"] - self.b["uptime_secs"] + up,
                "version": self.b["version"], "uptime_secs": up, "parts": ["status"], "dropped": [],
                "status": {"version": self.b["version"], "uptime_secs": up, "since_start_secs": up,
                           "memory": {"rss": 15_000_000, "heap_used": 4_500_000,
                                      "heap_free": 400_000, "mmap": 8_000_000},
                           "ipv6": {"attempts": 1}}}

    def run_collect(self, files=None, criteria="phase18", **env):
        srv = serve(FakeProfile(20), SNAPSHOT_B)
        self.addCleanup(srv.server_close)
        self.addCleanup(srv.shutdown)
        d = tempfile.mkdtemp(prefix="t182-")
        self.addCleanup(lambda: subprocess.run(["rm", "-rf", d]))
        files = dict(files or {})
        files.setdefault(self.PREV, self.a)
        for name, body in files.items():
            with open(os.path.join(d, name), "w") as f:
                # 文字列はそのまま書く (JSON として読めないファイルの試験。T40.1)
                if isinstance(body, str):
                    f.write(body)
                else:
                    json.dump(body, f)
        # 時刻は 00:00:00 にしない (いま撮る 1 枚が日次のスナップショットの名前になって、下の表に並んでしまう)
        e = dict(os.environ, PROBE="0", DASHBOARD="0", DIFF="1", ANON="0",
                 COLLECT_STAMP="2026-01-01T120000Z")
        for name in ("CRITERIA", "BEFORE", "ZERO", "AAAA", "PROFILE_BEFORE"):
            e.pop(name, None)
        if criteria:
            e["CRITERIA"] = criteria
        e.update({k: v.replace("{dir}", d) for k, v in env.items()})
        r = subprocess.run([SCRIPT, "127.0.0.1:%d" % srv.server_address[1], d],
                           env=e, capture_output=True, text=True, timeout=120)
        self.assertEqual(r.returncode, 0, r.stderr)
        return d, r.stdout, r.stderr

    @staticmethod
    def judged(out):
        """要約の末尾の判定の節。"""
        return out[out.index("## 完了の定義に対する判定"):]

    def test_the_default_criteria_is_T43_against_the_previous_snapshot(self):
        d, out, _ = self.run_collect(criteria=None)
        tail = self.judged(out)
        self.assertIn("## 完了の定義に対する判定 (snapshot-diff.py --criteria T48)", tail)
        self.assertIn("1〜27 行の並びと材料は T46 と同じで、5 行目 (`conn` 役の CPU) だけを差し替えています (T48.1)。", tail)
        # T41.1: 接続のエラーの行は、前に一度でもつながった相手への失敗だけで読む
        self.assertIn("| 接続のエラー (**前に一度でもつながった相手**への 443・80 宛て、名前解決の失敗を除く) ÷ 試行 が前の版の "
                      "1.5 倍未満か、後が 0.001 未満 (T41.1。", tail)
        # T41.0: 暇なときの費用の行は、時間で決まる裏の役割だけで読む
        self.assertIn("| 暇なときの費用: **時間で決まる裏の役割** (`history`・`persist`・`cache-probe`・`other`) の CPU を"
                      "機械の速さの物差し (T46.17 跨ぎ保護つき) で割って、前の版の 1.1 倍未満 (us/秒。", tail)
        # T43.2: `conn` 役の CPU の行は、`conn_split` で直に出した値段で値付けし合って読む
        self.assertIn("| `conn` 役の CPU を **`conn_split` で直に出した値段** (`idle` の要求量連動 `r=0.990` と `relay` の転送 MiB 補正を含む) で比べて、"
                      "前の版の 1.1 倍未満 (T48.1。", tail)
        # T40.5: 裏の引き直しの行は、答えのある名前 1 つあたりではなく合計で前の期間と比べる
        self.assertIn("| 裏の引き直しの**合計** (回/時) が前の期間の 1.5 倍未満 (T40.5。", tail)
        self.assertNotIn("答えのある名前 1 つあたりで前の期間の 1.5 倍未満 (T.33.2。", tail)
        # T36.2: CPU の 2 行は機械の速さの物差しで割ってから比べ、物差しの前後の比は表示だけの 27 行目
        self.assertIn("機械の速さの物差し: `history` 役の CPU ÷ 標本 (us/秒) の前後の比と T46.17 跨ぎ保護", tail)
        # T36.1: heap の行はキャッシュと名前解決の表の持ち物を引いた残りで読む (このスナップショットは
        # `memory.baseline` が無いので、行そのものは phase24 と同じ読み方に戻る。下)
        # (T36 の説明は T37 の説明に入らない)
        # T37.1: `dns_slow` の行はいつも絶対値の 500 ms 未満で読む
        self.assertIn("立った窓の、名前解決に**成功した**ミスの平均が 500 ms 未満", tail)
        # T35.9: `/events` の行は要約と同じ数え方 (T36 も同じ行)
        self.assertIn("`/events` の anomaly の種類別 件/時 (`dns_slow` を含めて表示だけ。要約と同じ数え方)", tail)
        # 前回のスナップショットに `/profile` も `/recent` も無いので conn 役と接続のエラーの行は「判定できず」で、
        # 参考の行は無い (表示だけは phase21 の 4 行 + `/events` の行 + phase22 の接続のエラーの行 +
        # phase29 で表示だけにした cgroup の CPU の行 + T36.2 の機械の速さの物差しの行)
        self.assertIn("(ほかに表示だけ 8 行。集計に数えない)", tail)
        self.assertNotIn("参考", tail.split("\n\n")[-2])
        # 表の頭 + 27 行 (T29.10・T29.15 で phase25 の 17 行に 9 行、T36.2 で末尾に表示だけの 1 行)
        self.assertEqual(tail.count("\n| "), 1 + 27)
        # `baseline` も `boot` も無いスナップショットなので、heap の行は phase23 の読み方に戻る
        self.assertIn("`heap_used + mmap − cache_memory` の 0 時間の雪像からの増えが 5 MB 未満", tail)
        self.assertIn("こちらが原因の無言の再起動", tail)
        # `BEFORE` も `ZERO` も無ければ今までどおり直前の 1 枚が相手で、(g) は判定できない
        self.assertNotIn("`BEFORE`", out)
        self.assertIn("`--zero` (0 時間の雪像) が渡されていない", tail)
        self.assertIn("### snapshot-diff: `%s` →" % os.path.join(d, self.PREV), out)

    def test_before_becomes_the_other_side_of_the_criteria_only(self):
        before = "2025-12-30T101010Z-snapshot.json"
        d, out, _ = self.run_collect(files={
            before: self.a,
            "2025-12-30T101010Z-profile_res_60.json": FakeProfile(50).page(0),
            # 直前の 1 枚の隣の `/profile?res=60` は、判定表には使わない
            "2025-12-31T120000Z-profile_res_60.json": FakeProfile(100).page(0),
        }, BEFORE="{dir}/" + before)
        path = os.path.join(d, before)
        self.assertIn("- 前回: `%s`" % os.path.join(d, self.PREV), out)
        self.assertIn("- 判定表の相手 (`BEFORE`): `%s`" % path, out)
        # 「2. 前回との差分」の相手は直前の 1 枚のまま。判定表はそこには出ない
        head = out[:out.index("## ホスト別 (status-diff.py)")]
        self.assertIn("### snapshot-diff: `%s` →" % os.path.join(d, self.PREV), head)
        self.assertNotIn("完了の定義に対する判定", head)
        tail = self.judged(out)
        self.assertIn("相手は `BEFORE` のスナップショット `%s` です" % path, tail)
        self.assertIn("後: `--profile` 20 標本", tail)
        self.assertIn("前: `--profile` 50 標本", tail)       # `BEFORE` の隣のもの
        self.assertNotIn("100 標本", tail)
        self.assertEqual(tail.count("\n| "), 1 + 10)

    def test_before_takes_the_last_long_profile_of_its_version(self):
        # T32.29: 「前」(停止の 1 枚) の隣に `-profile_res_60.json` が無ければ、前の版の最後の 12 時間以上の
        # ものを選ぶ (同じ時刻の `-snapshot.json` の版で見る。短いもの・違う版・匿名化した写しは選ばない)
        before = "2025-12-30T101010Z-shutdown-snapshot.json"
        other = dict(self.a, version="0.0.9+ccccccc", status=dict(self.a["status"], version="0.0.9+ccccccc"))
        _, out, _ = self.run_collect(files={
            before: self.a,
            "2025-12-29T000000Z-snapshot.json": self.a,
            "2025-12-29T000000Z-profile_res_60.json": FakeProfile(800, pad=0).page(0),
            "2025-12-30T000000Z-snapshot.json": self.a,
            "2025-12-30T000000Z-profile_res_60.json": FakeProfile(300, pad=0).page(0),      # 5 時間で短い
            "2025-12-30T000000Z-profile_res_60.anon.json": FakeProfile(900, pad=0).page(0),
            "2025-12-30T090000Z-snapshot.json": other,
            "2025-12-30T090000Z-profile_res_60.json": FakeProfile(1000, pad=0).page(0),     # 違う版
        }, BEFORE="{dir}/" + before)
        tail = self.judged(out)
        self.assertIn("前: `--profile` 800 標本", tail)

    def test_before_takes_the_profile_beside_the_shutdown(self):
        # T40.0: 「前」(停止の 1 枚) の隣に、プロキシが止めるときに書いた `/profile?res=60`
        # (`--from-server` が `-shutdown-profile_res_60.json` に置く) が 12 時間以上あれば、手元のものより先にそれ
        before = "2025-12-30T101010Z-shutdown-snapshot.json"
        _, out, _ = self.run_collect(files={
            before: self.a,
            "2025-12-30T101010Z-shutdown-profile_res_60.json": FakeProfile(1440, pad=0).page(0),
            "2025-12-29T000000Z-snapshot.json": self.a,
            "2025-12-29T000000Z-profile_res_60.json": FakeProfile(800, pad=0).page(0),
        }, BEFORE="{dir}/" + before)
        self.assertIn("前: `--profile` 1440 標本", self.judged(out))

    def test_a_short_profile_beside_the_shutdown_gives_way_to_a_long_local_one(self):
        # T40.0: 停止の隣のものが 12 時間に満たなければ、手元の前の版の 12 時間以上のもの (T32.29)。
        # 手元にも無ければ、短くても停止の隣のもの
        before = "2025-12-30T101010Z-shutdown-snapshot.json"
        side = {before: self.a,
                "2025-12-30T101010Z-shutdown-profile_res_60.json": FakeProfile(300, pad=0).page(0)}
        _, out, _ = self.run_collect(files=dict(side, **{
            "2025-12-29T000000Z-snapshot.json": self.a,
            "2025-12-29T000000Z-profile_res_60.json": FakeProfile(800, pad=0).page(0),
        }), BEFORE="{dir}/" + before)
        self.assertIn("前: `--profile` 800 標本", self.judged(out))
        _, out, _ = self.run_collect(files=side, BEFORE="{dir}/" + before)
        self.assertIn("前: `--profile` 300 標本", self.judged(out))

    def test_before_without_a_profile_next_to_it(self):
        before = "2025-12-30T101010Z-snapshot.json"
        _, out, _ = self.run_collect(files={before: self.a}, BEFORE="{dir}/" + before)
        tail = self.judged(out)
        self.assertIn("後: `--profile` 20 標本", tail)
        self.assertNotIn("前: `--profile`", tail)

    def test_zero_and_the_daily_snapshots_are_passed_under_phase20_too(self):
        """phase20・phase21・phase24〜T43 と既定 (T43) でも `ZERO` と日次のスナップショットが渡る (T44.10)。"""
        # 18 本を直列に子プロセスで回すと 10 秒超かかるので、代表 3 本 (最古の phase20・T 系の先頭 T35・既定 T43) を
        # `collect-deployed.sh` 越しに確かめ、残りの分岐と `snapshot-diff.py` の受理は同じプロセス内で確かめる
        all_criteria = ("phase20", "phase21", "phase24", "phase25", "phase26", "phase27", "phase28", "phase29", "phase30",
                        "T35", "T36", "T37", "T38", "T39", "T40", "T41", "T43")
        for criteria in ("phase20", "T35", None):
            with self.subTest(criteria=criteria):
                self.zero_and_daily(criteria)
        with open(SCRIPT, encoding="utf-8") as f:
            body = f.read()
        block = body[body.index("P18=()"):body.index("P18+=(--daily-snapshots")]
        for criteria in all_criteria:
            with self.subTest(dispatch=criteria):
                self.assertIn('[ "$CRITERIA" = %s ]' % criteria, block)

    def zero_and_daily(self, criteria):
        zero = self.zero()
        zero["status"]["memory"]["cache_memory"] = 0
        daily = self.zero()
        daily.update(uptime_secs=30_000, taken_at=daily["taken_at"] - 120 + 30_000)
        _, out, _ = self.run_collect(files={"2025-12-31T060000Z-snapshot.json": zero,
                                            "2025-12-30T000000Z-snapshot.json": daily},
                                     criteria=criteria, ZERO="{dir}/2025-12-31T060000Z-snapshot.json")
        tail = self.judged(out)
        self.assertIn("(snapshot-diff.py --criteria %s)" % (criteria or "T48"), tail)
        self.assertIn("`heap_used + mmap − cache_memory` の 0 時間の雪像からの増えが 5 MB 未満", tail)
        self.assertIn("**+1.5** MB (12.5 → 14.0 MB)", tail)
        self.assertIn("`cache_memory` 0.0 → 0.0", tail)
        self.assertIn("**日次の雪像**", tail)
        # 「2. 前回との差分」の表には成功した接続だけの行が出る (このスナップショットに `/recent` の部は無い)
        self.assertIn("| CONNECT 確立 (**成功した接続だけ**) |", out[:out.index("## ホスト別 (status-diff.py)")])

    def test_zero_is_passed_to_the_heap_row(self):
        _, out, _ = self.run_collect(files={"2025-12-31T060000Z-snapshot.json": self.zero()},
                                     ZERO="{dir}/2025-12-31T060000Z-snapshot.json")
        tail = self.judged(out)
        self.assertIn("- 0 時間のスナップショット (`ZERO`): ", out)
        self.assertIn("**+1.5** MB (12.5 → 14.0 MB)", tail)
        self.assertIn("`--zero` (起動から 2.0 分)", tail)

    def test_before_and_zero_together(self):
        before = "2025-12-30T101010Z-snapshot.json"
        _, out, _ = self.run_collect(files={before: self.a,
                                            "2025-12-31T060000Z-snapshot.json": self.zero()},
                                     BEFORE="{dir}/" + before,
                                     ZERO="{dir}/2025-12-31T060000Z-snapshot.json")
        tail = self.judged(out)
        self.assertIn("相手は `BEFORE` のスナップショット", tail)
        self.assertIn("**+1.5** MB (12.5 → 14.0 MB)", tail)

    def test_the_daily_snapshots_of_the_directory_are_listed_under_phase18(self):
        daily = self.zero()
        daily.update(uptime_secs=30_000, taken_at=daily["taken_at"] - 120 + 30_000)
        files = {"2025-12-30T000000Z-snapshot.json": daily}
        _, out, _ = self.run_collect(files=files)
        tail = self.judged(out)
        self.assertIn("**日次の雪像**", tail)
        self.assertIn("| `2025-12-30T000000Z-snapshot.json` | 8.3 | 15.0 | 4.5 | 0.4 | 8.0 | — | 1 |",
                      tail)
        # 古い定義の判定表には足さない (今までと同じ命令で出す)
        _, old, _ = self.run_collect(files=files, criteria="phase17")
        self.assertIn("(snapshot-diff.py --criteria phase17)", old)
        self.assertNotIn("**日次の雪像**", old)
        self.assertNotIn("`--zero`", old)

    def test_a_missing_before_or_zero_falls_back_with_a_note(self):
        d, out, err = self.run_collect(BEFORE="{dir}/nowhere-snapshot.json",
                                       ZERO="{dir}/nowhere-zero.json")
        self.assertIn("- **`BEFORE` のスナップショットが無い**", out)
        self.assertIn("- **`ZERO` のスナップショットが無い**", out)
        self.assertIn("is not a file", err)
        tail = self.judged(out)
        self.assertNotIn("相手は `BEFORE` のスナップショット", tail)
        self.assertEqual(tail.count("\n| "), 1 + 10)        # 直前の 1 枚との 10 行は出る
        self.assertIn("`--zero` (0 時間の雪像) が渡されていない", tail)

    def test_criteria_off_and_diff_0_still_suppress_the_table(self):
        before = "2025-12-30T101010Z-snapshot.json"
        _, off, _ = self.run_collect(files={before: self.a}, criteria="off",
                                     BEFORE="{dir}/" + before)
        self.assertIn("(CRITERIA=off なので出していない)", off)
        _, nodiff, _ = self.run_collect(files={before: self.a}, BEFORE="{dir}/" + before, DIFF="0")
        self.assertIn("(前回のスナップショットが無いか DIFF=0 なので判定できない)", nodiff)

    # --- 「前」の `/profile?res=60` を手で渡す口 (`PROFILE_BEFORE`。T40.1) ---------------------------------
    # 前の版の 24 時間ぶんの `/profile?res=60` が手元の `status/` にしか無いと、コンテナが入れ替わったあとの締めで
    # CPU の 2 行が判定できずになる (T39.99)。保存先の外に取ってあるファイルを渡せるようにした。
    # 下の `GIVEN` は、道具が自分では選ばない名前 (`<時刻>-profile_res_60.json` の形でない)

    GIVEN = "kept-profile.json"

    def test_a_profile_given_by_hand_goes_before_the_one_next_to_before(self):
        # `BEFORE` の隣に同じ時刻の `-profile_res_60.json` があっても、手で渡したものを判定表の `--profile-before` に使う
        before = "2025-12-30T101010Z-snapshot.json"
        d, out, err = self.run_collect(files={
            before: self.a,
            "2025-12-30T101010Z-profile_res_60.json": FakeProfile(50).page(0),
            self.GIVEN: FakeProfile(70).page(0),
        }, BEFORE="{dir}/" + before, PROFILE_BEFORE="{dir}/" + self.GIVEN)
        # 頭の箇条に「手で渡された」と、長さ・標本の数・標本の時刻の端を書く (12 時間に満たなければそうも書く)
        self.assertIn("- 前の `/profile?res=60` (`PROFILE_BEFORE`): 手で渡された `%s` (1.2 時間、70 標本、標本は "
                      "1970-01-12 13:46Z 〜 1970-01-12 14:55Z。12 時間に満たない) を判定表の `--profile-before` に使う\n"
                      % os.path.join(d, self.GIVEN), out)
        tail = self.judged(out)
        self.assertIn("前: `--profile` 70 標本", tail)
        self.assertNotIn("50 標本", tail)
        self.assertNotIn("PROFILE_BEFORE", err)

    def test_a_profile_given_by_hand_is_used_without_before_too(self):
        # `BEFORE` の無い普段の 1 回 (判定表の相手は直前の 1 枚) でも、前回の隣のものより先に使う
        d, out, _ = self.run_collect(files={
            "2025-12-31T120000Z-profile_res_60.json": FakeProfile(100).page(0),
            self.GIVEN: FakeProfile(70).page(0),
        }, PROFILE_BEFORE="{dir}/" + self.GIVEN)
        self.assertIn("手で渡された `%s` (1.2 時間、70 標本、" % os.path.join(d, self.GIVEN), out)
        tail = self.judged(out)
        self.assertIn("前: `--profile` 70 標本", tail)
        self.assertNotIn("100 標本", tail)

    def test_a_profile_given_by_hand_goes_before_the_one_beside_the_shutdown(self):
        # 「前」が停止の 1 枚で、その隣に 12 時間以上の `/profile?res=60` (T40.0) があっても、手で渡したものが先
        before = "2025-12-30T101010Z-shutdown-snapshot.json"
        _, out, _ = self.run_collect(files={
            before: self.a,
            "2025-12-30T101010Z-shutdown-profile_res_60.json": FakeProfile(1440, pad=0).page(0),
            self.GIVEN: FakeProfile(800, pad=0).page(0),
        }, BEFORE="{dir}/" + before, PROFILE_BEFORE="{dir}/" + self.GIVEN)
        self.assertIn("(13.3 時間、800 標本、標本は 1970-01-12 13:46Z 〜 1970-01-13 03:05Z) を判定表の `--profile-before` に使う\n", out)
        self.assertIn("前: `--profile` 800 標本", self.judged(out))

    def test_a_profile_given_by_hand_that_cannot_be_used_is_told(self):
        # 渡されたファイルが無い・読めないときは黙って無視しない: 頭の箇条と標準エラーで知らせて、渡されなかったときと
        # 同じに選ぶ (ここでは `BEFORE` の隣のもの)
        before = "2025-12-30T101010Z-snapshot.json"
        for body, why in ((None, "ファイルが無い"), ("{", "JSON として読めない"),
                          (FakeProfile(0).page(0), "標本が 1 本も無い")):
            with self.subTest(why=why):
                files = {before: self.a, "2025-12-30T101010Z-profile_res_60.json": FakeProfile(50).page(0)}
                if body is not None:
                    files[self.GIVEN] = body
                d, out, err = self.run_collect(files=files, BEFORE="{dir}/" + before,
                                               PROFILE_BEFORE="{dir}/" + self.GIVEN)
                path = os.path.join(d, self.GIVEN)
                self.assertIn("- **`PROFILE_BEFORE` の `/profile?res=60` が使えない**: `%s` (%s。判定表の "
                              "`--profile-before` は渡されなかったときと同じに選ぶ)\n" % (path, why), out)
                self.assertIn("PROFILE_BEFORE=%s is not a usable /profile?res=60 JSON" % path, err)
                self.assertNotIn("手で渡された", out)
                self.assertIn("前: `--profile` 50 標本", self.judged(out))


class GivenProfileTest(unittest.TestCase):
    """手で渡された「前」の `/profile?res=60` (`PROFILE_BEFORE`。T40.1) が使えるかの見方 (`collect_follow.py` の `given_profile`)。

    返すのは `(使えるか, 長さ・標本の数・標本の時刻の端か、使えない理由)`。`collect-deployed.sh` はこれをそのまま箇条に出す。
    """

    def check(self, body):
        with tempfile.TemporaryDirectory() as tmp:
            path = os.path.join(tmp, "p.json")
            if body is not None:
                with open(path, "w") as f:
                    f.write(body if isinstance(body, str) else json.dumps(body))
            return cf.given_profile(path)

    def test_what_can_be_used(self):
        self.assertEqual(self.check(FakeProfile(70).page(0)),
                         (True, "1.2 時間、70 標本、標本は 1970-01-12 13:46Z 〜 1970-01-12 14:55Z。12 時間に満たない"))
        # ちょうど 12 時間 (判定表の CPU の行が要る長さ) なら、満たないとは書かない
        self.assertEqual(self.check(FakeProfile(720, pad=0).page(0)),
                         (True, "12.0 時間、720 標本、標本は 1970-01-12 13:46Z 〜 1970-01-13 01:45Z"))
        # 標本に時刻の列が無ければ、端は書かない
        self.assertEqual(self.check({"interval_secs": 60, "keys": ["requests"], "samples": [[1]] * 720}),
                         (True, "12.0 時間、720 標本"))

    def test_the_committed_copy_of_0_39_13(self):
        # 0.40.0 の締めで `PROFILE_BEFORE` に渡す写し (T40.1 で `scripts/testdata/` に入れた)
        self.assertEqual(cf.given_profile(os.path.join(HERE, "..", PROFILE_1126)), (True, PROFILE_1126_NOTE))

    def test_what_cannot_be_used_and_why(self):
        shape = "`/profile` の応答の形でない (`samples` と `interval_secs` が要る)"
        for body, why in ((None, "ファイルが無い"), ("{", "JSON として読めない"), ("", "JSON として読めない"),
                          ([1, 2], shape), ({"parts": ["status"], "status": {}}, shape),
                          ({"samples": [[1]], "interval_secs": 0}, shape), ({"samples": [[1]]}, shape),
                          ({"samples": {"a": 1}, "interval_secs": 60}, shape),
                          (FakeProfile(0).page(0), "標本が 1 本も無い")):
            with self.subTest(body=body):
                self.assertEqual(self.check(body), (False, why))



class CollectAnonTest(unittest.TestCase):
    """スナップショットの隣に匿名化した写し (`-snapshot.anon.json` と隣の口の `.anon.json`) を置く (T17.16)。"""

    def run_collect(self, **env):
        srv = serve(FakeProfile(10))
        self.addCleanup(srv.server_close)
        self.addCleanup(srv.shutdown)
        d = tempfile.mkdtemp(prefix="t1716-")
        self.addCleanup(lambda: subprocess.run(["rm", "-rf", d]))
        e = dict(os.environ, PROBE="0", DASHBOARD="0", DIFF="0", CRITERIA="off",
                 COLLECT_STAMP="2026-01-01T000000Z")
        e.update(env)
        r = subprocess.run([SCRIPT, "127.0.0.1:%d" % srv.server_address[1], d],
                           env=e, capture_output=True, text=True, timeout=120)
        self.assertEqual(r.returncode, 0, r.stderr)
        return d, r.stdout

    def test_the_anonymized_copies_are_next_to_the_snapshot(self):
        d, out = self.run_collect()
        stamp = os.path.join(d, "2026-01-01T000000Z-")
        with open(stamp + "snapshot.anon.json") as f:
            text = f.read()
        snap = json.loads(text)
        with open(SNAPSHOT) as f:
            raw = json.load(f)
        # 数字と部はそのまま、宛先と接続元だけが置き換わる
        self.assertEqual(snap["parts"], raw["parts"])
        self.assertEqual(snap["uptime_secs"], raw["uptime_secs"])
        for h in raw["hosts"]["hosts"]:
            name = h["host"].split("://")[-1].rsplit(":", 1)[0]
            if name != "other":
                self.assertNotIn(name, text)
        self.assertRegex(snap["hosts"]["hosts"][0]["host"], r"host-\d{4}\.g\d{4}\.example")
        # 隣の口 (`/daily` と繋いだ `/profile?res=60`) も同じ表で
        for name in ("daily", "profile_res_60"):
            with open(stamp + name + ".json") as f, open(stamp + name + ".anon.json") as g:
                self.assertEqual(json.load(f), json.load(g))
        self.assertIn("- 匿名化した写し: `%ssnapshot.anon.json` (隣の口 2 つも同じ表で)" % stamp, out)

    def test_the_anonymized_copy_is_not_the_previous_snapshot(self):
        # 次の回の「前回」は生のスナップショット (`-snapshot.json`) で、`.anon.json` は拾わない
        d, _ = self.run_collect()
        e = dict(os.environ, PROBE="0", DASHBOARD="0", DIFF="0", CRITERIA="off",
                 COLLECT_STAMP="2026-01-02T000000Z")
        srv = serve(FakeProfile(10))
        self.addCleanup(srv.server_close)
        self.addCleanup(srv.shutdown)
        r = subprocess.run([SCRIPT, "127.0.0.1:%d" % srv.server_address[1], d],
                           env=e, capture_output=True, text=True, timeout=120)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("- 前回: `%s`" % os.path.join(d, "2026-01-01T000000Z-snapshot.json"), r.stdout)

    def test_anon_0_skips_it(self):
        d, out = self.run_collect(ANON="0")
        self.assertFalse([n for n in os.listdir(d) if n.endswith(".anon.json")])
        self.assertNotIn("匿名化した写し", out)


class FakeRows:
    """`/recent?n=2000&offset=` と `/hosts?limit=1000&offset=` の頁の切り方だけを写したもの (T22.5)。

    `rows` は**応答の並び** (`recent` は閉じた新しい順、`hosts` は要求数の順)。頁は
    `array_within` と同じく 1 行ずつ足して予算を越える手前で切り、`next_offset` は
    `offset + shown` が全件に届いていなければその値。行の中身は架空 (TEST-NET と example)。
    """

    def __init__(self, kind, count, pad=400):
        self.kind = kind
        self.pad = pad
        self.next_id = count
        if kind == "recent":
            self.rows = [self.recent_row(i) for i in reversed(range(count))]
        else:
            with open(SNAPSHOT) as f:
                self.host_base = json.load(f)["hosts"]["hosts"][0]
            self.rows = [self.host_row(i, count - i) for i in range(count)]
        self.busy_once = set()   # この offset の 1 回目は `busy` で断る
        self.grow_after_first = False  # スナップショットを返したあとに 1 行足す (頁の間の重なり)
        self.asked = []          # 引かれた offset (続きの頁だけ)

    def recent_row(self, i):
        return {"id": i, "at": 1_789_000_000 + i, "secs": 1, "client": "192.0.2.%d" % (i % 200 + 1),
                "target": "host-%04d.example:443" % (i % 50), "kind": "connect",
                "reason": "client_eof", "up": 100, "down": 1000, "ms": {"connect": 7},
                "pad": "x" * self.pad}

    def host_row(self, i, requests):
        h = dict(self.host_base, host="connect://host-%04d.example:443" % i, requests=requests,
                 pad="x" * self.pad)
        return h

    def grow(self):
        if self.kind == "recent":
            self.rows.insert(0, self.recent_row(self.next_id))
        else:
            self.rows.insert(0, self.host_row(self.next_id, 10**6))
        self.next_id += 1

    def page(self, offset, limit=2000):
        rows, used, cut = [], 0, False
        for r in self.rows[offset:offset + limit]:
            n = len(json.dumps(r, separators=(",", ":"))) + 1
            if used + n > BUDGET:
                cut = True
                break
            used += n
            rows.append(r)
        total = len(self.rows)
        shown = len(rows)
        nxt = offset + shown if offset + shown < total else None
        if self.kind == "recent":
            return {"schema": 1, "recent": rows, "count": shown, "matched": total, "shown": shown,
                    "kept": total, "capacity": 2000, "recorded": total, "sort": "time", "since": 0,
                    "client": "", "persisted": False, "restored": 0, "truncated": cut,
                    "lite": False, "offset": offset, "next_offset": nxt}
        return {"schema": 1, "hosts": rows, "count": total, "shown": shown, "sort": "requests",
                "limit": limit, "truncated": cut, "uptime_secs": 200000, "total_requests": 5000,
                "restored_since": 1788700000, "offset": offset, "next_offset": nxt}


class FakeDns:
    """`/dns?sort=age&limit=4096&offset=` の頁の切り方だけを写したもの (T27.1)。

    `old=True` は 0.25.4 までの `/dns` (`offset` も `next_offset` も無い。切れても続きは引けない)。
    """

    def __init__(self, count, pad=400, old=False):
        self.rows = [{"host": "name-%04d.example" % i, "addrs": ["192.0.2.%d" % (i % 200 + 1)],
                      "age_secs": i, "ttl_left": 60, "pad": "x" * pad} for i in range(count)]
        self.old = old
        self.asked = []

    def page(self, offset, limit=4096):
        rows, used, cut = [], 0, False
        for r in self.rows[offset:offset + limit]:
            n = len(json.dumps(r, separators=(",", ":"))) + 1
            if used + n > BUDGET:
                cut = True
                break
            used += n
            rows.append(r)
        total = len(self.rows)
        out = {"schema": 1, "entries": rows, "count": total, "shown": len(rows), "sort": "age",
               "ttl_secs": 60, "negative_ttl_secs": 60, "truncated": cut}
        if not self.old:
            out["offset"] = offset
            out["next_offset"] = offset + len(rows) if offset + len(rows) < total else None
        return out


def serve_follow(recent, hosts, dns=None, prof5=None):
    """スナップショットの `recent`・`hosts` を上の偽の 1 枚目にし、`/recent` `/hosts` で続きを返す。

    `dns` (`FakeDns`) と `prof5` (`FakeProfile` を `/profile?res=5` に見立てる) を渡すと、
    スナップショットのその部も偽の 1 枚目にし、`/dns` と `/profile?res=5` で続きを返す (T27.1)。
    """
    with open(SNAPSHOT) as f:
        base = json.load(f)
    profile = FakeProfile(10)

    class H(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def reply(self, code, body):
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            u = urlparse(self.path)
            q = parse_qs(u.query)
            if u.path == "/snapshot":
                snap = dict(base, recent=recent.page(0), hosts=hosts.page(0, 1000))
                if dns is not None:
                    snap["dns"] = dns.page(0)
                if prof5 is not None:
                    snap["profile"] = prof5.page(0)
                snap["parts"] = list(base["parts"]) + ["recent"]
                for fake in (recent, hosts):
                    if fake.grow_after_first:
                        fake.grow()
                        fake.grow_after_first = False
                return self.reply(200, json.dumps(snap).encode())
            fake = {"/recent": recent, "/hosts": hosts}.get(u.path)
            if fake is not None:
                off = int(q.get("offset", ["0"])[0])
                fake.asked.append(off)
                if off in fake.busy_once:
                    fake.busy_once.discard(off)
                    return self.reply(503, b'{"schema":1,"error":"busy"}')
                limit = int(q.get("n", q.get("limit", ["2000"]))[0])
                return self.reply(200, json.dumps(fake.page(off, limit)).encode())
            if u.path == "/dns" and dns is not None:
                off = int(q.get("offset", ["0"])[0])
                dns.asked.append(off)
                return self.reply(200, json.dumps(dns.page(off)).encode())
            if u.path == "/profile" and prof5 is not None and q.get("res") == ["5"]:
                return self.reply(200, json.dumps(prof5.page(int(q.get("offset", ["0"])[0]))).encode())
            if u.path == "/profile":
                return self.reply(200, json.dumps(profile.page(0)).encode())
            return self.reply(200, b'{"schema":1}')

    srv = ThreadingHTTPServer(("127.0.0.1", 0), H)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    return srv


class CollectFollowTest(unittest.TestCase):
    """切れた `recent`・`hosts` を既定で `offset=` で追い、スナップショットの同じ部に繋ぐ (T22.5)。

    偽の `recent` は 2,000 件 (リングの `MAX_RECENT`) で 1 枚に約 530 件、`hosts` は
    1,001 件 (`limit=1000` でも `offset=` で全部届く) で 1 枚に約 380 件。
    """

    STAMP = "2026-01-01T000000Z"

    def run_collect(self, recent=None, hosts=None, args=(), dns=None, prof5=None, **env):
        recent = recent or FakeRows("recent", 2000)
        hosts = hosts or FakeRows("hosts", 1001)
        self.recent, self.hosts = recent, hosts
        self.first = (len(recent.page(0)["recent"]), len(hosts.page(0, 1000)["hosts"]))
        srv = serve_follow(recent, hosts, dns=dns, prof5=prof5)
        self.addCleanup(srv.server_close)
        self.addCleanup(srv.shutdown)
        d = tempfile.mkdtemp(prefix="t225-")
        self.addCleanup(lambda: subprocess.run(["rm", "-rf", d]))
        # 偽のホスト名 1,001 件を `status-diff.py` に引かせない (AAAA の表を空で固定する)
        aaaa = os.path.join(tempfile.mkdtemp(prefix="t225-aaaa-"), "aaaa.json")
        self.addCleanup(lambda: subprocess.run(["rm", "-rf", os.path.dirname(aaaa)]))
        with open(aaaa, "w") as f:
            f.write("{}")
        e = dict(os.environ, PROBE="0", DASHBOARD="0", DIFF="0", CRITERIA="off",
                 COLLECT_STAMP=self.STAMP, AAAA=aaaa)
        for name in ("FULL", "MAX_PAGES", "FOLLOW_SECS"):
            e.pop(name, None)
        e.update(env)
        r = subprocess.run([SCRIPT, *args, "127.0.0.1:%d" % srv.server_address[1], d],
                           env=e, capture_output=True, text=True, timeout=120)
        self.assertEqual(r.returncode, 0, r.stderr)
        with open(os.path.join(d, self.STAMP + "-snapshot.json")) as f:
            return d, r.stdout, json.load(f)

    def test_recent_and_hosts_are_joined_into_the_snapshot_by_default(self):
        self.assertTrue(FakeRows("recent", 2000).page(0)["truncated"])
        d, out, snap = self.run_collect()
        rec = snap["recent"]
        ids = [r["id"] for r in rec["recent"]]
        self.assertEqual(ids, list(reversed(range(2000))))   # 新しい順・欠けも重なりも無し
        self.assertFalse(rec["truncated"])
        self.assertIsNone(rec["next_offset"])
        self.assertEqual((rec["count"], rec["shown"], rec["matched"]), (2000, 2000, 2000))
        hs = snap["hosts"]
        self.assertEqual([h["host"] for h in hs["hosts"]], [h["host"] for h in self.hosts.rows])
        self.assertEqual((hs["count"], hs["shown"], hs["truncated"]), (1001, 1001, False))
        # 形は `/snapshot` のまま (部の鍵の順も 1 枚目と同じ)
        self.assertEqual(list(rec), list(self.recent.page(0)))
        self.assertEqual(list(hs), list(self.hosts.page(0, 1000)))
        self.assertIn("recent", snap["parts"])
        pages = -(-2000 // self.first[0])
        self.assertIn("- 切れた部の続き (既定で追う。T22.5): `recent` %d 枚で %s → 2,000 件 (全 2,000 件)"
                      % (pages, format(self.first[0], ",")), out)
        self.assertIn("`hosts` 3 枚で %d → 1,001 件 (全 1,001 件)" % self.first[1], out)
        self.assertRegex(out, r"\(続き \d+\.\d 秒。`/snapshot` 自体は \d+\.\d 秒\)")
        self.assertNotIn("打ち切った", out)
        # 要点はそのまま繋いだ 2,000 本を読む (切れている、とは言わない)
        self.assertIn("覚えている 2000 本\n", out)
        # 別ファイルには落とさない (それは `--full` の仕事)
        self.assertFalse([n for n in os.listdir(d) if "-page" in n])

    def test_the_anonymized_copy_has_the_joined_rows(self):
        d, _, _ = self.run_collect()
        with open(os.path.join(d, self.STAMP + "-snapshot.anon.json")) as f:
            anon = json.load(f)
        self.assertEqual(len(anon["recent"]["recent"]), 2000)
        self.assertEqual(len(anon["hosts"]["hosts"]), 1001)

    def test_full_0_and_no_follow_keep_the_old_default(self):
        for args, env in (((), {"FULL": "0"}), (("--no-follow",), {})):
            with self.subTest(args=args, env=env):
                _, out, snap = self.run_collect(args=args, **env)
                self.assertEqual(snap["recent"], self.recent.page(0))
                self.assertEqual(snap["hosts"], self.hosts.page(0, 1000))
                self.assertEqual(self.recent.asked, [])
                self.assertIn("- 切れた部の続き: 追っていない (`FULL=0` か `--no-follow`)", out)
                self.assertIn("(**応答は 256 KiB で切れている**)", out)

    def test_overlap_between_pages_is_dropped_by_id(self):
        # スナップショットを返したあとに接続が 1 本閉じると並びがずれ、境目の 1 行が 2 枚に出る
        recent = FakeRows("recent", 2000)
        recent.grow_after_first = True
        _, out, snap = self.run_collect(recent=recent)
        ids = [r["id"] for r in snap["recent"]["recent"]]
        self.assertEqual(len(ids), len(set(ids)))
        self.assertEqual(sorted(ids), list(range(2000)))     # 新しく閉じた 1 本は入らない
        self.assertIn("頁の重なり 1 件を落とした", out)
        self.assertFalse(snap["recent"]["truncated"])
        # 繋いだ印と、プロキシが返した 1 枚の大きさ (T30.2。要約の大きさの警告はこちらで判定する)
        self.assertIn("recent", snap["joined"]["parts"])
        self.assertGreater(snap["joined"]["served_bytes"], 0)

    def test_max_pages_stops_and_says_so(self):
        _, out, snap = self.run_collect(MAX_PAGES="2")
        rec = snap["recent"]
        self.assertTrue(rec["truncated"])
        self.assertEqual(rec["next_offset"], len(rec["recent"]))  # 残りを指したまま
        self.assertEqual(rec["shown"], len(rec["recent"]))
        self.assertIn("`recent` 2 枚で", out)
        self.assertIn("**打ち切った**: `MAX_PAGES=2` で止めた (残りは offset=%d から)"
                      % rec["next_offset"], out)

    def test_follow_secs_stops_before_the_next_page(self):
        _, out, snap = self.run_collect(FOLLOW_SECS="0")
        self.assertEqual(snap["recent"]["recent"], self.recent.page(0)["recent"])
        self.assertTrue(snap["recent"]["truncated"])
        self.assertEqual(self.recent.asked, [])
        self.assertIn("**打ち切った**: 続きを引く時間が `FOLLOW_SECS=0` 秒を越えた", out)

    def test_busy_is_retried(self):
        recent = FakeRows("recent", 2000)
        second = recent.page(0)["next_offset"]
        recent.busy_once.add(second)
        _, out, snap = self.run_collect(recent=recent)
        self.assertEqual(recent.asked.count(second), 2)
        self.assertEqual(len(snap["recent"]["recent"]), 2000)
        self.assertNotIn("打ち切った", out)

    def test_a_short_snapshot_is_left_alone(self):
        recent, hosts = FakeRows("recent", 20), FakeRows("hosts", 5)
        _, out, snap = self.run_collect(recent=recent, hosts=hosts)
        self.assertEqual(snap["recent"], recent.page(0))
        self.assertEqual(recent.asked + hosts.asked, [])
        self.assertNotIn("切れた部の続き", out)

    def test_full_writes_only_what_is_still_cut(self):
        # 既定で繋いだあとの `--full` は、まだ切れている部だけを別ファイルに落とす
        d, out, _ = self.run_collect(args=("--full",), MAX_PAGES="2")
        pages = sorted(n for n in os.listdir(d) if "-page" in n)
        self.assertIn(self.STAMP + "-page2-recent.json", pages)
        self.assertIn(self.STAMP + "-page2-hosts.json", pages)
        # 繋いだ 2 枚の続き (3 枚目から) を引く
        for part, first in (("recent", self.first[0]), ("hosts", self.first[1])):
            with open(os.path.join(d, "%s-page2-%s.json" % (self.STAMP, part))) as f:
                self.assertEqual(json.load(f)["offset"], 2 * first)
        self.assertIn("**打ち切った**: `MAX_PAGES=2`", out)
        # 上限を越えなければ `--full` で別ファイルに落ちる `recent`・`hosts` は無い
        d, _, _ = self.run_collect(args=("--full",))
        self.assertFalse([n for n in os.listdir(d) if "-page" in n])
        # `--full --no-follow` は T22.5 より前の `--full` (2 つとも別ファイル)
        d, _, snap = self.run_collect(args=("--full", "--no-follow"))
        names = os.listdir(d)
        self.assertIn(self.STAMP + "-page2-recent.json", names)
        self.assertIn(self.STAMP + "-page2-hosts.json", names)
        self.assertTrue(snap["recent"]["truncated"])


    def test_dns_and_profile_are_joined_too(self):
        # T27.1: T25.99 のスナップショットは `dns` 811 件中 678 件、`profile` 720 標本中 348 で切れていた
        dns, prof5 = FakeDns(1500), FakeProfile(720)
        first = (len(dns.page(0)["entries"]), len(prof5.page(0)["samples"]))
        self.assertTrue(dns.page(0)["truncated"] and prof5.page(0)["truncated"])
        _, out, snap = self.run_collect(dns=dns, prof5=prof5)
        d = snap["dns"]
        self.assertEqual([e["host"] for e in d["entries"]], [e["host"] for e in dns.rows])
        self.assertEqual((d["count"], d["shown"], d["truncated"], d["next_offset"]), (1500, 1500, False, None))
        p = snap["profile"]
        # 後の頁ほど古いので前に繋ぐ = 全体は古い順のまま
        self.assertEqual([x[0] for x in p["samples"]], [x[0] for x in prof5.samples])
        self.assertEqual((p["count"], p["shown"], p["truncated"]), (720, 720, False))
        self.assertIn("`dns` %d 枚で %s → 1,500 件 (全 1,500 件)"
                      % (-(-1500 // first[0]), format(first[0], ",")), out)
        self.assertIn("`profile` %d 枚で %d → 720 件 (全 720 件)" % (-(-720 // first[1]), first[1]), out)

    def test_an_old_dns_without_offset_is_left_as_one_page(self):
        dns = FakeDns(1500, old=True)
        _, out, snap = self.run_collect(dns=dns)
        self.assertEqual(snap["dns"], dns.page(0))
        self.assertEqual(dns.asked, [])
        self.assertIn("`dns` は切れていますが、この版のプロキシに `offset=` がありません (1 枚ぶんだけ)", out)


class CollectViaTest(unittest.TestCase):
    """`VIA` (T27.2): デプロイ先への curl を全部 `-x "$VIA" -p` (CONNECT のトンネル) で通す。

    curl を偽物に差し替え、引数を控えてから `-x VAL -p` を外して本物の curl で偽のサーバーへ行く。
    """

    def run_collect(self, **env):
        srv = serve(FakeProfile(10))
        self.addCleanup(srv.server_close)
        self.addCleanup(srv.shutdown)
        d = tempfile.mkdtemp(prefix="t272-")
        self.addCleanup(lambda: subprocess.run(["rm", "-rf", d]))
        log = os.path.join(d, "curl.log")
        bindir = os.path.join(d, "bin")
        os.mkdir(bindir)
        with open(os.path.join(bindir, "curl"), "w") as f:
            f.write("#!/bin/bash\n"
                    'printf "%%s\\n" "$*" >> %s\n'
                    "args=()\n"
                    'while [ $# -gt 0 ]; do\n'
                    '  case "$1" in -x) shift ;; -p) ;; *) args+=("$1") ;; esac\n'
                    "  shift\n"
                    "done\n"
                    'exec %s "${args[@]}"\n' % (log, shutil.which("curl")))
        os.chmod(os.path.join(bindir, "curl"), 0o755)
        e = dict(os.environ, DASHBOARD="0", DIFF="0", CRITERIA="off",
                 COLLECT_STAMP="2026-01-01T000000Z", PATH=bindir + os.pathsep + os.environ["PATH"])
        for name in ("PROBE", "VIA"):
            e.pop(name, None)
        e.update(env)
        r = subprocess.run([SCRIPT, "127.0.0.1:%d" % srv.server_address[1], os.path.join(d, "out")],
                           env=e, capture_output=True, text=True, timeout=120)
        self.assertEqual(r.returncode, 0, r.stderr)
        with open(log) as f:
            return f.read().splitlines(), r.stdout

    def test_every_curl_goes_through_the_tunnel(self):
        calls, out = self.run_collect(VIA="http://127.0.0.1:9")
        self.assertTrue(calls)
        self.assertTrue(all(c.startswith("-x http://127.0.0.1:9 -p ") for c in calls), calls)
        # 探りは既定で飛ばす (トンネルの中ではデプロイ先をプロキシとして使えない)
        self.assertIn("(飛ばした: PROBE=0)", out)

    def test_probe_deployed_refuses_under_via(self):
        r = subprocess.run([os.path.join(HERE, "probe-deployed.sh"), "127.0.0.1:9"],
                           env=dict(os.environ, VIA="http://127.0.0.1:9"),
                           capture_output=True, text=True, timeout=30)
        self.assertEqual(r.returncode, 0)
        self.assertIn("VIA=http://127.0.0.1:9 があるので測らない", r.stdout)

    def test_without_via_curl_is_called_as_before(self):
        calls, _ = self.run_collect(PROBE="0")
        self.assertTrue(calls)
        self.assertFalse([c for c in calls if "-x " in c or c.endswith(" -p") or " -p " in c], calls)


class CollectFromServerTest(unittest.TestCase):
    """`--from-server` が日次のスナップショットに加えて起動と停止の 1 枚 (`moments`) も取り寄せ、
    `BEFORE` / `ZERO` に渡せる名前で置く試験 (T28.20)。偽のサーバーは `/snapshots` の形だけを写す。
    T29.26 から「前」と「0 時間」を各 1 枚の版で選ぶ (`T2899` の 4 枚)。`--closeout` は `live` を付けた
    偽のサーバー (`/status` と `/snapshot` も返す) で回す。"""

    DAY = "2026-10-24"
    SHUTDOWN = "2026-10-25T203134Z-shutdown"
    START = "2026-10-25T203301Z-start"
    OLD_START = "2026-10-20T010203Z-start"

    # T28.99 と同じ 4 枚 (+ 古い起動 1 枚): 0.27.8 の停止 → 0.28.39 の起動 → 53 分後に停止 → 0.28.48 の起動。
    # 時刻だけで選ぶと「前」が 0.28.39 の停止になる (T28.99 で手で差し替えた)
    T2899 = [
        ("2026-10-20T010203Z-start", "0.27.8+a01dd0c", "B0", 101),
        ("2026-10-25T203134Z-shutdown", "0.27.8+a01dd0c", "B0", 101),
        ("2026-10-25T203301Z-start", "0.28.39+a84923a", "B0", 102),
        ("2026-10-25T212612Z-shutdown", "0.28.39+a84923a", "B0", 102),
        ("2026-10-25T212745Z-start", "0.28.48+c0ffee1", "B1", 7),
    ]

    @staticmethod
    def moment_body(name, version, boot, pid):
        # 起動の 1 枚は起動から 60 秒、停止の 1 枚は停止の直前に撮る (T28.20)。taken_at は名前の時刻
        t = calendar.timegm(time.strptime(name[:18], "%Y-%m-%dT%H%M%SZ"))
        up = 60 if name.endswith("-start") else 3600
        return {"schema": 1, "taken_at": t, "version": version, "uptime_secs": up, "parts": ["status"],
                "status": {"version": version, "build": "release", "uptime_secs": up,
                           "boot": {"id": boot, "pid": pid}}}

    def t2899_listing(self):
        return {"schema": 1, "files": [{"date": self.DAY, "bytes": 10, "t": 1}],
                "moments": [{"name": n, "kind": n.rsplit("-", 1)[1], "bytes": 10, "t": i}
                            for i, (n, _, _, _) in enumerate(self.T2899)]}

    def t2899_versions(self):
        return {n: (v, b, p) for n, v, b, p in self.T2899}

    def serve(self, listing, versions=None, live=None, pad=None, extra=None):
        bodies = {}
        for name in [f["date"] for f in listing.get("files", [])] + \
                [m["name"] for m in listing.get("moments", [])]:
            if versions and name in versions:
                bodies[name] = json.dumps(self.moment_body(name, *versions[name])).encode()
            else:
                body = {"schema": 1, "taken_at": 1, "parts": ["status"], "status": {"requests": len(name)}}
                # 大きさの警告 (T29.16) を試す 1 枚だけ膨らませる
                if pad and name in pad:
                    body["pad"] = "x" * pad[name]
                bodies[name] = json.dumps(body).encode()
        # 名前ごとに中身を決めたもの (停止の隣の `/profile?res=60`。T40.0)
        for name, body in (extra or {}).items():
            bodies[name] = json.dumps(body).encode()
        with open(SNAPSHOT_B, "rb") as f:
            snapshot = f.read()
        self.fetched = []
        self.paths = []  # 届いた要求の順 (T32.31)

        class H(BaseHTTPRequestHandler):
            def log_message(self, *_):
                pass

            def reply(h, code, body):
                h.send_response(code)
                h.send_header("Content-Type", "application/json")
                h.send_header("Content-Length", str(len(body)))
                h.end_headers()
                h.wfile.write(body)

            def do_GET(h):
                self.paths.append(h.path)
                if h.path == "/snapshots":
                    return h.reply(200, json.dumps(listing).encode())
                name = h.path[len("/snapshots/"):] if h.path.startswith("/snapshots/") else None
                if name in bodies:
                    self.fetched.append(name)
                    return h.reply(200, bodies[name])
                if live is not None and name is None:
                    # `--closeout` の本番の口 (`/status` はいまの版、`/snapshot` は testdata、ほかは空)
                    if h.path == "/status":
                        return h.reply(200, json.dumps(live).encode())
                    if h.path == "/snapshot":
                        return h.reply(200, snapshot)
                    return h.reply(200, b'{"schema":1}')
                return h.reply(404, b'{"schema":1,"error":"no snapshot for that day"}')

        srv = ThreadingHTTPServer(("127.0.0.1", 0), H)
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        self.addCleanup(srv.server_close)
        self.addCleanup(srv.shutdown)
        return srv

    def run_from_server(self, listing, d=None, versions=None, pad=None, extra=None, **env):
        srv = self.serve(listing, versions, pad=pad, extra=extra)
        if d is None:
            d = tempfile.mkdtemp(prefix="t2820-")
            self.addCleanup(lambda: shutil.rmtree(d, ignore_errors=True))
        e = dict(os.environ)
        e.pop("PROFILE_BEFORE", None)   # 回す人の環境の `PROFILE_BEFORE` (T40.1) で選び方の箇条を変えない
        e.update(env)
        r = subprocess.run([SCRIPT, "--from-server", "127.0.0.1:%d" % srv.server_address[1], d],
                           env=e, capture_output=True, text=True, timeout=60)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        return d, r.stdout

    def listing(self):
        return {
            "schema": 1,
            "files": [{"date": self.DAY, "bytes": 10, "t": 1}],
            "moments": [
                {"name": self.OLD_START, "kind": "start", "bytes": 10, "t": 1},
                {"name": self.SHUTDOWN, "kind": "shutdown", "bytes": 10, "t": 2},
                {"name": self.START, "kind": "start", "bytes": 10, "t": 3},
            ],
        }

    def test_a_daily_snapshot_over_the_limit_is_warned(self):
        """T29.16: 取り寄せたスナップショットの大きさと上限 (`limit_bytes`、無ければ 4 MiB) の割合を 1 行ずつ出し、
        90% 以上なら警告する (日次が上限を越えると `recent` が 256 KiB に戻る)。"""
        _, out = self.run_from_server(self.listing(), pad={self.DAY: 4 * 1024 * 1024 + 10})
        line = [x for x in out.splitlines() if self.DAY + "T000000Z-snapshot.json`: " in x]
        self.assertEqual(len(line), 1, out)
        self.assertIn("**警告**: ", line[0])
        self.assertIn("上限 4,194,304 B の **100.", line[0])
        # 小さい 1 枚は警告しない
        small = [x for x in out.splitlines() if self.START + "-snapshot.json`: " in x]
        self.assertEqual(len(small), 1, out)
        self.assertNotIn("警告", small[0])

    def test_moments_are_fetched_next_to_the_daily_ones(self):
        d, out = self.run_from_server(self.listing())
        names = sorted(os.listdir(d))
        self.assertIn(self.DAY + "T000000Z-snapshot.json", names)
        for m in (self.OLD_START, self.SHUTDOWN, self.START):
            self.assertIn(m + "-snapshot.json", names)
            with open(os.path.join(d, m + "-snapshot.json")) as f:
                self.assertEqual(json.load(f)["status"]["requests"], len(m))
        self.assertFalse([n for n in names if n.endswith(".part")], names)
        # 最後の停止と、その後の最初の起動を `BEFORE` / `ZERO` に渡せる形で 1 行出す
        self.assertIn("BEFORE=%s/%s-snapshot.json ZERO=%s/%s-snapshot.json" % (
            d, self.SHUTDOWN, d, self.START), out)
        self.assertIn("取り寄せ 4 件", out)
        # 2 回目は手元にあるものを取りに行かない
        self.fetched.clear()
        _, out = self.run_from_server(self.listing(), d)
        self.assertEqual(self.fetched, [])
        self.assertIn("手元にあった 4 件", out)

    def test_an_old_server_without_moments_still_works(self):
        listing = self.listing()
        del listing["moments"]
        d, out = self.run_from_server(listing)
        self.assertEqual(sorted(os.listdir(d)), [self.DAY + "T000000Z-snapshot.json"])
        self.assertIn("取り寄せ 1 件", out)
        self.assertNotIn("BEFORE=", out)

    def test_before_and_zero_are_chosen_by_version_not_by_time(self):
        # T28.99 の 4 枚: 前 = 0.27.8 の停止 (系列 0.28 の途中の 0.28.39 は飛ばす)、0 時間 = 0.28.48 の起動
        d, out = self.run_from_server(self.t2899_listing(), versions=self.t2899_versions())
        self.assertIn("BEFORE=%s/2026-10-25T203134Z-shutdown-snapshot.json "
                      "ZERO=%s/2026-10-25T212745Z-start-snapshot.json" % (d, d), out)
        # 候補は全部、理由つきで並ぶ (いまの版は /status が無いので手元の最後の起動の版)
        self.assertIn("いまの版 `0.28.48+c0ffee1` (手元の最後の起動の版) で選んだ", out)
        for name, kind, ver, tag in (
                ("2026-10-20T010203Z-start", "start", "0.27.8+a01dd0c", "外した: いまの版でない起動"),
                ("2026-10-25T203134Z-shutdown", "shutdown", "0.27.8+a01dd0c", "**前 (BEFORE)**"),
                ("2026-10-25T203301Z-start", "start", "0.28.39+a84923a", "外した: いまの版でない起動"),
                ("2026-10-25T212612Z-shutdown", "shutdown", "0.28.39+a84923a",
                 "外した: いまと同じ系列 0.28 の途中の版"),
                ("2026-10-25T212745Z-start", "start", "0.28.48+c0ffee1", "**0 時間 (ZERO)**")):
            boot = "B1" if ver.startswith("0.28.48") else "B0"
            self.assertIn("`%s-snapshot.json` %s `%s` boot.id `%s` → %s" % (name, kind, ver, boot, tag), out)

    def test_the_profile_beside_the_shutdown_is_fetched_and_chosen(self):
        # T40.0: `moments` の種類 `shutdown-profile` (停止の 1 枚の隣の `/profile?res=60`) も手元に無ければ取り寄せ、
        # `<時刻>-shutdown-profile_res_60.json` に置く。大きさの割合の行には並べず、「前」に合わせる
        # `--profile-before` の選び方を 1 行出す
        listing = self.t2899_listing()
        side = "2026-10-25T203134Z-shutdown-profile"
        listing["moments"].append({"name": side, "kind": "shutdown-profile", "bytes": 10, "t": 9})
        # 形の合わない名前は取りに行かない
        listing["moments"].append({"name": "2026-10-25T203134Z-shutdown-profile/../x",
                                   "kind": "shutdown-profile", "bytes": 10, "t": 10})
        d, out = self.run_from_server(listing, versions=self.t2899_versions(),
                                      extra={side: FakeProfile(1440, pad=0).page(0)})
        path = os.path.join(d, side + "_res_60.json")
        with open(path) as f:
            self.assertEqual(len(json.load(f)["samples"]), 1440)
        self.assertIn(side, self.fetched)
        self.assertEqual(len([n for n in os.listdir(d) if "profile" in n]), 1, os.listdir(d))
        self.assertIn("取り寄せた: `%s`" % path, out)
        self.assertNotIn("`%s`: " % path, out)
        self.assertIn("- 前の CPU の材料 (`--profile-before`): 前の停止の隣の `/profile?res=60` `%s` "
                      "(24.0 時間。T40.0) を選んだ" % path, out)
        # 隣のものが無ければ、そう書く
        d, out = self.run_from_server(self.t2899_listing(), versions=self.t2899_versions())
        self.assertIn("- 前の CPU の材料 (`--profile-before`): 無い (前の停止の隣の `/profile?res=60` も", out)

    def run_closeout(self, d, live, **env):
        srv = self.serve(self.t2899_listing(), self.t2899_versions(), live=live)
        e = dict(os.environ, PROBE="0", DASHBOARD="0", DIFF="0", ANON="0", CRITERIA="off")
        for name in ("BEFORE", "ZERO", "COLLECT_STAMP", "VIA", "FULL", "PROFILE_BEFORE"):
            e.pop(name, None)
        e.update(env)
        r = subprocess.run([SCRIPT, "--closeout", "127.0.0.1:%d" % srv.server_address[1], d],
                           env=e, capture_output=True, text=True, timeout=120)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        return r.stdout

    def test_closeout_fetches_picks_runs_and_prints_the_premise_once(self):
        d = tempfile.mkdtemp(prefix="t2926-")
        self.addCleanup(lambda: shutil.rmtree(d, ignore_errors=True))
        live = {"schema": 1, "version": "0.28.48+c0ffee1", "build": "release"}
        out = self.run_closeout(d, live)
        before = "%s/2026-10-25T203134Z-shutdown-snapshot.json" % d
        zero = "%s/2026-10-25T212745Z-start-snapshot.json" % d
        # 要約の頭 (見出しの次) に前提の 1 行
        lines = out.splitlines()
        self.assertTrue(lines[0].startswith("# rust-http-proxy — 127.0.0.1:"), lines[:3])
        self.assertEqual(lines[2], "**締めの前提** (`--closeout`): 版 `0.28.48+c0ffee1` (`release`)・"
                                   "起動 2026-10-25T21:26:45Z (`boot.id` `B1`, pid 7)・"
                                   "前の版 `0.27.8+a01dd0c` の停止 2026-10-25T20:31:34Z・"
                                   "窓の途中の起動なし・"
                                   "後の期間 (`/profile`・`/recent`・起動からの数) は 0 時間の起動 2026-10-25T21:26:45Z から")
        # 取り寄せ (起動と停止 5 枚 + 日次 1 枚) と選択の箇条、選んだ 2 枚が本番の BEFORE / ZERO に渡っている
        self.assertIn("取り寄せ 6 件", out)
        self.assertIn("いまの版 `0.28.48+c0ffee1` (`/status`) で選んだ", out)
        self.assertIn("- 判定表の相手 (`BEFORE`): `%s`" % before, out)
        self.assertIn("- 0 時間のスナップショット (`ZERO`): `%s`" % zero, out)
        self.assertIn("## 要点", out)
        # 本番の要約はファイルにも残り、そこにも前提が入る
        mds = [n for n in os.listdir(d) if n.endswith("-collect.md")]
        self.assertEqual(len(mds), 1, os.listdir(d))
        with open(os.path.join(d, mds[0])) as f:
            self.assertIn("**締めの前提** (`--closeout`): 版 `0.28.48+c0ffee1`", f.read())
        # 2 回目は取り寄せ済みのものを取りに行かず、同じ 2 枚を選ぶ
        self.fetched.clear()
        out = self.run_closeout(d, live, COLLECT_STAMP="2026-10-26T120000Z")
        self.assertEqual(self.fetched, [])
        self.assertIn("- 判定表の相手 (`BEFORE`): `%s`" % before, out)

    def test_closeout_writes_a_restart_in_the_window_and_the_later_period(self):
        # T39.7: 0.38.10 の締め (T38.99) と同じ形。0 時間の起動のあと、停止の 1 枚なしに `boot.id` の変わった
        # 起動が 1 回 (ホストの再起動)。前提にそれと、後の期間がその起動から `/status` の `uptime_secs` だけなことを書く
        d = tempfile.mkdtemp(prefix="t397-")
        self.addCleanup(lambda: shutil.rmtree(d, ignore_errors=True))
        reboot = "2026-10-26T183011Z-start"
        self.T2899 = self.T2899 + [(reboot, "0.28.48+c0ffee1", "B2", 26)]
        live = {"schema": 1, "version": "0.28.48+c0ffee1", "build": "release", "uptime_secs": 91080,
                "boot": {"id": "B2", "pid": 26}}
        out = self.run_closeout(d, live)
        premise = out.splitlines()[2]
        self.assertIn("・前の版 `0.27.8+a01dd0c` の停止 2026-10-25T20:31:34Z・"
                      "**窓の途中の起動 1 回**: 2026-10-26T18:29:11Z にホストの再起動 "
                      "(`boot.id` が `B2` に変わった、pid 26。停止の 1 枚なし)・"
                      "後の期間 (`/profile`・`/recent`・起動からの数) は 最後の起動 2026-10-26T18:29:11Z から 25.3 時間",
                      premise)
        # 0 時間は最初の起動のまま
        self.assertIn("- 0 時間のスナップショット (`ZERO`): `%s/2026-10-25T212745Z-start-snapshot.json`" % d, out)

    def test_closeout_tells_a_process_restart_and_a_restart_without_its_snapshot(self):
        # T39.7: 停止の 1 枚を残した、`boot.id` の同じ起動 (プロセスだけの再起動)。`/status` の pid が
        # 手元の最後の起動と違えば、起動の 1 枚の無い再起動があると断り、後の期間は `/status` の起動から数える
        d = tempfile.mkdtemp(prefix="t397-")
        self.addCleanup(lambda: shutil.rmtree(d, ignore_errors=True))
        self.T2899 = self.T2899 + [("2026-10-26T100000Z-shutdown", "0.28.48+c0ffee1", "B1", 7),
                                   ("2026-10-26T100130Z-start", "0.28.48+c0ffee1", "B1", 8)]
        live = {"schema": 1, "version": "0.28.48+c0ffee1", "uptime_secs": 7200, "boot": {"id": "B1", "pid": 9}}
        premise = self.run_closeout(d, live).splitlines()[2]
        self.assertIn("**窓の途中の起動 1 回**: 2026-10-26T10:00:30Z にプロセスだけの再起動 "
                      "(`boot.id` は同じ `B1`、pid 8)・"
                      "後の期間 (`/profile`・`/recent`・起動からの数) は `/status` の起動から 2.0 時間 "
                      "(`boot.id` `B1`, pid 9。手元の最後の起動の 1 枚と違う: 起動の 1 枚の無い再起動がある)",
                      premise)

    def test_closeout_takes_the_status_first(self):
        # T32.31: 日次のスナップショット (`/snapshots/<date>`。丸ごと `String` に読む) を引く前に `/status` を 1 本取り、
        # 要約の RSS にはそれを使う (本番の 1 回で `/status` を取り直さない)
        d = tempfile.mkdtemp(prefix="t3231-")
        self.addCleanup(lambda: shutil.rmtree(d, ignore_errors=True))
        self.run_closeout(d, {"schema": 1, "version": "0.28.48+c0ffee1", "build": "release"})
        firsts = [p for i, p in enumerate(self.paths) if p in ("/status", "/snapshots", "/snapshot")
                  and p not in self.paths[:i]]
        self.assertEqual(firsts, ["/status", "/snapshots", "/snapshot"], self.paths)
        self.assertTrue(self.paths[1].startswith("/snapshots"), self.paths)
        self.assertEqual(self.paths.count("/status"), 1, self.paths)

    def test_closeout_keeps_a_given_before(self):
        d = tempfile.mkdtemp(prefix="t2926-")
        self.addCleanup(lambda: shutil.rmtree(d, ignore_errors=True))
        mine = os.path.join(d, "2026-10-25T200000Z-snapshot.json")
        with open(mine, "w") as f:
            json.dump(self.moment_body("2026-10-25T200000Z-shutdown", "0.27.8+a01dd0c", "B0", 101), f)
        out = self.run_closeout(d, {"schema": 1, "version": "0.28.48+c0ffee1"}, BEFORE=mine)
        self.assertIn("- 判定表の相手 (`BEFORE`): `%s`" % mine, out)
        self.assertIn("`BEFORE` は渡されたもの (`%s`) を使う" % mine, out)
        self.assertIn("- 0 時間のスナップショット (`ZERO`): `%s/2026-10-25T212745Z-start-snapshot.json`" % d, out)

    def test_from_server_writes_a_profile_given_by_hand_in_the_choice(self):
        # T40.1: `PROFILE_BEFORE` で手で渡されていれば、「前の CPU の材料」の箇条は「手で渡された」と書き、道具が選ぶはず
        # だったものを添える (比べられるように)。相対パスはリポジトリの根から (`scripts/testdata/` の写しをそのまま渡せる)
        choice = "- 前の CPU の材料 (`--profile-before`): "
        given = "手で渡された `%s` (%s。`PROFILE_BEFORE`。T40.1) を使う " % (PROFILE_1126, PROFILE_1126_NOTE)
        _, out = self.run_from_server(self.t2899_listing(), versions=self.t2899_versions(), PROFILE_BEFORE=PROFILE_1126)
        self.assertIn(choice + given + "(道具が選ぶのは 無し)\n", out)
        # 停止の隣に `/profile?res=60` (T40.0) があれば、それが道具の選ぶもの
        listing = self.t2899_listing()
        side = "2026-10-25T203134Z-shutdown-profile"
        listing["moments"].append({"name": side, "kind": "shutdown-profile", "bytes": 10, "t": 9})
        d, out = self.run_from_server(listing, versions=self.t2899_versions(),
                                      extra={side: FakeProfile(1440, pad=0).page(0)}, PROFILE_BEFORE=PROFILE_1126)
        self.assertIn(choice + given + "(道具が選ぶのは `%s`)\n" % os.path.join(d, side + "_res_60.json"), out)
        # 使えないものは理由を書いて (黙って無視しない)、渡されなかったときと同じ選び方を続けて書く
        _, out = self.run_from_server(self.t2899_listing(), versions=self.t2899_versions(),
                                      PROFILE_BEFORE="nowhere/profile.json")
        self.assertIn(choice + "**`PROFILE_BEFORE` で手で渡された `nowhere/profile.json` は使えない** (ファイルが無い)。"
                      "渡されなかったときと同じに選ぶ: 無い (前の停止の隣の `/profile?res=60` も、手元の前の版の 12 時間以上の "
                      "`-profile_res_60.json` も無い。判定表は `--profile-before` 無しで読む。"
                      "別の置き場に取ってあれば `PROFILE_BEFORE=<ファイル>` で手で渡せる)\n", out)

    def test_closeout_uses_a_profile_given_by_hand(self):
        # T40.1: 0.40.0 の締めの形。前の版の 24 時間ぶんの `/profile?res=60` は手元の保存先に無く (コンテナが入れ替わると
        # `status/` ごと消える)、`scripts/testdata/` に入れた匿名の写しを `PROFILE_BEFORE` で渡す。取り寄せの箇条にも
        # 本番の頭の箇条にも「手で渡された」と出て、判定表の「前」の材料になる
        d = tempfile.mkdtemp(prefix="t401-")
        self.addCleanup(lambda: shutil.rmtree(d, ignore_errors=True))
        # 起動と停止の 1 枚を、偽のサーバーの「いまのスナップショット」(2026-09-10 に撮った形) より前の日付にする
        # (`snapshot-diff.py` は 2 枚のうち古い方を「前」にする)
        self.T2899 = [(name.replace("2026-10-", "2026-08-"), ver, boot, pid) for name, ver, boot, pid in self.T2899]
        out = self.run_closeout(d, {"schema": 1, "version": "0.28.48+c0ffee1"}, DIFF="1", CRITERIA="phase18",
                                PROFILE_BEFORE=PROFILE_1126)
        self.assertIn("- 前の CPU の材料 (`--profile-before`): 手で渡された `%s` (%s。`PROFILE_BEFORE`。T40.1) を使う "
                      "(道具が選ぶのは 無し)\n" % (PROFILE_1126, PROFILE_1126_NOTE), out)
        self.assertIn("- 前の `/profile?res=60` (`PROFILE_BEFORE`): 手で渡された `%s` (%s) を判定表の `--profile-before` に使う\n"
                      % (PROFILE_1126, PROFILE_1126_NOTE), out)
        self.assertEqual(out.count("手で渡された"), 2, out)
        tail = out[out.index("## 完了の定義に対する判定"):]
        self.assertIn("相手は `BEFORE` のスナップショット `%s/2026-08-25T203134Z-shutdown-snapshot.json` です" % d, tail)
        self.assertIn("前: `--profile` 1440 標本 (24.0 時間、要求 17,932 本)", tail)

    def test_without_a_start_after_the_last_shutdown_only_before_is_offered(self):
        listing = self.listing()
        listing["moments"] = [m for m in listing["moments"] if m["name"] != self.START]
        d, out = self.run_from_server(listing)
        self.assertIn("BEFORE=%s/%s-snapshot.json" % (d, self.SHUTDOWN), out)
        self.assertNotIn("ZERO=", out)


# --- 並べて回す (T28.29) ---------------------------------------------------------

class _Recorder(unittest.TestResult):
    """1 本の試験の結果 (成功・失敗・飛ばし・subTest) を控え、あとで本物の結果へ同じ順に流し直す。"""

    def __init__(self):
        super().__init__()
        self.events = []

    def _keep(name):  # noqa: N805 (クラスの中で使う小さな作り手)
        def keep(self, *args):
            self.events.append((name, args))
        return keep

    addSuccess = _keep("addSuccess")
    addError = _keep("addError")
    addFailure = _keep("addFailure")
    addSkip = _keep("addSkip")
    addExpectedFailure = _keep("addExpectedFailure")
    addUnexpectedSuccess = _keep("addUnexpectedSuccess")
    addSubTest = _keep("addSubTest")
    addDuration = _keep("addDuration")  # 3.12 から (それより前は呼ばれない)
    del _keep


def _record(test):
    rec = _Recorder()
    test.run(rec)
    return rec.events


class _ParallelSuite(unittest.TestSuite):
    """中の試験を `jobs` 本ずつ同時に回し、結果は元の順に `result` へ流す。

    クラスの準備 (`setUpClass` など) は持たない試験だけを入れる (`load_tests` で確かめる)。
    `result.startTest` から `stopTest` までは元の順に 1 本ずつ呼ぶので、数・`-v` の並び・失敗の文面は
    1 本ずつ回したときと同じ。`-f` (failfast) や Ctrl-C で `shouldStop` が立てば、まだ始まっていない
    ぶんは回さない。
    """

    def __init__(self, tests, jobs):
        super().__init__(tests)
        self.jobs = jobs

    def run(self, result, debug=False):
        tests = list(self)
        if not tests:
            return result
        # 前のモジュール・クラスの後片付け (親の `TestSuite.run` が 1 本ずつのときにやること)
        self._tearDownPreviousClass(tests[0], result)
        self._handleModuleFixture(tests[0], result)
        result._previousTestClass = tests[-1].__class__
        with ThreadPoolExecutor(max_workers=self.jobs) as pool:
            futures = [pool.submit(_record, t) for t in tests]
            for test, fut in zip(tests, futures):
                if result.shouldStop:
                    for f in futures:
                        f.cancel()
                    break
                events = fut.result()
                result.startTest(test)
                for name, args in events:
                    method = getattr(result, name, None)
                    if method is not None:
                        method(*args)
                result.stopTest(test)
        return result


def _own_fixture(cls):
    return any(getattr(cls, n).__func__ is not getattr(unittest.TestCase, n).__func__
               for n in ("setUpClass", "tearDownClass"))


def load_tests(loader, tests, pattern):
    flat = []

    def walk(s):
        for t in s:
            if isinstance(t, unittest.TestSuite):
                walk(t)
            else:
                flat.append(t)

    walk(tests)
    try:
        jobs = int(os.environ.get("COLLECT_TEST_JOBS") or min((os.cpu_count() or 1) * 2, 8))
    except ValueError:
        jobs = 1
    if jobs <= 1 or len(flat) <= 1 or any(_own_fixture(type(t)) for t in flat) \
            or not all(isinstance(t, unittest.TestCase) for t in flat):
        return tests
    return _ParallelSuite(flat, jobs)


if __name__ == "__main__":
    unittest.main()
