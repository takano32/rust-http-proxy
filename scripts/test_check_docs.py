#!/usr/bin/env python3
"""`scripts/check-docs.sh` の単体テスト (T46.30・T46.80)。

    python3 -m unittest scripts/test_check_docs.py

実リポジトリで通ること、および `.rs` 700 行上限 (`[.rs 行数上限]`) と
`.rrd` 版の印 (`[.rrd 版の印]`) の破損を検出して exit 1 することを検証する。
"""

import os
import shutil
import subprocess
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
SCRIPT = os.path.join(HERE, "check-docs.sh")


def clean_env():
    env = dict(os.environ)
    env.pop("BASH_ENV", None)
    return env


def make_symlink_repo(dst, skip_entries=()):
    skip = set(skip_entries) | {"target", ".git", "status"}
    for name in os.listdir(ROOT):
        if name in skip:
            continue
        os.symlink(os.path.join(ROOT, name), os.path.join(dst, name))


class CheckDocsTest(unittest.TestCase):
    def test_real_repo_passes(self):
        r = subprocess.run(
            ["/usr/bin/bash", SCRIPT],
            env=clean_env(),
            capture_output=True,
            text=True,
            timeout=60,
        )
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("[.rs 行数上限]", r.stdout)
        self.assertIn("[.rrd 版の印]", r.stdout)
        self.assertIn("差分 0 件。", r.stdout)

    def test_rs_line_ceiling_fails_over_700(self):
        with tempfile.TemporaryDirectory(prefix="test-check-docs-rs-") as tmp:
            make_symlink_repo(tmp, skip_entries=("src", "scripts"))
            shutil.copytree(os.path.join(ROOT, "src"), os.path.join(tmp, "src"))
            shutil.copytree(os.path.join(ROOT, "scripts"), os.path.join(tmp, "scripts"))
            with open(os.path.join(tmp, "src", "too_long.rs"), "w", encoding="utf-8") as f:
                f.write("// line\n" * 701)
            r = subprocess.run(
                ["/usr/bin/bash", os.path.join(tmp, "scripts", "check-docs.sh")],
                env=clean_env(),
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
            self.assertIn("NG [.rs 行数上限]", r.stdout)
            self.assertIn("src/too_long.rs が 701 行", r.stdout)

    def test_rrd_magic_mismatch_fails(self):
        with tempfile.TemporaryDirectory(prefix="test-check-docs-rrd-") as tmp:
            make_symlink_repo(tmp, skip_entries=("README.md", "scripts"))
            shutil.copytree(os.path.join(ROOT, "scripts"), os.path.join(tmp, "scripts"))
            with open(os.path.join(ROOT, "README.md"), encoding="utf-8") as f:
                readme = f.read()
            with open(os.path.join(tmp, "README.md"), "w", encoding="utf-8") as f:
                f.write(readme.replace("SHPRRD04", "SHPRRD03"))
            r = subprocess.run(
                ["/usr/bin/bash", os.path.join(tmp, "scripts", "check-docs.sh")],
                env=clean_env(),
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
            self.assertIn("NG [.rrd 版の印]", r.stdout)
            self.assertIn("README.md", r.stdout)


if __name__ == "__main__":
    unittest.main()
