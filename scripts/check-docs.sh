#!/bin/bash
# README・`/` の案内・`/snapshot`・画面の関数名が**コードと同じ集合**か、README が叩く道具に
# 実行ビットがあるかを機械で見る (T14.56・T24.7)。台帳 (`docs/task-index.md` の索引と `docs/tasks/TNN.md`) の
# 1 対 1 も一緒に見る (T24.10)。
#
# 今日の版はエンドポイントが 10 本以上増え、環境変数も増えた。増やしたのは別々のエージェントで、
# **コードにあるのに文書に無い / 文書にあるのにコードに無い**が目で見つからなくなっている。
# 突き合わせるのは次の 16。検査は何を見るかの名前で呼び、出力の行の頭と NG の行にも `[名前]` で出す
# (T37.7 で `(a)`〜`(k)` の記号から変えた):
#
#   [エンドポイント]   … `crates/endpoints/src/endpoints/dispatch.rs` の経路表 (match の腕)
#                        vs README の「動作確認 (curl)」の一覧 vs `/` の案内 (`endpoint_list`)
#   [環境変数]         … コードの `"PROXY_…"` / `"SERVER_…"` vs 仕様 S7 (`docs/specs/S7.md`) の環境変数の表の鍵の欄 (T37.4 で README から移した)
#   [スナップショットの部] … `recent::snapshot` の `parts` vs 個票のエンドポイント
#   [画面の関数]       … `check-dashboard.js` が `pick()` で切り出す名前 vs HTML の `function` と、呼び出し
#   [クレート]         … README の「クレート構成」の表 vs `crates/*/Cargo.toml` の `[package] name`
#   [道具の実行ビット] … README・`docs/*.md`・仕様 (`SPECS.md`・`docs/specs/*.md`) が `scripts/<名前>.py` と書いている道具 vs 実ファイルの実行ビット
#                        (直接叩かないもの = 共通部品・割った部・unittest が読むものは除外表)
#   [台帳]             … `TASKS.md` (未着手)・`docs/task-index.md` (索引。T37.5 で `TODO.md` から移した)・`docs/tasks/TNN.md` の
#                        1 対 1 (移し忘れ・リンク・番号・1 行目)、相対リンクがその置き場所から辿れること (T32.38)。
#                        中身は `scripts/check-ledger.py` (試験は `scripts/test_check_ledger.py`)
#   [判定表の既定]     … `collect-deployed.sh` の `CRITERIA` の既定 vs README・`docs/*.md`・仕様の「既定は phaseNN」(T28.23)
#   [-h の既定]        … `crates/base/src/cli.rs` の `-h` の括弧の数 vs 仕様 S7 (`docs/specs/S7.md`) の環境変数の表の既定 (T28.23)
#   [上の・下の]       … README・`docs/*.md`・仕様 (`SPECS.md`・`docs/specs/*.md`) の「上の「X」」「下の「X」」 vs 同じファイルの見出し・太字・段落の頭と向き (T32.28)
#   [いまの数字の版]   … `docs/perf.md` の「いまの数字」の版 vs `docs/status.md` の「デプロイ先の現在地」の版 (T32.28)
#   [仕様に載っているか] … [環境変数] と [エンドポイント] が集めたコードの名前 vs 仕様 (`SPECS.md`・`docs/specs/*.md`) の
#                        どこかに出てくること (T38.5。[環境変数] は S7 の表だけを見る)。
#                        中身は `scripts/check-spec-names.py` (試験は `scripts/test_check_spec_names.py`)
#   [位置で指す識別]   … 文書・コード・道具・CI に、このリポジトリの中を位置や記号で指す識別 (`§`・付録の記号・章の番号・
#                        タスクの中の札・検査の記号や番号) が戻っていないこと (T37.9)。
#                        中身は `scripts/check-position-refs.py` (試験は `scripts/test_check_position_refs.py`)
#   [言葉の決まり]     … 道具・CI・README に、使わないと決めた言葉 (`AGENTS.md` の「言葉の決まり」の表の左の欄) が
#                        戻っていないこと (T39.10)。中身は `scripts/check-words.py` (試験は `scripts/test_check_words.py`)
#   [.rs 行数上限]     … `crates/`・`src/`・`tests/` 配下の `.rs` が 700 行を超えていないこと (T46.30)
#   [.rrd 版の印]      … `crates/rrd` の `MAGIC` 定数 (`SHPRRD04`) と `SPECS.md`・`README.md` の記載が一致すること (T46.30)
#
# **意図的に外してあるものは下の除外表に理由つきで持つ** (黙って無視しない)。
# 差分が 1 件でもあれば理由を印字して exit 1。
#
# 使う道具は bash + grep / sed / awk / python3 の標準ライブラリだけ (外部依存なし)。
# 使い方: scripts/check-docs.sh   (引数なし。CI の `check` ジョブが毎回回す)
set -u
cd "$(dirname "$0")/.." || exit 1

