# TASKS.md — 未着手のタスク

`rust-http-proxy` の**まだ着手していないタスクだけ**をここに置く (2026-10-22、T24.13)。入り口は [`TODO.md`](TODO.md) (どの文書・台帳に何があるかの索引)。
台帳の決まり (済んだら移す・番号・版・デプロイまでの進め方) と呼び方は [`docs/ledger.md`](docs/ledger.md) にある (T39.1)。

## いま開いているタスク

### タスク 48 (2026-12-19 に起こした: `0.47.5` 13.0 時間締め実測で見つけた `conn_split.idle` / `idle-watch` 要求量連動 CPU・`T43` `conn` CPU 値付けの偽陽性・`profile-sample` 高トラフィック時 CPU・`--closeout` 短命 `BEFORE` 回避・`origin` プール残存期限切れの改善)

- [ ] **T48.0 `conn_split.idle` (`332.7 us/要求`・`conn` 全体の 31.0%) と `idle-watch` (`38 → 82 us/秒`) の高頻度要求時 CPU 削減**
  - 目的: `0.47.5` の 13.0 時間実測 (`2,752 本/時` = `0.46.82` の 2.11 倍) で、`conn_split.idle` が `11.86 秒` (`conn` CPU `38.22 秒` の 31.0%、`conn_split.request` `1.40 秒` の 8.5 倍)、`idle-watch` が `38 → 82 us/秒` (2.17 倍)、役割未割当が `32 → 73 us/秒` (2.27 倍) を占めた。時間別相関は `conn_split.idle` と要求数が `r = 0.990` で、接続終了時のスレッドプール復帰・`epoll` パーク／アンパーク・`idle-watch` 起床コストが要求数に比例して増えている。
  - 変更箇所: `crates/net-conn/src/net/{park.rs,workers.rs}`、`crates/proxy/src/proxy/` (接続ハンドラ・ワーカープール待機)
  - やること: `conn` ワーカーの待機・起床パスと `idle-watch` の登録／解除・タイムアウト監視の不要なシステムコール／ロック競合を計測・削減し、要求あたり `conn_split.idle` (`332.7 us/要求`) と `idle-watch` CPU を低減する。
  - 受け入れ基準: 手元ベンチまたは再現試験で `conn` 待機／起床コストまたは `idle-watch` CPU の削減が確認でき、既存試験と `scripts/check-all.sh` が全通過すること。
  - 値打ち: 高 (高トラフィック帯での `conn` CPU と総 CPU の最大の削減余地)。

- [ ] **T48.1 判定表 `T43` の `conn` 役 CPU 値付け見直し (`conn_split.idle` の要求量連動 `r = 0.990` と `relay` の転送量補正)**
  - 目的: `0.47.5` の 13.0 時間締め (要求 2.11 倍・転送量 2.47 倍) で、`conn_split.request` (`0.75 倍`)・要求あたり `conn_split.idle` (`377.0 → 332.7 us/要求`, `0.88 倍`)・転送量あたり `relay` (`91.3 → 58.5 us/MiB`, `0.64 倍`) の全要素が改善したにもかかわらず、現行 `T43` が `idle` を窓の秒で割り (`2.05 倍`)、`relay` を秒で割る (`1.33 倍`) ため `1.466 倍` の偽陽性「届かず」となった。
  - 変更箇所: `scripts/criteria/{t43.py,rules.py}`、`scripts/snapshot_criteria.py`、`scripts/test_snapshot_criteria_*.py`
  - やること: `conn_split.idle` の要求量連動 (`r = 0.990`) と `relay` の転送量 (`us/MiB`) を反映した新しい値付けまたは判定基準を設計・実装し、`0.46.82` → `0.47.5` のような高トラフィック変動時の偽陽性を防ぎつつ真の CPU リグレッションを確実に検知できるようにする。
  - 受け入れ基準: 実測パターン (`0.46.82` vs `0.47.5` 相当) で偽陽性にならず、CPU 単価悪化ケースで確実に「届かず」になる単体試験を追加し、`scripts/check-all.sh` が全通過すること。
  - 値打ち: 高 (12 時間締め判定表の信頼性を維持し、トラフィック倍増時の誤検知を排除)。

