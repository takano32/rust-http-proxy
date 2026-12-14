#!/usr/bin/env python3
"""台帳の締め (`TASKS.md` の済んだ小タスクを `tasks/TNN.md` へ移す) を道具にしたもの (T32.26)。

前はセッションの作業場に写し (`close_task29.py`〜`close_task31.py`) を置き、番号・題・日付・前のタスクの
正規表現を毎回書き換えていた。写しが直さないもの (`TODO.md` 冒頭の「T15〜TN」、`tasks/README.md` の
「タスク 0〜N」、全部済んだときの前置きの移動、索引の「タスク N は全部済んだ」) は毎回手で直していた。

**索引と現在地の置き場は T37.5 で `TODO.md` の章から文書へ移した**: 「済んだ N 本の本文は …」の行と
「タスク N は全部済んだ」は `docs/task-index.md` (見出しは `## タスク N (…)`)、「デプロイ先の現在地」の見出しは
`docs/status.md`。その文書が無い木 (T37.5 より前のコミットの台帳) では、今までどおり `TODO.md` の章を直す
(過去の台帳を読み直す試験のため)。`TODO.md` の「T15〜TN」の印は、あれば広げる (T37.5 で `TODO.md` から外した)。

使い方 (リポジトリの根から。`-C DIR` で別の根):

  scripts/ledger-close.py T32.5 結果.txt [--title 題] [--index 索引の題] [--date YYYY-MM-DD]
      `TASKS.md` の `- [ ] **T32.5 …` とその下の字下げした行を `[x]` にし、`結果.txt` の行 (`  - 結果 (…): …`
      の形で書いておく) を足して `tasks/T32.md` の末尾へ移す。`tasks/T32.md` が無ければ 1 行目と前書きを作る
      (`--title` は 1 行目の題。省くと `TASKS.md` の `### タスク 32 (… に起こした: 題)` の題)。
      `docs/task-index.md` の「済んだ N 本の本文は …」の行 (無ければタスク 31 の節の後ろに節ごと)、`tasks/README.md` の
      表の行 (`--index` は新しく作るときの説明。省くと `--title` と同じ)、範囲の印 (`tasks/README.md` の 1 行目の
      「タスク 0〜N」と、あれば `TODO.md` の「T15〜TN」) を直す。

  scripts/ledger-close.py --finish 32 [--deployed X.Y.Z[+hash]] [--hours H] [--note 文] [--date YYYY-MM-DD]
      小タスクが全部済んだ (`TASKS.md` の節に `- [ ]` が残っていない) タスクを締める: 節の前置き (見出しと
      小タスク以外の段落) を `tasks/T32.md` の末尾の「## タスク 32 の前置きと判断の記録 (…)」へ移し
      (見出しは `####` に下げる)、`TASKS.md` から節を消し (ほかに開いているタスクが無ければ「なし (…)。」)、
      `docs/task-index.md` の行の末尾に「タスク 32 は全部済んだ (日付、文)。」を足す (`--note` を省くと「T32.99 で締めた」、
      `--deployed` なら「T32.99 で X.Y.Z を締めた」)。`--deployed` を渡すと `docs/status.md` の
      「## デプロイ先の現在地 (…)」の見出しの日付・版 (と `--hours` の時間) と、次の段落の参照先
      (`tasks/TNN.md` の **TN.99 の結果** (タスク 34 だけ T34.999)) を直す (要点の数字は手で書く。最後に書き直す場所を出す)。

**移すときは本文を 1 文字も変えない。ただし相対リンクだけは、移した先 (`tasks/`) から辿れる形に書き換える**
(T32.38。`TASKS.md` の `[x](tasks/T30.md)` は `tasks/T30.md` の中では `[x](T30.md)`。リンクの文字は変えない)。
`結果.txt` は移した先に置く文として書く (書き換えない)。

最後に `scripts/check-ledger.py` を回し、差分があれば 1 で抜ける (`--no-check` で回さない)。

**続けてクレートの版の決まり (`scripts/crate-versions.py --check`) も回し、合わなければその場で知らせて 1 で
抜ける** (T36.25。`--no-check` で回さない)。タスク 34 の取り込みのあいだ、main の CI は版の確かめで 12 回続けて
赤だった (本体を変える小タスクを main に入れるたびに版がずれ、そろえたのは最後)。赤のあいだはほかの失敗が隠れる。
台帳を締めるのは小タスクを取り込んだ直後なので、ここで食い違いを出し、直す命令 (`crate-versions.py --task
<小タスク> --fix`) を添える。根に `Cargo.toml` が無い (台帳だけの) ときは見ない。版の道具が回らなかった
(git が無い等) ときは、そう書くだけで落とさない。
終了コード: 0 = 締めた / 1 = check-ledger が差分を出した・版が決まりに合わない / 2 = 使い方の誤り・台帳の形が想定と違う。
外部のパッケージは使わない (標準ライブラリだけ)。
"""

