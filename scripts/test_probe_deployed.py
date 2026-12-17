#!/usr/bin/env python3
"""scripts/probe-deployed.sh の単体試験 (T46.78)。"""
import os
import stat
import subprocess
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
SCRIPT = REPO_ROOT / "scripts" / "probe-deployed.sh"


def _make_fake_curl(bindir: Path, body: str) -> Path:
    path = bindir / "curl"
    path.write_text("#!/bin/bash\n" + body + "\n", encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR)
    return path


class ProbeDeployedTest(unittest.TestCase):
    def _run(self, args, env_extra=None, curl_body=None):
        with tempfile.TemporaryDirectory(prefix="test-probe-") as td:
            td_path = Path(td)
            env = os.environ.copy()
            env.pop("VIA", None)
            if curl_body is not None:
                _make_fake_curl(td_path, curl_body)
                env["PATH"] = f"{td_path}:{env.get('PATH', '')}"
            if env_extra:
                env.update(env_extra)
            proc = subprocess.run(
                ["bash", str(SCRIPT), *args],
                env=env,
                capture_output=True,
                text=True,
            )
            return proc

    def test_missing_arg_exits_2(self):
        proc = self._run([])
        self.assertEqual(proc.returncode, 2)
        self.assertIn("usage:", proc.stderr)

    def test_via_skips_without_calling_curl(self):
        proc = self._run(
            ["example.proxy:8080"],
            env_extra={"VIA": "127.0.0.1:8080"},
            curl_body="exit 99",
        )
        self.assertEqual(proc.returncode, 0)
        self.assertIn("VIA=127.0.0.1:8080", proc.stdout)

    def test_normal_responses_and_app_conn_diff(self):
        curl_body = r"""
url="${@: -1}"
if [[ "$url" == https://* ]]; then
  printf '200 0.050 0.310 0.400 0.420 1234'
else
  printf '200 0.050 0.000 0.120 0.130 512'
fi
"""
        proc = self._run(
            ["example.proxy:8080"],
            env_extra={"REPEAT": "1", "BUDGET": "28"},
            curl_body=curl_body,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        lines = proc.stdout.splitlines()
        status_line = next(l for l in lines if l.startswith("GET /status"))
        self.assertIn(" 200 ", status_line)
        self.assertTrue(status_line.rstrip().endswith("-"))
        aaaa_line = next(l for l in lines if "(AAAA)" in l)
        self.assertIn(" 200 ", aaaa_line)
        self.assertTrue(aaaa_line.rstrip().endswith("0.260"))

    def test_curl_nonzero_exit_with_000_output_is_fail(self):
        curl_body = "printf '000 0.000 0.000 0.000 0.000 0'; exit 28"
        proc = self._run(
            ["example.proxy:8080"],
            env_extra={"REPEAT": "1"},
            curl_body=curl_body,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        data_lines = [l for l in proc.stdout.splitlines() if l.startswith(("GET ", "http://", "https://"))]
        self.assertEqual(len(data_lines), 5)
        for line in data_lines:
            self.assertIn(" fail ", line)
            self.assertNotIn(" 000 ", line)

    def test_curl_zero_exit_with_code_000_is_fail(self):
        curl_body = "printf '000 0.010 0.000 0.000 0.010 0'; exit 0"
        proc = self._run(
            ["example.proxy:8080"],
            env_extra={"REPEAT": "1"},
            curl_body=curl_body,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        data_lines = [l for l in proc.stdout.splitlines() if l.startswith(("GET ", "http://", "https://"))]
        self.assertEqual(len(data_lines), 5)
        for line in data_lines:
            self.assertIn(" fail ", line)

    def test_http_prefix_and_trailing_slash_are_stripped(self):
        with tempfile.TemporaryDirectory(prefix="test-probe-log-") as td:
            log = Path(td) / "args.log"
            curl_body = f"""
printf '%s\\n' "$*" >> {str(log)!r}
printf '200 0.010 0.000 0.020 0.030 10'
"""
            proc = self._run(
                ["http://example.proxy:8080/"],
                env_extra={"REPEAT": "1"},
                curl_body=curl_body,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertIn("# probe-deployed: example.proxy:8080 ", proc.stdout)
            logged = log.read_text(encoding="utf-8")
            self.assertNotIn("http://http://", logged)
            self.assertIn("http://example.proxy:8080/status", logged)
            self.assertIn("-x http://example.proxy:8080 ", logged)

    def test_budget_zero_skips_all_rows(self):
        proc = self._run(
            ["example.proxy:8080"],
            env_extra={"REPEAT": "1", "BUDGET": "0"},
            curl_body="exit 99",
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        data_lines = [l for l in proc.stdout.splitlines() if l.startswith(("GET ", "http://", "https://"))]
        self.assertEqual(len(data_lines), 5)
        for line in data_lines:
            self.assertIn(" skip ", line)


if __name__ == "__main__":
    unittest.main()
