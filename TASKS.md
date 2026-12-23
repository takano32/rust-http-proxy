# TASKS.md — 未着手のタスク

`rust-http-proxy` の**まだ着手していないタスクだけ**をここに置く (2026-10-22、T24.13)。入り口は [`TODO.md`](TODO.md) (どの文書・台帳に何があるかの索引)。
台帳の決まり (済んだら移す・番号・版・デプロイまでの進め方) と呼び方は [`docs/ledger.md`](docs/ledger.md) にある (T39.1)。

## いま開いているタスク

### タスク 53 (2026-12-23 に起こした: `0.52.90` 14.8 時間締め実測に基づく継続改善 — `dns_slow` anomaly S/N・`login.microsoftonline.com` DNS 引き直し・低転送量窓の `conn` CPU・`silent_closes` 増加要因・`gh-push-api.py` 仕上げ。`T53.0`〜`T53.90` + `T53.99`)

- [ ] **T53.99 締める**
  - 前提: `T53.0`〜`T53.90` の実装・検査・版上げ (`0.53.90`)・`main` 反映・CI 通過・リリース公開後、`tokyo.sorahost.net:60357` へデプロイして 12 時間経過後に `scripts/collect-deployed.sh --closeout tokyo.sorahost.net:60357 status/tokyo` を実行して実測で確かめる。
