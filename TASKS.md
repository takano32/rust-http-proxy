# TASKS.md — 未着手のタスク

`rust-http-proxy` の**まだ着手していないタスクだけ**をここに置く (2026-10-22、T24.13)。入り口は [`TODO.md`](TODO.md) (どの文書・台帳に何があるかの索引)。
台帳の決まり (済んだら移す・番号・版・デプロイまでの進め方) と呼び方は [`docs/ledger.md`](docs/ledger.md) にある (T39.1)。

## いま開いているタスク

### タスク 54 (2026-12-24 に起こした: `0.53.90` 12.3 時間締め実測に基づく修正・継続改善 — `emergency_flush` 85% 閾値とキャッシュ自動予算 90% 上限の不整合解消・`/events` ライフサイクル保護・`cache` 自動予算余裕・`dns-refresh` 4 秒失敗・`origin` プール高命中維持。`T54.0`〜`T54.4` + `T54.99`)

- [ ] **T54.0 `emergency_flush` (`EMERGENCY_MEM_PCT = 85%`・30 秒周期) とメモリキャッシュ自動予算 (`cgroup_keep_free = 10%` = 90% 上限) の不整合を解消し、定常キャッシュ満杯時の 30 秒連打・`/events` 溢れ・`cache-probe` CPU 2.24 倍を防ぐ**
  - 目的: `0.53.90` 12.3 時間締めで forward メモリキャッシュが 186.9 MiB / 198.6 MiB まで埋まった結果、`cgroup_unreclaimable` が 219/256 MiB (85.5%) に定常滞在し、キャッシュ自動予算上限 (90%) 以下にもかかわらず `emergency_flush` が 30 秒ごとに 512 件連続発火して `/events` リングを 512/512 占有 (`start` 押し出しで `無言の再起動` が判定できず) かつ `cache-probe` CPU を 24 → 53 us/秒 (2.24 倍 → `時間で決まる裏の役割` 1.16 倍で届かず) へ押し上げた。
  - 変更箇所: `crates/metrics/src/persist.rs`、`crates/metrics/src/persist/memory.rs`、`crates/metrics/src/persist/tests.rs`、`crates/metrics/src/tick.rs`
  - やること: (1) `memory_danger_from` の cgroup 危険判定を、回収可能な `cache.memory` を除いた実危険域またはキャッシュ自動予算上限 (90%) を超える高水準 (例: `EMERGENCY_MEM_PCT` 引き上げ or `cgroup_unreclaimable - cache_memory` 併用) へ整合させ、(2) 同一理由での連続 `emergency_flush` に指数バックオフ/ヒステリシスを入れて定常状態で `/events` とディスク同期を連打しないようにし、単体テストを追加する。
  - 受け入れ基準: `cargo test -p proxy-metrics` および `scripts/check-all.sh` が全通過すること。

- [ ] **T54.1 256 MiB cgroup 環境におけるメモリキャッシュ自動予算 (`cgroup_keep_free_bytes = 10%`) と `budget_evictions` の安全余裕を再点検する**
  - 目的: `0.53.90` 実測では `cache.memory` が 186.9 MiB / 198.6 MiB に達した時点で `cgroup` 使用量が 223.8 MiB (回収不可 219.7 MiB = 85.8%) となり、OOM までの余白が約 32 MiB まで詰まった (`budget_evictions = 3`)。
  - 変更箇所: `crates/cache/src/`、`crates/cachemem/src/`
  - やること: `cgroup_keep_free_bytes` の割合・下限値と `emergency_flush` 閾値の段差が逆転しない設計関係を単体テストで固定し、256 MiB 級コンテナでも安全余白を保てるよう調整・検証する。
  - 受け入れ基準: `cargo test -p proxy-cache -p proxy-cachemem` および `scripts/check-all.sh` が全通過すること。

- [ ] **T54.2 `/events` リング満杯時でも起動 `start`・`shutdown` や `anomaly` 監視が `pressure` 連打で欠落しない保護策を検証する**
  - 目的: `0.53.90` 実測で `pressure` 512 件が `/events` リングを埋め尽くし、起動 08:47:09Z の `start` イベントが押し出されて `無言の再起動` 判定が不能になった。
  - 変更箇所: `crates/metrics/src/events.rs`、`crates/metrics-types/src/`
  - やること: `EventKind::Pressure` 等の連続イベントの重複畳み込みまたはクールダウン制御を検証し、`start` / `shutdown` / `anomaly` 履歴が長時間の圧迫状態でも保護されることを単体テストで確認する。
  - 受け入れ基準: `cargo test -p proxy-metrics -p proxy-metrics-types` および `scripts/check-all.sh` が全通過すること。

- [ ] **T54.3 `dns-refresh` の失敗 3 回 (最大 4,000.1 ms) および上位回転ホスト (`login.microsoftonline.com` 11.5 回/時・`mobile-api.haodf.com` 86 回/12.3h) の挙動を検証する**
  - 目的: `0.53.90` 実測で `dns-refresh` 合計は 188.9 回/時 (前比 1.17 倍 < 1.5 倍)・`stale_retries = 0.00%` と良好だったが、引き直し失敗が 3 回 (最大 4,000.1 ms = 4 秒上限) 発生し、死んだ/不安定ホスト `mobile-api.haodf.com` が引き直し上位 (86 回 / 12.3h) に入った。
  - 変更箇所: `crates/net-dns/src/dns/`
  - やること: 4 秒タイムアウト失敗時のバックオフ・再試行抑止と、エラー 100% ホストに対する不要な裏引き直し抑止の余地を境界テストで検証する。
  - 受け入れ基準: `cargo test -p proxy-net-dns` および `scripts/check-all.sh` が全通過すること。

- [ ] **T54.4 高転送量窓 (`2.8 GiB` / `cache.stores = 108`) での `origin_connections.pool` 高命中 (`75.15%`) と `discard_expired` (22 件) / `discard_peer_closed` (5 件) の挙動を検証する**
  - 目的: `0.53.90` 実測では forward トラフィック増加に伴い `origin_connections.pool` 命中率が `0% → 75.15%` (127 hits / 42 misses) へ大きく向上した一方、`discard_expired` 22 件・`discard_peer_closed` 5 件が発生した。
  - 変更箇所: `crates/origin/src/`
  - やること: 高再利用時のアイドルプール保持・先閉じ検知・期限切れ回収の境界条件を単体テストで確認する。
  - 受け入れ基準: `cargo test -p proxy-origin` および `scripts/check-all.sh` が全通過すること。

- [ ] **T54.99 締める**
  - 前提: `T54.0`〜`T54.x` の実装・検査・版上げ・`main` 反映・CI 通過・リリース公開後、`tokyo.sorahost.net:60357` へデプロイして 12 時間経過後に `scripts/collect-deployed.sh --closeout tokyo.sorahost.net:60357 status/tokyo` を実行して実測で確かめる。