import argparse
import datetime
import os
import posixpath
import re
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))

TID = re.compile(r"^T(\d+)\.(\d+)$")
SECTION = re.compile(r"^### タスク (\d+) \((\d{4}-\d{2}-\d{2}) に起こした: (.*)\)$")
TASKS_DIR = "docs/tasks"
TASKS_DOC = "docs/TASKS.md"
TODO_DOC = "docs/TODO.md"
INDEX = "docs/task-index.md"    # 済んだタスクの見出しと索引 (T37.5 で TODO.md から移した。無い木では TODO.md)
STATUS = "docs/status.md"       # 「デプロイ先の現在地」(同じく T37.5。無い木では TODO.md)
LINK = re.compile(r"(\]\()([^)\s]+)(\))")
TODO_RANGE = re.compile(r"(済んだタスクのタスク本文 \(T15〜T)(\d+)(。)")
README_HEAD = re.compile(r"^(# (?:docs/)?tasks/ — 済んだタスクの本文 \(タスク 0〜)(\d+)(\))", re.M)
CURRENT_HEAD = re.compile(r"^(#{2,3}) デプロイ先の現在地 \((\d{4}-\d{2}-\d{2})、(.*) に (\d+\.\d+\.\d+) をデプロイして "
                          r"([\d.]+) 時間\)$", re.M)
CURRENT_REF = re.compile(r"\[`(?:docs/)?tasks/T(\d+)\.md`\]\((?:\.\./)?(?:docs/)?tasks/T\d+\.md\) の \*\*T\d+\.999? の結果\*\*")


class Error(Exception):
    pass


def read(root, rel):
    with open(os.path.join(root, rel), encoding="utf-8") as f:
        return f.read()


def write(root, rel, text):
    with open(os.path.join(root, rel), "w", encoding="utf-8") as f:
        f.write(text)


def place(root, rel):
    """新しい置き場 `rel` があればそれ、無い (T37.5 より前の) 木なら `TODO.md`。"""
    return rel if os.path.exists(os.path.join(root, rel)) else "TODO.md"


def tasks_rel(root):
    """済んだタスクの置き場 (`docs/tasks` があればそれ、古い木なら `tasks`)。"""
    return TASKS_DIR if os.path.isdir(os.path.join(root, TASKS_DIR)) else "tasks"


def tasks_md_rel(root):
    """未着手の台帳の置き場 (`docs/TASKS.md` があればそれ、古い木なら `TASKS.md`)。"""
    return TASKS_DOC if os.path.isfile(os.path.join(root, TASKS_DOC)) else "TASKS.md"


def todo_rel(root):
    """入り口 `TODO.md` の置き場 (`docs/TODO.md` があればそれ、古い木なら `TODO.md`)。"""
    return TODO_DOC if os.path.isfile(os.path.join(root, TODO_DOC)) else "TODO.md"


def heading(index, line):
    """`TASKS.md` の `### タスク N (…)` の見出しを、索引の置き場の深さにする (`docs/task-index.md` は `##`)。"""
    return line[1:] if index != "TODO.md" and line.startswith("### ") else line


