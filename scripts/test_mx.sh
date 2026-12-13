#!/bin/bash
# `scripts/mx` (機械のロック) のテスト (T17.15。7 は T18.3、8 は T29.31)。
#
# 見るのは 8 つ:
#   1. 終了コード      … 命令の終了コードをそのまま返す (引数なしは 2)
#   2. 残った子の片付け … 命令が終わったあと (正常終了) と、mx が TERM を受けたとき (143) に、
#                         命令が裏に残した子がグループごと止まる
#   3. 占有の待ち      … `MX_SLOTS=1` が走っている間は、`MX_SLOTS=1` も `MX_SLOTS=2` も待つ
#   4. 2 口の並列      … `MX_SLOTS=2` なら 2 本は同時に走り、3 本目は口が空くまで待つ
#   5. 他人のベンチ待ち … 命令の先頭が `target/release/rust-http-proxy` のプロセス (ここでは
#                         その名前で起動した `sleep` の偽物) が居なくなるまで待ってから走る
#   6. `MX_WAIT` で 75  … 待ちきれなければ命令を走らせずに 75 で抜ける
#   7. 起動の直後の TERM … 命令を起動した直後 (mx が `CHILD=$!` を実行する前) に TERM が届いても
#                         143 で抜け、命令もその子も残らない。起動の前後に時刻をずらした TERM でも同じ
#   8. 待つ相手の型    … `MX_OTHERS` の型に当たらないプロキシは待たず、無指定の型は
#                         `target/release/rust-http-proxy` を見る。`MX_IGNORE_OTHERS=1` なら型に当たるものも待たない
#
# **口のファイルは一時ディレクトリ** (`MX_DIR`) に置く。既定の `MX_DIR` は同じ機械で並列に
# 走っている本物の mx が使っているので、テストが触ると他人の口を取ってしまう。
# **待つ相手も自分の偽物だけ** (`MX_OTHERS` を一時ディレクトリの偽物の名前にする)。前は機械全体の
# `target/release/rust-http-proxy` を待ったので、本物のプロキシが 1 本動いているだけで項目ごとに
# `MX_WAIT` (180 秒) 待ち、`unittest discover` が 7 分半たっても終わらなかった (T29.31)。
# ただし 5・6・8 の偽物のベンチは機械全体の `pgrep` に見えるので、同じ機械の他人の mx も
# 数秒だけ待つ (偽物は数秒で止める)。
#
# 使い方: scripts/test_mx.sh [番号...]   (引数なしは全部。`scripts/test_mx.sh 7` は 7 だけ —
# 偽物のベンチを起動しないので、繰り返し回しても他人の mx を待たせない。
# `python3 -m unittest discover -s scripts` からも `scripts/test_mx.py` 経由で回る)。
# 全部通れば 0、1 つでも落ちれば 1 (番号が 1〜8 でなければ 2)。
set -u
cd "$(dirname "$0")/.." || exit 1
MX=$PWD/scripts/mx

# 回す項目 (引数なしは全部)
for a in "$@"; do
  case "$a" in
  [1-8]) ;;
  *)
    echo "usage: $0 [1-8]..." >&2
    exit 2
    ;;
  esac
done
ONLY=" $* "
want() {
  case "$ONLY" in "  " | *" $1 "*) return 0 ;; esac
  return 1
}

W=$(mktemp -d -t mx-test.XXXXXX) || exit 1
# 呼び出し元の設定を持ち込まない (既定の値を見るテストがある)
unset MX_SLOTS MX_WAIT MX_QUIET MX_IGNORE_OTHERS
# 待ちきれないときも長くは待たない (5・6 は自分で決める。180 秒の既定を踏まない保険。T29.31)
export MX_WAIT=20
# 口と他人のベンチは 0.1 秒ごとに見直させる (既定の 1 秒・2 秒の間隔を待つだけの時間を省く。T28.29)
export MX_POLL=0.1
export MX_DIR="$W/mx"
FAKE="$W/target/release/rust-http-proxy"
# 待つ相手は自分の偽物だけ (機械の本物のプロキシは数えない。T29.31)
export MX_OTHERS="^$FAKE( |\$)"

