#!/usr/bin/env python3
"""scripts/bench.py の単体試験 (T46.79)。"""
import contextlib
import importlib.util
import io
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

BENCH_PATH = Path(__file__).resolve().parent / "bench.py"
_SPEC = importlib.util.spec_from_file_location("bench_mod", BENCH_PATH)
bench = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(bench)


class _StatusHandler(BaseHTTPRequestHandler):
    status_code = 200

    def do_GET(self):
        self.send_response(self.status_code)
        self.send_header("Content-Length", "2")
        self.end_headers()
        self.wfile.write(b"ok")

    def log_message(self, *args):
        pass


class BenchTest(unittest.TestCase):
    def test_parse_proxy_addr_ipv4_and_host(self):
        self.assertEqual(bench.parse_proxy_addr("127.0.0.1:8080"), ("127.0.0.1", 8080))
        self.assertEqual(bench.parse_proxy_addr("localhost:3128"), ("localhost", 3128))
        self.assertEqual(bench.parse_proxy_addr("http://127.0.0.1:8080/"), ("127.0.0.1", 8080))

    def test_parse_proxy_addr_ipv6_literal(self):
        self.assertEqual(bench.parse_proxy_addr("[::1]:8080"), ("::1", 8080))
        self.assertEqual(bench.parse_proxy_addr("http://[2001:db8::1]:3128/"), ("2001:db8::1", 3128))

    def test_parse_proxy_addr_invalid(self):
        for bad in ("", "127.0.0.1", "::1:8080", "[::1]", "[::1]:abc", "127.0.0.1:0", "127.0.0.1:70000", ":8080"):
            with self.subTest(bad=bad):
                with self.assertRaises(ValueError):
                    bench.parse_proxy_addr(bad)

    def test_bench_forward_zero_ok_does_not_raise_index_error(self):
        class ErrHandler(_StatusHandler):
            status_code = 502

        srv = ThreadingHTTPServer(("127.0.0.1", 0), ErrHandler)
        t = threading.Thread(target=srv.serve_forever, daemon=True)
        t.start()
        try:
            out = io.StringIO()
            err = io.StringIO()
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                bench.bench_forward(("127.0.0.1", srv.server_address[1]), srv.server_address[1], 2, 0.2)
            self.assertIn("0 req/s", out.getvalue())
            self.assertIn("p50=-", out.getvalue())
        finally:
            srv.shutdown()
            srv.server_close()

    def test_bench_forward_normal_200(self):
        class OkHandler(_StatusHandler):
            status_code = 200

        srv = ThreadingHTTPServer(("127.0.0.1", 0), OkHandler)
        t = threading.Thread(target=srv.serve_forever, daemon=True)
        t.start()
        try:
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                bench.bench_forward(("127.0.0.1", srv.server_address[1]), srv.server_address[1], 2, 0.15)
            text = out.getvalue()
            self.assertIn("req/s", text)
            self.assertIn("p50=", text)
            self.assertIn("p99=", text)
            self.assertNotIn("p50=-", text)
        finally:
            srv.shutdown()
            srv.server_close()


if __name__ == "__main__":
    unittest.main()
