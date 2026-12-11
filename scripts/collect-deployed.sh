#!/bin/bash
# デプロイ先の様子を **1 回で取って 1 枚に読む** (TODO.md T14.4)。
#
# `/snapshot` (T14.4) を保存し、前回のスナップショットとの差分 (`snapshot-diff.py` と `status-diff.py`)、
# ダッシュボードの読み方の確認 (`check-dashboard.js`)、手元から見た待ち (`probe-deployed.sh`) を
# 続けて回して、**Markdown 1 枚**を標準出力に出す。T14.0 で 17 本の URL を手で叩いていた作業の代わり。
# **前回のスナップショットがあれば `snapshot-diff.py` (T14.17) を呼ぶ** (再起動で切った平常時の前後・ホスト別・
# 接続元別・名前解決・エラー・バースト)。**完了の定義に対する判定表は要約のいちばん最後**に置く。
# 判定表の相手は既定では前回のスナップショットで、`BEFORE=<再デプロイ直前のスナップショット>` を渡すとそちらになる (T18.2)。
#
# 使い方:
#   scripts/collect-deployed.sh HOST:PORT [DIR]
#     例: scripts/collect-deployed.sh tokyo.sorahost.net:60357
#         scripts/collect-deployed.sh 127.0.0.1:8080 /tmp/snaps      # 手元のプロキシで試す
#   保存先の既定はリポジトリの `status/` (`<UTC 時刻>-snapshot.json`、秒まで)。
#   同じ時刻の名前で、要約 (`-collect.md`)・道具の文句 (`-collect.err`、空なら残さない)・スナップショットに入らない口
#   (`-daily.json` `-healthz.json` `-slo.json` `-config.json` `-profile_res_60.json`) も隣に置く。
#   `-profile_res_60.json` は 1 枚 (256 KiB) で切れるので、`--full` が無くても `offset=` で追って
#   24 時間ぶんを 1 つに繋ぐ (T17.0b。`samples` を連結して `truncated` は `false`)。
#   **スナップショットの `recent` と `hosts` も、切れていれば既定で `offset=` で追ってスナップショットの同じ部に繋ぐ** (T22.5。
#   T27.1 から `dns` と `profile` も。形は `/snapshot` のまま。上限は部ごとに `MAX_PAGES` 枚、続きを引く時間の合計 `FOLLOW_SECS` 秒で、
#   越えたら止めて要約に書く)。`FULL=0` か `--no-follow` で T22.5 より前のとおり追わない。
#   **`status/` は .gitignore 済みでコミットしない** (個票には接続元 IP と宛先ホストが並ぶため)。
#   テストへ持ち込めるように、**匿名化した写し** (`-snapshot.anon.json`、`-daily.anon.json`、
#   `-profile_res_60.anon.json`) も隣に置く (T17.16。`anonymize-snapshot.py --side` で同じ表を使う)。
#   `$HOME` には書かない (2026-09-26、利用者の決定。前の既定は ~/rust-http-proxy-status/)。
#
#   scripts/collect-deployed.sh --from-server HOST:PORT [DIR]
#     プロキシ自身が 1 日 1 回書いている日次の snapshot (T14.34) のうち、**手元に無い日付だけ**を
#     `/snapshots` の一覧から取り寄せる (取りに行くのは `/snapshots/<date>` で、中身は
#     `/snapshot` そのもの)。名前は今の流儀に合わせて `<日付>T000000Z-snapshot.json`
#     (日付は**その 1 日を写したもの**。実際に撮られたのは翌日 00:00 UTC の直後)。
#     回し忘れた日の個票がこれで埋まる。
#     **起動と停止の 1 枚** (T28.20。プロキシが停止シグナルで状態ファイルを書く前と、起動から 60 秒で
#     残す `<UTC 時刻>-shutdown` / `-start`。一覧の `moments`) も手元に無いものだけ取り寄せて
#     `<UTC 時刻>-shutdown-snapshot.json` / `-start-snapshot.json` に置き、**最後の停止とその後の
#     最初の起動**を `BEFORE=… ZERO=…` の形で 1 行出す (締めの「前」と「0 時間」にそのまま渡せる)。
#     停止の 1 枚の隣の `/profile?res=60` (T40.0。`moments` の種類 `shutdown-profile`) も手元に無ければ取り寄せて
#     `<UTC 時刻>-shutdown-profile_res_60.json` に置き、「前」に合わせる `--profile-before` の選び方を 1 行出す
#     (停止の隣のものが 12 時間以上あればそれ、無ければ手元の前の版の 12 時間以上の `-profile_res_60.json`。
#     `PROFILE_BEFORE` で手で渡されていれば、それを使うと書く。T40.1)。
#     T29.26 から**版で選ぶ**: 前 = いまの版と系列 (`0.<Phase>`) の違う版の最後の停止 (同じ系列の途中の
#     デプロイは飛ばす)、0 時間 = その後のいまの版の最初の起動。候補は全部、選んだ / 外した理由つきで並べる。
#
#   scripts/collect-deployed.sh --closeout HOST:PORT [DIR]
#     締めを 1 コマンドで (T29.26): `--from-server` で取り寄せ → 上の決まりで「前」と「0 時間」を選ぶ →
#     それを `BEFORE` / `ZERO` にして普段の 1 回 (本番) → 要約の頭に**前提の 1 行** (版・ビルド・起動時刻・
#     `boot.id`・前の版の停止時刻・窓の途中の起動 (ホストの再起動かプロセスだけか)・後の期間の始まり。T39.7)
#     と取り寄せ・選択の箇条。`BEFORE` / `ZERO` / `PROFILE_BEFORE` を渡せばそちらを使う。
#
#   scripts/collect-deployed.sh --full HOST:PORT [DIR]
#     スナップショットで `truncated` が立った部 (`recent` / `hosts` / `profile`) の**続き**を `offset=` で
#     追って `<UTC 時刻>-page<何枚目>-<部>.json` に落とす (T15.0)。スナップショット 1 枚には `/recent` は
#     2,000 件中 615 件、`/hosts` は 1,000 件中 639 件、`/profile?res=5` は 720 標本中 456 (T15.0 の実測) しか
#     入らないので、全部を残したい日だけ付ける。`recent` と `hosts` は T22.5 から、`profile` は T27.1 から
#     既定でスナップショットに繋ぐので、別ファイルに落ちるのはそのあとも切れている部だけ (上限で止めた残り)。
#     `--full --no-follow` で T22.5 より前の `--full` (3 つとも別ファイル) になる。
#     `snapshot-summary.py` に渡すスナップショットの形は変わらない (落とすのは別ファイル)。
#     **名前が `page<N>-<部>` の順なのはわざと**: `<部>-<N>` にすると
#     `snapshot-diff.py --from-files` と `anonymize-snapshot.py` の `classify()` が
#     「`<UTC 時刻>-` の後ろが部の名前で始まれば 1 口 1 ファイル」と見分けるので、
#     続きの 1 枚を部そのものと取り違える (`page2-hosts.json` はどちらも読み飛ばす)。
#     `--from-server` とは併用できない (あちらは保存済みのスナップショットを取り寄せるだけ)。
#
# 環境変数:
#   VIA (無指定)        … デプロイ先への curl を全部 `-x "$VIA" -p` (CONNECT のトンネル) で通す (T27.2)。
#                         クラウドのセッションのエージェントのプロキシは平文の HTTP を通さず CONNECT だけを
#                         通すので、`VIA=$HTTPS_PROXY` で回す。**`VIA` があるときの `PROBE` の既定は 0**
#                         (探りはデプロイ先をプロキシとして使う要求で、トンネルの中では測れない)
#   PROBE (既定 1)      … 0 で `probe-deployed.sh` を飛ばす (デプロイ先へ本物の要求を
#                         15 本送るので、何度も回すときは 0 にする)
#   DASHBOARD (既定 1)  … 0 で `check-dashboard.js` を飛ばす (Node が無ければ自動で飛ばす)
#   DIFF (既定 1)       … 0 で前回との差分を飛ばす
#   CRITERIA (既定 T43) … 判定表に使う完了の定義 (`T41` `T40` `T39` `T38` `T37` `T36` `T35` `phase30` `phase29` `phase28` `phase27` `phase26` `phase25` `phase24` `phase23` `phase22` `phase21` `phase20` `phase18` `phase17`
#                         `phase15` `phase14` も残してある)。phase20 は phase18 の物差しを直したもの (T20.1)、
#                         phase21 は phase20 のミス・conn 役・IPv6 の探りの 3 行の読み方を直したもの (T21.2)、
#                         phase22 は phase21 の 10 行 + 22a の 4 行で、平常時を「300 本と期間の中央値の
#                         3 倍の大きい方」未満で切るもの (T22.1)、phase23 は phase22 の 14 行のうち接続の
#                         エラーの行を「名前解決に成功した試行あたり」(`/recent` から `dns` の失敗を外した
#                         分母) に差し替え、heap の行に `/events` の `start` の時刻を添え、無言の再起動の
#                         行を足した 16 行 (T23.1)、phase24 は phase23 の 16 行を持ち越し、heap の行を
#                         「起動から 60 秒の基準 (`/status` の `memory.baseline`) からの増え」に、無言の
#                         再起動の行を「こちらが原因 (同じ `boot` のまま起動し直した回) が 0 回」に
#                         読み替えたもの (T24.2)、phase25 は phase24 の 17 行を持ち越し、接続のエラーの行に
#                         試行 1,000 本の下限、引き直しの行を「1 名前あたり」、無言の再起動の行を「前のスナップショットより
#                         後の `start` だけ」に読み替えたもの (T27.0)、phase26 は phase25 の 17 行に、T28.99 で
#                         手で読んだ 408・`/log` の error・`/errors` の `local`・3 秒で切った確立・
#                         `rejected_requests` と、T29.99 の RSS・CPU・`/log` の 502 の 9 行を足したもの (T29.10)、
#                         phase27 は phase26 の 26 行のうち接続のエラーの行の下限を分母 (名前解決に成功した試行) に
#                         掛け、RSS の行を「前の版より下がる」に読み替えたもの (T30.0・T30.1)、
#                         phase28 は phase27 の 26 行のうち cgroup の CPU を要求 1 本あたりに、RSS の行を
#                         「`malloc_trim` が毎時動いて返している」に読み替えたもの (T31.0・T31.1)、
#                         phase29 は phase28 の 26 行のうち 5 行 (`conn` 役の CPU・裏の役割・cgroup の CPU・
#                         接続のエラー・`dns_slow`) を名前解決の失敗の割合で動かない形にしたもの (T32.16・
#                         T32.29・T32.30)、
#                         phase30 は phase29 の 26 行のうち `dns_slow` の行を「立った窓の成功したミスの平均が
#                         前の版の 1.5 倍未満」に (T33.1)、1 名前あたりの引き直しの行を「答えのある名前 1 つ
#                         あたり (`/dns` の一覧が切れていれば合計)」に読み替えたもの (T33.2)、
#                         T35 は phase30 の 26 行のうち `/events` の anomaly の行を要約と同じ関数で数え (T35.9)、
#                         heap の行をキャッシュの持ち物 (本文の確保の端数と索引) を引いた残りで読むもの (T35.11)、
#                         T36 は T35 の 26 行のうち heap の行を、キャッシュに加えて名前解決の表の持ち物
#                         (`dns.entries` × 1 名前あたりの大きさ) も引いた残りで読み (T36.1)、接続のエラーの行に
#                         下限 0.001、`dns_slow` の行に前が 0 件のときの絶対値の閾 500 ms を置き (T36.3)、
#                         CPU の 2 行を機械の速さの物差し (`history` 役の us/秒) で割ってから比べ、物差しの
#                         前後の比を表示だけの 27 行目に出したもの (T36.2)、
#                         T37 は T36 の 27 行のうち `dns_slow` の行を、前の版との比ではなくいつも絶対値の
#                         500 ms 未満で読むもの (T37.1)、
#                         T38 は T37 の 27 行のうち `conn` 役の CPU の行を、要求の量 (名前解決に成功した要求/時) が
#                         前の版の 0.8〜1.25 倍の外なら判定できずにし (T38.0)、接続のエラーの行から窓の中で
#                         1 本も確立できなかった宛先を外したもの (T38.1)、
#                         T39 は T38 の 27 行のうち `conn` 役の CPU の行を、名前解決に成功した要求と中継の時間で
#                         前と後の値段を決め、互いの仕事を値付けし合った比で読むもの (T39.9)、
#                         T40 は T39 の 27 行のうち `conn` 役の CPU を値付けし合う行に、同じ版の日ごとのぶれの帯を
#                         入れ (値付けし合った比が前の版の 1.1 倍未満なら満たした、1.1 倍以上 1.3 倍以下なら
#                         判定できず、1.3 倍を越えたら届かず。T40.4)、同じ行を、前か後の `/profile?res=60` の窓を
#                         同じスナップショットの `/history` が覆っていなければ判定できずにし (T40.5)、裏の引き直しの
#                         行を、答えのある名前 1 つあたりではなく合計 (回/時) で前の期間と比べるもの (T40.5。
#                         前か後を割った時間が 3 時間に満たなければ判定できず。T40.7)、
#                         T41 は T40 の 27 行のうち暇なときの費用の行を、時間で決まる裏の役割 (`history`・`persist`・
#                         `cache-probe`・`other`) の CPU だけを物差しで割って前の版と比べ (量で動く分は表示だけ。T41.0)、
#                         接続のエラーの行を、前に一度でもつながった相手への失敗だけで読むもの (T41.1)、
#                         T43 は T41 の 27 行のうち `conn` 役の CPU の行を、`/profile?res=60` の `conn_split` で値段を
#                         直に出して (要求 1 本・中継 1 秒・空き 1 秒。回帰は使わない) 値付けし合った比で読むもの
#                         (前か後が schedstat の `conn_split` でなければ判定できず。T43.2)。
#                         `off` で判定表を出さない
#   BEFORE (無指定)     … **判定表の相手**にするスナップショット (再デプロイの直前に撮った「前」。T18.2)。
#                         無ければ今までどおり直前の 1 枚 (再デプロイのあとは 0 時間のスナップショットになるので、
#                         T17.99 では手で `snapshot-diff.py` を回した)。隣に同じ時刻の
#                         `-profile_res_60.json` があれば `--profile-before` で渡す。
#                         「2. 前回との差分」とホスト別の相手は変わらない (直前の 1 枚のまま)
#   ZERO (無指定)       … 0 時間のスナップショット (再デプロイの直後に撮った 1 枚)。`snapshot-diff.py --zero` に
#                         渡す (phase25 / phase24 / phase22 / phase21 / phase20 / phase18 の `heap_used + mmap` の増えの行と、
#                         phase22 / phase21 の IPv6 の探りの行。phase24 は `memory.baseline` が無いスナップショットのときだけ
#                         こちらで読む。無ければ「判定できず」)。
#   PROFILE_BEFORE (無指定) … 「前」の `/profile?res=60` を**手で渡す** (T40.1)。`--closeout` でも普段の 1 回でも、
#                         判定表の `--profile-before` にこれを使い (`BEFORE` の隣のものや、道具が停止の隣・手元の
#                         `status/` から選ぶものより先)、要約の頭の箇条に「手で渡された」と長さ・標本の時刻の端を書く。
#                         手元の `status/` の写しはコンテナが入れ替わると消えるので、前の版の 12 時間以上の
#                         `/profile?res=60` を別の置き場 (`scripts/testdata/` に入れた匿名の写しなど) から渡すのに使う。
#                         ファイルが無い・JSON として読めない・`/profile` の応答の形でない・標本が無いときは、要約の頭と
#                         標準エラーで知らせて、渡されなかったときと同じに選ぶ (黙って無視しない)。
#                         **渡した `/profile?res=60` の窓を、判定表の相手のスナップショット (`BEFORE`。`--closeout` では
#                         前の版の停止の 1 枚) の `/history` が覆っていなければ、判定表 T40・T41・T43 の `conn` 役の CPU を値付けし合う
#                         行は判定できずになる** (T40.5。相手より後に取ったものや別の日のものは覆われない。相手より前に
#                         取ったものは、30 日ぶんある `/history?res=3600` が覆う)
#                         BEFORE も ZERO も PROFILE_BEFORE も、相対パスはリポジトリの根から (`DIR` と同じ)
#   MAX_TIME (既定 30)  … `/snapshot` を取る上限 (秒)。8 MiB まであるので長めに (T39.8・T43.1)
#   MAX_PAGES (既定 8)  … `--full` が 1 つの部について追う続きの枚数の上限。`/profile?res=60` と
#                         既定で追う `recent`・`hosts`・`dns`・`profile` を繋ぐ枚数の上限 (1 枚目を含む) にも使う
#                         (2,000 件の `recent` は 1 枚 576 件の今の tokyo で 4 枚)
#   FOLLOW_SECS (既定 60) … 既定で追う `recent`・`hosts`・`dns`・`profile` の続きを引く時間の合計の上限 (秒)。
#                         越えたら次の 1 枚を引かずに止める (T22.5)
#   FULL (無指定)       … `0` で `--no-follow` と同じ (切れた部をどれも追わない)、`1` で `--full` と同じ
#   AAAA (無指定)       … `status-diff.py --aaaa FILE` に渡す表 (数字を残すときは固定する。`docs/measuring.md`)
#   ANON (既定 1)       … 0 で匿名化した写し (`<時刻>-snapshot.anon.json` ほか) を置かない
#
# 出口: スナップショットが取れなければ 1 (それ以外は、途中の道具が失敗しても 1 枚は出す)。
set -u
# 要約をファイルにも残すため、自分をもう 1 回呼ぶ (下の「1. 取る」の手前)。`cd` の前に絶対パスにしておく
SELF="$(cd "$(dirname "$0")" && pwd)/$(basename "$0")"
ORIG_ARGS=("$@")
cd "$(dirname "$0")/.." || exit 1
FROM_SERVER=0
CLOSEOUT=0
# 切れた部の追い方は 3 段 (T22.5): `FOLLOW=1` (既定) は `recent`・`hosts`・`dns`・`profile` を追ってスナップショットに繋ぐ、
# `FULL=1` (`--full`) はそのうえで残りの部 (`profile` ほか) も別ファイルに落とす、
# `FULL=0` (`--no-follow`) は T22.5 より前の既定 (どれも追わない) に戻す
FOLLOW=1
FULL_ENV=${FULL:-}
FULL=0
case "$FULL_ENV" in
  0) FOLLOW=0 ;;
  1) FULL=1 ;;