def rewrite_links(text, src_dir, dst_dir):
    """`src_dir` (根からの相対。根は "") に置いてあった本文の相対リンクを、`dst_dir` から辿れる形にする (T32.38)。"""
    if src_dir == dst_dir:
        return text

    def one(m):
        target = m.group(2)
        if re.match(r"^[a-z][a-z0-9+.-]*:", target) or target.startswith(("#", "/")):
            return m.group(0)
        path, sep, frag = target.partition("#")
        if not path:
            return m.group(0)
        full = posixpath.normpath(posixpath.join(src_dir, path))
        new = posixpath.relpath(full, dst_dir or ".")
        return m.group(1) + new + sep + frag + m.group(3)

    return LINK.sub(one, text)


def date_range(start, end):
    """「2026-10-30〜」(同じ日) / 「2026-10-30〜31」(同じ月) / 「2026-10-30〜11-02」/ 年をまたげば全部。"""
    if end <= start:
        return start + "〜"
    if end[:7] == start[:7]:
        return "%s〜%s" % (start, end[8:])
    if end[:4] == start[:4]:
        return "%s〜%s" % (start, end[5:])
    return "%s〜%s" % (start, end)


def section_of(lines, n):
    """`TASKS.md` の `### タスク n (…)` の節: (頭の行番号, 終わりの行番号 (次の見出し), 見出しの match)。"""
    for i, line in enumerate(lines):
        m = SECTION.match(line)
        if m and int(m.group(1)) == n:
            j = i + 1
            while j < len(lines) and not lines[j].startswith(("### ", "## ")):
                j += 1
            return i, j, m
    return None


def minor(tid):
    return int(tid.split(".")[-1])


def done_ids(text, n):
    return sorted(set(re.findall(r"^- \[x\] \*\*(T%d\.\d+)" % n, text, re.M)), key=minor)


def todo_line(n, done, span, index="TODO.md", tasks="tasks", tasks_md="TASKS.md"):
    """索引の「済んだ N 本の本文は …」の行。相対リンクは索引の置き場 (`index`) から辿れる形にする。"""
    line = ("**済んだ %d 本の本文は [`%s/T%d.md`](%s/T%d.md) に移した** (%s。%s、1 文字も変えていない)。"
            "未着手の残りは [`%s`](%s)。" % (len(done), tasks, n, tasks, n, span, "・".join(done), tasks_md, tasks_md))
    return rewrite_links(line, "", posixpath.dirname(index))


def bump_ranges(root, n):
    """範囲の印 (`tasks/README.md` の「タスク 0〜N」と、あれば `TODO.md` 冒頭の「T15〜TN」) を N まで広げる。"""
    todo_path = todo_rel(root)
    if os.path.exists(os.path.join(root, todo_path)):
        o = read(root, todo_path)
        o2 = TODO_RANGE.sub(lambda m: m.group(1) + str(max(n, int(m.group(2)))) + m.group(3), o, count=1)
        if o2 != o:
            write(root, todo_path, o2)
    tdir = tasks_rel(root)
    r = read(root, tdir + "/README.md")
    r2 = README_HEAD.sub(lambda m: m.group(1) + str(max(n, int(m.group(2)))) + m.group(3), r, count=1)
    if r2 != r:
        write(root, tdir + "/README.md", r2)


