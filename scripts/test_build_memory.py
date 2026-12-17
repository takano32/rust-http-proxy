#!/usr/bin/env python3
"""scripts/build-memory.sh の単体試験 (T46.79)。"""
import os
import signal
import stat
import subprocess
import tempfile
import time
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
SCRIPT = REPO_ROOT / "scripts" / "build-memory.sh"


def _write_exec(path: Path, body: str) -> Path:
    path.write_text("#!/bin/sh\n" + body + "\n", encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR)
    return path


class BuildMemoryTest(unittest.TestCase):
    def _clean_env(self, bindir: Path) -> dict[str, str]:
        env = os.environ.copy()
        env.pop("BASH_ENV", None)
        env["PATH"] = f"{bindir}:{env.get('PATH', '')}"
        return env

    def test_cwd_pinned_to_repo_root_and_cgroup_ok(self):
        with tempfile.TemporaryDirectory(prefix="test-build-mem-") as td:
            td_path = Path(td)
            pwd_log = td_path / "cargo.pwd"
            _write_exec(
                td_path / "systemd-run",
                """
for a in "$@"; do
  if [ "$a" = "/bin/true" ]; then exit 0; fi
done
while [ $# -gt 0 ]; do
  case "$1" in
    --scope|--user|--quiet|--uid=*|--gid=*) shift ;;
    -p|-E) shift 2 ;;
    *) break ;;
  esac
done
exec "$@"
""",
            )
            _write_exec(
                td_path / "cargo",
                f"pwd > {str(pwd_log)!r}\nexit 0\n",
            )
            _write_exec(td_path / "sudo", 'shift; exec "$@"')
            proc = subprocess.run(
                ["bash", str(SCRIPT), "120"],
                cwd="/tmp",
                env=self._clean_env(td_path),
                capture_output=True,
                text=True,
            )
            self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
            self.assertIn("OK: 120 MB", proc.stdout)
            self.assertEqual(Path(pwd_log.read_text(encoding="utf-8").strip()).resolve(), REPO_ROOT.resolve())

    def test_find_mode_picks_first_passing_limit(self):
        with tempfile.TemporaryDirectory(prefix="test-build-mem-find-") as td:
            td_path = Path(td)
            _write_exec(
                td_path / "systemd-run",
                """
limit=""
for a in "$@"; do
  case "$a" in
    /bin/true) exit 0 ;;
    MemoryMax=*M) limit="${a#MemoryMax=}"; limit="${limit%M}" ;;
  esac
done
if [ "${limit:-0}" -ge 95 ]; then exit 0; else exit 137; fi
""",
            )
            _write_exec(td_path / "cargo", "exit 0")
            _write_exec(td_path / "sudo", 'shift; exec "$@"')
            proc = subprocess.run(
                ["bash", str(SCRIPT), "--find", "85", "90", "95", "100"],
                cwd="/tmp",
                env=self._clean_env(td_path),
                capture_output=True,
                text=True,
            )
            self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
            self.assertIn("通る最小の上限: 95 MB", proc.stdout)

    def test_no_systemd_falls_back_to_rss_and_cleans_up_on_sigint(self):
        with tempfile.TemporaryDirectory(prefix="test-build-mem-int-") as td:
            td_path = Path(td)
            started = td_path / "started"
            _write_exec(td_path / "systemd-run", "exit 1")
            _write_exec(td_path / "sudo", "exit 1")
            _write_exec(td_path / "pgrep", "exit 1")
            _write_exec(
                td_path / "cargo",
                f"touch {str(started)!r}\nsleep 10\n",
            )
            env = self._clean_env(td_path)
            env["TMPDIR"] = str(td_path / "tmp")
            (td_path / "tmp").mkdir()
            proc = subprocess.Popen(
                ["bash", str(SCRIPT), "120"],
                cwd="/tmp",
                env=env,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
            )
            try:
                deadline = time.monotonic() + 5.0
                while not started.exists() and time.monotonic() < deadline:
                    time.sleep(0.05)
                self.assertTrue(started.exists(), "cargo stub did not start")
                proc.send_signal(signal.SIGINT)
                proc.wait(timeout=5)
                self.assertEqual(list((td_path / "tmp").iterdir()), [])
            finally:
                if proc.poll() is None:
                    proc.kill()
                    proc.wait(timeout=5)
                proc.stdout.close()
                proc.stderr.close()


if __name__ == "__main__":
    unittest.main()