# 自分が起動したものだけを覚えておき、最後に止める
PIDS=()
# shellcheck disable=SC2317,SC2329  # trap から呼ぶ (shellcheck には呼び出しが見えない)
finish() {
  local p
  for p in "${PIDS[@]}"; do kill -KILL "$p" 2>/dev/null; done
  rm -rf "$W"
}
trap finish EXIT

NG=0
ok() { echo "  ok   $*"; }
ng() {
  echo "  NG   $*"
  NG=1
}

# ファイルができるまで待つ (最大 $2 秒)
wait_file() {
  local i
  for ((i = 0; i < $2 * 10; i++)); do
    [ -e "$1" ] && return 0
    sleep 0.1
  done
  return 1
}

# PID が居なくなるまで待つ (最大 $2 秒。0 なら今だけ見る)。ゾンビは `/proc/<pid>/stat` の 3 つめが Z
gone() {
  local i st
  for ((i = 0; i <= $2 * 10; i++)); do
    st=$(awk '{print $3}' "/proc/$1/stat" 2>/dev/null)
    if [ -z "$st" ] || [ "$st" = Z ]; then return 0; fi
    [ "$i" -lt $(($2 * 10)) ] && sleep 0.1
  done
  return 1
}

# 命令行に $1 を含むプロセスが居なくなるまで待つ (最大 $2 秒)。残っていればその PID を印字して 1。
# $1 は一時ディレクトリの中の名前なので、当たるのは自分が起動したものだけ
none_with() {
  local i p=
  for ((i = 0; i <= $2 * 10; i++)); do
    p=$(pgrep -f -- "$1" | tr '\n' ' ')
    [ -z "$p" ] && return 0
    [ "$i" -lt $(($2 * 10)) ] && sleep 0.1
  done
  echo "$p"
  return 1
}

# mx と同じ探し方で、偽物のベンチが見えるまで待つ (最大 $1 秒)
wait_fake_visible() {
  local i
  for ((i = 0; i < $1 * 10; i++)); do
    pgrep -f "^$FAKE( |\$)" >/dev/null && return 0
    sleep 0.1
  done
  return 1
}

if pgrep -f '^[^ ]*target/release/rust-http-proxy( |$)' >/dev/null; then
  echo "注意: 他人のベンチ (target/release/rust-http-proxy) が走っている (テストは MX_OTHERS で自分の偽物だけを待つ)" >&2
fi

# --- 1. 終了コード --------------------------------------------------------------
if want 1; then
  echo "1. 終了コード"
  "$MX" sh -c 'exit 7'
  rc=$?
  if [ "$rc" = 7 ]; then ok "命令の 7 をそのまま返す"; else ng "exit 7 が $rc になった"; fi
  "$MX" true
  rc=$?
  if [ "$rc" = 0 ]; then ok "命令の 0 をそのまま返す"; else ng "true が $rc になった"; fi
  "$MX" 2>/dev/null
  rc=$?
  if [ "$rc" = 2 ]; then ok "引数なしは 2"; else ng "引数なしが $rc になった"; fi
fi

# --- 2. 残った子の片付け --------------------------------------------------------
if want 2; then
  echo "2. 残った子の片付け"
  # 正常終了: 命令 (bash) は裏に sleep を残して先に終わる
  "$MX" bash -c 'sleep 300 & echo $! >"$1"' _ "$W/child1"
  rc=$?
  c1=$(cat "$W/child1" 2>/dev/null)
  PIDS+=("$c1")
  if [ "$rc" = 0 ] && [ -n "$c1" ] && gone "$c1" 5; then
    ok "正常終了のあと、裏に残った子 ($c1) が止まる"
  else
    ng "正常終了のあと、裏の子 ($c1) が残った (rc=$rc)"
  fi

  # TERM: 命令が子を待っている最中に mx を止める
  "$MX" bash -c 'sleep 300 & echo $! >"$1"; wait' _ "$W/child2" &
  m=$!
  PIDS+=("$m")
  if wait_file "$W/child2" 10; then
    c2=$(cat "$W/child2")
    PIDS+=("$c2")
    kill -TERM "$m"
    wait "$m"
    rc=$?
    if [ "$rc" = 143 ] && gone "$c2" 5; then
      ok "TERM で 143、裏の子 ($c2) も止まる"
    else
      ng "TERM のあと rc=$rc、裏の子 ($c2) は $(gone "$c2" 0 && echo 止まった || echo 残った)"
    fi
  else
    ng "TERM の試験の命令が起動しなかった"
  fi