def close(root, tid, result, title=None, index=None, date=None):
    """1 本の小タスクを移す。移した先の相対パスを返す。"""
    m = TID.match(tid)
    if not m:
        raise Error("小タスクの番号は T<タスク>.<番号> の形で渡す (例: T32.5): %s" % tid)
    n = int(m.group(1))
    date = date or datetime.date.today().isoformat()
    tmd = tasks_md_rel(root)
    t = read(root, tmd).split("\n")
    sec = section_of(t, n)
    if sec is None:
        raise Error("TASKS.md に「### タスク %d (YYYY-MM-DD に起こした: …)」の節が無い" % n)
    head_line, started, sec_title = sec[2].group(0), sec[2].group(2), sec[2].group(3)
    i = next((k for k, line in enumerate(t) if line.startswith("- [ ] **%s " % tid)), None)
    if i is None:
        raise Error("TASKS.md に未着手の「- [ ] **%s …」が無い" % tid)
    if not (sec[0] < i < sec[1]):
        raise Error("%s がタスク %d の節の外にある" % (tid, n))
    j = i + 1
    while j < len(t) and t[j].startswith("  "):
        j += 1
    block = t[i:j]
    block[0] = block[0].replace("- [ ] ", "- [x] ", 1)
    tdir = tasks_rel(root)
    block = rewrite_links("\n".join(block), posixpath.dirname(tmd), tdir).split("\n")
    block += result.rstrip("\n").split("\n")
    del t[i:j]
    # 抜いたところの空行が 2 つ続いたら 1 つに (後ろに何か続くときだけ)
    if 0 < i < len(t) - 1 and t[i - 1] == "" and t[i] == "":
        del t[i]
    write(root, tmd, "\n".join(t))

    rel = "%s/T%d.md" % (tdir, n)
    path = os.path.join(root, rel)
    if not os.path.exists(path):
        write(root, rel, "# タスク %d — 記録 (%s)\n\n> `TASKS.md` のタスク %d のうち、済んだものをここへ移した (%s)。"
                         "**本文は 1 文字も変えていない** (見出しの `[ ]` を `[x]` にし、`結果` を足しただけ)。\n"
              % (n, title or sec_title, n, date))
        index = index or title or sec_title
    u = read(root, rel).rstrip("\n") + "\n\n" + "\n".join(block) + "\n"
    write(root, rel, u)
    done = done_ids(u, n)

    # 索引 (docs/task-index.md。古い木では TODO.md の章) の行
    where = place(root, INDEX)
    o = read(root, where)
    line = todo_line(n, done, date_range(started, date), where, tdir, tmd)
    head = heading(where, head_line)
    if head in o.split("\n"):
        o = re.sub(re.escape(head) + r"\n\n[^\n]*\n", lambda _: head + "\n\n" + line + "\n", o, count=1)
    else:
        prev = re.search(r"^#{2,3} タスク %d \([^\n]*\n\n[^\n]*\n" % (n - 1), o, re.M)
        if prev is None:
            raise Error("%s にタスク %d の節も、その前に置くタスク %d の節も無い" % (where, n, n - 1))
        o = o[:prev.end()] + "\n" + head + "\n\n" + line + "\n" + o[prev.end():]
    write(root, where, o)

    # tasks/README.md の表の行
    r = read(root, tdir + "/README.md")
    span = "%s〜%s" % (done[0], done[-1])
    row = re.compile(r"^\| T%d\.[^|]*\| \[T%d\.md\]\(T%d\.md\) \|" % (n, n, n), re.M)
    if row.search(r):
        r = row.sub(lambda _: "| %s | [T%d.md](T%d.md) |" % (span, n, n), r, count=1)
    else:
        if index is None:
            raise Error("%s/README.md にタスク %d の行が無い (--index で説明を渡す)" % (tdir, n))
        prev = re.search(r"^\| T%d\.[^\n]*$" % (n - 1), r, re.M)
        if prev is None:
            raise Error("%s/README.md にタスク %d の行の前に置くタスク %d の行が無い" % (tdir, n, n - 1))
        new_row = "| %s | [T%d.md](T%d.md) | %s (%s) |" % (span, n, n, index, date)
        r = r[:prev.end()] + "\n" + new_row + r[prev.end():]
    write(root, tdir + "/README.md", r)
    bump_ranges(root, n)
    return rel