W=$(mktemp -d) || exit 1
trap 'rm -rf "$W"' EXIT
NG=0
MOD=crates/endpoints/src/endpoints/dispatch.rs
GUIDE=crates/endpoints/src/endpoints/pages.rs
REC=crates/endpoints/src/endpoints/recent/snapshot.rs

# 2 つの一覧 (整列済み) を突き合わせ、片側にしか無いものを印字する。
#   diffset <見出し> <左の名前> <左のファイル> <右の名前> <右のファイル>
diffset() {
  local title=$1 ln=$2 lf=$3 rn=$4 rf=$5 only_l only_r
  only_l=$(comm -23 "$lf" "$rf" | tr '\n' ' ')
  only_r=$(comm -13 "$lf" "$rf" | tr '\n' ' ')
  if [ -n "$only_l$only_r" ]; then
    NG=1
    [ -n "$only_l" ] && echo "  NG $title: $ln にあって $rn に無い: $only_l"
    [ -n "$only_r" ] && echo "  NG $title: $rn にあって $ln に無い: $only_r"
  fi
}

echo "rust-http-proxy — 文書とコードの整合 (scripts/check-docs.sh)"
echo

# --- [エンドポイント] -------------------------------------------------------
# コード側は `path == "/…"` と `path.strip_prefix("/snapshots/")` の全部。
# 別名 (末尾の `/`、`/dashboard/inspect`、`/probe`) は代表の綴りに寄せてから比べる。
norm_ep() {
  sed -e 's|\(.\)/$|\1|' \
      -e 's|^/dashboard/inspect$|/inspect|' \
      -e 's|^/probe$|/probe.html|' \
      -e 's|^\(/snapshots\)/..*|\1/<date>|' |
    grep -v '^/$' | grep -v '^$' | LC_ALL=C sort -u
}
{
  # 経路表の match の腕 (`"/a" | "/b" => …`)。T34.4 で `path == "/…"` の if の連鎖から変えた。
  grep -E '^ *"/[^"]*"( \| "[^"]*")* =>' "$MOD" | grep -oE '"/[^"]*"' | tr -d '"'
  grep -oE 'path\.strip_prefix\("[^"]*"\)' "$MOD" | sed 's/.*"\(.*\)".*/\1<date>/'
} | norm_ep >"$W/ep-code"

# `/` の案内 (`fn endpoint_list`)。1 行の先頭の `/…` がその行のパス。
sed -n '/^\(pub(super) \)\{0,1\}fn endpoint_list/,/^}/p' "$GUIDE" |
  awk '/\\x20 \/|"  \// { if (match($0, /\/[A-Za-z0-9<>_.\/-]+/)) print substr($0, RSTART, RLENGTH) }' |
  sed 's|^/snapshots/<YYYY-MM-DD>$|/snapshots/<date>|' | norm_ep >"$W/ep-guide"

# README 側は「動作確認 (curl)」の節の URL (コメント行の URL も拾う)。
# **この節が README のエンドポイント一覧**で、他の節の言及は説明であって一覧ではない。
sed -n '/^## 動作確認 (curl)/,/^```$/p' README.md |
  grep -oE 'http://127\.0\.0\.1:8080/[A-Za-z0-9<>?=&|,.:/_%$()-]*' |
  sed -e 's|http://127.0.0.1:8080||' -e 's/[?].*//' | norm_ep >"$W/ep-readme"

printf '[エンドポイント] %s の経路表 %s 件 / README「動作確認 (curl)」 %s 件 / `/` の案内 %s 件\n' \
  "$MOD" "$(wc -l <"$W/ep-code")" "$(wc -l <"$W/ep-readme")" "$(wc -l <"$W/ep-guide")"