fi

# --- 3. 占有の待ち --------------------------------------------------------------
if want 3; then
  echo "3. 占有の待ち (MX_SLOTS=1)"
  : >"$W/log3"
  # 固定の sleep ではなく合図ファイルで解放する (T44.10)
  MX_SLOTS=1 "$MX" bash -c 'echo A-start >>"$1"; for ((i = 0; i < 200; i++)); do [ -e "$2" ] && break; sleep 0.05; done; echo A-end >>"$1"' _ "$W/log3" "$W/release3" &
  a=$!
  PIDS+=("$a")
  for ((i = 0; i < 100; i++)); do
    grep -q A-start "$W/log3" && break
    sleep 0.05
  done
  MX_SLOTS=1 "$MX" bash -c 'echo B1 >>"$1"' _ "$W/log3" 2>"$W/err3b1" &
  b1=$!
  MX_SLOTS=2 "$MX" bash -c 'echo B2 >>"$1"' _ "$W/log3" 2>"$W/err3b2" &
  b2=$!
  PIDS+=("$b1" "$b2")
  for ((i = 0; i < 100; i++)); do
    grep -q '機械の占有を待っています' "$W/err3b1" 2>/dev/null &&
      grep -q '空いている口を待っています' "$W/err3b2" 2>/dev/null && break
    sleep 0.05
  done
  sleep 0.15
  touch "$W/release3"
  wait "$a" "$b1" "$b2"
  # A-start と A-end が続けて並び、B1 / B2 はそのあと (B1 と B2 の順は問わない)
  order=$(tr '\n' ' ' <"$W/log3")
  case "$order" in
  "A-start A-end B1 B2 " | "A-start A-end B2 B1 ")
    ok "占有の間は MX_SLOTS=1 も 2 も待ち、終わってから走る ($order)"
    ;;
  *) ng "走った順が違う: $order" ;;
  esac
  if grep -q '機械の占有を待っています' "$W/err3b1"; then
    ok "MX_SLOTS=1 の側は「占有を待っています」と言う"
  else
    ng "MX_SLOTS=1 の待ちの知らせが無い: $(cat "$W/err3b1")"
  fi
  if grep -q '空いている口を待っています' "$W/err3b2"; then
    ok "MX_SLOTS=2 の側は「空いている口を待っています」と言う"
  else
    ng "MX_SLOTS=2 の待ちの知らせが無い: $(cat "$W/err3b2")"
  fi
fi

# --- 4. 2 口の並列 --------------------------------------------------------------
if want 4; then
  echo "4. 2 口の並列 (MX_SLOTS=2)"
  # 2 本は相手が起動したのを見てから、release ができるまで口を持ち続ける
  hold='touch "$1"; for ((i = 0; i < 200; i++)); do [ -e "$2" ] && [ -e "$3" ] && exit 0; sleep 0.05; done; exit 1'
  MX_SLOTS=2 "$MX" bash -c "$hold" _ "$W/p4a" "$W/p4b" "$W/release4" &
  p4a=$!
  MX_SLOTS=2 "$MX" bash -c "$hold" _ "$W/p4b" "$W/p4a" "$W/release4" &
  p4b=$!
  PIDS+=("$p4a" "$p4b")
  if wait_file "$W/p4a" 10 && wait_file "$W/p4b" 10; then
    ok "2 本が同時に走っている"
    MX_SLOTS=2 "$MX" touch "$W/p4c" 2>"$W/err4c" &
    p4c=$!
    PIDS+=("$p4c")
    # 3 本目が口を全部試して「待っています」と言ってから、さらに数回 (0.1 秒ごと) 見直す間も走らない
    # (前は決め打ちで 1.5 秒寝ていた。T28.29)
    for ((i = 0; i < 100; i++)); do
      grep -q '空いている口を待っています' "$W/err4c" 2>/dev/null && break
      sleep 0.05
    done
    sleep 0.2
    if ! grep -q '空いている口を待っています' "$W/err4c" 2>/dev/null; then
      ng "3 本目が「空いている口を待っています」と言わない: $(cat "$W/err4c")"
    fi
    if [ -e "$W/p4c" ]; then
      ng "口が 2 つとも埋まっているのに 3 本目が走った"
    else
      ok "3 本目は口が空くのを待つ"
    fi
    touch "$W/release4"
    wait "$p4c"
    rc=$?
    if [ "$rc" = 0 ] && [ -e "$W/p4c" ]; then
      ok "口が空いたら 3 本目が走る"
    else
      ng "3 本目が走らなかった (rc=$rc)"
    fi
  else
    touch "$W/release4"
    ng "2 本が同時に走らなかった"
  fi
  wait "$p4a"
  ra=$?
  wait "$p4b"
  rb=$?
  if [ "$ra" != 0 ] || [ "$rb" != 0 ]; then
    ng "並列の 2 本の終了コードが 0 でない ($ra, $rb)"
  fi
