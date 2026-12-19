#!/usr/bin/env python3
"""`scripts/cpu-per-request.sh` の構文・基本引数検証テスト (T48.74)。"""

import subprocess
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "scripts" / "cpu-per-request.sh"


class CpuPerRequestTest(unittest.TestCase):
    def test_bash_syntax_ok(self):
        proc = subprocess.run(
            ["bash", "-n", str(SCRIPT)],
            capture_output=True,
            text=True,
            timeout=10,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)

    def test_missing_binary_fails_cleanly(self):
        proc = subprocess.run(
            ["bash", str(SCRIPT)],
            env={"BIN": "/nonexistent/rust-http-proxy", "BENCH": "/nonexistent/bench", "PATH": "/usr/bin:/bin"},
            capture_output=True,
            text=True,
            timeout=10,
        )
        self.assertNotEqual(proc.returncode, 0)


if __name__ == "__main__":
    unittest.main()
