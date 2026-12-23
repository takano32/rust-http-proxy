#!/usr/bin/env python3
"""gh-push-api.py の単体テスト。"""

from __future__ import annotations

import importlib.util
import pathlib
import sys
import unittest

_SCRIPT = pathlib.Path(__file__).resolve().parent / "gh-push-api.py"
_SPEC = importlib.util.spec_from_file_location("gh_push_api", _SCRIPT)
assert _SPEC and _SPEC.loader
gh_push_api = importlib.util.module_from_spec(_SPEC)
sys.modules["gh_push_api"] = gh_push_api
_SPEC.loader.exec_module(gh_push_api)


class ParseGithubRepoTest(unittest.TestCase):
    def test_https_and_ssh_urls(self) -> None:
        self.assertEqual(
            gh_push_api.parse_github_repo("https://github.com/takano32/rust-http-proxy.git"),
            "takano32/rust-http-proxy",
        )
        self.assertEqual(
            gh_push_api.parse_github_repo("https://github.com/takano32/rust-http-proxy"),
            "takano32/rust-http-proxy",
        )
        self.assertEqual(
            gh_push_api.parse_github_repo("git@github.com:takano32/rust-http-proxy.git"),
            "takano32/rust-http-proxy",
        )

    def test_invalid_url_raises(self) -> None:
        with self.assertRaises(ValueError):
            gh_push_api.parse_github_repo("https://example.com/foo/bar.git")


class DiffTreeParsingTest(unittest.TestCase):
    def test_parses_add_modify_delete_and_exec_mode(self) -> None:
        raw = "\n".join(
            [
                ":000000 100755 0000000 1111111 A\tscripts/gh-push-api.py",
                ":100644 100644 2222222 3333333 M\tTASKS.md",
                ":100644 000000 4444444 0000000 D\told.txt",
            ]
        )
        entries = gh_push_api.parse_diff_tree_raw(raw)
        self.assertEqual(len(entries), 3)
        self.assertEqual(entries[0].status, "A")
        self.assertEqual(entries[0].new_mode, "100755")
        self.assertEqual(entries[0].path, "scripts/gh-push-api.py")
        self.assertEqual(entries[2].status, "D")
        self.assertEqual(entries[2].old_mode, "100644")

    def test_rejects_status_directory(self) -> None:
        raw = ":000000 100644 0000000 1111111 A\tstatus/tokyo/snap.json"
        entries = gh_push_api.parse_diff_tree_raw(raw)
        with self.assertRaises(ValueError):
            gh_push_api.check_forbidden_paths(entries)


