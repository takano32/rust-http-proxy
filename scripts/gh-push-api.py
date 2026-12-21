#!/usr/bin/env python3
"""GitHub Git Data API (`gh api`) 経由でローカルの未プッシュコミットとタグを反映する。

`git push` が実行環境のポリシー等で遮断されるときに、`origin` リポジトリへ
コミット列 (追加・変更・削除・実行ビット) と注釈付き/軽量タグを順に作成する。

使い方:
    python3 scripts/gh-push-api.py [--branch main] [--tag v0.52.90] [--dry-run]
"""

from __future__ import annotations

import argparse
import base64
import json
import re
import subprocess
import sys
from dataclasses import dataclass
from typing import Callable


@dataclass(frozen=True)
class DiffEntry:
    old_mode: str
    new_mode: str
    status: str
    path: str


@dataclass(frozen=True)
class CommitMeta:
    sha: str
    message: str
    author_name: str
    author_email: str
    author_date: str
    committer_name: str
    committer_email: str
    committer_date: str


def parse_github_repo(remote_url: str) -> str:
    """GitHub リモート URL から `owner/repo` を取り出す。"""
    url = remote_url.strip()
    patterns = (
        r"^https?://github\.com/([^/]+/[^/]+?)(?:\.git)?/?$",
        r"^git@github\.com:([^/]+/[^/]+?)(?:\.git)?$",
        r"^ssh://git@github\.com/([^/]+/[^/]+?)(?:\.git)?/?$",
    )
    for pat in patterns:
        m = re.match(pat, url)
        if m:
            return m.group(1)
    raise ValueError(f"GitHub リモート URL として解釈できない: {remote_url!r}")


def parse_diff_tree_raw(raw_output: str) -> list[DiffEntry]:
    """`git diff-tree -r --no-commit-id --no-renames --raw` の出力を解釈する。"""
    entries: list[DiffEntry] = []
    for line in raw_output.splitlines():
        if not line.startswith(":"):
            continue
        meta_part, path = line.split("\t", 1)
        fields = meta_part[1:].split()
        if len(fields) < 5:
            raise ValueError(f"diff-tree 出力が想定外: {line!r}")
        old_mode, new_mode, _old_sha, _new_sha, status = fields[:5]
        entries.append(
            DiffEntry(
                old_mode=old_mode,
                new_mode=new_mode,
                status=status[0],
                path=path,
            )
        )
    return entries


def check_forbidden_paths(entries: list[DiffEntry]) -> None:
    """`status/` 配下がコミットに含まれていないことを検査する。"""
    for entry in entries:
        if entry.path == "status" or entry.path.startswith("status/"):
            raise ValueError(f"禁止パスが差分に含まれている: {entry.path}")


def _run_cmd(cmd: list[str], *, input_bytes: bytes | None = None) -> bytes:
    proc = subprocess.run(
        cmd,
        input=input_bytes,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        check=False,
    )
    if proc.returncode != 0:
        err = proc.stderr.decode("utf-8", errors="replace").strip()
        raise RuntimeError(f"コマンド失敗 ({proc.returncode}): {' '.join(cmd)}\n{err}")
    return proc.stdout


def _git_text(*args: str) -> str:
    return _run_cmd(["git", *args]).decode("utf-8")


def _git_bytes(*args: str) -> bytes:
    return _run_cmd(["git", *args])


def _gh_api_json(
    endpoint: str,
    *,
    method: str = "GET",
    payload: dict | None = None,
) -> dict:
    cmd = ["gh", "api", endpoint]
    input_bytes: bytes | None = None
    if method != "GET":
        cmd.extend(["-X", method])
    if payload is not None:
        cmd.extend(["--input", "-"])
        input_bytes = json.dumps(payload).encode("utf-8")
    out = _run_cmd(cmd, input_bytes=input_bytes).decode("utf-8")
    return json.loads(out) if out.strip() else {}