esac
while :; do
  case "${1:-}" in
    --from-server)
      FROM_SERVER=1
      shift
      ;;
    --closeout)
      CLOSEOUT=1
      shift
      ;;
    --full)
      FULL=1
      shift
      ;;
    --no-follow)
      FOLLOW=0
      shift
      ;;
    *) break ;;
  esac
done
PROXY=${1:-}
if [ -z "$PROXY" ]; then
  # **2 つの旗は排他** (`--from-server` は保存済みのスナップショットを取り寄せるだけで、続きを引く相手が居ない)
  echo "usage: $0 [--full] [--no-follow] HOST:PORT [DIR]   (例: $0 tokyo.sorahost.net:60357)" >&2
  echo "       $0 --from-server HOST:PORT [DIR]   (回し忘れた日を取り寄せる。--full は効きません)" >&2
  echo "       $0 --closeout HOST:PORT [DIR]      (締め: 取り寄せ → 前と 0 時間を版で選ぶ → 本番 → 要約の頭に前提)" >&2
  exit 2
fi
# `http://host:port` と書かれても `host:port` として扱う (URL でも通るように)
PROXY=${PROXY#http://}
PROXY=${PROXY%/}
# 相対パスはリポジトリの根から (上の `cd`)
DIR=${2:-status}
VIA=${VIA:-}
# `VIA` (T27.2) のときは探りを既定で飛ばす (トンネルの中ではデプロイ先をプロキシとして使えない)
if [ -n "$VIA" ]; then
  PROBE=${PROBE:-0}
else
  PROBE=${PROBE:-1}
fi
DASHBOARD=${DASHBOARD:-1}
DIFF=${DIFF:-1}
CRITERIA=${CRITERIA:-T43}
# 判定表の相手 (「前」のスナップショット) と 0 時間のスナップショット (T18.2)。どちらも無指定なら今までどおり
JUDGE_BEFORE=${BEFORE:-}
ZERO=${ZERO:-}
# 「前」の `/profile?res=60` を手で渡す口 (T40.1)。無指定なら今までどおり道具が選ぶ。
# 中の変数は `GIVEN_PROFILE` (前回のスナップショットの隣のものは `PREV_PROFILE`、`BEFORE` に合わせて選んだものは
# `JUDGE_PROFILE`)。環境変数と同じ名前の変数を中で書き換えると、自分をもう 1 回呼ぶときに子へ伝わってしまう
GIVEN_PROFILE=${PROFILE_BEFORE:-}
MAX_TIME=${MAX_TIME:-30}
MAX_PAGES=${MAX_PAGES:-8}
FOLLOW_SECS=${FOLLOW_SECS:-60}
AAAA=${AAAA:-}
ANON=${ANON:-1}

mkdir -p "$DIR" || exit 1

# デプロイ先への curl は全部ここを通る (T27.2)。`VIA` があれば CONNECT のトンネル (`-p`) を張る。
# `-p` が無いと curl は `GET http://…` を絶対形式でプロキシに送り、CONNECT だけを通すプロキシに断られる
curl() {
  if [ -n "$VIA" ]; then
    command curl -x "$VIA" -p "$@"
  else
    command curl "$@"
  fi
}

# いまの時刻 (ミリ秒)。取得にかかった時間を要約に書く (T22.5)。bash 5 の `EPOCHREALTIME` が
# 無ければ `date` (小数点が `,` の地域設定でも読めるように、区切りは数字以外を全部落とす)
now_ms() {
  local t=${EPOCHREALTIME:-}
  if [ -n "$t" ]; then
    t=${t//[!0-9]/}
    echo $((10#$t / 1000))
  else
    echo $(($(date +%s%N) / 1000000))
  fi
}

# --- 保存済みの日次 snapshot を取り寄せる (--from-server。T14.34) ----------
# プロキシが `$HOME/.rust-http-proxy/snapshots/` に 1 日 1 ファイル書いているので、
# 手元に無い日付だけを取って `$DIR` に置く (`/snapshots` の一覧 → `/snapshots/<date>`)。
# --- 締めを 1 コマンドで (--closeout。T29.26) ----------------------------------
# 取り寄せ (`--from-server`) → 「前」と「0 時間」を版で選ぶ (下の 0. の終わり) → 本番 (`BEFORE` / `ZERO` を
# 付けた普段の 1 回) → 要約の頭に**前提の 1 行** (版・ビルド・起動時刻・`boot.id`・前の版の停止時刻) を出す。
# 0 時間の起動より後の起動 (ホストの再起動か、プロセスだけか) と、後の期間の始まり・長さ (最初に取った
# `/status` の `uptime_secs`) も前提に書く (T39.7。T38.99 では手で足した)。
# 前は 2 枚を選び、前提を手で打っていた (T28.99)。`BEFORE` / `ZERO` を自分で渡したときはそちらを使う。
# `PROFILE_BEFORE` (「前」の `/profile?res=60` を手で渡す口。T40.1) は取り寄せにも本番にもそのまま渡し、取り寄せの
# 「前の CPU の材料」の箇条と本番の頭の箇条の両方に「手で渡された」と出る。
# いまの版は `/status` の `version` (読めなければ手元の最後の起動の版)
closeout() {
  if [ "$FROM_SERVER" = 1 ]; then
    echo "--closeout は --from-server を含みます (2 つ並べない)" >&2
    exit 2
  fi
  CO=$(mktemp -d) || exit 1
  # shellcheck disable=SC2064  # いまの $CO で張る
  trap "rm -rf '$CO'" EXIT
  # **最初の 1 本は `/status`** (T32.31): 下の取り寄せは日次のスナップショット (3.9 MB。`/snapshots/<date>` はファイルを
  # 丸ごと `String` に読む) を引くので、そのあとに取ると RSS が押し上がって見える。いまの版もここで読む。
  # 取った 1 本は本番の 1 回の `STATUS_BEFORE` (要約の RSS) にそのまま使う
  CO_STATUS="$CO/status-before.json"
  curl -s --max-time "$MAX_TIME" "http://$PROXY/status" -o "$CO_STATUS" || { rm -f "$CO_STATUS"; CO_STATUS=; }
  CUR=$(python3 scripts/collect_follow.py status-version <"${CO_STATUS:-/dev/null}" 2>/dev/null) || CUR=
  CURRENT_VERSION=$CUR CURRENT_STATUS=$CO_STATUS CLOSEOUT_PICK="$CO/pick" PROFILE_BEFORE=$GIVEN_PROFILE \
    "$SELF" --from-server "$PROXY" "$DIR" >"$CO/fetch.md"
  fetch_rc=$?
  touch "$CO/pick"
  pick_before=$(sed -n 's/^BEFORE=//p' "$CO/pick")
  pick_zero=$(sed -n 's/^ZERO=//p' "$CO/pick")
  premise=$(sed -n 's/^PREMISE=//p' "$CO/pick")
  {
    printf '**締めの前提** (`--closeout`): %s\n\n' "${premise:-組めなかった (起動と停止の 1 枚が手元に無い)}"
    # 取り寄せの要約の見出し (1 行目と空行) は落とし、箇条だけを普段の要約の頭の箇条に並べる
    tail -n +3 "$CO/fetch.md"
    [ "$fetch_rc" = 0 ] || printf -- '- **取り寄せが exit %s で終わった** (上の「取れなかった」を見る)\n' "$fetch_rc"
    [ -n "$JUDGE_BEFORE" ] && printf -- '- `BEFORE` は渡されたもの (`%s`) を使う (選んだのは `%s`)\n' "$JUDGE_BEFORE" "${pick_before:-無し}"
    [ -n "$ZERO" ] && printf -- '- `ZERO` は渡されたもの (`%s`) を使う (選んだのは `%s`)\n' "$ZERO" "${pick_zero:-無し}"
  } >"$CO/head.md"
  args=()
  [ "$FULL" = 1 ] && args+=(--full)
  [ "$FOLLOW" = 0 ] && args+=(--no-follow)
  BEFORE=${JUDGE_BEFORE:-$pick_before} ZERO=${ZERO:-$pick_zero} PROFILE_BEFORE=$GIVEN_PROFILE \
    CLOSEOUT_HEAD="$CO/head.md" \
    CLOSEOUT_STATUS=$([ -s "$CO_STATUS" ] && echo "$CO_STATUS") \
    "$SELF" "${args[@]}" "$PROXY" "$DIR"
  exit $?
}
if [ "$CLOSEOUT" = 1 ]; then
  closeout
fi

# 保存済みの日次と起動・停止の 1 枚を取り寄せ、締めの「前」と「0 時間」を版で選ぶ
from_server() {
  # `--full` はこの枝では効かない (取り寄せるのは保存済みのスナップショットそのもので、
  # `offset=` で続きを引く相手が居ない)。黙って無視しないで 1 行断る
  if [ "$FULL" = 1 ]; then
    echo "note: --full は --from-server では効きません (保存済みのスナップショットをそのまま取り寄せます)" >&2
  fi
  LIST=$(curl -s --max-time "$MAX_TIME" "http://$PROXY/snapshots") || LIST=
  if [ -z "$LIST" ]; then
    echo "failed to fetch http://$PROXY/snapshots" >&2
    exit 1
  fi
  # 1 行 1 枚 (`<日付> <バイト数> <置く名前>`)。日次は `<日付>T000000Z-snapshot.json`、起動と停止の
  # 1 枚 (T28.20。`moments` が無い古い版のプロキシでは 0 枚) は `<名前>-snapshot.json`。
  # **名前は形を確かめてから使う** (一覧に何が書かれていても `$DIR` の外へは置かない)
  DAYS=$(printf '%s' "$LIST" | python3 scripts/collect_follow.py snapshot-list) || exit 1
  printf '# rust-http-proxy — 日次と起動・停止の snapshot を取り寄せる (%s)\n\n' "$PROXY"
  printf -- '- 保存先: `%s`\n' "$DIR"
  got=0
  skipped=0
  failed=0
  fetched=()
  while read -r day bytes file; do
    [ -n "$day" ] || continue
    out="$DIR/$file"
    if [ -f "$out" ]; then
      skipped=$((skipped + 1))
      continue
    fi
    if curl -s --max-time "$MAX_TIME" "http://$PROXY/snapshots/$day" -o "$out.part" &&
      python3 -c 'import json,sys; json.load(open(sys.argv[1]))' "$out.part" 2>/dev/null; then
      mv "$out.part" "$out"
      got=$((got + 1))
      # 停止の隣の `/profile?res=60` (T40.0) はスナップショットではないので、大きさの割合の行には並べない
      case "$out" in
        *-shutdown-profile_res_60.json) ;;
        *) fetched+=("$out") ;;
      esac
      printf -- '- 取り寄せた: `%s` (%s B、サーバー側 %s B)\n' "$out" "$(wc -c <"$out" | tr -d ' ')" "$bytes"
    else
      rm -f "$out.part"
      failed=$((failed + 1))
      printf -- '- **取れなかった**: %s\n' "$day"
    fi
  done <<<"$DAYS"
  printf -- '- 取り寄せ %d 件、手元にあった %d 件、失敗 %d 件\n' "$got" "$skipped" "$failed"
  # 取り寄せたスナップショットの大きさと上限 (`limit_bytes`) の割合・部の `truncated`。90% 以上は警告 (T29.16。
  # 日次の 1 枚が上限を越えると、プロキシは `recent` を 256 KiB に戻して黙って T28.18 の形に戻る)
  if [ "${#fetched[@]}" -gt 0 ]; then
    printf -- '- 大きさ (上限の 90%% 以上は警告。T29.16):\n'
    python3 scripts/snapshot-summary.py --size-check "${fetched[@]}" | sed 's/^/  /'
  fi
  # 締めの「前」と「0 時間」を**版で**選ぶ (T28.20 は時刻だけで「最後の停止」と「その後の最初の起動」を
  # 選んでいて、T28.99 では 0.28.39 を 53 分挟んだので「前」が 0.28.39 の停止になり、手で差し替えた。T29.26)。
  # 各 1 枚の `status.version` (と `build`・`boot.id`) を読み、
  #   いまの版 = `CURRENT_VERSION` (`--closeout` が `/status` から渡す) か、無ければ手元の最後の起動の版
  #   前      = **いまの版と系列 (`0.<Phase>`) の違う版**の最後の停止 (同じ系列の途中のデプロイは飛ばす。
  #             系列の違う停止が無ければ、版の違う最後の停止)
  #   0 時間  = 前より後の、**いまの版** (`+<コミット>` は見ない) の最初の起動
  # 候補は全部、選んだ / 外した理由つきで並べる。どの 1 枚にも版が無ければ (T28.20 より前の形) 今までどおり
  # 時刻だけで選ぶ。名前の先頭 18 文字 (`YYYY-MM-DDTHHMMSSZ`) は時刻なので、文字列の並びがそのまま時刻の並び。
  # `CLOSEOUT_PICK` があれば、選んだ 2 枚を `BEFORE=…` / `ZERO=…` の 2 行で、前提の 1 行を `PREMISE=…` で書く。
  # `PROFILE_BEFORE` (手で渡された「前」の `/profile?res=60`。T40.1) があれば、「前の CPU の材料」の箇条はそれを使うと書く
  CURRENT_VERSION=${CURRENT_VERSION:-} CURRENT_STATUS=${CURRENT_STATUS:-} CLOSEOUT_PICK=${CLOSEOUT_PICK:-} \
    PROFILE_BEFORE=$GIVEN_PROFILE python3 scripts/collect_follow.py pick "$DIR"
  [ "$failed" = 0 ] || exit 1
  exit 0
}
if [ "$FROM_SERVER" = 1 ]; then
  from_server
fi

STAMP=${COLLECT_STAMP:-$(date -u +%Y-%m-%dT%H%M%SZ)}
# **要約 (標準出力) を `<時刻>-collect.md`、途中の道具の文句 (標準エラー) を `<時刻>-collect.err` に残す**。
# 前は呼ぶ側がリダイレクトしていて、忘れると要約が端末にしか残らなかった。
# 自分を `COLLECT_STAMP` 付きでもう 1 回呼び、標準出力は `tee` で端末にも出す
# (標準エラーはファイルに溜めて、最後に端末へまとめて出す。空なら消す)
if [ -z "${COLLECT_STAMP:-}" ]; then
  MD="$DIR/$STAMP-collect.md"
  ERR="$DIR/$STAMP-collect.err"
  COLLECT_STAMP=$STAMP "$SELF" "${ORIG_ARGS[@]}" 2>"$ERR" | tee "$MD"
  rc=${PIPESTATUS[0]}
  if [ -s "$ERR" ]; then
    cat "$ERR" >&2
  else
    rm -f "$ERR"
  fi
  echo "要約: $MD" >&2
  exit "$rc"
fi
OUT="$DIR/$STAMP-snapshot.json"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# --- 取る --------------------------------------------------------------------
# **スナップショットの前に `/status` を 1 本** (T15.0)。要約が使うのは **RSS だけ**で、
# `/snapshot` は 17 部・最大 8 MiB を 1 つの文字列に組むので、**スナップショットを配ること自体が
# RSS を約 1.0 MB 押し上げる**。ほかの通算は 1 秒差で意味が変わらないのでそのままスナップショットを使う。
# 取れなくても続ける (そのときはスナップショットの中の `/status` の RSS になる)。
# (変数の名前は `STATUS_BEFORE`。`BEFORE` は判定表の相手を渡す環境変数。T18.2)
fetch_snapshot() {
  STATUS_BEFORE="$work/status-before.json"
  # `--closeout` は取り寄せの前に取った 1 本を使う (T32.31)
  if [ -n "${CLOSEOUT_STATUS:-}" ] && [ -s "$CLOSEOUT_STATUS" ]; then
    cp "$CLOSEOUT_STATUS" "$STATUS_BEFORE"
  elif ! curl -s --max-time "$MAX_TIME" "http://$PROXY/status" -o "$STATUS_BEFORE" ||
    ! python3 -c 'import json,sys; json.load(open(sys.argv[1]))' "$STATUS_BEFORE" 2>/dev/null; then
    rm -f "$STATUS_BEFORE"
    STATUS_BEFORE=
  fi
  SNAP_START=$(now_ms)
  if ! curl -s --max-time "$MAX_TIME" "http://$PROXY/snapshot" -o "$OUT"; then
    echo "failed to fetch http://$PROXY/snapshot" >&2
    rm -f "$OUT"
    exit 1
  fi
  if ! python3 -c 'import json,sys; json.load(open(sys.argv[1]))' "$OUT" 2>/dev/null; then
    echo "http://$PROXY/snapshot did not return JSON (kept at $OUT for inspection)" >&2
    exit 1
  fi
  SNAP_MS=$(($(now_ms) - SNAP_START))
}
fetch_snapshot

# --- 続きを追う: 切れた `recent`・`hosts`・`dns`・`profile` の続きを既定で追ってスナップショットに繋ぐ (T22.5・T27.1) ---
# 量が 12 倍になった tokyo (T21.99) では、スナップショットの `recent` は 2,000 件中 576 件 (33 分ぶん)、
# `hosts` は 1,001 件中 574 件で 256 KiB に切れる。**`--full` を付けなくても**、この 2 つの部 (T27.1 からは
# `dns` (T25.99 で 811 件中 678 件) と `profile` (720 標本中 348) も) は
# `next_offset` が `null` になるまで `offset=` で追い、**スナップショットの同じ部に行を足して** `/snapshot` の形の
# まま置き直す (`/profile?res=60` を繋ぐ T17.0b と同じ流儀。鍵は足さない・消さない)。
# 読む道具 (`snapshot-summary.py`・`snapshot-diff.py`・`status-diff.py`・`anonymize-snapshot.py`) は
# 隣のファイルを知らないので、繋いでおけばそのまま全部を読む。
# **`/recent?since=<前のスナップショットの取得時刻>` にしないのはわざと**: `since` は「**開いた**時刻がこれ以降」で
# 絞るので、前のスナップショットより前に開いて後に閉じた長生きのトンネルが前のスナップショットにも今回にも入らない。
# それにリングは 2,000 件 (`MAX_RECENT`) しか持たないので、`since` を付けても取れる窓は広がらない。
# 頁の間に新しく閉じた接続があると並びがずれて同じ行が 2 枚に出る (欠けはしない) ので `id` で、
# `hosts` は `host` で重ねを落とす (`hosts` は要求数の順なので、頁の間に順位が入れ替わった
# ホストは出ないことがある。`--full` の別ファイルでも同じ)。
# 上限は部ごとの枚数 `MAX_PAGES` (1 枚目を含む) と、続きを引く時間の合計 `FOLLOW_SECS`。
# 越えたら止めて、繋いだぶんの `truncated` と `next_offset` は残りを指したままにし、要約に書く
follow_parts() {
  FOLLOW_NOTE=
  if [ "$FOLLOW" = 1 ]; then
    FOLLOW_START=$(now_ms)
    # 1 行は `+ <部> <URL の形> <次の offset> <1 枚目の件数>` か `- <部> <引けない理由>`
    FOLLOW_PLAN=$(python3 scripts/collect_follow.py follow-plan "$OUT") || FOLLOW_PLAN=
    JOIN_ARGS=()
    while read -r kind part tmpl off _; do
      [ -n "${kind:-}" ] || continue
      if [ "$kind" = - ]; then
        JOIN_ARGS+=("@$part:old")
        continue
      fi
      page=2
      why="done"
      files=()
      while [ "${off:-null}" != null ]; do
        if [ "$page" -gt "$MAX_PAGES" ]; then
          why=max_pages
          break
        fi
        if [ $(($(now_ms) - FOLLOW_START)) -ge $((FOLLOW_SECS * 1000)) ]; then
          why="time"
          break
        fi
        f="$work/follow-$part-page$page.json"
        ok=0
        for _ in 1 2 3; do
          # 重い口が塞がっていると `{"error":"busy"}` (503) も JSON で返るので、それは取れていない扱い
          if curl -s --max-time "$MAX_TIME" "http://$PROXY$tmpl$off" -o "$f" &&
            python3 -c 'import json,sys; json.load(open(sys.argv[1]))' "$f" 2>/dev/null &&
            ! grep -q '"error":"busy"' "$f"; then
            ok=1
            break
          fi
          sleep 1 # 重い口は同時 1 本 (T14.51)。`Retry-After: 1` に従う
        done
        if [ "$ok" != 1 ]; then
          echo "failed to fetch http://$PROXY$tmpl$off" >&2
          why=failed
          break
        fi
        files+=("$f")
        off=$(python3 scripts/collect_follow.py next-offset "$f" 2>/dev/null) || off=null
        page=$((page + 1))
      done
      JOIN_ARGS+=("@$part:$why" "${files[@]}")
    done <<<"$FOLLOW_PLAN"
    FOLLOW_MS=$(($(now_ms) - FOLLOW_START))
    if [ "${#JOIN_ARGS[@]}" -gt 0 ]; then
      FOLLOW_NOTE=$(python3 scripts/collect_follow.py follow-join "$OUT" "$FOLLOW_MS" "$SNAP_MS" "$MAX_PAGES" "$FOLLOW_SECS" "${JOIN_ARGS[@]}") || FOLLOW_NOTE='**繋げなかった** (スナップショットは 1 枚目のまま)'
    fi
  fi
}
follow_parts

# --- スナップショットに入らない口 ------------------------------------------------------------
# `/daily` `/healthz` `/slo` `/config` `/profile?res=60` は `/snapshot` の部に無いので、
# T15.99 までは親が手で取っていた。同じ時刻の名前 (`<時刻>-<口>.json`) で隣に置く。
# `/profile` は重い口 (同時 1 本) なので、JSON が返らなければ 1 秒おいて 3 回まで試す。
# 取れなくてもスナップショットは出す (要約に「取れなかった」と書く)
fetch_extras() {
  EXTRA_GOT=
  EXTRA_FAILED=
  for spec in daily:/daily healthz:/healthz slo:/slo config:/config 'profile_res_60:/profile?res=60'; do
    name=${spec%%:*}
    path=${spec#*:}
    f="$DIR/$STAMP-$name.json"
    ok=0
    for _ in 1 2 3; do
      # 重い口が塞がっていると `{"error":"busy"}` (503) も JSON で返るので、それは取れていない扱い
      if curl -s --max-time "$MAX_TIME" "http://$PROXY$path" -o "$f" &&
        python3 -c 'import json,sys; json.load(open(sys.argv[1]))' "$f" 2>/dev/null &&
        ! grep -q '"error":"busy"' "$f"; then
        ok=1
        break
      fi
      sleep 1
    done
    if [ "$ok" = 1 ]; then
      EXTRA_GOT="$EXTRA_GOT $name"
    else
      rm -f "$f"
      EXTRA_FAILED="$EXTRA_FAILED $name"
      echo "failed to fetch http://$PROXY$path" >&2
    fi
  done
  DAILY="$DIR/$STAMP-daily.json"

  # `/profile?res=60` の 1 枚は 256 KiB で切れ、24 時間 (1,440 標本) のうち約 5 時間 (308 標本) しか
  # 入らない (T16.99)。**`--full` を付けなくても** `next_offset` が `null` になるまで `offset=` で追い、
  # 1 つの JSON に繋いで同じ名前 (`<時刻>-profile_res_60.json`) に置き直す (T17.0b)。1 日 1 回の口で、
  # 重い口は同時 1 本 (T14.51) なので順に引く。枚数の上限は `--full` と同じ `MAX_PAGES` (1 枚目を含む)。
  # `offset` は**新しい順**に飛ばす本数で、各頁の中は古い順なので、後の頁ほど古い = 前に繋ぐ。
  # 頁の間に標本が 1 本増えると境目の 1 本が 2 枚に出るので、`t` で重ねを落とす。
  # 途中で取れなくなったら取れたぶんだけ繋ぎ、`truncated` と `next_offset` は残りを指したままにする
  PROFILE_NOTE=
  PROFILE60="$DIR/$STAMP-profile_res_60.json"
  if [ -f "$PROFILE60" ]; then
    pages=("$PROFILE60")
    off=$(python3 scripts/collect_follow.py next-offset "$PROFILE60" 2>/dev/null) || off=null
    page=2
    while [ "${off:-null}" != null ] && [ "$page" -le "$MAX_PAGES" ]; do
      pf="$work/profile_res_60-page$page.json"
      ok=0
      for _ in 1 2 3; do
        if curl -s --max-time "$MAX_TIME" "http://$PROXY/profile?res=60&offset=$off" -o "$pf" &&
          python3 -c 'import json,sys; json.load(open(sys.argv[1]))' "$pf" 2>/dev/null &&
          ! grep -q '"error":"busy"' "$pf"; then
          ok=1
          break
        fi
        sleep 1 # 重い口は同時 1 本 (T14.51)。`Retry-After: 1` に従う
      done
      if [ "$ok" != 1 ]; then
        echo "failed to fetch http://$PROXY/profile?res=60&offset=$off" >&2
        break
      fi
      pages+=("$pf")
      off=$(python3 scripts/collect_follow.py next-offset "$pf" 2>/dev/null) || off=null
      page=$((page + 1))
    done
    if [ "${#pages[@]}" -gt 1 ]; then
      PROFILE_NOTE=$(python3 scripts/collect_follow.py profile-join "$PROFILE60" "${pages[@]}") || PROFILE_NOTE='繋げなかった (1 枚目のまま)'
    fi
  fi
  # 取れた (繋いだあとの) `/profile?res=60`。要点の `conn` 役の内訳の行 (T40.1) と、判定表の「後」の材料に渡す
  PROFILE_AFTER=$PROFILE60
  [ -f "$PROFILE_AFTER" ] || PROFILE_AFTER=
  [ -f "$DAILY" ] || DAILY=
}
fetch_extras

# --- 匿名化した写しを隣に置く (T17.16) ---------------------------------------
# スナップショットは `status/` にしか置けない (閲覧先と接続元が並ぶ) ので、テストへ持ち込めるように
# `anonymize-snapshot.py` で名前・IP・UA だけを置き換えた写しを `<時刻>-snapshot.anon.json` に置く。
# `/daily` と (繋いだあとの) `/profile?res=60` も `--side` で**同じ表**に通して `<時刻>-<口>.anon.json` に。
# 失敗してもスナップショットと要約は出す (写しを消して 1 行知らせるだけ)
write_anon() {
  ANON_NOTE=
  if [ "$ANON" = 1 ]; then
    ANON_OUT="$DIR/$STAMP-snapshot.anon.json"
    ANON_SIDES=()
    for name in daily profile_res_60; do
      [ -f "$DIR/$STAMP-$name.json" ] && ANON_SIDES+=(--side "$DIR/$STAMP-$name.json")
    done
    if python3 scripts/anonymize-snapshot.py -q "$OUT" -o "$ANON_OUT" "${ANON_SIDES[@]}"; then
      ANON_NOTE="\`$ANON_OUT\`"
      [ "${#ANON_SIDES[@]}" -gt 0 ] && ANON_NOTE="$ANON_NOTE (隣の口 $((${#ANON_SIDES[@]} / 2)) つも同じ表で)"
    else
      rm -f "$ANON_OUT"
      echo "anonymize-snapshot.py failed (no .anon.json this time)" >&2
      ANON_NOTE='**作れなかった**'
    fi
  fi
}
write_anon

# 要約の頭の箇条 (スナップショット・隣の口・続き・匿名化・前回・判定表の相手と 0 時間・手で渡された「前」の `/profile?res=60`)
print_head() {
  # 前回のスナップショット (名前が UTC 時刻なので、名前順の 1 つ前が前回)
  # shellcheck disable=SC2010  # 名前は自分で付けた UTC 時刻 (英数字と - だけ) なので ls | grep で足りる
  PREV=$(ls -1 "$DIR"/*-snapshot.json 2>/dev/null | grep -vF "$OUT" | tail -1)

  printf '# rust-http-proxy — %s (%s)\n\n' "$PROXY" "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  # `--closeout` (T29.26) から呼ばれたときは、前提の 1 行と取り寄せ・選択の箇条を頭に置く
  [ -n "${CLOSEOUT_HEAD:-}" ] && [ -f "$CLOSEOUT_HEAD" ] && cat "$CLOSEOUT_HEAD"
  printf -- '- スナップショット: `%s` (%s B)\n' "$OUT" "$(wc -c <"$OUT" | tr -d ' ')"
  # shellcheck disable=SC2086  # 先頭の空白を落とすため、わざと語に割る
  [ -n "$EXTRA_GOT" ] && printf -- '- スナップショットに入らない口: `%s-{%s}.json`\n' "$DIR/$STAMP" "$(echo $EXTRA_GOT | tr ' ' ',')"
  [ -n "$EXTRA_FAILED" ] && printf -- '- **取れなかった口**:%s\n' "$EXTRA_FAILED"
  [ -n "$FOLLOW_NOTE" ] && printf -- '- 切れた部の続き (既定で追う。T22.5): %s\n' "$FOLLOW_NOTE"
  [ "$FOLLOW" = 1 ] || printf -- '- 切れた部の続き: 追っていない (`FULL=0` か `--no-follow`)\n'
  [ -n "$PROFILE_NOTE" ] && printf -- '- `/profile?res=60` は `offset=` で追って %s\n' "$PROFILE_NOTE"
  [ -n "$ANON_NOTE" ] && printf -- '- 匿名化した写し: %s\n' "$ANON_NOTE"
  [ -n "$PREV" ] && printf -- '- 前回: `%s`\n' "$PREV"
  # 判定表の相手と 0 時間のスナップショット (T18.2)。読めないものは 1 行断って、渡されなかったことにする
  if [ -n "$JUDGE_BEFORE" ]; then
    if [ -f "$JUDGE_BEFORE" ]; then
      printf -- '- 判定表の相手 (`BEFORE`): `%s`\n' "$JUDGE_BEFORE"
    else
      printf -- '- **`BEFORE` のスナップショットが無い**: `%s` (判定表の相手は前回のスナップショットのまま)\n' "$JUDGE_BEFORE"
      echo "BEFORE=$JUDGE_BEFORE is not a file (judging against the previous snapshot)" >&2
      JUDGE_BEFORE=
    fi
  fi
  if [ -n "$ZERO" ]; then
    if [ -f "$ZERO" ]; then
      printf -- '- 0 時間のスナップショット (`ZERO`): `%s`\n' "$ZERO"
    else
      printf -- '- **`ZERO` のスナップショットが無い**: `%s`\n' "$ZERO"
      echo "ZERO=$ZERO is not a file (the heap row cannot be judged)" >&2
      ZERO=
    fi
  fi
  # 手で渡された「前」の `/profile?res=60` (`PROFILE_BEFORE`。T40.1)。使えるかは `collect_follow.py given-profile` が見て、
  # 長さ・標本の数・標本の時刻の端か、使えない理由 (ファイルが無い・JSON として読めない・`/profile` の応答の形でない・
  # 標本が無い) を 1 行で返す。使えないものは 1 行断って、渡されなかったことにする (黙って無視しない)
  if [ -n "$GIVEN_PROFILE" ]; then
    if GIVEN_NOTE=$(python3 scripts/collect_follow.py given-profile "$GIVEN_PROFILE"); then
      printf -- '- 前の `/profile?res=60` (`PROFILE_BEFORE`): 手で渡された `%s` (%s) を判定表の `--profile-before` に使う\n' "$GIVEN_PROFILE" "$GIVEN_NOTE"
    else
      printf -- '- **`PROFILE_BEFORE` の `/profile?res=60` が使えない**: `%s` (%s。判定表の `--profile-before` は渡されなかったときと同じに選ぶ)\n' "$GIVEN_PROFILE" "${GIVEN_NOTE:-確かめられなかった}"
      echo "PROFILE_BEFORE=$GIVEN_PROFILE is not a usable /profile?res=60 JSON (choosing --profile-before as if it were not given)" >&2
      GIVEN_PROFILE=
    fi
  fi
}
print_head

# --- 切れた部の続きを取る (--full。T15.0) -----------------------------
# スナップショット 1 枚は部ごとに 256 KiB で切れる (`truncated`)。`offset=` を持つ 3 つの部だけ、
# `next_offset` が `null` になるまで**追加の URL で**引いて別ファイルに落とす。
# `recent` と `hosts` は上の「続きを追う」(T22.5) で繋いだあとなので、ここに来るのはまだ切れている
# ときだけ (続きは繋いだ部の `next_offset` から引く)
# 続きはどれも重い口 (同時 1 本) なので順に引き、断られたら `Retry-After: 1` に従う。
fetch_full_pages() {
  if [ "$FULL" = 1 ]; then
    printf -- '- `--full`: 切れた部の続きを `offset=` で追います (重い口は同時 1 本なので順に引きます)\n'
    PAGES=$(python3 scripts/collect_follow.py full-plan "$OUT") || PAGES=
    # 1 行は `+ <部> <URL の形> <次の offset>` か `- <部> <引けない理由>`
    while read -r kind part rest; do
      [ -n "${kind:-}" ] || continue
      if [ "$kind" = - ]; then
        printf -- '  - **%s** は切れていますが続きを引けません (%s)\n' "$part" "$rest"
        continue
      fi
      off=${rest##* }    # 最後の語が次の offset
      rest=${rest% *}    # その手前までが URL の形
      page=2
      while [ "${off:-null}" != null ] && [ "$page" -le "$MAX_PAGES" ]; do
        # 名前は `page<N>-<部>` の順 (`<部>-<N>` だと `snapshot-diff.py --from-files` と
        # `anonymize-snapshot.py` の `classify()` が「後ろが部の名前で始まれば 1 口 1 ファイル」と
        # 見分けるので、続きの 1 枚を部そのものと取り違える)
        f="$DIR/$STAMP-page$page-$part.json"
        ok=0
        for try in 1 2 3; do
          if curl -s --max-time "$MAX_TIME" "http://$PROXY$rest$off" -o "$f"; then
            if grep -q '"error":"busy"' "$f" 2>/dev/null; then
              sleep 1 # 重い口は同時 1 本 (T14.51)。`Retry-After: 1` に従う
              continue
            fi
            ok=1
            break
          fi
          sleep 1
        done
        if [ "$ok" != 1 ]; then
          printf -- '  - **取れなかった**: %s の %s 枚目 (%s 回試した)\n' "$part" "$page" "$try"
          rm -f "$f"
          break
        fi
        next=$(python3 scripts/collect_follow.py next-offset "$f" 2>/dev/null) || next=null
        printf -- '  - `%s` (%s B、offset=%s、次は %s)\n' \
          "$f" "$(wc -c <"$f" | tr -d ' ')" "$off" "$next"
        off=$next
        page=$((page + 1))
      done
      if [ "${off:-null}" != null ]; then
        printf -- '  - **%s はまだ続きがあります** (offset=%s。MAX_PAGES=%s で止めました)\n' \
          "$part" "$off" "$MAX_PAGES"
      fi
    done <<<"$PAGES"
  fi
  printf '\n'
}
fetch_full_pages

# --- 要点 ---------------------------------------------------------------------
# CPU の表の `conn` 役の内訳の行 (T40.1) は、取れていれば 24 時間ぶんの `/profile?res=60` (`--profile`) で出す
# (無ければスナップショットの `/profile` の部の 1 時間ぶん。どちらを使ったかは行に出る)
section_summary() {
  printf '## 要点\n\n'
  python3 scripts/snapshot-summary.py "$OUT" ${PREV:+--prev "$PREV"} \
    ${STATUS_BEFORE:+--status-before "$STATUS_BEFORE"} \
    ${PROFILE_AFTER:+--profile "$PROFILE_AFTER"} || echo '(要点を組めなかった)'
  printf '\n'
}
section_summary

# --- 前回との差分 (snapshot-diff.py) ---------------------------------------
# 判定表 (snapshot-diff.py の「完了の定義に対する判定」の節) だけは要約のいちばん最後に回すので、ここではその手前までを出す
section_diff() {
  DIFFMD=
  CRIT=
  # 判定表の「前」の `/profile?res=60`: 手で渡されたもの (`PROFILE_BEFORE`。T40.1。頭の箇条で使えると確かめた) があれば
  # それ、無ければ前回のスナップショットの隣の同じ時刻のもの (`BEFORE` があるときは下の `JUDGE_PROFILE`)
  PREV_PROFILE=$GIVEN_PROFILE
  [ -z "$PREV_PROFILE" ] && [ -n "$PREV" ] && [ -f "${PREV%-snapshot.json}-profile_res_60.json" ] &&
    PREV_PROFILE=${PREV%-snapshot.json}-profile_res_60.json
  [ "$CRITERIA" = off ] || CRIT="--criteria $CRITERIA"
  # phase18 の 2 行の材料 (T18.2): `ZERO` があれば `--zero` で、日次のスナップショットの表は保存先 (`--from-server`
  # が `<日付>T000000Z-snapshot.json` を置く所) を `--daily-snapshots` で渡す。**phase18 と、同じ材料を
  # 使う phase20 (T20.1)・phase21 (T21.2)・phase22 (T22.1)・phase23 (T23.1)・phase24 (T24.2)・phase25 (T27.0)・phase26 (T29.10)・phase27 (T30.0)・phase28 (T31.0)・phase29 (T32.29)・phase30 (T33.1・T33.2)・T35 (T35.9・T35.11)・T36 (T36.1・T36.3)・T37 (T37.1)・T38 (T38.0・T38.1)・T39 (T39.9)・T40 (T40.4・T40.5)・T41 (T41.0・T41.1)・T43 (T43.2) のときだけ**
  # (phase24 と phase25 は `memory.baseline` が無いスナップショットのときだけ 0 時間のスナップショットで読むので、渡しておく)
  # (古い定義の判定表は今までと同じ命令で出す)
  P18=()
  if [ "$CRITERIA" = phase18 ] || [ "$CRITERIA" = phase20 ] || [ "$CRITERIA" = phase21 ] ||
    [ "$CRITERIA" = phase22 ] || [ "$CRITERIA" = phase23 ] || [ "$CRITERIA" = phase24 ] ||
    [ "$CRITERIA" = phase25 ] || [ "$CRITERIA" = phase26 ] || [ "$CRITERIA" = phase27 ] ||
    [ "$CRITERIA" = phase28 ] || [ "$CRITERIA" = phase29 ] || [ "$CRITERIA" = phase30 ] ||
    [ "$CRITERIA" = T35 ] || [ "$CRITERIA" = T36 ] ||
    [ "$CRITERIA" = T37 ] || [ "$CRITERIA" = T38 ] || [ "$CRITERIA" = T39 ] ||
    [ "$CRITERIA" = T40 ] || [ "$CRITERIA" = T41 ] || [ "$CRITERIA" = T43 ]; then
    [ -n "$ZERO" ] && P18+=(--zero "$ZERO")
    P18+=(--daily-snapshots "$DIR")
  fi
  # `BEFORE` があるときは判定表だけ相手が違うので、下の差分には判定表を付けず、もう 1 回回す
  DIFF_CRIT=$CRIT
  DIFF_P18=("${P18[@]}")
  if [ -n "$JUDGE_BEFORE" ] || [ -z "$CRIT" ]; then
    DIFF_CRIT=
    DIFF_P18=()
  fi
  if [ "$DIFF" = 1 ] && [ -n "$PREV" ]; then
    DIFFMD=$work/snapshot-diff.md
    # 判定表の無い差分 (`BEFORE` があるとき・`CRITERIA=off`) も、平常時は「300 本と中央値 × 3 の大きい方」で切る
    # (T29.13。サーバーの `normal_hours_only=1` と同じ規則。300 本だけだと tokyo の後の 23 時間が全部バーストだった)
    MEDIAN_K=()
    [ -n "$DIFF_CRIT" ] || MEDIAN_K=(--burst-median-k 3)
    # shellcheck disable=SC2086  # $DIFF_CRIT は 2 語に分けたい
    # `/daily` はスナップショットに無いので、取れていれば判定表のミスの行に日ごとの幅を並べる (T15.15)
    # `/profile?res=60` (上で繋いだ 24 時間ぶん) は phase17 の conn 役の CPU/要求 の材料 (T17.0a)。
    # 前回のスナップショットの隣に同じ時刻の `-profile_res_60.json` があれば `--profile-before` で前にも渡す
    # (`--from-server` で取り寄せた日のスナップショットには無いので、そのときはスナップショットの `/profile` の部で参考になる。
    # `PROFILE_BEFORE` で手で渡されていれば、隣のものより先にそれ。T40.1)
    python3 scripts/snapshot-diff.py "$PREV" "$OUT" ${AAAA:+--aaaa "$AAAA"} $DIFF_CRIT "${MEDIAN_K[@]}" \
      ${DIFF_CRIT:+${DAILY:+--daily "$DAILY"}} \
      ${DIFF_CRIT:+${PROFILE_AFTER:+--profile "$PROFILE_AFTER"}} \
      ${DIFF_CRIT:+${PREV_PROFILE:+--profile-before "$PREV_PROFILE"}} \
      "${DIFF_P18[@]}" \
      >"$DIFFMD" 2>&1 || echo '(snapshot-diff.py が失敗した)' >>"$DIFFMD"
  fi
  # 判定表の相手が `BEFORE` のとき (T18.2。T17.99 で手で回していた 1 回)。前の `/profile?res=60` は
  # `BEFORE` の隣の同じ時刻のもの。ここで要るのは判定表より後ろだけで、AAAA の有無はホスト別の表
  # (snapshot-diff.py の「ホスト別」) にしか出ないので、`AAAA` の表が無ければ名前は引かない (`--no-dns`)
  CRITMD=$DIFFMD
  if [ "$DIFF" = 1 ] && [ -n "$JUDGE_BEFORE" ] && [ -n "$CRIT" ]; then
    CRITMD=$work/snapshot-criteria.md
    # 手で渡された「前」の `/profile?res=60` (`PROFILE_BEFORE`。T40.1) があれば、`BEFORE` の隣のものや道具が選ぶものより先にそれ
    JUDGE_PROFILE=$GIVEN_PROFILE
    if [ -z "$JUDGE_PROFILE" ]; then
      case "$JUDGE_BEFORE" in
        *-shutdown-snapshot.json) ;;
        *)
          [ -f "${JUDGE_BEFORE%-snapshot.json}-profile_res_60.json" ] &&
            [ "${JUDGE_BEFORE%-snapshot.json}" != "$JUDGE_BEFORE" ] &&
            JUDGE_PROFILE=${JUDGE_BEFORE%-snapshot.json}-profile_res_60.json
          ;;
      esac
    fi
    # 「前」が停止の 1 枚なら (普段の 1 回の隣の `-profile_res_60.json` は無い)、`collect_follow.py judge-profile` が選ぶ
    # (取り寄せの箇条の「前の CPU の材料」と同じ関数): **前の停止の隣の `/profile?res=60`** (プロキシが止めるときに
    # 書いたもの。`--from-server` が `<時刻>-shutdown-profile_res_60.json` に置く。T40.0) が 12 時間以上あればそれ、
    # 無いか短ければ**前の版の最後の `-profile_res_60.json` で 12 時間以上あるもの** (T32.29。前は停止の 1 枚の
    # `/profile` の部 (0.5 時間) しか無く、T29.99 から 3 回続けて CPU の行が「参考」だった。版は同じ時刻の
    # `-snapshot.json` の `status.version` (`+<コミット>` は見ない)、長さは標本の数 × `interval_secs`)、
    # それも無ければ短くても停止の隣のもの
    if [ -z "$JUDGE_PROFILE" ]; then
      JUDGE_PROFILE=$(python3 scripts/collect_follow.py judge-profile "$JUDGE_BEFORE" "$DIR") || JUDGE_PROFILE=
    fi
    if [ -n "$AAAA" ]; then
      JUDGE_AAAA=(--aaaa "$AAAA")
    else
      JUDGE_AAAA=(--no-dns)
    fi
    # shellcheck disable=SC2086  # $CRIT は 2 語に分けたい
    python3 scripts/snapshot-diff.py "$JUDGE_BEFORE" "$OUT" "${JUDGE_AAAA[@]}" $CRIT \
      ${DAILY:+--daily "$DAILY"} \
      ${PROFILE_AFTER:+--profile "$PROFILE_AFTER"} \
      ${JUDGE_PROFILE:+--profile-before "$JUDGE_PROFILE"} \
      "${P18[@]}" \
      >"$CRITMD" 2>&1 || echo '(snapshot-diff.py が失敗した)' >>"$CRITMD"
  fi
  printf '## 前回との差分 (snapshot-diff.py)\n\n'
  if [ -n "$DIFFMD" ]; then
    # 見出しは 1 段下げる (この文書の `##` の見出しと同じ段にならないように)
    sed -e '/^## 9\. /,$d' -e 's/^#\{1,2\} /### /' "$DIFFMD"
  else
    echo '(前回のスナップショットが無いか DIFF=0)'
  fi
  printf '\n'
}
section_diff

# --- ホスト別 (status-diff.py) ------------------------------------------------
section_hosts() {
  printf '## ホスト別 (status-diff.py)\n\n```\n'
  if [ "$DIFF" = 1 ] && [ -n "$PREV" ]; then
    scripts/status-diff.py "$PREV" "$OUT" ${AAAA:+--aaaa "$AAAA"} --min-timed 1 --top 40 2>&1 ||
      echo '(status-diff.py が失敗した)'
  else
    scripts/status-diff.py "$OUT" ${AAAA:+--aaaa "$AAAA"} --sort slow --top 40 2>&1 ||
      echo '(status-diff.py が失敗した)'
  fi
  printf '```\n\n'
}
section_hosts

# --- ダッシュボードの読み方 (check-dashboard.js) ------------------------------
section_dashboard() {
  printf '## ダッシュボード (check-dashboard.js)\n\n```\n'
  if [ "$DASHBOARD" = 1 ] && command -v node >/dev/null 2>&1; then
    python3 scripts/collect_follow.py dashboard-inputs "$OUT" "$work/history.json" "$work/status.json"
    node scripts/check-dashboard.js "$work/history.json" "$work/status.json" 2>&1 ||
      echo '(check-dashboard.js が失敗した)'
  else
    echo '(飛ばした: node が無いか DASHBOARD=0)'
  fi
  printf '```\n\n'
}
section_dashboard

# --- 手元から見た待ち (probe-deployed.sh) -------------------------------------
section_probe() {
  printf '## 手元から見た待ち (probe-deployed.sh)\n\n```\n'
  if [ "$PROBE" = 1 ]; then
    scripts/probe-deployed.sh "$PROXY" 2>&1 || echo '(probe-deployed.sh が失敗した)'
  else
    echo '(飛ばした: PROBE=0)'
  fi
  printf '```\n\n'
}
section_probe

# --- 完了の定義に対する判定 (要約の末尾) -----------------------------------
section_criteria() {
  printf '## 完了の定義に対する判定'
  [ "$CRITERIA" = off ] || printf ' (snapshot-diff.py --criteria %s)' "$CRITERIA"
  printf '\n'
  if [ -n "$CRITMD" ] && grep -q '^## 9\. ' "$CRITMD"; then
    # 相手が `BEFORE` のときは、どの 1 枚と比べた表かを先に書く (上の差分とは相手が違う)
    [ "$CRITMD" = "$DIFFMD" ] || printf '\n相手は `BEFORE` のスナップショット `%s` です (上の差分の相手は前回のスナップショット)。\n' "$JUDGE_BEFORE"
    sed -n '/^## 9\. /,$p' "$CRITMD" | sed '1d'   # 見出しは上で出している
  elif [ "$CRITERIA" = off ]; then
    printf '\n(CRITERIA=off なので出していない)\n'
  elif [ -n "$CRITMD" ] && [ "$CRITMD" != "$DIFFMD" ]; then
    # `BEFORE` との判定が表まで届かなかった (道具の文句をそのまま出す)
    printf '\n(`BEFORE` のスナップショットとの判定表を組めなかった)\n\n```\n'
    cat "$CRITMD"
    printf '```\n'
  else
    printf '\n(前回のスナップショットが無いか DIFF=0 なので判定できない)\n'
  fi
}
section_criteria