diffset "[エンドポイント]" "コード" "$W/ep-code" "README" "$W/ep-readme"
diffset '[エンドポイント]' 'コード' "$W/ep-code" '`/` の案内' "$W/ep-guide"
echo "    除外: /  — 案内そのもの (自分を一覧に載せない)"
echo "    別名: /inspect=/dashboard/inspect, /probe.html=/probe, 末尾の / は同じ口"

# --- [環境変数] -------------------------------------------------------------
# コード側は `crates/` と `src/` の `"PROXY_…"` / `"SERVER_…"` の文字列すべて
# (`config.rs` の `src.mark()` と各クレートの `envfile::var()` はここに入る)。
cat >"$W/env-skip" <<'EOF'
PROXY_VERSION	crates/server/build.rs が作るビルド時の値 (`env!`)。実行時に読む設定ではない
PROXY_BUILD	crates/server/build.rs が作るビルドの種類 (`env!`。T28.42)。実行時に読む設定ではない
PROXY_NO_SUCH_KEY_T1415	「設定されていない鍵」を確かめるテスト専用の名前
EOF
grep -rhoE '"(PROXY|SERVER)_[A-Z0-9]+[A-Z0-9_]*"' --include='*.rs' crates/ src/ |
  tr -d '"' | LC_ALL=C sort -u >"$W/env-all"
cut -f1 "$W/env-skip" | LC_ALL=C sort -u >"$W/env-skip-names"
comm -23 "$W/env-all" "$W/env-skip-names" >"$W/env-code"

# 表は T37.4 で README の「環境変数」から仕様 S7 (`docs/specs/S7.md`) へ移した。表は「変数ごとの説明」の前まで
ENVSPEC=docs/specs/S7.md
sed -n '1,/^### 変数ごとの説明/p' "$ENVSPEC" |
  sed -n 's/^| \(`[^|]*`[^|]*\) |.*/\1/p' |
  grep -oE '`(PROXY|SERVER)_[A-Z0-9_]+`' | tr -d '`' | LC_ALL=C sort -u >"$W/env-readme"

printf '[環境変数] コードの文字列 %s 件 (除外 %s) / %s の表の鍵 %s 件\n' \
  "$(wc -l <"$W/env-code")" "$(wc -l <"$W/env-skip-names")" "$ENVSPEC" "$(wc -l <"$W/env-readme")"
diffset "[環境変数]" "コード" "$W/env-code" "$ENVSPEC の表" "$W/env-readme"
sed 's/^/    除外: /;s/\t/ — /' "$W/env-skip"

# --- [スナップショットの部] `/snapshot` の parts -------------------------------------------------
# `parts` の名前を口の綴りに戻す: `status_errors` / `status_dns` は `/status` の並べ替え、
# `history.5` などは `/history` の解像度、`hosts_series` は `/hosts/series`。部の並びは `collect_parts` の `vec![…]` (T34.91)。
sed -n '/^fn collect_parts(/,/^    \]$/p' "$REC" |
  grep -oE '^ *\(?"[a-z0-9_.]+",' | sed 's/[^"]*"\([^"]*\)".*/\1/' >"$W/parts-raw"
sed -e 's/^status_.*$/status/' -e 's/^history\..*$/history/' -e 's|^hosts_series$|hosts/series|' \
  "$W/parts-raw" | sed 's|^|/|' | LC_ALL=C sort -u >"$W/parts-ep"

# **`/snapshot` に入れていない口は、ここに理由を書いて外す** (書かずに外すと気づけない)。
cat >"$W/snap-skip" <<'EOF'
/dashboard	ブラウザで開く画面 (HTML)
/inspect	ブラウザで開く画面 (HTML)
/probe.html	ブラウザで開く画面 (HTML)
/proxy.pac	ブラウザの自動設定スクリプト (JSON ではない)
/metrics	Prometheus 形式。数字は `/status` と同じもの
/healthz	いまの生死の判定。元の数字は `/status` に入っている
/config	効いている設定。`/status` の `settings` に同じものが入る
/purge	キャッシュを消す操作の口 (写真ではない)
/lookup	1 URL を指定して引く口 (`?url=` が要る)
/blocklist	1 ホストを指定して引く / 変える口 (`?host=` が要る)
/explain	1 相手を指定して組む口 (`?host=` / `?client=` が要る。中身は `/hosts` `/dns` `/recent` の組み直し)
/snapshot	自分自身
/snapshots	ディスクに残した過去のスナップショットの一覧 (スナップショットの中にスナップショットは入れない)
/snapshots/<date>	同上 (1 日ぶんの中身)
/readers	`/status` の末尾の `readers` に上位 20 が入る (T14.53)
/trace	`PROXY_TRACE_CLIENT` を設定したときだけ中身があり、**URL のパスが入る** (T14.27)。誰でも取れるスナップショットには入れない
/slo	`/history` の標本から判定し直せる (T14.50)
/daily	日ごとの要約はファイル (`~/.rust-http-proxy.daily.jsonl`) に永久に残る。スナップショットは「そのときの様子」を撮るもの (T14.20 の申し送り「`parts` に足す」は T28.28 で足さないと決めた: `collect-deployed.sh` が `-daily.json` を別に取り、スナップショットの 4 MiB の枠を食わないため。足すなら `scripts/anonymize-snapshot.py` の PART_ORDER と `snapshot-diff.py` も一緒に直す)
EOF
cut -f1 "$W/snap-skip" | LC_ALL=C sort -u >"$W/snap-skip-names"
LC_ALL=C sort -u "$W/ep-code" | comm -23 - "$W/snap-skip-names" >"$W/snap-want"