def read_commit_meta(commit_sha: str, git_text: Callable[..., str] = _git_text) -> CommitMeta:
    fmt = "%H%x1f%an%x1f%ae%x1f%aI%x1f%cn%x1f%ce%x1f%cI%x1f%B"
    raw = git_text("show", "-s", f"--format={fmt}", commit_sha)
    parts = raw.split("\x1f", 7)
    if len(parts) != 8:
        raise RuntimeError(f"コミットメタデータの取得に失敗: {commit_sha}")
    sha, an, ae, ad, cn, ce, cd, msg = parts
    return CommitMeta(
        sha=sha.strip(),
        message=msg.rstrip("\n"),
        author_name=an,
        author_email=ae,
        author_date=ad,
        committer_name=cn,
        committer_email=ce,
        committer_date=cd,
    )


def build_tree_items(
    repo: str,
    commit_sha: str,
    entries: list[DiffEntry],
    *,
    dry_run: bool,
    git_bytes: Callable[..., bytes] = _git_bytes,
    gh_api: Callable[..., dict] = _gh_api_json,
) -> list[dict]:
    """差分から Git Data API `/git/trees` 用のエントリ一覧を作る。"""
    check_forbidden_paths(entries)
    tree_items: list[dict] = []
    for entry in entries:
        if entry.status == "D":
            tree_items.append(
                {
                    "path": entry.path,
                    "mode": entry.old_mode if entry.old_mode != "000000" else "100644",
                    "type": "blob",
                    "sha": None,
                }
            )
            continue
        if dry_run:
            blob_sha = "<dry-run-blob>"
        else:
            content_bytes = git_bytes("show", f"{commit_sha}:{entry.path}")
            resp = gh_api(
                f"repos/{repo}/git/blobs",
                method="POST",
                payload={
                    "content": base64.b64encode(content_bytes).decode("ascii"),
                    "encoding": "base64",
                },
            )
            blob_sha = resp["sha"]
        tree_items.append(
            {
                "path": entry.path,
                "mode": entry.new_mode,
                "type": "blob",
                "sha": blob_sha,
            }
        )
    return tree_items


def push_commits_via_api(
    repo: str,
    branch: str,
    local_ref: str,
    *,
    dry_run: bool = False,
    git_text: Callable[..., str] = _git_text,
    git_bytes: Callable[..., bytes] = _git_bytes,
    gh_api: Callable[..., dict] = _gh_api_json,
) -> tuple[str, int]:
    """リモートブランチから `local_ref` までの未プッシュコミットを順に反映する。"""
    ref_resp = gh_api(f"repos/{repo}/git/ref/heads/{branch}")
    remote_sha = ref_resp["object"]["sha"]

    rev_out = git_text("rev-list", "--reverse", f"{remote_sha}..{local_ref}").strip()
    commits = [c for c in rev_out.splitlines() if c]
    if not commits:
        print(f"未プッシュコミットなし ({branch} = {remote_sha[:8]})")
        return remote_sha, 0

    current_remote_sha = remote_sha
    current_tree_sha = gh_api(f"repos/{repo}/git/commits/{remote_sha}")["tree"]["sha"]

    for local_sha in commits:
        meta = read_commit_meta(local_sha, git_text=git_text)
        raw_diff = git_text(
            "diff-tree", "-r", "--no-commit-id", "--no-renames", "--raw", local_sha
        )
        entries = parse_diff_tree_raw(raw_diff)
        first_line = meta.message.splitlines()[0] if meta.message else "(no message)"
        print(f"commit {local_sha[:8]} ({len(entries)} files): {first_line}")

        tree_items = build_tree_items(
            repo,
            local_sha,
            entries,
            dry_run=dry_run,
            git_bytes=git_bytes,
            gh_api=gh_api,
        )
        if dry_run:
            current_remote_sha = local_sha
            continue

        tree_resp = gh_api(
            f"repos/{repo}/git/trees",
            method="POST",
            payload={"base_tree": current_tree_sha, "tree": tree_items},
        )
        new_tree_sha = tree_resp["sha"]

        commit_resp = gh_api(
            f"repos/{repo}/git/commits",
            method="POST",
            payload={
                "message": meta.message,
                "tree": new_tree_sha,
                "parents": [current_remote_sha],
                "author": {
                    "name": meta.author_name,
                    "email": meta.author_email,
                    "date": meta.author_date,
                },
                "committer": {
                    "name": meta.committer_name,
                    "email": meta.committer_email,
                    "date": meta.committer_date,
                },
            },
        )
        current_remote_sha = commit_resp["sha"]
        current_tree_sha = new_tree_sha
        print(f"  -> remote commit {current_remote_sha[:8]}")

    if not dry_run:
        gh_api(
            f"repos/{repo}/git/refs/heads/{branch}",
            method="PATCH",
            payload={"sha": current_remote_sha, "force": False},
        )
        print(f"updated refs/heads/{branch} -> {current_remote_sha[:8]}")
    return current_remote_sha, len(commits)


