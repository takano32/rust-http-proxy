#!/bin/bash
# scripts/collect-deployed.sh の取得・集計セクション補助ライブラリ (T46.80 で分離)。
# shellcheck shell=bash
# shellcheck disable=SC2154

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
    FOLLOW_PLAN=$(python3 "$SCRIPT_DIR/collect_follow.py" follow-plan "$OUT") || FOLLOW_PLAN=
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
        off=$(python3 "$SCRIPT_DIR/collect_follow.py" next-offset "$f" 2>/dev/null) || off=null
        page=$((page + 1))
      done
      JOIN_ARGS+=("@$part:$why" "${files[@]}")
    done <<<"$FOLLOW_PLAN"
    FOLLOW_MS=$(($(now_ms) - FOLLOW_START))
    if [ "${#JOIN_ARGS[@]}" -gt 0 ]; then
      FOLLOW_NOTE=$(python3 "$SCRIPT_DIR/collect_follow.py" follow-join "$OUT" "$FOLLOW_MS" "$SNAP_MS" "$MAX_PAGES" "$FOLLOW_SECS" "${JOIN_ARGS[@]}") || FOLLOW_NOTE='**繋げなかった** (スナップショットは 1 枚目のまま)'
    fi
  fi
}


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
    off=$(python3 "$SCRIPT_DIR/collect_follow.py" next-offset "$PROFILE60" 2>/dev/null) || off=null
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
      off=$(python3 "$SCRIPT_DIR/collect_follow.py" next-offset "$pf" 2>/dev/null) || off=null
      page=$((page + 1))
    done
    if [ "${#pages[@]}" -gt 1 ]; then
      PROFILE_NOTE=$(python3 "$SCRIPT_DIR/collect_follow.py" profile-join "$PROFILE60" "${pages[@]}") || PROFILE_NOTE='繋げなかった (1 枚目のまま)'
    fi
  fi
  # 取れた (繋いだあとの) `/profile?res=60`。要点の `conn` 役の内訳の行 (T40.1) と、判定表の「後」の材料に渡す
  PROFILE_AFTER=$PROFILE60
  [ -f "$PROFILE_AFTER" ] || PROFILE_AFTER=
  [ -f "$DAILY" ] || DAILY=
}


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
    if python3 "$SCRIPT_DIR/anonymize-snapshot.py" -q "$OUT" -o "$ANON_OUT" "${ANON_SIDES[@]}"; then
      ANON_NOTE="\`$ANON_OUT\`"
      [ "${#ANON_SIDES[@]}" -gt 0 ] && ANON_NOTE="$ANON_NOTE (隣の口 $((${#ANON_SIDES[@]} / 2)) つも同じ表で)"
    else
      rm -f "$ANON_OUT"
      echo "anonymize-snapshot.py failed (no .anon.json this time)" >&2
      ANON_NOTE='**作れなかった**'
    fi
  fi
}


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
    if GIVEN_NOTE=$(python3 "$SCRIPT_DIR/collect_follow.py" given-profile "$GIVEN_PROFILE"); then
      printf -- '- 前の `/profile?res=60` (`PROFILE_BEFORE`): 手で渡された `%s` (%s) を判定表の `--profile-before` に使う\n' "$GIVEN_PROFILE" "$GIVEN_NOTE"
    else
      printf -- '- **`PROFILE_BEFORE` の `/profile?res=60` が使えない**: `%s` (%s。判定表の `--profile-before` は渡されなかったときと同じに選ぶ)\n' "$GIVEN_PROFILE" "${GIVEN_NOTE:-確かめられなかった}"
      echo "PROFILE_BEFORE=$GIVEN_PROFILE is not a usable /profile?res=60 JSON (choosing --profile-before as if it were not given)" >&2
      GIVEN_PROFILE=
    fi
  fi
}


# --- 切れた部の続きを取る (--full。T15.0) -----------------------------
# スナップショット 1 枚は部ごとに 256 KiB で切れる (`truncated`)。`offset=` を持つ 3 つの部だけ、
# `next_offset` が `null` になるまで**追加の URL で**引いて別ファイルに落とす。
# `recent` と `hosts` は上の「続きを追う」(T22.5) で繋いだあとなので、ここに来るのはまだ切れている
# ときだけ (続きは繋いだ部の `next_offset` から引く)
# 続きはどれも重い口 (同時 1 本) なので順に引き、断られたら `Retry-After: 1` に従う。
fetch_full_pages() {
  if [ "$FULL" = 1 ]; then
    printf -- '- `--full`: 切れた部の続きを `offset=` で追います (重い口は同時 1 本なので順に引きます)\n'
    PAGES=$(python3 "$SCRIPT_DIR/collect_follow.py" full-plan "$OUT") || PAGES=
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
        next=$(python3 "$SCRIPT_DIR/collect_follow.py" next-offset "$f" 2>/dev/null) || next=null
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


# --- 要点 ---------------------------------------------------------------------
# CPU の表の `conn` 役の内訳の行 (T40.1) は、取れていれば 24 時間ぶんの `/profile?res=60` (`--profile`) で出す
# (無ければスナップショットの `/profile` の部の 1 時間ぶん。どちらを使ったかは行に出る)
section_summary() {
  printf '## 要点\n\n'
  python3 "$SCRIPT_DIR/snapshot-summary.py" "$OUT" ${PREV:+--prev "$PREV"} \
    ${STATUS_BEFORE:+--status-before "$STATUS_BEFORE"} \
    ${PROFILE_AFTER:+--profile "$PROFILE_AFTER"} || echo '(要点を組めなかった)'
  printf '\n'
}


# --- ホスト別 (status-diff.py) ------------------------------------------------
section_hosts() {
  printf '## ホスト別 (status-diff.py)\n\n```\n'
  if [ "$DIFF" = 1 ] && [ -n "$PREV" ]; then
    "$SCRIPT_DIR/status-diff.py" "$PREV" "$OUT" ${AAAA:+--aaaa "$AAAA"} --min-timed 1 --top 40 2>&1 ||
      echo '(status-diff.py が失敗した)'
  else
    "$SCRIPT_DIR/status-diff.py" "$OUT" ${AAAA:+--aaaa "$AAAA"} --sort slow --top 40 2>&1 ||
      echo '(status-diff.py が失敗した)'
  fi
  printf '```\n\n'
}


# --- ダッシュボードの読み方 (check-dashboard.js) ------------------------------
section_dashboard() {
  printf '## ダッシュボード (check-dashboard.js)\n\n```\n'
  if [ "$DASHBOARD" = 1 ] && command -v node >/dev/null 2>&1; then
    python3 "$SCRIPT_DIR/collect_follow.py" dashboard-inputs "$OUT" "$work/history.json" "$work/status.json"
    node "$SCRIPT_DIR/check-dashboard.js" "$work/history.json" "$work/status.json" 2>&1 ||
      echo '(check-dashboard.js が失敗した)'
  else
    echo '(飛ばした: node が無いか DASHBOARD=0)'
  fi
  printf '```\n\n'
}


# --- 手元から見た待ち (probe-deployed.sh) -------------------------------------
section_probe() {
  printf '## 手元から見た待ち (probe-deployed.sh)\n\n```\n'
  if [ "$PROBE" = 1 ]; then
    "$SCRIPT_DIR/probe-deployed.sh" "$PROXY" 2>&1 || echo '(probe-deployed.sh が失敗した)'
  else
    echo '(飛ばした: PROBE=0)'
  fi
  printf '```\n\n'
}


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

