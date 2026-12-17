#!/usr/bin/env python3
"""`scripts/memory-replay.py` の単体テスト (T46.80)。

    python3 -m unittest scripts/test_memory_replay.py
"""

import http.server
import importlib.machinery
import importlib.util
import io
import json
import os
import threading
import unittest
from contextlib import redirect_stdout
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
MOD_PATH = os.path.join(HERE, "memory-replay.py")


def load_module():
    loader = importlib.machinery.SourceFileLoader("memory_replay", MOD_PATH)
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


MR = load_module()


class PureHelpersTest(unittest.TestCase):
    def test_mb_formatting(self):
        self.assertEqual(MR.mb(None), "-")
        self.assertEqual(MR.mb(0), "0.0")
        self.assertEqual(MR.mb(1_500_000), "1.5")

    def test_body_json(self):
        raw_resp = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{\"a\":1,\"b\":\"ok\"}"
        self.assertEqual(MR.body_json(raw_resp), {"a": 1, "b": "ok"})

    def test_run_many_covers_every_index_once(self):
        seen = []
        lock = threading.Lock()

        def record(i):
            with lock:
                seen.append(i)

        MR.run_many(25, 4, record)
        self.assertEqual(sorted(seen), list(range(25)))

    def test_show_formats_markdown_row(self):
        row = {
            "label": "idle",
            "rss": 12_000_000,
            "hwm": 15_000_000,
            "anon": 8_000_000,
            "file": 4_000_000,
            "heap_used": 2_500_000,
            "heap_free": 500_000,
            "mmap": None,
            "thr": "131072",
            "nodyn": "0",
            "arenas": "2",
        }
        buf = io.StringIO()
        with redirect_stdout(buf):
            MR.show(row)
        self.assertEqual(
            buf.getvalue().strip(),
            "| idle | 12.0 | 15.0 | 8.0 | 4.0 | 2.5 | 0.5 | - | 131072 | 0 | 2 |",
        )

    def test_proc_status_reads_current_process(self):
        st = MR.proc_status(os.getpid())
        self.assertIn("VmRSS", st)
        self.assertGreater(st["VmRSS"], 0)

    def test_gdb_returns_nones_when_missing(self):
        with mock.patch.object(MR.shutil, "which", return_value=None):
            self.assertEqual(MR.gdb(os.getpid(), ["p 1", "p 2"]), [None, None])


class OriginAndHttpTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.port = MR.free_port()
        cls.srv = http.server.ThreadingHTTPServer(("127.0.0.1", cls.port), MR.Origin)
        cls.thread = threading.Thread(target=cls.srv.serve_forever, daemon=True)
        cls.thread.start()

    @classmethod
    def tearDownClass(cls):
        cls.srv.shutdown()
        cls.srv.server_close()

    def test_origin_zero_and_one_mib(self):
        r0 = MR.get(self.port, "/big/0/test")
        head0, body0 = r0.split(b"\r\n\r\n", 1)
        self.assertIn(b"200 OK", head0)
        self.assertIn(b"Cache-Control: public, max-age=60", head0)
        self.assertEqual(len(body0), 0)

        r1 = MR.get(self.port, "/big/1/test")
        head1, body1 = r1.split(b"\r\n\r\n", 1)
        self.assertIn(b"Content-Length: 1048576", head1)
        self.assertEqual(len(body1), 1 << 20)

    def test_measure_reads_status_memory(self):
        class StatusHandler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                payload = json.dumps({
                    "memory": {"heap_used": 1_000_000, "heap_free": 200_000, "mmap": 300_000}
                }).encode()
                self.send_response(200)
                self.send_header("Content-Length", str(len(payload)))
                self.end_headers()
                self.wfile.write(payload)

            def log_message(self, *a):
                pass

        p = MR.free_port()
        srv = http.server.ThreadingHTTPServer(("127.0.0.1", p), StatusHandler)
        t = threading.Thread(target=srv.serve_forever, daemon=True)
        t.start()
        try:
            row = MR.measure(os.getpid(), p, "step-a", knobs=False)
            self.assertEqual(row["label"], "step-a")
            self.assertEqual(row["heap_used"], 1_000_000)
            self.assertEqual(row["heap_free"], 200_000)
            self.assertEqual(row["mmap"], 300_000)
            self.assertGreater(row["rss"], 0)
        finally:
            srv.shutdown()
            srv.server_close()


if __name__ == "__main__":
    unittest.main()
