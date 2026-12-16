# TASKS.md — 未着手のタスク

`rust-http-proxy` の**まだ着手していないタスクだけ**をここに置く (2026-10-22、T24.13)。入り口は [`TODO.md`](TODO.md) (どの文書・台帳に何があるかの索引)。
台帳の決まり (済んだら移す・番号・版・デプロイまでの進め方) と呼び方は [`docs/ledger.md`](docs/ledger.md) にある (T39.1)。

## いま開いているタスク

### タスク 45 (2026-12-16 に起こした: 0.44.12 締め実測で見つけた裏スレッド CPU・非 UTF-8 入力・DNS 回転ホスト・中継 CPU 指標の改善)

T44.99 で `0.44.12` の 60.7 時間実測を締めた結果から起こした次の改善サイクル (12 時間周期運用、2026-12-14 利用者の指示)。

- [ ] **T45.0 `cache-probe` の間引き条件を実使用率ベースに広げて無駄ポーリング CPU を削る**
  - 目的: `0.44.12` 60.7 時間実測で `cache-probe` は 3.46 秒/24 時間 (61 us/秒) と裏スレッド 3 位のまま。メモリキャッシュに 1 件 (540 KiB / 予算 185.9 MiB = 0.28%) 入っているだけで `mem_used == 0` が偽になり、5 秒周期から 30 秒周期へ緩まなかった。
  - 変更箇所: `crates/cache/src/cache/probe.rs`
  - やること: `next_probe_interval` にメモリ予算 `mem_limit` を渡し、圧迫・ディスク割当探索・バラストが無く `mem_used` が予算の 10% 以下なら `IDLE_PROBE_INTERVAL` (30 秒) へ緩め、10% 超または圧迫検知で即座に既定間隔 (5 秒) へ戻す。単体試験を追加する。
  - 受け入れ基準: 境界値 (0%・10%・10% 超・圧迫時・バラストあり) の単体試験が通り、全検査が通ること。
  - 値打ち: 高 (裏スレッド CPU の 3 位 `cache-probe` を約 80% 削減)。

- [ ] **T45.1 非 UTF-8 の要求行・ヘッダーを `ERROR` ログではなく `400 Bad Request` (`refuse`) で処理する**
  - 目的: `0.44.12` 60.7 時間実測の `/log` で唯一の `error` 行が `stream did not contain valid UTF-8` だった。`crates/server/src/conn/header_read.rs` の `read_line` が返した `InvalidData` を拾わず `conn.rs` が `log_error!` で出しており、応答も返さず `rejected_requests` にも数えていない。
  - 変更箇所: `crates/server/src/conn/first_line.rs`、`crates/server/src/conn/header_read.rs`
  - やること: 要求行およびヘッダー読み取りでの `io::ErrorKind::InvalidData` を `refuse(..., BadRequestReason::Malformed, 400, "Bad Request", ...)` に流し、レート制限付き WARN・`/errors` 個票・`400 Bad Request` 応答で閉じる。再現試験を追加する。
  - 受け入れ基準: 要求行・ヘッダー双方へ非 UTF-8 バイト列を送る再現試験で `400 Bad Request` が返り `rejected_requests` が増え、`ERROR` ログが出ないこと。
  - 値打ち: 高 (バイナリ走査による `/log` の `error` 汚染を 0 にする)。

- [ ] **T45.2 DNS の安定ホスト引き直しバックオフ上限を 16 倍 (960 秒) に広げ、CDN 回転ホストの重複引き直しも抑える**
  - 目的: `0.44.12` 60.7 時間実測で `api.ipinfo.io` (579 回)・`icanhazip.com` (577 回) など無変化ホストがまだ 6 分ごとに引き直され、`login.live.com` (2,259 回)・`gsa.apple.com` (1,726 回)・`login.microsoftonline.com` (1,164 回)・`www.data.jma.go.jp` (967 回) の上位 4 回転ホストだけで全引き直しの 38.7% (6,116 / 15,789 回) を占めている。
  - 変更箇所: `crates/net-dns/src/dns/entry.rs`、`crates/net-dns/src/dns/warm.rs`
  - やること: 無変化時の `BACKOFF_MAX_SHIFT` を `3` (8 倍 = 480 秒) から `4` (16 倍 = 960 秒) へ引き上げ、さらに旧アドレス集合と新アドレス集合に 1 つ以上の重なりがある回転 CDN プールでは `unchanged_streak` を 0 に戻さず上限 `2` (4 倍 = 240 秒) まで緩やかに伸ばす (重なり 0 の完全切替時は即 0 に戻し、`changes` 計数は従来どおり正確に残す)。単体試験を追加する。
  - 受け入れ基準: 完全一致・部分重複 (CDN 回転)・完全切替 (重なり 0) の各境界試験が通り、全検査が通ること。
  - 値打ち: 高 (裏の DNS 引き直し回数をさらに半減級に削減)。

- [ ] **T45.3 判定表 `T43` の `conn` 役 CPU 行に 24 時間転送量と中継 CPU/MiB (`us/MiB`) を併記する**
  - 目的: `0.44.12` の T44.99 締めで `conn_split.relay` が `100.9 → 235.7 us/中継秒` (2.34 倍) で判定できずになったが、実態は 24 時間転送量が `34.2 → 101.9 GB` (2.98 倍) に増え、転送量あたりでは `673 → 333 ns/KB` (0.49 倍) と半減していた。判定表だけ読むと中継 CPU の悪化と誤認しやすい。
  - 変更箇所: `scripts/criteria/t43.py`、`scripts/test_snapshot_criteria_t43.py`
  - やること: `T43` の 5 行目の判定式・過去互換は変えず、実測列の表示だけ備考に前後窓の転送量 (GB) と中継 CPU/MiB (`us/MiB`) を併記する (`bytes` 欄が無い古い材料では省略)。回帰試験を追加する。
  - 受け入れ基準: 既存の `test_snapshot_criteria_t43.py` を壊さず、転送量併記の試験と全検査が通ること。
  - 値打ち: 中〜高 (12 時間・24 時間締めでのトラフィック密度変動による誤認をなくす)。

- [ ] **T45.99 締める**
  - 前提: `T45.0`〜`T45.3` を実装・検査・版上げして `main` 反映・`release.yml` でタグと配布物を作り、`tokyo.sorahost.net:60357` へデプロイして 12 時間経過後に `scripts/collect-deployed.sh --closeout tokyo.sorahost.net:60357 status/tokyo` (判定表 `T43`) で実測確認する。