class PushFlowMockTest(unittest.TestCase):
    def test_push_commits_and_annotated_tag_via_mock_api(self) -> None:
        calls: list[tuple[str, str, dict | None]] = []

        def fake_gh_api(endpoint: str, *, method: str = "GET", payload: dict | None = None) -> dict:
            calls.append((method, endpoint, payload))
            if method == "GET" and endpoint.endswith("/git/ref/heads/main"):
                return {"object": {"sha": "aaaa0000"}}
            if method == "GET" and endpoint.endswith("/git/commits/aaaa0000"):
                return {"tree": {"sha": "tree0000"}}
            if method == "POST" and endpoint.endswith("/git/blobs"):
                return {"sha": "blob1111"}
            if method == "POST" and endpoint.endswith("/git/trees"):
                return {"sha": "tree1111"}
            if method == "POST" and endpoint.endswith("/git/commits"):
                return {"sha": "bbbb1111"}
            if method == "PATCH" and endpoint.endswith("/git/refs/heads/main"):
                return {"object": {"sha": "bbbb1111"}}
            if method == "POST" and endpoint.endswith("/git/tags"):
                return {"sha": "tagobj99"}
            if method == "POST" and endpoint.endswith("/git/refs"):
                return {"ref": "refs/tags/v0.52.90"}
            raise AssertionError(f"unexpected call: {method} {endpoint}")

        def fake_git_text(*args: str) -> str:
            if args[:2] == ("rev-list", "--reverse"):
                return "local111\n"
            if args[:2] == ("show", "-s"):
                return (
                    "local111\x1fAlice\x1falice@example.com\x1f2026-12-21T00:00:00Z"
                    "\x1fAlice\x1falice@example.com\x1f2026-12-21T00:00:00Z"
                    "\x1ffeat: test commit\n"
                )
            if args[0] == "diff-tree":
                return (
                    ":000000 100755 0000000 1111111 A\tscripts/foo.py\n"
                    ":100644 000000 2222222 0000000 D\told.txt\n"
                )
            if args[:2] == ("cat-file", "-t"):
                return "tag\n"
            if args[0] == "for-each-ref":
                return "Alice\x00alice@example.com\x002026-12-21T00:01:00Z\x00Release v0.52.90\n"
            raise AssertionError(f"unexpected git args: {args}")

        def fake_git_bytes(*args: str) -> bytes:
            if args == ("show", "local111:scripts/foo.py"):
                return b"print('ok')\n"
            raise AssertionError(f"unexpected git bytes args: {args}")

        new_sha, count = gh_push_api.push_commits_via_api(
            "takano32/rust-http-proxy",
            "main",
            "HEAD",
            git_text=fake_git_text,
            git_bytes=fake_git_bytes,
            gh_api=fake_gh_api,
        )
        self.assertEqual(new_sha, "bbbb1111")
        self.assertEqual(count, 1)

        tag_sha = gh_push_api.push_tag_via_api(
            "takano32/rust-http-proxy",
            "v0.52.90",
            new_sha,
            git_text=fake_git_text,
            gh_api=fake_gh_api,
        )
        self.assertEqual(tag_sha, "tagobj99")

        tree_post = [c for c in calls if c[0] == "POST" and c[1].endswith("/git/trees")][0]
        assert tree_post[2] is not None
        self.assertEqual(len(tree_post[2]["tree"]), 2)
        self.assertEqual(tree_post[2]["tree"][0]["mode"], "100755")
        self.assertIsNone(tree_post[2]["tree"][1]["sha"])


    def test_noop_when_no_unpushed_commits(self) -> None:
        calls: list[str] = []

        def fake_gh_api(endpoint: str, *, method: str = "GET", payload: dict | None = None) -> dict:
            calls.append(f"{method} {endpoint}")
            if method == "GET" and endpoint.endswith("/git/ref/heads/main"):
                return {"object": {"sha": "aaaa0000"}}
            raise AssertionError(f"unexpected call: {method} {endpoint}")

        def fake_git_text(*args: str) -> str:
            if args[:2] == ("rev-list", "--reverse"):
                return ""
            raise AssertionError(f"unexpected git args: {args}")

        sha, count = gh_push_api.push_commits_via_api(
            "takano32/rust-http-proxy",
            "main",
            "HEAD",
            git_text=fake_git_text,
            gh_api=fake_gh_api,
        )
        self.assertEqual(sha, "aaaa0000")
        self.assertEqual(count, 0)
        self.assertEqual(len(calls), 1)

    def test_dry_run_makes_no_mutating_api_calls_and_lightweight_tag_works(self) -> None:
        methods: list[str] = []

        def fake_gh_api(endpoint: str, *, method: str = "GET", payload: dict | None = None) -> dict:
            methods.append(method)
            if method == "GET" and endpoint.endswith("/git/ref/heads/main"):
                return {"object": {"sha": "aaaa0000"}}
            if method == "GET" and endpoint.endswith("/git/commits/aaaa0000"):
                return {"tree": {"sha": "tree0000"}}
            if method == "POST" and endpoint.endswith("/git/refs"):
                assert payload is not None
                self.assertEqual(payload["ref"], "refs/tags/v0.53.0-light")
                self.assertEqual(payload["sha"], "bbbb1111")
                return {"ref": payload["ref"]}
            raise AssertionError(f"unexpected call: {method} {endpoint}")

        def fake_git_text(*args: str) -> str:
            if args[:2] == ("rev-list", "--reverse"):
                return "empty111\n"
            if args[:2] == ("show", "-s"):
                return (
                    "empty111\x1fBob\x1fbob@example.com\x1f2026-12-23T00:00:00Z"
                    "\x1fBob\x1fbob@example.com\x1f2026-12-23T00:00:00Z"
                    "\x1fchore: empty commit\n"
                )
            if args[0] == "diff-tree":
                return ""
            if args[:2] == ("cat-file", "-t"):
                return "commit\n"
            raise AssertionError(f"unexpected git args: {args}")

        sha, count = gh_push_api.push_commits_via_api(
            "takano32/rust-http-proxy",
            "main",
            "HEAD",
            dry_run=True,
            git_text=fake_git_text,
            gh_api=fake_gh_api,
        )
        self.assertEqual(sha, "empty111")
        self.assertEqual(count, 1)
        self.assertTrue(all(m == "GET" for m in methods))

        ref_sha = gh_push_api.push_tag_via_api(
            "takano32/rust-http-proxy",
            "v0.53.0-light",
            "bbbb1111",
            dry_run=False,
            git_text=fake_git_text,
            gh_api=fake_gh_api,
        )
        self.assertEqual(ref_sha, "bbbb1111")

if __name__ == "__main__":
    unittest.main()