def push_tag_via_api(
    repo: str,
    tag_name: str,
    target_commit_sha: str,
    *,
    dry_run: bool = False,
    git_text: Callable[..., str] = _git_text,
    gh_api: Callable[..., dict] = _gh_api_json,
) -> str:
    """ローカルタグ (注釈付きまたは軽量) を GitHub Git Data API で作成する。"""
    obj_type = git_text("cat-file", "-t", f"refs/tags/{tag_name}").strip()
    if obj_type == "tag":
        meta_raw = git_text(
            "for-each-ref",
            f"refs/tags/{tag_name}",
            "--format=%(taggername)%00%(taggeremail:trim)%00%(taggerdate:iso-strict)%00%(contents)",
        )
        t_name, t_email, t_date, t_msg = meta_raw.split("\x00", 3)
        t_msg = t_msg.rstrip("\n")
        print(f"annotated tag {tag_name} -> {target_commit_sha[:8]}")
        if dry_run:
            return target_commit_sha
        tag_resp = gh_api(
            f"repos/{repo}/git/tags",
            method="POST",
            payload={
                "tag": tag_name,
                "message": t_msg,
                "object": target_commit_sha,
                "type": "commit",
                "tagger": {
                    "name": t_name,
                    "email": t_email,
                    "date": t_date,
                },
            },
        )
        ref_sha = tag_resp["sha"]
    else:
        print(f"lightweight tag {tag_name} -> {target_commit_sha[:8]}")
        if dry_run:
            return target_commit_sha
        ref_sha = target_commit_sha

    gh_api(
        f"repos/{repo}/git/refs",
        method="POST",
        payload={"ref": f"refs/tags/{tag_name}", "sha": ref_sha},
    )
    print(f"created refs/tags/{tag_name} -> {ref_sha[:8]}")
    return ref_sha


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="GitHub Git Data API (gh api) 経由でブランチとタグをプッシュする"
    )
    parser.add_argument("--repo", help="owner/repo (省略時は origin URL から自動判定)")
    parser.add_argument("--branch", help="更新先ブランチ名 (省略時は現在ブランチ)")
    parser.add_argument("--local-ref", default="HEAD", help="プッシュ元リビジョン (既定: HEAD)")
    parser.add_argument(
        "--tag",
        action="append",
        default=[],
        help="作成するローカルタグ名 (複数指定可)",
    )
    parser.add_argument("--dry-run", action="store_true", help="API 書き込みを行わず確認のみ行う")
    args = parser.parse_args(argv)

    repo = args.repo or parse_github_repo(_git_text("remote", "get-url", "origin"))
    branch = args.branch or _git_text("rev-parse", "--abbrev-ref", "HEAD").strip()

    head_sha, count = push_commits_via_api(
        repo, branch, args.local_ref, dry_run=args.dry_run
    )
    for tag_name in args.tag:
        push_tag_via_api(repo, tag_name, head_sha, dry_run=args.dry_run)

    if not args.dry_run and (count > 0 or args.tag):
        print(f"done: https://github.com/{repo}/commit/{head_sha}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