printf '[スナップショットの部] `/snapshot` の parts %s 部 = %s 口 / スナップショットに入るべき口 %s (除外 %s)\n' \
  "$(wc -l <"$W/parts-raw")" "$(wc -l <"$W/parts-ep")" "$(wc -l <"$W/snap-want")" "$(wc -l <"$W/snap-skip-names")"
diffset "[スナップショットの部]" "parts" "$W/parts-ep" "個票の口" "$W/snap-want"
sed 's/^/    除外: /;s/\t/ — /' "$W/snap-skip"

# --- [画面の関数] ---------------------------------------------------------
# `check-dashboard.js` は HTML の `<script>` から名前で関数を切り出して 1 つの object にする。
# 見るのは 3 つ: 載せた名前が HTML にあること、呼んでいる名前を載せてあること、
# 載せたのに誰も (テストも、切り出した他の関数も) 呼ばない名前が残っていないこと。
python3 - <<'PY' >"$W/api-out"
import re

src = ''.join(open(p, encoding='utf-8').read() for p in ['scripts/check-dashboard.js'] + sorted(__import__('glob').glob('scripts/check-dashboard/[0-9][0-9]-*.js')))
consts = dict(re.findall(r"const\s+(\w+)\s*=\s*\[([^\]]*)\];", src))
pages = {}


def body_of(js, name):
    """`function name(` から対応する `}` まで (check-dashboard.js の pick() と同じ切り方)。"""
    at = js.find('function ' + name + '(')
    if at < 0:
        return ''
    depth, i = 0, js.index('{', at)
    for j in range(i, len(js)):
        if js[j] == '{':
            depth += 1
        elif js[j] == '}':
            depth -= 1
            if depth == 0:
                return js[at:j + 1]
    return ''


total = 0
for m in re.finditer(
        r"const\s+(\w+)\s*=\s*pick\(\s*[^,]+,\s*(\[[^\]]*\]|\w+)\s*,\s*'([^']+)'", src):
    var, arr, html = m.groups()
    listed = re.findall(r"'([A-Za-z_]\w*)'", arr[1:-1] if arr.startswith('[') else consts.get(arr, ''))
    if html not in pages:
        page = open('crates/web/src/' + html, encoding='utf-8').read()
        pages[html] = re.search(r"<script>([\s\S]*?)</script>", page).group(1)
    js = pages[html]
    bodies = {n: body_of(js, n) for n in listed}
    called = set(re.findall(r"\b" + var + r"\.([A-Za-z_]\w*)", src))
    # 切り出した関数どうしの呼び出し (`timeline` の中の `num()` など) も「呼ばれている」
    inner = {o for n in listed for o in listed if o != n and re.search(r"\b" + o + r"\s*\(", bodies[n])}
    total += len(listed)
    print('    %s (%s): %d 個' % (var, html, len(listed)))
    for kind, names in (
            ('HTML に無い', [n for n in listed if not bodies[n]]),
            ('呼んでいるが載せていない', sorted(called - set(listed))),
            ('載せたが誰も呼ばない', sorted(set(listed) - called - inner))):
        if names:
            print('  NG [画面の関数]: %s の %s: %s' % (var, kind, ' '.join(names)))
