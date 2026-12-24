# TASKS.md — 未着手のタスク

`rust-http-proxy` の**まだ着手していないタスクだけ**をここに置く (2026-10-22、T24.13)。入り口は [`TODO.md`](TODO.md) (どの文書・台帳に何があるかの索引)。
台帳の決まり (済んだら移す・番号・版・デプロイまでの進め方) と呼び方は [`docs/ledger.md`](docs/ledger.md) にある (T39.1)。

## いま開いているタスク

### タスク 55 (2026-12-24 に起こした: `0.54.90` 9.1 時間運用締め後の継続改善 — 高キャッシュ充填下での `T54.0` 検証・`collect-deployed.sh` 起動跨ぎ表示・`local` 403 / 死んだホスト DNS 引き直し・`proxy-metrics` 並列試験安定化)

- [ ] **T55.0 高キャッシュ充填 (`~187 MiB`) 下での `T54.0` (`EMERGENCY_MEM_PCT = 92%` + 指数バックオフ) の実測確認と、`scripts/collect-deployed.sh` の `emergency_flush` 表示を現在 boot 範囲に絞る改善を検討する**
  - 根拠: `0.54.90` 9.1h 締めでは `cache.memory` が 7.9 MiB までしか埋まらず満杯近傍が未到達だったこと、および `/events` に残った前版 `v0.53.90` の古い `emergency_flush` 506 件がそのまま表示されたこと。
- [ ] **T55.1 `T48` 判定表の `local` 403 (`169.254.169.254` リンクローカル/クラウドメタデータ宛て 3 件) の扱いを確認・整理する**
  - 根拠: `0.54.90` で唯一の届かず項目だが、`PROXY_ALLOW_LOCAL` 既定で正当に遮断された非 Web ポート IP リテラルだった。
- [ ] **T55.2 `dns-refresh` の上位ホスト `mobile-api.haodf.com` (95 回 / 9.1h = 10.4 回/時) の引き直し挙動とエラー率を確認し、死んだホスト向けの不要更新抑止余地を調べる**
- [ ] **T55.3 `proxy-metrics` 並列実行時の `emergency_flush_persists_memory_breakdown_and_log_tail_across_abrupt_restart` 一時失敗の原因を切り分け、決定的に安定化する**
- [ ] **T55.4 `origin_connections.pool` 命中率 (今回 16.67%、`discard_expired` 10 / `discard_peer_closed` 1) と `silent_closes` (571.3 本/24h) の推移を監視・検証する**
- [ ] **T55.99 締める**
  - 前提: `0.55.x` を `tokyo.sorahost.net:60357` へデプロイし、途中再起動なしで 12 時間以上経過後に `scripts/collect-deployed.sh --closeout tokyo.sorahost.net:60357 status/tokyo` を実行して `T48` 全 16 項目 (`conn` 役 CPU・`時間で決まる裏の役割` 含む) を確認する。
