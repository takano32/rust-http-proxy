# TASKS.md — 未着手のタスク

`rust-http-proxy` の**まだ着手していないタスクだけ**をここに置く (2026-10-22、T24.13)。入り口は [`TODO.md`](TODO.md) (どの文書・台帳に何があるかの索引)。
台帳の決まり (済んだら移す・番号・版・デプロイまでの進め方) と呼び方は [`docs/ledger.md`](docs/ledger.md) にある (T39.1)。

## いま開いているタスク

### タスク 49 (2026-12-19 に起こした: `0.48.6` 12.4 時間締め合格後の継続改善 — `errors` anomaly S/N・DNS 負キャッシュ・`idle-watch`・長大ファイル分割・全クレート・Web UI・スクリプト・試験拡充)

- [ ] **T49.99 締める**
  - 前提: `T49.0`〜`T49.65` のうち次のデプロイに含める実装・検査・版上げ・`main` 反映・CI 通過・リリース公開後、`tokyo.sorahost.net:60357` へデプロイして 12 時間経過後に `scripts/collect-deployed.sh --closeout tokyo.sorahost.net:60357 status/tokyo` を実行して実測で確かめる。