print('TOTAL %d' % total)
PY
printf '[画面の関数] check-dashboard.js が切り出す %s 個\n' "$(sed -n 's/^TOTAL //p' "$W/api-out")"
grep -v '^TOTAL ' "$W/api-out"
grep -q '^  NG ' "$W/api-out" && NG=1

# --- [クレート] README の表 ---------------------------------------------------------
awk '/^\[package\]/{p=1;next} /^\[/{p=0} p && /^name = /{gsub(/name = "|"/,"");print}' \
  crates/*/Cargo.toml Cargo.toml | LC_ALL=C sort -u >"$W/crate-code"
sed -n '/^## クレート構成/,/^## /p' README.md |
  sed -n 's/^| `\([a-z0-9-]*\)` |.*/\1/p' | LC_ALL=C sort -u >"$W/crate-readme"
printf '[クレート] Cargo.toml %s 個 / README の表 %s 行\n' \
  "$(wc -l <"$W/crate-code")" "$(wc -l <"$W/crate-readme")"
diffset "[クレート]" "Cargo.toml" "$W/crate-code" "README の表" "$W/crate-readme"
# 表の前の文の「(N + 本体)」も表と合っていること (本体 = rust-http-proxy の 1 行を引く)
SAID=$(sed -n 's/.*分けてあります (\([0-9]*\) + 本体).*/\1/p' README.md)
HAVE=$(($(wc -l <"$W/crate-code") - 1))
if [ "$SAID" != "$HAVE" ]; then
  NG=1
  echo "  NG [クレート]: README の「($SAID + 本体)」が表の $HAVE 個と合わない"
fi

