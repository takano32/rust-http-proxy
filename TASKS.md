# TASKS.md — 未着手のタスク

`rust-http-proxy` の**まだ着手していないタスクだけ**をここに置く (2026-10-22、T24.13)。入り口は [`TODO.md`](TODO.md) (どの文書・台帳に何があるかの索引)。
台帳の決まり (済んだら移す・番号・版・デプロイまでの進め方) と呼び方は [`docs/ledger.md`](docs/ledger.md) にある (T39.1)。

## いま開いているタスク

### タスク 47 (2026-12-18 に起こした: `0.46.82` 12.1 時間締め実測で見つけた `profile-sample` CPU・既知ピア断続失敗ホスト・origin プール期限切れ・`connect_p95` ノイズ・`connect_negative` 回復率・`--closeout` `ZERO` 選定の改善)

`T46.99` で `0.46.82+583d8f21` の 12.1 時間実測 (`status/tokyo/2026-12-18T102538Z-*`) を締めた結果 (`T43` 基準 15/16 合格、唯一の届かず `known_peer_web_errors` は外部断続失敗 7 ホストが 561/563 = 99.64% で本体リグレッション無し) から抽出した次期改善サイクル (`T47.0`〜`T47.5` + `T47.99`。12 時間周期運用・継続改善方針)。

- [ ] **T47.0 `profile-sample` 役の CPU 2.10 倍増 (`62 → 130 us/秒`・`3.36 → 6.11 us/標本`) の原因調査と削減**
  - 目的: `0.45.81` → `0.46.82` で `profile-sample` の CPU が `62 → 130 us/秒` (2.10 倍)、1 標本あたり `3.36 → 6.11 us` (1.82 倍)、`/profile` 上位スレッド 1 位 (`528 ms`) へ増加した原因を特定し、`0.45.81` 水準 (`≤ 70 us/秒`) 以下へ戻す。
  - 変更箇所: `crates/metrics-profile/src/profile/{sampler.rs,threads.rs}`、`crates/sysinfo/src/sysinfo/proc/{tasks.rs,kept.rs}`
  - やること: `T46` での `profile-sample` / `/proc` 読み取り・スレッド保持キャッシュの変更差分と `TaskStatFiles` 再オープン／全スレッド走査頻度を計測・プロファイルし、不要な `/proc/<pid>/task` 再走査や `openat`/`read` の増加を削減する。
  - 受け入れ基準: 手元プロファイルおよび単体試験で `profile-sample` の 1 標本コスト増加原因が解消され、既存試験と `scripts/check-all.sh` が全通過すること。
  - 値打ち: 高 (裏スレッド中最大の CPU 消費源を約半減し、cgroup CPU に余裕を戻す)。

- [ ] **T47.1 `known_peer_web_errors` における断続成功・高失敗率の外部ホスト分離 (健全ピア定義または判定表 `T47` の見直し)**
  - 目的: `T46.99` で `known_peer_web_errors` が `0.01295 → 0.04616` で唯一の届かずとなったが、563 件中 **561 件 (99.64%)** が「過去に十数回成功しているが直近 90〜100% タイムアウトする」外部 7 ホスト (`*.skifi-ns.ru`・`*.asesoriasnvr.cl`・`162.55.14.25:80`) だった。一度でも成功しただけで永久に既知ピア扱いになるため、外部の断続失敗ホストが本体リグレッション判定を覆い隠している。
  - 変更箇所: `crates/metrics-core/src/metrics/host_table.rs`、`scripts/criteria/{t41.py,rules.py}`、`scripts/snapshot_criteria.py`、`scripts/test_snapshot_criteria_*.py`
  - やること: 本体側の「既知健全ピア」判定 (例: 累計成功数だけでなく成功率下限や直近連続失敗での降格) または判定表 `T47` の補助列・除外条件を設計し、外部の高失敗率ホストと本体起因の既知ピア失敗を切り分けられるようにする。実測スナップショット由来の回帰テストを追加する。
  - 受け入れ基準: `0.46.82` のような外部断続失敗 7 ホスト支配ケースで誤って届かずにならず、通常 Web ホストのエラー率上昇は確実に検知できることを単体試験で確認すること。
  - 値打ち: 高 (12 時間締め判定の信頼性を高め、真のリグレッションを見逃さない)。

