# TASKS.md — 未着手のタスク

`rust-http-proxy` の**まだ着手していないタスクだけ**をここに置く (2026-10-22、T24.13)。入り口は [`TODO.md`](TODO.md) (どの文書・台帳に何があるかの索引)。
台帳の決まり (済んだら移す・番号・版・デプロイまでの進め方) と呼び方は [`docs/ledger.md`](docs/ledger.md) にある (T39.1)。

## いま開いているタスク

### タスク 51 (`0.51.90` デプロイ後 12 時間運用締め — 済んだ 91 本 `T51.0`〜`T51.90` は [`docs/tasks/T51.md`](docs/tasks/T51.md) へ移した)

- [ ] **T51.99 締める**
  - 前提: `T51.0`〜`T51.90` の実装・検査・版上げ (`0.51.90`)・`main` 反映・CI 通過・リリース公開後、`tokyo.sorahost.net:60357` へデプロイして 12 時間経過後に `scripts/collect-deployed.sh --closeout tokyo.sorahost.net:60357 status/tokyo` を実行して実測で確かめる。