# --- [道具の実行ビット] 道具の置き方 ----------------------------------------------
# README が `scripts/<名前>.py` と書いているものは、**そのまま叩ける道具**であること
# (`scripts/snapshot-diff.py a.json b.json` のように打つ。T24.7)。README にあるのにファイルが
# 無いものも NG (名前を変えたのに文書を直し忘れた、がここで出る)。
# **叩かないものは下の除外表に理由つきで持つ** (書かずに外すと、次に足した道具が素通りする)。
cat >"$W/py-skip" <<'EOF'
proxydata.py	共通部品。他の道具が import する (単体では動かさない)
snapshot_criteria.py	判定の部。入口は `snapshot-diff.py` (単体では動かさない)
test_*.py	unittest が名前で読む (`python3 -m unittest discover -s scripts`)
EOF
# 同じ名前は説明の節と例の節の両方に出るので 1 つに畳む。
# README から分けた本文 (`docs/*.md`。T29.32) と仕様 (`SPECS.md`・`docs/specs/*.md`。T37.4) も同じ文書として読む
grep -ohE 'scripts/[A-Za-z0-9_.-]+\.py' README.md docs/*.md SPECS.md docs/specs/*.md | sed 's|^scripts/||' | LC_ALL=C sort -u >"$W/py-readme"
WANT=0
: >"$W/py-want"
while read -r name; do
  skip=0
  while IFS=$'\t' read -r pat _why; do
    # shellcheck disable=SC2254  # 除外表は名前の型 (`test_*.py`) のまま当てたい
    case "$name" in $pat) skip=1 ;; esac
  done <"$W/py-skip"
  if [ "$skip" = 0 ]; then
    echo "$name" >>"$W/py-want"
    WANT=$((WANT + 1))
  fi
done <"$W/py-readme"
printf '[道具の実行ビット] README の `scripts/*.py` の参照 %s 種類 / 直接叩く %s 件 (除外 %s)\n' \
  "$(wc -l <"$W/py-readme")" "$WANT" "$(wc -l <"$W/py-skip")"
sed 's/^/    除外: /;s/\t/ — /' "$W/py-skip"
while read -r name; do
  if [ ! -f "scripts/$name" ]; then
    NG=1
    echo "  NG [道具の実行ビット]: README にあるが scripts/$name が無い"
  elif [ ! -x "scripts/$name" ]; then
    NG=1
    echo "  NG [道具の実行ビット]: README の scripts/$name に実行ビットが無い (chmod +x scripts/$name)"
  fi
done <"$W/py-want"

# --- [台帳] (TASKS.md の未着手・docs/task-index.md の索引・tasks/TNN.md) ---------
# 済んだ Phase の本文を `docs/tasks/TNN.md` へ移したので (T24.9)、**移し忘れ・リンク切れ・番号の重複**を
# 見る (T24.10)。見る中身 (名前つきの小さな検査) は `scripts/check-ledger.py` の頭に書いてある (試験は
# `scripts/test_check_ledger.py`)。**`TODO.md`・`docs/*.md`・`docs/tasks/*.md` は読むだけで、1 文字も変えない。**
python3 scripts/check-ledger.py || NG=1

# --- [判定表の既定] (T28.23) -------------------------------------------------
# `collect-deployed.sh` の `CRITERIA` の既定と、README の「既定は phaseNN」の書き方がそろっているか。
# T27.0 で phase25 にしたのに README は 3 か所 phase24 のままだった (2026-10-25 の洗い出しで見つかった)
python3 - <<'CRITPY' || NG=1
import glob, re, sys
src = open('scripts/collect-deployed.sh', encoding='utf-8').read()
m = re.search(r'^CRITERIA=\$\{CRITERIA:-(phase\d+|T\d+)\}', src, re.M)
if not m:
    print("  NG [判定表の既定]: scripts/collect-deployed.sh に CRITERIA の既定が見つからない")
    sys.exit(1)
want = m.group(1)
# README から分けた本文 (`docs/*.md`。T29.32) と仕様 (`SPECS.md`・`docs/specs/*.md`。T37.4) も同じ文書として読む
readme = ''.join(open(f, encoding='utf-8').read()
                 for f in ['README.md', 'SPECS.md'] + sorted(glob.glob('docs/*.md')) + sorted(glob.glob('docs/specs/*.md')))
bad = sorted(set(x for x in re.findall(r'(?:collect-deployed\.sh`? の既定は\s*|判定表の既定は \*\*`CRITERIA=)(phase\d+|T\d+)', readme)
                 if x != want))
print("[判定表の既定] collect-deployed.sh は %s / README の「既定は」の書き方 %d か所"
      % (want, len(re.findall(r'(?:collect-deployed\.sh`? の既定は\s*|判定表の既定は \*\*`CRITERIA=)(?:phase\d+|T\d+)', readme))))
for x in bad:
    print("  NG [判定表の既定]: README に「既定は %s」と書いた所がある (collect-deployed.sh の既定は %s)" % (x, want))
sys.exit(1 if bad else 0)
CRITPY

# --- [-h の既定] (T28.23) ----------------------------------------------------
# `crates/base/src/cli.rs` の `-h` が括弧で書く既定 (`(5, 0 = unlimited)` の 5) と、仕様 S7 (`docs/specs/S7.md`。T37.4 で README から移した) の環境変数の表の
# 既定の欄がそろっているか。T23.3 で CONNECT の締め切りを 5 秒にしたのに `-h` は 10 のままだった
python3 - <<'HELPPY' || NG=1
import re, sys
cli = open('crates/base/src/cli.rs', encoding='utf-8').read()
readme = open('docs/specs/S7.md', encoding='utf-8').read()
table = dict(re.findall(r'^\| `((?:PROXY|SERVER)_[A-Z0-9_]+)` \| `([^`]*)` \|', readme, re.M))
pairs = re.findall(r'^\s+((?:PROXY|SERVER)_[A-Z0-9_]+)\s*\n?\s+[^\n(]*\((\d+)[,)]', cli, re.M)
ng = 0
for name, num in pairs:
    have = table.get(name)
    if have is not None and have.isdigit() and have != num:
        print("  NG [-h の既定]: `-h` の %s の既定が %s、docs/specs/S7.md の表は %s" % (name, num, have))
        ng = 1
print("[-h の既定] 数で書いた %d 個を docs/specs/S7.md の表と比べた" % len(pairs))
sys.exit(ng)
HELPPY

# --- [上の・下の] 「上の」「下の」の指す先 (T32.28) ------------------------------------------
# README・`docs/*.md`・仕様 (`SPECS.md`・`docs/specs/*.md`。T37.4) の「上の「X」」「下の「X」」が、**同じファイルの**見出し・太字 (`**…X…**`)・段落の頭 (`X…`) に
# 実在し、向きが合うか。README を `docs/` に分けたとき (T29.32) に指す先が別のファイルへ移って切れた所と、
# 下にあるのに「上の」と書いた所があった。別のファイルを指すときは「上の」ではなくリンクで書く。
# コードの囲みの中は見ない
python3 - <<'UPDOWNPY' || NG=1
import glob, re, sys
REF = re.compile(r"(上|下)の「(?:\*\*)?([^」]+?)(?:\*\*)?」")
ng = total = 0
for path in ['README.md', 'SPECS.md'] + sorted(glob.glob('docs/*.md')) + sorted(glob.glob('docs/specs/*.md')):
    lines = open(path, encoding='utf-8').read().split('\n')
    fence, body = False, []
    for i, line in enumerate(lines):
        if line.startswith('```'):
            fence = not fence
            continue
        if not fence:
            body.append((i, line))
    for i, line in body:
        for m in REF.finditer(line):
            total += 1
            way, name = m.group(1), m.group(2)
            key = re.sub(r"\]\(#[^)]*\)|\[|`|\*", "", name).split("…")[0].strip()
            hits = []
            for j, other in body:
                if j == i or not key:
                    continue
                plain = REF.sub("", other)          # ほかの「上の「X」」の中の X は指す先にしない
                text = plain.replace("`", "")
                head = re.match(r"^#{1,6} (.*)", text)
                bold = any(key in b for b in re.findall(r"\*\*(.+?)\*\*", text))
                lead = re.sub(r"^[\s>*-]*(?:\*\*)?", "", text).startswith(key)
                if (head and key in head.group(1)) or bold or lead:
                    hits.append(j)
            if not hits:
                print("  NG [上の・下の]: %s:%d の %sの「%s」の指す先が同じファイルに無い (別のファイルならリンクで書く)"
                      % (path, i + 1, way, name))
                ng = 1
            elif not any((j < i) if way == "上" else (j > i) for j in hits):
                print("  NG [上の・下の]: %s:%d の %sの「%s」は向きが逆 (%s 行目)"
                      % (path, i + 1, way, name, ",".join(str(j + 1) for j in hits[:3])))
                ng = 1
print("[上の・下の] README・docs/*.md・SPECS.md・docs/specs/*.md の %d か所を見た" % total)
sys.exit(ng)
UPDOWNPY

# --- [いまの数字の版] `docs/perf.md` の「いまの数字」の版 (T32.28) --------------------------------
# `docs/perf.md` の「**いまの数字は 日付、… に X.Y.Z をデプロイして …**」の版が、`docs/status.md` の
# 「## デプロイ先の現在地 (…)」の見出しの版と同じか。締めは現在地を直すが perf.md は 0.27.8 のまま 3 回残っていた
# (現在地は T37.5 で `TODO.md` の章から `docs/status.md` へ移した)
python3 - <<'NOWPY' || NG=1
import re, sys
perf = open('docs/perf.md', encoding='utf-8').read()
status = open('docs/status.md', encoding='utf-8').read()
m = re.search(r"\*\*いまの数字は [^*]*? (\d+\.\d+\.\d+) をデプロイして", perf)
h = re.search(r"^#{2,3} デプロイ先の現在地 \([^\n]*? (\d+\.\d+\.\d+) をデプロイして", status, re.M)
if not m or not h:
    print("  NG [いまの数字の版]: %s に版が見つからない" % ("docs/perf.md の「いまの数字は」" if not m else "docs/status.md の「デプロイ先の現在地」の見出し"))
    sys.exit(1)
print("[いまの数字の版] docs/perf.md %s / docs/status.md %s" % (m.group(1), h.group(1)))
if m.group(1) != h.group(1):
    print("  NG [いまの数字の版]: docs/perf.md の「いまの数字」が %s (docs/status.md は %s)。締めで表ごと書き直す" % (m.group(1), h.group(1)))
    sys.exit(1)
NOWPY

# --- [仕様に載っているか] (T38.5) ---------------------------------------------------
# コードの環境変数 ([環境変数] の `env-code`。除外表のものは除いたあと) と経路表のエンドポイント
# ([エンドポイント] の `ep-code`。別名は代表の綴りに寄せたあと) が、どれかの仕様に出てくるか。
# 意図して外すものは `scripts/check-spec-names.py` の除外表に理由つきで持つ
python3 scripts/check-spec-names.py "$W/env-code" "$W/ep-code" || NG=1

# --- [位置で指す識別] (T37.9) -------------------------------------------------------
# 利用者の指示 (2026-11-13)「タスクと仕様、それからドキュメントのみで表現しよう」で消した識別が戻っていないか。
# 指すのはタスク (`T37.9`)・仕様 (`S7`)・文書の名前 (中の場所は見出しの名前) だけ (`AGENTS.md` の「指し方」)。
# 済んだタスクの記録 (`docs/tasks/TNN.md`)・外の規格の節 (`RFC 9110 §7.6.3`)・凍結した判定表の文面・`TODO.md` の
# 古い章の対応表などは、`scripts/check-position-refs.py` の除外表に理由つきで持つ
python3 scripts/check-position-refs.py || NG=1

# --- [言葉の決まり] (T39.10) --------------------------------------------------------
# 「スナップショット」と書く (2026-11-12、利用者の指示。前の呼び方は `AGENTS.md` の「言葉の決まり」の表)。凍結した判定表の文面・`snapshot-diff.py` の
# 出力の文面と、それを確かめる試験の期待値は、`scripts/check-words.py` の除外表に理由つきで持つ
python3 scripts/check-words.py || NG=1

# --- [.rs 行数上限] (T46.30) --------------------------------------------------------
# `crates/`・`src/`・`tests/` 配下の `.rs` ファイルが 700 行を超えていないか (T45.75 の再肥大化防止)
python3 - <<'RSLINESPY' || NG=1
import os, sys

LIMIT = 700
over = []
total = 0
for root_dir in ("crates", "src", "tests"):
    if not os.path.isdir(root_dir):
        continue
    for dirpath, _, filenames in os.walk(root_dir):
        for fn in sorted(filenames):
            if not fn.endswith(".rs"):
                continue
            path = os.path.join(dirpath, fn)
            total += 1
            with open(path, encoding="utf-8") as fh:
                lines = sum(1 for _ in fh)
            if lines > LIMIT:
                over.append((path, lines))

print("[.rs 行数上限] crates/・src/・tests/ の .rs %d ファイルを見た (上限 %d 行)" % (total, LIMIT))
for path, lines in sorted(over):
    print("  NG [.rs 行数上限]: %s が %d 行 (上限 %d 行を超過)" % (path, lines, LIMIT))
sys.exit(1 if over else 0)
RSLINESPY

# --- [.rrd 版の印] (T46.30) ---------------------------------------------------------
# `crates/rrd` の MAGIC 定数 (`SHPRRD04`) と `SPECS.md`・`README.md` の記載を自動突合する
python3 - <<'RRDMAGICPY' || NG=1
import os, re, sys

magic = None
source_path = None
for cand in ("crates/rrd/src/rrd/codec.rs", "crates/rrd/src/rrd/mod.rs"):
    if not os.path.isfile(cand):
        continue
    text = open(cand, encoding="utf-8").read()
    m = re.search(r'const\s+MAGIC\s*:\s*&\[u8;\s*8\]\s*=\s*b"(SHPRRD\d\d)"', text)
    if m:
        magic = m.group(1)
        source_path = cand
        break

if not magic:
    print("  NG [.rrd 版の印]: crates/rrd/src/rrd/{codec,mod}.rs に MAGIC 定数が見つからない")
    sys.exit(1)

ver = int(magic[-2:])
print("[.rrd 版の印] %s の MAGIC は %s (版 %d)" % (source_path, magic, ver))
ng = 0
for doc in ("SPECS.md", "README.md"):
    body = open(doc, encoding="utf-8").read()
    if magic not in body:
        print("  NG [.rrd 版の印]: %s に %s の記載が無い" % (doc, magic))
        ng = 1
    for m in re.finditer(r"いまは[^。\n]*?(SHPRRD(\d\d))", body):
        if m.group(1) != magic:
            print("  NG [.rrd 版の印]: %s に古い版の記載 (%s; 正は %s)" % (doc, m.group(1), magic))
            ng = 1
    for m in re.finditer(r"いまは\*{0,2}版\s*(\d+)\*{0,2}", body):
        if int(m.group(1)) != ver:
            print("  NG [.rrd 版の印]: %s に古い版の記載 (版 %s; 正は 版 %d)" % (doc, m.group(1), ver))
            ng = 1
sys.exit(ng)
RRDMAGICPY

echo
if [ "$NG" = 0 ]; then
  echo "16 を突き合わせて 差分 0 件。"
  exit 0
fi
echo "差分あり。README / \`/\` の案内 / \`/snapshot\` / 環境変数の表 / 台帳 (\`docs/task-index.md\` と \`docs/tasks/\`) / 判定表の既定 / \`-h\` の既定 / 上の・下の / いまの数字 / 仕様に載っているか / 位置で指す識別 / 言葉の決まり / .rs 行数上限 / .rrd 版の印 を直すか、理由を除外表に書くこと。"
exit 1