fi

# --- 5. 他人のベンチ待ち --------------------------------------------------------
if want 5; then
  echo "5. 他人のベンチ待ち"
  # 命令の先頭 (argv[0]) だけを target/release/rust-http-proxy にした sleep を偽物にする
  # (sleep へのシンボリックリンクは、uutils の coreutils が argv[0] の名前で断るので使わない)
  # 固定の sleep 3 ではなく、待ちに入ったことを確認してから偽物を止める (T44.10)
  (exec -a "$FAKE" sleep 10) &
  f=$!
  PIDS+=("$f")
  if wait_fake_visible 5; then
    t0=$(date +%s%N)
    MX_WAIT=30 "$MX" bash -c 'echo ran >"$1"' _ "$W/ran5" 2>"$W/err5" &
    m5=$!
    PIDS+=("$m5")
    for ((i = 0; i < 100; i++)); do
      grep -q '他人のベンチ' "$W/err5" 2>/dev/null && break
      sleep 0.05
    done
    sleep 0.2
    early=0
    [ -e "$W/ran5" ] && early=1
    kill -KILL "$f" 2>/dev/null
    wait "$f" 2>/dev/null
    wait "$m5"
    rc=$?
    ms=$((($(date +%s%N) - t0) / 1000000))
    if [ "$rc" = 0 ] && [ "$early" = 0 ] && [ -e "$W/ran5" ] && gone "$f" 0 && [ "$ms" -ge 150 ]; then
      ok "偽物のベンチが終わるのを待ってから走る (${ms} ms 待った)"
    else
      ng "他人のベンチを待たなかった (rc=$rc、early=$early、${ms} ms)"
    fi
    if grep -q '他人のベンチ' "$W/err5"; then
      ok "「他人のベンチ … を待っています」と言う"
    else
      ng "他人のベンチの知らせが無い: $(cat "$W/err5")"
    fi
  else
    ng "偽物のベンチが pgrep に見えない"
  fi
  kill -KILL "$f" 2>/dev/null
  wait "$f" 2>/dev/null
fi

# --- 6. MX_WAIT で 75 -----------------------------------------------------------
if want 6; then
  echo "6. MX_WAIT で 75"
  (exec -a "$FAKE" sleep 30) &
  f=$!
  PIDS+=("$f")
  if wait_fake_visible 5; then
    # MX_POLL=0.1 のまま MX_WAIT=1 で 75 になるのを待つ (既定 2 秒の見直し待ちを省く。T44.10)
    MX_WAIT=1 "$MX" touch "$W/ran6" 2>"$W/err6"
    rc=$?
    # 偽物はすぐ止める (同じ機械の他人の mx も待たせているので)
    kill -KILL "$f" 2>/dev/null
    wait "$f" 2>/dev/null
    if [ "$rc" = 75 ] && [ ! -e "$W/ran6" ]; then
      ok "MX_WAIT=1 秒で待ちきれず、命令を走らせずに 75"
    else
      ng "MX_WAIT を過ぎても 75 にならない (rc=$rc、命令は $([ -e "$W/ran6" ] && echo 走った || echo 走らなかった))"
    fi
    if grep -q '1 秒待っても終わらなかった' "$W/err6"; then
      ok "待ちきれなかったことを言う"
    else
      ng "待ちきれなかった知らせが無い: $(cat "$W/err6")"
    fi
  else
    kill -KILL "$f" 2>/dev/null
    ng "偽物のベンチが pgrep に見えない"
  fi
