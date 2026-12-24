# TASKS.md — 未着手のタスク

`rust-http-proxy` の**まだ着手していないタスクだけ**をここに置く (2026-10-22、T24.13)。入り口は [`TODO.md`](TODO.md) (どの文書・台帳に何があるかの索引)。
台帳の決まり (済んだら移す・番号・版・デプロイまでの進め方) と呼び方は [`docs/ledger.md`](docs/ledger.md) にある (T39.1)。

## いま開いているタスク

### タスク 54 (2026-12-24 に起こした: `T54.0`〜`T54.90` 実装済み・`0.54.90` リリース準備完了。残りは `T54.99` 締めのみ)

- [ ] **T54.99 締める**
  - 前提: `0.54.90` の `main` 反映・CI 通過・リリース公開後、`tokyo.sorahost.net:60357` へデプロイして 12 時間経過後に `scripts/collect-deployed.sh --closeout tokyo.sorahost.net:60357 status/tokyo` を実行して実測で確かめる (`emergency_flush` 連打解消・`/events` `start` 保持・`cache-probe` CPU 回帰・`T48` 全項目再確認)。