def finish(root, n, deployed=None, hours=None, note=None, date=None, next_task=None):
    """全部済んだタスク n を締める。書き直しが手で要る場所の並びを返す。"""
    date = date or datetime.date.today().isoformat()
    tmd = tasks_md_rel(root)
    t = read(root, tmd).split("\n")
    sec = section_of(t, n)
    if sec is None:
        raise Error("TASKS.md に「### タスク %d (…)」の節が無い (もう締めたか、番号の誤り)" % n)
    i, j, m = sec
    body = t[i:j]
    left = [line for line in body if line.startswith("- [ ] ")]
    if left:
        raise Error("タスク %d に未着手が %d 本残っている (先に移す): %s" % (n, len(left), left[0][:60]))
    head_line = m.group(0)
    tdir = tasks_rel(root)
    rel = "%s/T%d.md" % (tdir, n)
    if not os.path.exists(os.path.join(root, rel)):
        raise Error("%s が無い (小タスクを 1 本も移していない)" % rel)
    done = done_ids(read(root, rel), n)
    # 締めの番号は最後の小タスク (ふつうは `Tn.99`。小タスクが 99 本を越えたタスク 34 だけ `T34.999`)
    last = done[-1] if done else "T%d.99" % n

    # 前置きを tasks/TNN.md の末尾へ (見出しは #### に下げる。相対リンクは移した先から辿れる形に)
    pre = list(body)
    while pre and pre[-1] == "":
        pre.pop()
    pre[0] = "#" + pre[0]
    text = rewrite_links("\n".join(pre), posixpath.dirname(tmd), tdir)
    u = read(root, rel).rstrip("\n")
    u += ("\n\n## タスク %d の前置きと判断の記録 (%s、全部済んだので TASKS.md から移した。1 文字も変えていない)\n\n"
          % (n, date)) + text + "\n"
    write(root, rel, u)

    # TASKS.md から節を消す。ほかに開いているタスクが無ければ「なし (…)。」
    del t[i:j]
    others = any(SECTION.match(line) for line in t)
    if not others:
        nxt = next_task if next_task is not None else n + 1
        t.insert(i, "なし (タスク %d は %s に %s で締めた。タスク %d はまだ起こしていない)。" % (n, date, last, nxt))
        if i + 1 >= len(t) or t[i + 1] != "":
            t.insert(i + 1, "")
    else:
        while i < len(t) and i > 0 and t[i - 1] == "" and t[i] == "":
            del t[i]
    write(root, tmd, "\n".join(t))

    # 索引の行の末尾に「タスク N は全部済んだ」
    where = place(root, INDEX)
    o = read(root, where)
    if note is None:
        version = deployed.split("+")[0] if deployed else None
        note = "%s で %s を締めた" % (last, version) if version else "%s で締めた" % last
    mark = "タスク %d は全部済んだ (%s、%s)。" % (n, date, note)
    head = heading(where, head_line)
    pat = re.compile(re.escape(head) + r"\n\n([^\n]*)\n")
    hit = pat.search(o)
    if hit is None:
        raise Error("%s に「%s」の節が無い" % (where, head))
    if "タスク %d は全部済んだ" % n not in hit.group(1):
        o = o[:hit.end(1)] + mark + o[hit.end(1):]
    write(root, where, o)
    todo_hand = []
    if deployed:
        version = deployed.split("+")[0]
        status = place(root, STATUS)
        o = read(root, status)
        cur = CURRENT_HEAD.search(o)
        if cur is None:
            raise Error("%s に「## デプロイ先の現在地 (日付、… に X.Y.Z をデプロイして H 時間)」が無い" % status)
        new_head = "%s デプロイ先の現在地 (%s、%s に %s をデプロイして %s 時間)" % (
            cur.group(1), date, cur.group(3), version, hours if hours is not None else cur.group(5))
        o = o[:cur.start()] + new_head + o[cur.end():]
        ref = CURRENT_REF.search(o, cur.start())
        if ref is not None:
            target = rewrite_links("[`%s/T%d.md`](%s/T%d.md)" % (tdir, n, tdir, n), "", posixpath.dirname(status))
            o = o[:ref.start()] + ("%s の **%s の結果**" % (target, last)) + o[ref.end():]
        todo_hand.append("%s「デプロイ先の現在地」の段落のスナップショットの名前・判定・要点 (見出しと参照先は直した)"
                         % status)
        write(root, status, o)
    bump_ranges(root, n)
    return todo_hand


def check(root):
    tool = os.path.join(HERE, "check-ledger.py")
    out = subprocess.run([sys.executable, tool, root], stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                         universal_newlines=True)
    sys.stdout.write(out.stdout)
    return out.returncode


