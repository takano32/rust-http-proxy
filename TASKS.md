# TASKS.md — 未着手のタスク

`rust-http-proxy` の**まだ着手していないタスクだけ**をここに置く (2026-10-22、T24.13)。入り口は [`TODO.md`](TODO.md) (どの文書・台帳に何があるかの索引)。
台帳の決まり (済んだら移す・番号・版・デプロイまでの進め方) と呼び方は [`docs/ledger.md`](docs/ledger.md) にある (T39.1)。

## いま開いているタスク

### タスク 47 (2026-12-18 に起こした: `0.46.82` 12.1 時間締め実測で見つけた `profile-sample` CPU・既知ピア断続失敗ホスト・origin プール期限切れ・`connect_p95` ノイズ・`connect_negative` 回復率・`--closeout` `ZERO` 選定の改善)

`T47.0`〜`T47.5` の 6 本はすべて実装・検査済み (`docs/tasks/T47.md` へ移した、`0.47.5`)。残りはデプロイ後の 12 時間締め (`T47.99`)。

- [ ] **T47.99 締める**
  - 前提: `T47.0`〜`T47.5` の実装・検査・版上げ (`0.47.5`)・`main` 反映・CI 通過・リリース公開後、`tokyo.sorahost.net:60357` へデプロイして 12 時間経過後に `scripts/collect-deployed.sh --closeout tokyo.sorahost.net:60357 status/tokyo` を実行して実測で確かめる。