- [ ] **T47.2 `origin_connections.pool` の `discard_expired: 124 / misses: 139` (`pool_hit_ratio: 0.1636`) 改善**
  - 目的: `0.46.82` の 12.1 時間実測で HTTP forward オリジン接続プールの `hits: 27` に対し `misses: 139`・`discard_expired: 124` (`discard_peer_closed: 0`) となっており、プールへ戻された接続の大半が再利用前にアイドル期限切れで破棄されている。
  - 変更箇所: `crates/origin/src/pool.rs`、`crates/config/src/config/{defaults.rs,settings.rs}`、`crates/origin/src/pool/tests.rs`
  - やること: 本番の forward リクエスト間隔分布を `/recent` から確認し、既定のプールアイドル TTL・掃除周期および peer-closed 検出 (`MSG_PEEK`) との兼ね合いを見直して、不要な期限切れ破棄を減らし `pool_hit_ratio` を改善する。
  - 受け入れ基準: アイドル期限切れと peer-closed の境界試験が通り、既存結合試験・`scripts/check-all.sh` が全通過すること。
  - 値打ち: 中 (HTTP forward 経路の TCP 再確立コストとレイテンシ削減)。

- [ ] **T47.3 `connect_p95` anomaly (5 件 / 0.412 件/時) のノイズ抑制**
  - 目的: `0.46.82` の 12.1 時間で `connect_p95` anomaly が 5 件 (`connect-rtt p95 512〜1,300 ms` vs 1 時間ベースライン `1.0 ms`、5 分窓 56〜69 本) 発火したが、`/recent` の `ms.connect − rtt_ms.origin` p95 は `+0.6 ms`・`syn_retrans` は 2 本のみで、少数の遅い外部宛先や SYN 再送が 5 分窓の p95 を押し上げるノイズとなっている。
  - 変更箇所: `crates/metrics-watch/src/anomaly/{detector.rs,mod.rs,text.rs}`、`crates/metrics-watch/src/anomaly/detector_tests.rs`
  - やること: `connect_p95` 発火条件 (最小標本数・単一/少数宛先集中時の扱い・連続窓確認・ベースライン下限) を見直し、実害のない単発 SYN 再送や特定外部宛先由来の誤警報を抑制しつつ、プロキシ全体の確立遅延は確実に検知する。
  - 受け入れ基準: 正常系＋少数遅延宛先混入ケースで誤発火せず、全体遅延ケースで発火することを単体試験で確認すること。
  - 値打ち: 中 (`/events` とダッシュボードの異常通知の S/N 比改善)。

- [ ] **T47.4 `connect_negative` の低回復率 (`opened: 1,013` / `probes: 376` / `recovered: 8` = 2.1%) に対するプローブ間隔・バックオフ最適化**
  - 目的: `T46.0` で `connect_negative` が機能し始め 12.1 時間で `skipped: 641` 件の 3 秒タイムアウトを回避できたが、`probes: 376` 回に対し回復は `recovered: 8` 件 (2.1%) に留まり、依然として `timeout` が `146.36 件/時` 発生している。
  - 変更箇所: `crates/net-conn/src/net/negative.rs`、`crates/config/src/config/{defaults.rs,settings.rs}`
  - やること: 連続失敗時の指数バックオフ上限・初期クールダウン・sweep 保持時間を見直し、回復見込みの低い宛先への無駄な再プローブを減らして `skipped` 比率をさらに引き上げる (通常宛先の一時障害からの回復遅延は許容範囲に抑える)。
  - 受け入れ基準: 連続失敗・回復・上限到達・エントリ上限 (`evicted`) の単体試験が通り、既存試験が全通過すること。
  - 値打ち: 高 (3 秒タイムアウト待ちスレッドと fd の滞留をさらに削減)。

- [ ] **T47.5 `scripts/collect-deployed.sh --closeout` のホスト再起動時 `ZERO` 自動選定改善**
  - 目的: `T46.99` のようにデプロイ後にホスト再起動が 1 回起きた場合、現在の `--closeout` は同一版の最初の起動 (`2026-12-17T154437Z`) を `ZERO` に選び、現在の稼働に合う再起動後の起動 (`2026-12-17T221835Z`) を「2 回目以降の起動」として外すため、手動で `ZERO=...` を渡す必要があった。
  - 変更箇所: `scripts/collect-deployed.sh`、`scripts/test_collect_deployed.py`
  - やること: 現在の稼働の `boot.id` / 起動時刻と一致する最新の `-start-snapshot.json` が存在する場合は、窓の途中のホスト再起動があった旨を明記した上でそれを `ZERO` 候補として自動選択 (または明示フラグで切替) できるようにし、単体試験を追加する。
  - 受け入れ基準: `test_collect_deployed.py` にホスト再起動ありケースの試験を追加し、`shellcheck`・`python3 -m unittest discover -s scripts` が全通過すること。
  - 値打ち: 中 (12 時間締め自動化時の手動 `ZERO=` 指定を不要にし、運用ミスを防ぐ)。

- [ ] **T47.99 締める**
  - 前提: `T47.0`〜`T47.5` の実装・検査・版上げ・`main` 反映・CI 通過・リリース公開後、`tokyo.sorahost.net:60357` へデプロイして 12 時間経過後に `scripts/collect-deployed.sh --closeout tokyo.sorahost.net:60357 status/tokyo` を実行して実測で確かめる。
