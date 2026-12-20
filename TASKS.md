# TASKS.md — 未着手のタスク

`rust-http-proxy` の**まだ着手していないタスクだけ**をここに置く (2026-10-22、T24.13)。入り口は [`TODO.md`](TODO.md) (どの文書・台帳に何があるかの索引)。
台帳の決まり (済んだら移す・番号・版・デプロイまでの進め方) と呼び方は [`docs/ledger.md`](docs/ledger.md) にある (T39.1)。

## いま開いているタスク

### タスク 51 (2026-12-20 に起こした: `0.50.90` 12.3 時間締め全 16 項目合格後の継続改善 — `cargo doc` CI 修正・`errors` anomaly S/N 改善・ダッシュボード容量余裕確保・DNS 回転 CDN 分析・ローカル検査強化)

- [ ] **T51.0 `crates/server/src/admit.rs:17` の曖昧な rustdoc リンクを修正し CI の `cargo doc` 検査をグリーンに戻す**
  - 目的: `v0.50.90` の `main` CI (`cargo doc --no-deps --workspace` with `-D warnings`) が `` [`admit`] `` の関数/モジュール曖昧リンク 1 件で失敗しているため修正する。
  - 変更箇所: `crates/server/src/admit.rs`
  - やること: `` [`admit`] `` を `` [`admit()`] `` へ修正し、`RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --workspace` が警告ゼロで通ることを確認する。
  - 受け入れ基準: `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --workspace` および `scripts/check-all.sh` が全通過すること。

- [ ] **T51.1 `/events` の `errors` anomaly で外部不安定ホストによる誤発火 (`0.811 件/時`) を抑える**
  - 目的: `0.50.90` 12.3 時間実測で `T50.1` により `known_peer_web_errors` は 6 件 / 22,262 試行 (`0.00027`) まで低下した一方、`/events` の `errors` anomaly は 5 分間 5〜6 件の外部タイムアウト・接続拒否で 10 件発火し 6〜13 分後に自然解除された。異常検知の S/N を高める。
  - 変更箇所: `crates/metrics-watch/src/anomaly/detector.rs`、`crates/metrics-watch/src/anomaly/tests/`
  - やること: `errors` anomaly の判定に `known_peer_web_errors` または失敗率条件を組み込めるか検証し、単体テストを追加する。
  - 受け入れ基準: 既存の本体障害検知を維持したまま外部断続ノイズでの誤発火を抑え、`cargo test -p proxy-metrics-watch` と `scripts/check-all.sh` が全通過すること。

- [ ] **T51.2 `dashboard.html` のサイズ余裕 (現在 86,939 B / 上限 90,112 B) を 5 KiB 以上確保する**
  - 目的: 残り余裕 3,173 B の状態だと今後の小変更で上限に抵触しやすいため、可読性と機能を保ちつつ冗長記述を整理する。
  - 変更箇所: `crates/web/src/dashboard.html`
  - やること: 重複 CSS ルールや冗長なヘルパー記述を整理し、`node scripts/check-dashboard.js` の全検査を維持したまま 85,000 B 以下を目指す。
  - 受け入れ基準: `node scripts/check-dashboard.js` および `scripts/check-all.sh` が全通過すること。

- [ ] **T51.3 `dns-refresh` 上位ホスト `login.live.com` (24.8 回/時・全体の 14.2%) の不要引き直し削減余地を検証する**
  - 目的: `0.50.90` の `dns.refreshes` は 174.6 回/時 (0.85 倍) と良好だが、単一ホスト `login.live.com` が 306 回 / 12.3 時間を占めている。
  - 変更箇所: `crates/net-dns/src/dns/`
  - やること: 回転 CDN 判定の窓長・バックオフ段数を実測分布と突合し、接続失敗 (`stale_retries`) を増やさずに引き直しを抑えられる条件を検証・必要に応じ調整する。
  - 受け入れ基準: `cargo test -p proxy-net-dns` および `scripts/check-all.sh` が全通過すること。

- [ ] **T51.4 `scripts/check-all.sh` に `cargo doc` 壊れリンク検査を追加し CI との差分を無くす**
  - 目的: `T51.0` のような `cargo doc -D warnings` の失敗をプッシュ前のローカルゲートで確実に検出できるようにする。
  - 変更箇所: `scripts/check-all.sh`、`README.md`
  - やること: `check-all.sh` に `doc` ステップ (`RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --workspace`) を追加し、実行時間と動作を確認する。
  - 受け入れ基準: `scripts/check-all.sh` が全項目通過すること。

- [ ] **T51.99 締める**
  - 前提: `T51.0`〜`T51.4` の実装・検査・版上げ・`main` 反映・CI 通過・リリース公開後、`tokyo.sorahost.net:60357` へデプロイして 12 時間経過後に `scripts/collect-deployed.sh --closeout tokyo.sorahost.net:60357 status/tokyo` を実行して実測で確かめる。