fi

# --- 7. 起動の直後の TERM -------------------------------------------------------
if want 7; then
  echo "7. 起動の直後の TERM"
  # 命令は裏に sleep を残して待つ。命令行にも裏の sleep の名前にも目印 ($1) が入るので、
  # 残ったものは `none_with` で見つかる (命令がファイルを書く前に止まっても分かる)
  cmd7='(exec -a "$1.sleep" sleep 300) & echo $! >"$1"; wait'

  # (a) mx が命令を起動した直後、`CHILD=$!` を実行する直前に mx 自身へ TERM を送る。
  # 時刻では狙えない隙間 (数十 µs) なので、`BASH_ENV` で mx に DEBUG の trap を仕込み、
  # その行に来たところで送る (mx の `CHILD=$!` の行が目印。当たらなければ NG にする)
  printf '%s\n' 'unset BASH_ENV' \
    'trap '\''if [ "$BASH_COMMAND" = "CHILD=\$!" ] && [ ! -e "$MX_TEST_HOOK" ]; then : >"$MX_TEST_HOOK"; kill -TERM $$; fi'\'' DEBUG' \
    >"$W/hook7"
  mark="$W/term7a"
  BASH_ENV="$W/hook7" MX_TEST_HOOK="$mark.fired" "$MX" bash -c "$cmd7" _ "$mark" &
  m=$!
  PIDS+=("$m")
  wait "$m" 2>/dev/null
  rc=$?
  if [ ! -e "$mark.fired" ]; then
    ng "目印 (mx の \`CHILD=\$!\` の行) に当たらなかった (rc=$rc)。mx の文面が変わった?"
  elif [ "$rc" != 143 ]; then
    ng "起動の直後の TERM で rc=$rc (143 のはず)"
  elif left=$(none_with "$mark" 5); then
    ok "起動の直後 (CHILD=\$! の前) の TERM で 143、命令も子も残らない"
  else
    ng "起動の直後の TERM のあと、命令が残った: $left"
    # shellcheck disable=SC2206  # PID の並びを語に割る
    PIDS+=($left)
  fi

  # (b) 同じ TERM を、子がまだ `setsid` を呼んでいない (プロセスグループが無い) うちに受ける。
  # 普段は 1 ms ほどの隙間で、mx の 0.2 秒あとの KILL が拾う。負荷で `setsid` が遅れた形を、
  # 0.5 秒寝てから本物に渡す偽物の `setsid` を PATH の先頭に置いて作る (mx は PID に送って止める)
  real_setsid=$(command -v setsid)
  mkdir -p "$W/bin"
  printf '%s\n' '#!/bin/bash' 'sleep 0.3' "exec $real_setsid \"\$@\"" >"$W/bin/setsid"
  chmod +x "$W/bin/setsid"
  mark="$W/term7b"
  PATH="$W/bin:$PATH" BASH_ENV="$W/hook7" MX_TEST_HOOK="$mark.fired" "$MX" bash -c "$cmd7" _ "$mark" &
  m=$!
  PIDS+=("$m")
  wait "$m" 2>/dev/null
  rc=$?
  # 残っていれば偽物の `setsid` が 0.3 秒後に命令を起動するので、それより長く置いてから見る
  sleep 0.4
  left=$(none_with "$mark" 0)
  if [ ! -e "$mark.fired" ]; then
    ng "目印 (mx の \`CHILD=\$!\` の行) に当たらなかった (rc=$rc)。mx の文面が変わった?"
  elif [ "$rc" = 143 ] && [ ! -e "$mark" ] && [ -z "$left" ]; then
    ok "setsid の前に TERM を受けても 143、命令は起動せず何も残らない"
  else
    ng "setsid の前の TERM のあと rc=$rc、命令は $([ -e "$mark" ] && echo 走った || echo 走らなかった)、残り: ${left:-なし}"
  fi
  # shellcheck disable=SC2206  # PID の並びを語に割る
  PIDS+=($left)

  # (c) 外から、起動の前後に時刻をずらして TERM を送る (0〜90 ms。口を取る前・他人のベンチを
  # 数えている最中・起動の前後のどこに当たっても、143 で抜けて何も残らない)
  bad=
  for d in 00 01 02 03 04 05 06 07 08 09; do
    mark="$W/term7c.$d"
    "$MX" bash -c "$cmd7" _ "$mark" &
    m=$!
    PIDS+=("$m")
    sleep "0.$d"
    kill -TERM "$m"
    wait "$m" 2>/dev/null
    rc=$?
    if [ "$rc" != 143 ]; then
      bad="$bad ${d#0}0ms:rc=$rc"
    elif ! left=$(none_with "$mark" 5); then
      bad="$bad ${d#0}0ms:残った($left)"
      # shellcheck disable=SC2206  # PID の並びを語に割る
      PIDS+=($left)
    fi
  done
  if [ -z "$bad" ]; then
    ok "時刻をずらした TERM (0〜90 ms、10 回) でも 143、何も残らない"
  else
    ng "時刻をずらした TERM で:$bad"
  fi
