#!/usr/bin/env python3
"""`scripts/ci-snapshot.sh` の単体テスト (T46.80)。

    python3 -m unittest scripts/test_ci_snapshot.py

偽のプロキシ (Python HTTP サーバ) と偽の bench を使い、名前空間なし (`CI_SNAPSHOT_NO_NS=1`) で
正常通過・p50 退行・`/snapshot` 構造欠落・未ビルド終了コード 2 を検証する。
"""

import json
import os
import socket
import stat
import subprocess
import tempfile
import textwrap
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = os.path.join(HERE, "ci-snapshot.sh")


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def write_exec(path, content):
    with open(path, "w", encoding="utf-8") as f:
        f.write(content)
    os.chmod(path, os.stat(path).st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


def clean_env(**extra):
    env = dict(os.environ)
    env.pop("BASH_ENV", None)
    env.pop("RHP_DEPLOYED_LIKE", None)
    env.update(extra)
    return env


def make_mock_proxy(path, snapshot_obj):
    snap_json = json.dumps(snapshot_obj)
    write_exec(
        path,
        textwrap.dedent(
            f"""\
            #!/usr/bin/env python3
            import http.server, json, sys

            port = 18080
            args = sys.argv[1:]
            for i, a in enumerate(args):
                if a == "-p" and i + 1 < len(args):
                    port = int(args[i + 1])

            SNAP = {snap_json!r}.encode("utf-8")
            SUMM = json.dumps({{
                "connects": 10, "p50_ms": 1.1, "p95_ms": 2.2, "max_ms": 5.0,
                "forwards": 8, "forward_p50_ms": 1.5, "forward_p95_ms": 3.0,
                "dns_misses": 0, "errors": 0, "active_max": 3,
            }}).encode("utf-8")

            class H(http.server.BaseHTTPRequestHandler):
                def do_GET(self):
                    body = SNAP if self.path.startswith("/snapshot") else SUMM
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(body)))
                    self.end_headers()
                    self.wfile.write(body)
                def log_message(self, *a):
                    pass

            http.server.ThreadingHTTPServer(("127.0.0.1", port), H).serve_forever()
            """
        ),
    )


def make_mock_bench(path, connect_p50="1.2", forward_p50="2.3"):
    write_exec(
        path,
        textwrap.dedent(
            f"""\
            #!/bin/sh
            only=""
            while [ $# -gt 0 ]; do
              if [ "$1" = "--only" ]; then only=$2; shift 2; else shift; fi
            done
            if [ "$only" = "forward" ]; then
              echo "forward   100 req/s  p50 {forward_p50} ms  p95 5.0 ms"
            else
              echo "connect   100 req/s  p50 {connect_p50} ms  p95 4.0 ms"
            fi
            """
        ),
    )


def valid_snapshot():
    return {
        "version": "0.46.0+test",
        "uptime_secs": 12,
        "parts": ["status", "profile"],
        "dropped": [],
        "status": {
            "version": "0.46.0+test",
            "requests": 100,
            "connections": 50,
            "active_connections": 0,
            "ipv6": {"v4_first": 0},
        },
        "profile": {
            "sampler": "test",
            "interval_secs": 5,
            "keys": ["t", "connect", "forward"],
            "stages": {"connect": ["dns", "tcp"], "forward": ["parse", "upstream"]},
            "samples": [[1000, [[5, 100], [5, 200]], [[4, 150], [4, 250]]]],
        },
    }


class CiSnapshotTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="test-ci-snapshot-")

    def tearDown(self):
        self.tmp.cleanup()

    def test_help_and_unknown_option(self):
        r = subprocess.run(
            ["/usr/bin/bash", SCRIPT, "--help"],
            env=clean_env(),
            capture_output=True,
            text=True,
            timeout=30,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("CI_SNAPSHOT_P50_MAX_MS", r.stdout)

        r2 = subprocess.run(
            ["/usr/bin/bash", SCRIPT, "--no-such-flag"],
            env=clean_env(),
            capture_output=True,
            text=True,
            timeout=30,
        )
        self.assertEqual(r2.returncode, 2)
        self.assertIn("unknown option", r2.stderr)

    def test_missing_binary_exits_2(self):
        r = subprocess.run(
            ["/usr/bin/bash", SCRIPT],
            env=clean_env(BIN=os.path.join(self.tmp.name, "missing"), BENCH="/bin/true"),
            capture_output=True,
            text=True,
            timeout=30,
        )
        self.assertEqual(r.returncode, 2)
        self.assertIn("not built", r.stderr)

    def test_ok_run_with_mocks(self):
        proxy = os.path.join(self.tmp.name, "mock-proxy")
        bench = os.path.join(self.tmp.name, "mock-bench")
        out_path = os.path.join(self.tmp.name, "snap.json")
        make_mock_proxy(proxy, valid_snapshot())
        make_mock_bench(bench, connect_p50="1.2", forward_p50="2.3")
        r = subprocess.run(
            ["/usr/bin/bash", SCRIPT, "--out", out_path, "--seconds", "1", "--conc", "3"],
            env=clean_env(
                BIN=proxy,
                BENCH=bench,
                PORT=str(free_port()),
                CI_SNAPSHOT_NO_NS="1",
                CI_SNAPSHOT_P50_MAX_MS="50",
            ),
            capture_output=True,
            text=True,
            timeout=60,
        )
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("ci-snapshot: ok", r.stdout)
        self.assertTrue(os.path.isfile(out_path))

    def test_p50_regression_exits_1(self):
        proxy = os.path.join(self.tmp.name, "mock-proxy")
        bench = os.path.join(self.tmp.name, "mock-bench")
        out_path = os.path.join(self.tmp.name, "snap.json")
        make_mock_proxy(proxy, valid_snapshot())
        make_mock_bench(bench, connect_p50="75.0", forward_p50="2.3")
        r = subprocess.run(
            ["/usr/bin/bash", SCRIPT, "--out", out_path, "--seconds", "1", "--conc", "3"],
            env=clean_env(
                BIN=proxy,
                BENCH=bench,
                PORT=str(free_port()),
                CI_SNAPSHOT_NO_NS="1",
                CI_SNAPSHOT_P50_MAX_MS="50",
            ),
            capture_output=True,
            text=True,
            timeout=60,
        )
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertIn("退行", r.stdout)

    def test_missing_ipv6_v4_first_exits_1(self):
        proxy = os.path.join(self.tmp.name, "mock-proxy")
        bench = os.path.join(self.tmp.name, "mock-bench")
        out_path = os.path.join(self.tmp.name, "snap.json")
        snap = valid_snapshot()
        snap["status"]["ipv6"] = {}
        make_mock_proxy(proxy, snap)
        make_mock_bench(bench)
        r = subprocess.run(
            ["/usr/bin/bash", SCRIPT, "--out", out_path, "--seconds", "1", "--conc", "3"],
            env=clean_env(
                BIN=proxy,
                BENCH=bench,
                PORT=str(free_port()),
                CI_SNAPSHOT_NO_NS="1",
            ),
            capture_output=True,
            text=True,
            timeout=60,
        )
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertIn("ipv6.v4_first が無い", r.stdout)


if __name__ == "__main__":
    unittest.main()
