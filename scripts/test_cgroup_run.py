#!/usr/bin/env python3
"""`scripts/cgroup-run.sh` の引数検証・基本動作テスト (T48.73)。"""

import subprocess
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "scripts" / "cgroup-run.sh"


class CgroupRunTest(unittest.TestCase):
    def test_unknown_option_exits_2(self):
        proc = subprocess.run(
            ["bash", str(SCRIPT), "--no-such-option"],
            capture_output=True,
            text=True,
            timeout=10,
        )
        self.assertEqual(proc.returncode, 2)
        self.assertIn("unknown option", proc.stderr)


if __name__ == "__main__":
    unittest.main()