fi

# --- 8. 待つ相手の型 -----------------------------------------------------------
if want 8; then
  echo "8. 待つ相手の型 (MX_OTHERS / MX_IGNORE_OTHERS)"
  # 型 (自分の偽物 $FAKE) に当たらない別の場所の「プロキシ」。無指定の型には当たる
  OTHER="$W/elsewhere/target/release/rust-http-proxy"
  (exec -a "$OTHER" sleep 10) &
  f=$!
  PIDS+=("$f")
  for ((i = 0; i < 50; i++)); do
    pgrep -f "^$OTHER( |\$)" >/dev/null && break
    sleep 0.1
  done
  # (a) 型に当たらないので待たない
  t0=$(date +%s%N)
  "$MX" touch "$W/ran8a" 2>"$W/err8a"
  rc=$?
  ms=$((($(date +%s%N) - t0) / 1000000))
  if [ "$rc" = 0 ] && [ -e "$W/ran8a" ] && [ "$ms" -lt 1000 ] && ! grep -q '他人のベンチ' "$W/err8a"; then
    ok "MX_OTHERS の型に当たらないプロキシは待たない (${ms} ms)"
  else
    ng "型に当たらないプロキシを待った (rc=$rc、${ms} ms): $(cat "$W/err8a")"
  fi
  # (b) 無指定の型 (target/release/rust-http-proxy) には当たる。待ちきれず 75
  MX_OTHERS='' MX_WAIT=1 "$MX" touch "$W/ran8b" 2>"$W/err8b"
  rc=$?
  if [ "$rc" = 75 ] && [ ! -e "$W/ran8b" ]; then
    ok "無指定の型は target/release/rust-http-proxy を待つ (MX_WAIT=1 で 75)"
  else
    ng "無指定の型が別の場所のプロキシを見ない (rc=$rc)"
  fi
  kill -KILL "$f" 2>/dev/null
  wait "$f" 2>/dev/null
  # (c) MX_IGNORE_OTHERS=1 なら型に当たる偽物も待たない
  (exec -a "$FAKE" sleep 10) &
  f=$!
  PIDS+=("$f")
  if wait_fake_visible 5; then
    t0=$(date +%s%N)
    MX_IGNORE_OTHERS=1 "$MX" touch "$W/ran8c" 2>"$W/err8c"
    rc=$?
    ms=$((($(date +%s%N) - t0) / 1000000))
    if [ "$rc" = 0 ] && [ -e "$W/ran8c" ] && [ "$ms" -lt 1000 ]; then
      ok "MX_IGNORE_OTHERS=1 なら型に当たる偽物も待たない (${ms} ms)"
    else
      ng "MX_IGNORE_OTHERS=1 でも待った (rc=$rc、${ms} ms): $(cat "$W/err8c")"
    fi
  else
    ng "偽物のベンチが pgrep に見えない"
  fi
  kill -KILL "$f" 2>/dev/null
  wait "$f" 2>/dev/null
fi

if [ "$NG" = 0 ]; then
  echo "test_mx: all ok"
else
  echo "test_mx: FAILED"
fi
exit "$NG"
