#!/usr/bin/env python3
"""`scripts/deployed-like.sh` の引数検証・入れ子短絡テスト (T48.75)。"""

import os
import subprocess
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "scripts" / "deployed-like.sh"


class DeployedLikeTest(unittest.TestCase):
    def test_help_exits_0(self):
        proc = subprocess.run(
            ["bash", str(SCRIPT), "--help"],
            capture_output=True,
            text=True,
            timeout=10,
        )
        self.assertEqual(proc.returncode, 0)
        self.assertIn("deployed-like.sh", proc.stdout)

    def test_unknown_option_and_missing_command_exit_2(self):
        p1 = subprocess.run(
            ["bash", str(SCRIPT), "--bad-opt"],
            capture_output=True,
            text=True,
            timeout=10,
        )
        self.assertEqual(p1.returncode, 2)
        p2 = subprocess.run(
            ["bash", str(SCRIPT), "--"],
            capture_output=True,
            text=True,
            timeout=10,
        )
        self.assertEqual(p2.returncode, 2)

    def test_nested_env_execs_command_directly(self):
        env = dict(os.environ, RHP_DEPLOYED_LIKE="1")
        proc = subprocess.run(
            ["bash", str(SCRIPT), "--", "echo", "nested-ok"],
            env=env,
            capture_output=True,
            text=True,
            timeout=10,
        )
        self.assertEqual(proc.returncode, 0)
        self.assertEqual(proc.stdout.strip(), "nested-ok")


if __name__ == "__main__":
    unittest.main()