- [ ] **T48.2 `profile-sample` 役の高トラフィック時 CPU (`130 us/秒`・`/profile` 上位スレッド 1 位 `408 ms`) のさらなる削減**
  - 目的: `T47.0` により要求 2.11 倍下でも `profile-sample` は `130 → 130 us/秒` (要求あたり `359 → 170 us/要求` の 0.47 倍、cgroup 比率 `13.6% → 9.8%`) へ抑え込めたが、依然として `/profile` 上位スレッド 1 位 (`408 ms/h`) であり、`0.45.81` 水準 (`62 us/秒`) には届いていない。
  - 変更箇所: `crates/metrics-profile/src/profile/sampler.rs`、`crates/sysinfo/src/sysinfo/proc/{tasks.rs,kept.rs}`
  - やること: アクティブ窓での `/proc/<pid>/task` ディレクトリ再走査 (`readdir`) 頻度や既知スレッド再利用キャッシュ、サンプリング時の余分な `schedstat`/`stat` 読み取りをプロファイルし、`2,700+ req/h` の高トラフィック時でも `≤ 70 us/秒` を狙えるよう削減する。
  - 受け入れ基準: 単体試験で `/proc` 読み取り・走査回数の削減と精度維持が確認でき、`scripts/check-all.sh` が全通過すること。
  - 値打ち: 中〜高 (裏スレッド中最大の CPU 消費源をさらに半減)。

- [ ] **T48.3 `scripts/collect-deployed.sh --closeout` の `BEFORE` 選定で短命停止 (< 3 時間) を回避し `dns.refreshes` の「判定できず」を解消**
  - 目的: `0.47.5` 締めで直前の `0.46.82` 停止スナップショット (`2026-12-18T123809Z`, 稼働 43 分) が `BEFORE` に選ばれたため、`--profile-before` は 12.1 時間の `2026-12-18T102538Z` を自動採用した一方で、`BEFORE` 本体スナップショットの稼働が 3 時間未満となり `dns.refreshes` 合計が「判定できず」になった (12.1 時間版比では `195.2 → 236.0 回/時` = `1.21 倍` で合格)。
  - 変更箇所: `scripts/collect_follow.py`、`scripts/collect-deployed.sh`、`scripts/test_collect_follow.py`
  - やること: 前の版の直前停止スナップショットが `uptime_secs < 10800` (3 時間未満) の場合、手元の前の版の 3 時間以上稼働した最新スナップショットを `BEFORE` (または `dns.refreshes` 比較元) として選定・案内できるようにし、単体試験を追加する。
  - 受け入れ基準: 短命停止 (< 3h) と長時間スナップショット (≥ 12h) が混在するケースの単体試験が通り、`scripts/check-all.sh` が全通過すること。
  - 値打ち: 中 (誤デプロイ直後の再デプロイ時でも 12 時間締めが全項目判定可能になる)。

- [ ] **T48.4 `origin_connections.pool` の残存期限切れ破棄 (`discard_expired: 160 / misses: 174`) の原因切り分けと最適化**
  - 目的: `T47.2` (`DEFAULT_IDLE_TIMEOUT` `75s → 180s`) により `pool_hit_ratio` は `0.1636 → 0.2500` (+52.8%) へ改善し `discard_peer_closed: 0` を維持したが、依然として `misses: 174` のうち `discard_expired: 160` (92.0%) が再利用前にアイドル期限切れで破棄されている。
  - 変更箇所: `crates/origin/src/pool.rs`、`crates/origin/src/pool/tests.rs`
  - やること: 本番スナップショットの HTTP forward 宛先 (`162.55.14.25` 等) のリクエスト間隔分布を分析し、アイドル TTL やプール保持方針・上限数を見直す (接続先が先に切る場合は `MSG_PEEK` 検知と組み合わせて安全に処理)。
  - 受け入れ基準: プール保持・期限切れ・`MSG_PEEK` 破棄の単体試験と既存結合試験、`scripts/check-all.sh` が全通過すること。
  - 値打ち: 中 (HTTP forward 経路の TCP 再確立とレイテンシをさらに削減)。

- [ ] **T48.99 締める**
  - 前提: `T48.0`〜`T48.4` の実装・検査・版上げ・`main` 反映・CI 通過・リリース公開後、`tokyo.sorahost.net:60357` へデプロイして 12 時間経過後に `scripts/collect-deployed.sh --closeout tokyo.sorahost.net:60357 status/tokyo` を実行して実測で確かめる。