def check_versions(root, tid=None):
    """`crate-versions.py --check` を回し、(終了コード, 知らせる文) を返す (T36.25)。

    合えば (0, "")。合わなければ (1, 道具の出力 + 直す命令)。根に `Cargo.toml` が無ければ見ない (0, "")。
    道具が回らなかった (終了コード 2) ときは (0, 理由) で、台帳の締めは落とさない。
    """
    if not os.path.exists(os.path.join(root, "Cargo.toml")):
        return 0, ""
    tool = os.path.join(HERE, "crate-versions.py")
    out = subprocess.run([sys.executable, tool, "-C", root, "--check"], stdout=subprocess.PIPE,
                         stderr=subprocess.STDOUT, universal_newlines=True)
    if out.returncode == 0:
        return 0, ""
    if out.returncode != 1:
        return 0, "版の決まりは確かめられなかった (crate-versions.py --check が %d で終わった):\n%s" % (
            out.returncode, out.stdout)
    bad = [line for line in out.stdout.split("\n") if line.startswith("NG ")]
    task = tid or "<取り込んだ小タスク>"
    return 1, ("%s"
               "版の決まりに合わない: %d 個 (このまま main に入れると CI の crate-versions.py --check が落ちる)。\n"
               "取り込んだ main の上でそろえるなら: scripts/crate-versions.py --task %s --fix "
               "(上げ忘れだけを %s の番号に上げる。Cargo.lock も直る) を回し、台帳と一緒にコミットする。\n"
               % (out.stdout, len(bad), task, task))


def main(argv=None):
    ap = argparse.ArgumentParser(description="台帳の締め (TASKS.md の済んだ小タスクを tasks/TNN.md へ移す。T32.26)")
    ap.add_argument("-C", dest="root", default=os.path.dirname(HERE), help="リポジトリの根 (既定はこの 1 つ上)")
    ap.add_argument("tid", nargs="?", help="移す小タスク (T32.5 など)")
    ap.add_argument("result", nargs="?", help="足す「結果」の行を書いたファイル")
    ap.add_argument("--title", help="tasks/TNN.md を新しく作るときの 1 行目の題")
    ap.add_argument("--index", help="tasks/README.md の表に新しく足す行の説明 (省くと --title)")
    ap.add_argument("--finish", type=int, metavar="N", help="全部済んだタスク N を締める")
    ap.add_argument("--deployed", metavar="X.Y.Z[+hash]",
                    help="--finish: デプロイした版 (docs/status.md の「デプロイ先の現在地」の見出しを直す)")
    ap.add_argument("--hours", help="--finish --deployed: docs/status.md の「デプロイ先の現在地」の見出しの時間")
    ap.add_argument("--note", help="--finish: docs/task-index.md の「全部済んだ (日付、…)」の文")
    ap.add_argument("--next", type=int, dest="next_task", help="--finish: 「タスク M はまだ起こしていない」の M")
    ap.add_argument("--date", help="書く日付 (既定は今日)")
    ap.add_argument("--no-check", action="store_true", help="最後に check-ledger.py を回さない")
    a = ap.parse_args(argv)
    try:
        if a.date and not re.match(r"^\d{4}-\d{2}-\d{2}$", a.date):
            raise Error("--date は YYYY-MM-DD: %s" % a.date)
        if a.finish is not None:
            if a.tid or a.result or a.title or a.index:
                raise Error("--finish は小タスクの番号・結果・--title・--index と一緒に使わない")
            if a.hours and not a.deployed:
                raise Error("--hours は --deployed と一緒に使う")
            hand = finish(a.root, a.finish, a.deployed, a.hours, a.note, a.date, a.next_task)
            print("締めた: タスク %d (前置きを %s/T%d.md へ移した)" % (a.finish, tasks_rel(a.root), a.finish))
            for h in hand:
                print("手で書く: %s" % h)
        else:
            if not (a.tid and a.result):
                raise Error("小タスクの番号と結果のファイルを渡す (か --finish N)")
            if a.deployed or a.hours or a.note or a.next_task is not None:
                raise Error("--deployed・--hours・--note・--next は --finish と一緒に使う")
            with open(a.result, encoding="utf-8") as f:
                result = f.read()
            if not result.strip():
                raise Error("結果のファイルが空: %s" % a.result)
            rel = close(a.root, a.tid, result, a.title, a.index, a.date)
            print("移した: %s → %s" % (a.tid, rel))
    except (Error, OSError) as e:
        print("ledger-close: %s" % e, file=sys.stderr)
        return 2
    if a.no_check:
        return 0
    ledger = check(a.root)
    code, note = check_versions(a.root, a.tid if a.finish is None else None)
    if note:
        sys.stdout.write(note)
    return 1 if ledger or code else 0


if __name__ == "__main__":
    sys.exit(main())
