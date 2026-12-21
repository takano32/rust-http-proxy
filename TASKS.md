# TASKS.md — 未着手のタスク

`rust-http-proxy` の**まだ着手していないタスクだけ**をここに置く (2026-10-22、T24.13)。入り口は [`TODO.md`](TODO.md) (どの文書・台帳に何があるかの索引)。
台帳の決まり (済んだら移す・番号・版・デプロイまでの進め方) と呼び方は [`docs/ledger.md`](docs/ledger.md) にある (T39.1)。

## いま開いているタスク

### タスク 52 (2026-12-21 に起こした: `0.51.90` 12.4 時間締め実測に基づく継続改善・長大ファイル監査・全クレート境界検証・Web UI/スクリプト監査・リリース前ゲート。`T52.0`〜`T52.90` + `T52.99`)

- [ ] **T52.0 `/errors` の `local` 403 判定で外部非 Web ポートの私設 IP 解決 (`timesharevn.com:2083`) の扱いと注記を整理する**
  - 目的: `0.51.90` 12.4 時間締めで唯一の「届かず」だった `local` 403 1 件は外部ドメイン `timesharevn.com:2083` が私設/ループバック IP へ解決された正常 SSRF 遮断であり、正規利用の誤遮断ではない。サマリ・判定出力で外部ドメイン解決と明示 IP 走査の判別をしやすくする。
  - 変更箇所: `scripts/snapshot-summary.py`、`scripts/test_snapshot_summary.py`（凍結済み判定表は変更しない）
  - やること: `local` 403 個票の集計・表示で、IP リテラル宛てとドメイン解決結果の私設 IP 遮断（および 443/80 か非 Web ポートか）を補足出力できるよう検討・単体試験を追加する。
  - 受け入れ基準: `python3 -m unittest discover -s scripts` および `scripts/check-all.sh` が全通過すること。

- [ ] **T52.1 `/events` の `errors` anomaly で低トラフィック時の 5 分 5 件誤発火 (`0.161 件/時`) をさらに抑えられるか検証する**
  - 目的: `T51.1` の 5% エラー率ガードにより `errors` anomaly は `0.811 → 0.161 件/時` (-80.1%) へ激減したが、残った 2 件はいずれも低トラフィック帯で 5 分ちょうど 5 件の外部タイムアウト/接続拒否で発火し 6〜9 分後に自然解除された。
  - 変更箇所: `crates/metrics-watch/src/anomaly/detector.rs`、`crates/metrics-watch/src/anomaly/tests/`
  - やること: 既知健全ピア以外の一過性タイムアウトが 5 件ちょうど集まった場合の誤発火抑止条件（最小試行母数や `known_peer_web_errors` 連動など）を検証し、本体障害の検出力を落とさない範囲で調整・単体テストを追加する。
  - 受け入れ基準: `cargo test -p proxy-metrics-watch` および `scripts/check-all.sh` が全通過すること。

- [ ] **T52.2 `origin_connections.pool` 命中率 (`35.0% → 16.7%`) と `discard_peer_closed` (`0 → 15 件`) の原因と改善余地を検証する**
  - 目的: `0.51.90` の 12.4 時間実測では forward 先オリジン側からの先閉じ (`discard_peer_closed` 15 件) と期限切れ (`discard_expired` 99 件) によりプール命中率が 16.7% (27 hits / 135 misses) に低下した。
  - 変更箇所: `crates/origin/src/`
  - やること: アイドル接続の保持時間・先閉じ検知タイミング・同一オリジン再接続時の再利用条件を実測パターンと照合し、無駄な先閉じ廃棄や再接続待ちを抑えられる余地を検証・テストする。
  - 受け入れ基準: `cargo test -p proxy-origin` および `scripts/check-all.sh` が全通過すること。

- [ ] **T52.3 `dns-refresh` 次点上位ホスト `gsa.apple.com` (92 回 / 12.4h) と `b-graph.facebook.com` (69 回) の不要引き直し削減余地を検証する**
  - 目的: `T51.3` (`RECENT_IP_CAP` 8→16) で `login.live.com` は `24.8 → 9.3 回/時` (-62.5%)、全体引き直しも `146.8 回/時` (0.89 倍) まで減少した。次の引き直し上位ホストの TTL・回転挙動を確認する。
  - 変更箇所: `crates/net-dns/src/dns/`
  - やること: `gsa.apple.com`・`b-graph.facebook.com` 級の短 TTL / 多数 IP 回転ホストに対するバックオフ段数と再引き直し間隔の最適点を検証し、`stale_retries = 0%` を維持できる調整余地があればテスト付きで反映する。
  - 受け入れ基準: `cargo test -p proxy-net-dns` および `scripts/check-all.sh` が全通過すること。

- [ ] **T52.4 `connect_negative` (`blocked 2 / skipped 285 / opened 744 / probes 189 / recovered 2`) と死んだメールサーバー宛て 3 秒タイムアウトの抑制効率を検証する**
  - 目的: 今回 `recovered 2` で正常復帰が実測確認できた一方、`imap.uol.com.br:993` (139 件) や `pop3.uol.com.br` (114 件) など死んだ非 Web ポートへの 3 秒タイムアウトが依然 `timeout` 上位を占めている。
  - 変更箇所: `crates/net-conn/src/`
  - やること: 非 Web ポートの負キャッシュ遮断時間・プローブ間隔・ドメイン単位 vs IP 単位の適用境界を検証し、不要な 3 秒待ちをさらに削減できるか境界テストで確認する。
  - 受け入れ基準: `cargo test -p proxy-net-conn` および `scripts/check-all.sh` が全通過すること。

- [ ] **T52.5 全ワークスペースクレートの `cargo doc --workspace --no-deps --document-private-items` 警告ゼロを継続監査する**
  - 変更箇所: `crates/、src/`
  - やること: T52 変更を含む全 41 クレートで intra-doc link 曖昧性・壊れリンク・未閉タグがゼロであることを確認する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.6 `conn` CPU (`T48` 秒ベース 0.845 倍・要求 55.2 us・空き 418.8 us/成功) の低転送量窓における内訳挙動を検証する**
  - 変更箇所: `crates/metrics-profile/src/、scripts/criteria/t48.py`
  - やること: 低転送量 (733.3 MiB) 時の中継 `us/MiB` 上昇と秒ベース採用の挙動・単体テストを確認する（凍結判定表は変更しない）。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.7 `profile-sample` (121 us/秒・4.93 us/標本 = 0.93 倍) のスレッド走査省略経路の回帰テストを検証する**
  - 変更箇所: `crates/metrics-profile/src/`
  - やること: アイドル時省略・高負荷時全走査の切り替えと標本欠損ゼロを単体テストで確認する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.8 `idle-watch` (73 us/秒・1.12 倍) の登録数 0・高密度接続時の poll 待機境界を検証する**
  - 変更箇所: `crates/tunnel/src/、crates/server/src/`
  - やること: アイドル接続の預け入れ・復帰・タイムアウト回収時のレース不在と CPU 効率を確認する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.9 `malloc_trim` (13 回 / 31.1 MB 返却・最後 0.5 MB / 155 us) の周期実行と閾値判定境界を検証する**
  - 変更箇所: `crates/sysinfo/src/sysinfo/malloc.rs`
  - やること: `heap_free > heap_used` 判定・最小実行間隔・返却量 0 時のログ抑止をテストで確認する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.10 `silent_closes` (339 本 / 12.4h = 656.7 /24h) と `rejected_requests.header_timeout` (0 件) の分類境界を検証する**
  - 変更箇所: `crates/server/src/conn/header_read.rs`
  - やること: 要求行前の無通信切断と 1 バイト受信後タイムアウトのカウント分離・個票非汚染を確認する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.11 `/snapshot` 応答サイズ (4.45 MiB / 上限 8 MiB = 53.0%) の肥大化防止上限テストを検証する**
  - 変更箇所: `crates/endpoints/src/endpoints/recent/snapshot/`
  - やること: 高負荷時でも 8 MiB 上限内に収まる切り詰め順序と `truncated` フラグ整合を確認する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.12 `canary` の IPv6 スキップ (17 実行 / 726 スキップ) と `dns_slow` 0 件維持ガードの整合を検証する**
  - 変更箇所: `crates/metrics-watch/src/canary/、crates/metrics-watch/src/anomaly/`
  - やること: IPv4 優先切替後の再プローブ間隔とカナリア健全時の `dns_slow` 抑制境界を確認する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.13 `is_known_healthy_peer` (`known_peer_web_errors` 0.00068 = 9/13,150・T38.1 `0.00000`) の境界条件を検証する**
  - 変更箇所: `crates/metrics-core/src/metrics/host_table.rs`
  - やること: 断続失敗ホスト除外 (5% 閾値)・飽和演算・エントリ追い出し後の再集計境界を確認する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.14 `RECENT_IP_CAP` 16 拡張 (T51.3) のメモリ増分と多数 IP 回転 CDN 履歴の境界を検証する**
  - 変更箇所: `crates/net-dns/src/dns/entry.rs`
  - やること: IPv4/IPv6 混在・重複 IP・16 件超飽和時の重複判定とバックオフ遷移を単体テストで確認する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.15 長大ファイル `crates/net-dns/src/dns/warm_tests.rs` (658 行) の責務と 700 行上限余裕を監査する**
  - 変更箇所: `crates/net-dns/src/dns/warm_tests.rs`
  - やること: テスト分離や共通ヘルパー抽出の要否を確認し、700 行上限に対する余裕と可読性を維持する。
  - 受け入れ基準: 700 行未満を維持し、該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.16 長大ファイル `crates/endpoints/src/endpoints/recent/snapshot/tests.rs` (622 行) の責務と 700 行上限余裕を監査する**
  - 変更箇所: `crates/endpoints/src/endpoints/recent/snapshot/tests.rs`
  - やること: テスト分離や共通ヘルパー抽出の要否を確認し、700 行上限に対する余裕と可読性を維持する。
  - 受け入れ基準: 700 行未満を維持し、該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.17 長大ファイル `crates/metrics-slo/src/slo/tracker_tests.rs` (596 行) の責務と 700 行上限余裕を監査する**
  - 変更箇所: `crates/metrics-slo/src/slo/tracker_tests.rs`
  - やること: テスト分離や共通ヘルパー抽出の要否を確認し、700 行上限に対する余裕と可読性を維持する。
  - 受け入れ基準: 700 行未満を維持し、該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.18 長大ファイル `crates/cache/src/cache/tests/disk.rs` (591 行) の責務と 700 行上限余裕を監査する**
  - 変更箇所: `crates/cache/src/cache/tests/disk.rs`
  - やること: テスト分離や共通ヘルパー抽出の要否を確認し、700 行上限に対する余裕と可読性を維持する。
  - 受け入れ基準: 700 行未満を維持し、該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.19 長大ファイル `crates/metrics-watch/src/canary/tests.rs` (587 行) の責務と 700 行上限余裕を監査する**
  - 変更箇所: `crates/metrics-watch/src/canary/tests.rs`
  - やること: テスト分離や共通ヘルパー抽出の要否を確認し、700 行上限に対する余裕と可読性を維持する。
  - 受け入れ基準: 700 行未満を維持し、該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.20 長大ファイル `tests/cache_test.rs` (576 行) の責務と 700 行上限余裕を監査する**
  - 変更箇所: `tests/cache_test.rs`
  - やること: テスト分離や共通ヘルパー抽出の要否を確認し、700 行上限に対する余裕と可読性を維持する。
  - 受け入れ基準: 700 行未満を維持し、該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.21 長大ファイル `crates/workers/src/workers/tests.rs` (562 行) の責務と 700 行上限余裕を監査する**
  - 変更箇所: `crates/workers/src/workers/tests.rs`
  - やること: テスト分離や共通ヘルパー抽出の要否を確認し、700 行上限に対する余裕と可読性を維持する。
  - 受け入れ基準: 700 行未満を維持し、該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.22 長大ファイル `tests/resp_framing_test.rs` (561 行) の責務と 700 行上限余裕を監査する**
  - 変更箇所: `tests/resp_framing_test.rs`
  - やること: テスト分離や共通ヘルパー抽出の要否を確認し、700 行上限に対する余裕と可読性を維持する。
  - 受け入れ基準: 700 行未満を維持し、該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.23 長大ファイル `tests/slo_test.rs` (550 行) の責務と 700 行上限余裕を監査する**
  - 変更箇所: `tests/slo_test.rs`
  - やること: テスト分離や共通ヘルパー抽出の要否を確認し、700 行上限に対する余裕と可読性を維持する。
  - 受け入れ基準: 700 行未満を維持し、該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.24 長大ファイル `crates/metrics-core/src/metrics/record_tests.rs` (550 行) の責務と 700 行上限余裕を監査する**
  - 変更箇所: `crates/metrics-core/src/metrics/record_tests.rs`
  - やること: テスト分離や共通ヘルパー抽出の要否を確認し、700 行上限に対する余裕と可読性を維持する。
  - 受け入れ基準: 700 行未満を維持し、該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.25 長大ファイル `crates/http/src/http/tests.rs` (550 行) の責務と 700 行上限余裕を監査する**
  - 変更箇所: `crates/http/src/http/tests.rs`
  - やること: テスト分離や共通ヘルパー抽出の要否を確認し、700 行上限に対する余裕と可読性を維持する。
  - 受け入れ基準: 700 行未満を維持し、該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.26 長大ファイル `crates/net-dns/src/dns/tests.rs` (545 行) の責務と 700 行上限余裕を監査する**
  - 変更箇所: `crates/net-dns/src/dns/tests.rs`
  - やること: テスト分離や共通ヘルパー抽出の要否を確認し、700 行上限に対する余裕と可読性を維持する。
  - 受け入れ基準: 700 行未満を維持し、該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.27 長大ファイル `crates/net-conn/src/net/ipv6_tests.rs` (542 行) の責務と 700 行上限余裕を監査する**
  - 変更箇所: `crates/net-conn/src/net/ipv6_tests.rs`
  - やること: テスト分離や共通ヘルパー抽出の要否を確認し、700 行上限に対する余裕と可読性を維持する。
  - 受け入れ基準: 700 行未満を維持し、該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.28 長大ファイル `crates/metrics-window/src/history/tests.rs` (528 行) の責務と 700 行上限余裕を監査する**
  - 変更箇所: `crates/metrics-window/src/history/tests.rs`
  - やること: テスト分離や共通ヘルパー抽出の要否を確認し、700 行上限に対する余裕と可読性を維持する。
  - 受け入れ基準: 700 行未満を維持し、該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.29 長大ファイル `crates/metrics-core/src/metrics/window_tests.rs` (528 行) の責務と 700 行上限余裕を監査する**
  - 変更箇所: `crates/metrics-core/src/metrics/window_tests.rs`
  - やること: テスト分離や共通ヘルパー抽出の要否を確認し、700 行上限に対する余裕と可読性を維持する。
  - 受け入れ基準: 700 行未満を維持し、該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.30 長大ファイル `crates/prom/src/prom/tests.rs` (527 行) の責務と 700 行上限余裕を監査する**
  - 変更箇所: `crates/prom/src/prom/tests.rs`
  - やること: テスト分離や共通ヘルパー抽出の要否を確認し、700 行上限に対する余裕と可読性を維持する。
  - 受け入れ基準: 700 行未満を維持し、該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.31 長大ファイル `crates/metrics/src/persist.rs` (527 行) の責務と 700 行上限余裕を監査する**
  - 変更箇所: `crates/metrics/src/persist.rs`
  - やること: テスト分離や共通ヘルパー抽出の要否を確認し、700 行上限に対する余裕と可読性を維持する。
  - 受け入れ基準: 700 行未満を維持し、該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.32 長大ファイル `crates/metrics-core/src/metrics/host_table.rs` (525 行) の責務と 700 行上限余裕を監査する**
  - 変更箇所: `crates/metrics-core/src/metrics/host_table.rs`
  - やること: テスト分離や共通ヘルパー抽出の要否を確認し、700 行上限に対する余裕と可読性を維持する。
  - 受け入れ基準: 700 行未満を維持し、該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.33 長大ファイル `crates/server/src/conn/header_read.rs` (522 行) の責務と 700 行上限余裕を監査する**
  - 変更箇所: `crates/server/src/conn/header_read.rs`
  - やること: テスト分離や共通ヘルパー抽出の要否を確認し、700 行上限に対する余裕と可読性を維持する。
  - 受け入れ基準: 700 行未満を維持し、該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.34 長大ファイル `crates/http/src/http/fetch.rs` (522 行) の責務と 700 行上限余裕を監査する**
  - 変更箇所: `crates/http/src/http/fetch.rs`
  - やること: テスト分離や共通ヘルパー抽出の要否を確認し、700 行上限に対する余裕と可読性を維持する。
  - 受け入れ基準: 700 行未満を維持し、該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.35 `proxy-base` の境界値・異常系単体テストを監査・確認する**
  - 変更箇所: `crates/base/src/`
  - やること: `proxy-base` の境界値・エラー経路・エッジケース試験の網羅性を確認し、欠落があれば単体テストを追加する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.36 `proxy-blocklist` の境界値・異常系単体テストを監査・確認する**
  - 変更箇所: `crates/blocklist/src/`
  - やること: `proxy-blocklist` の境界値・エラー経路・エッジケース試験の網羅性を確認し、欠落があれば単体テストを追加する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.37 `proxy-cache` の境界値・異常系単体テストを監査・確認する**
  - 変更箇所: `crates/cache/src/`
  - やること: `proxy-cache` の境界値・エラー経路・エッジケース試験の網羅性を確認し、欠落があれば単体テストを追加する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.38 `proxy-cachecfg` の境界値・異常系単体テストを監査・確認する**
  - 変更箇所: `crates/cachecfg/src/`
  - やること: `proxy-cachecfg` の境界値・エラー経路・エッジケース試験の網羅性を確認し、欠落があれば単体テストを追加する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.39 `proxy-cachedisk` の境界値・異常系単体テストを監査・確認する**
  - 変更箇所: `crates/cachedisk/src/`
  - やること: `proxy-cachedisk` の境界値・エラー経路・エッジケース試験の網羅性を確認し、欠落があれば単体テストを追加する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.40 `proxy-cachekey` の境界値・異常系単体テストを監査・確認する**
  - 変更箇所: `crates/cachekey/src/`
  - やること: `proxy-cachekey` の境界値・エラー経路・エッジケース試験の網羅性を確認し、欠落があれば単体テストを追加する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.41 `proxy-cachemem` の境界値・異常系単体テストを監査・確認する**
  - 変更箇所: `crates/cachemem/src/`
  - やること: `proxy-cachemem` の境界値・エラー経路・エッジケース試験の網羅性を確認し、欠落があれば単体テストを追加する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.42 `proxy-capacity` の境界値・異常系単体テストを監査・確認する**
  - 変更箇所: `crates/capacity/src/`
  - やること: `proxy-capacity` の境界値・エラー経路・エッジケース試験の網羅性を確認し、欠落があれば単体テストを追加する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.43 `proxy-config` の境界値・異常系単体テストを監査・確認する**
  - 変更箇所: `crates/config/src/`
  - やること: `proxy-config` の境界値・エラー経路・エッジケース試験の網羅性を確認し、欠落があれば単体テストを追加する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.44 `proxy-diskprobe` の境界値・異常系単体テストを監査・確認する**
  - 変更箇所: `crates/diskprobe/src/`
  - やること: `proxy-diskprobe` の境界値・エラー経路・エッジケース試験の網羅性を確認し、欠落があれば単体テストを追加する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.45 `proxy-endpoints` の境界値・異常系単体テストを監査・確認する**
  - 変更箇所: `crates/endpoints/src/`
  - やること: `proxy-endpoints` の境界値・エラー経路・エッジケース試験の網羅性を確認し、欠落があれば単体テストを追加する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.46 `proxy-endpoints-core` の境界値・異常系単体テストを監査・確認する**
  - 変更箇所: `crates/endpoints-core/src/`
  - やること: `proxy-endpoints-core` の境界値・エラー経路・エッジケース試験の網羅性を確認し、欠落があれば単体テストを追加する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.47 `proxy-endpoints-explain` の境界値・異常系単体テストを監査・確認する**
  - 変更箇所: `crates/endpoints-explain/src/`
  - やること: `proxy-endpoints-explain` の境界値・エラー経路・エッジケース試験の網羅性を確認し、欠落があれば単体テストを追加する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.48 `proxy-freshness` の境界値・異常系単体テストを監査・確認する**
  - 変更箇所: `crates/freshness/src/`
  - やること: `proxy-freshness` の境界値・エラー経路・エッジケース試験の網羅性を確認し、欠落があれば単体テストを追加する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.49 `proxy-http` の境界値・異常系単体テストを監査・確認する**
  - 変更箇所: `crates/http/src/`
  - やること: `proxy-http` の境界値・エラー経路・エッジケース試験の網羅性を確認し、欠落があれば単体テストを追加する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.50 `proxy-metrics` の境界値・異常系単体テストを監査・確認する**
  - 変更箇所: `crates/metrics/src/`
  - やること: `proxy-metrics` の境界値・エラー経路・エッジケース試験の網羅性を確認し、欠落があれば単体テストを追加する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.51 `proxy-metrics-core` の境界値・異常系単体テストを監査・確認する**
  - 変更箇所: `crates/metrics-core/src/`
  - やること: `proxy-metrics-core` の境界値・エラー経路・エッジケース試験の網羅性を確認し、欠落があれば単体テストを追加する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.52 `proxy-metrics-profile` の境界値・異常系単体テストを監査・確認する**
  - 変更箇所: `crates/metrics-profile/src/`
  - やること: `proxy-metrics-profile` の境界値・エラー経路・エッジケース試験の網羅性を確認し、欠落があれば単体テストを追加する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.53 `proxy-metrics-recent` の境界値・異常系単体テストを監査・確認する**
  - 変更箇所: `crates/metrics-recent/src/`
  - やること: `proxy-metrics-recent` の境界値・エラー経路・エッジケース試験の網羅性を確認し、欠落があれば単体テストを追加する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.54 `proxy-metrics-slo` の境界値・異常系単体テストを監査・確認する**
  - 変更箇所: `crates/metrics-slo/src/`
  - やること: `proxy-metrics-slo` の境界値・エラー経路・エッジケース試験の網羅性を確認し、欠落があれば単体テストを追加する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.55 `proxy-metrics-types` の境界値・異常系単体テストを監査・確認する**
  - 変更箇所: `crates/metrics-types/src/`
  - やること: `proxy-metrics-types` の境界値・エラー経路・エッジケース試験の網羅性を確認し、欠落があれば単体テストを追加する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.56 `proxy-metrics-watch` の境界値・異常系単体テストを監査・確認する**
  - 変更箇所: `crates/metrics-watch/src/`
  - やること: `proxy-metrics-watch` の境界値・エラー経路・エッジケース試験の網羅性を確認し、欠落があれば単体テストを追加する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.57 `proxy-metrics-window` の境界値・異常系単体テストを監査・確認する**
  - 変更箇所: `crates/metrics-window/src/`
  - やること: `proxy-metrics-window` の境界値・エラー経路・エッジケース試験の網羅性を確認し、欠落があれば単体テストを追加する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.58 `proxy-msg` の境界値・異常系単体テストを監査・確認する**
  - 変更箇所: `crates/msg/src/`
  - やること: `proxy-msg` の境界値・エラー経路・エッジケース試験の網羅性を確認し、欠落があれば単体テストを追加する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.59 `proxy-net` の境界値・異常系単体テストを監査・確認する**
  - 変更箇所: `crates/net/src/`
  - やること: `proxy-net` の境界値・エラー経路・エッジケース試験の網羅性を確認し、欠落があれば単体テストを追加する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.60 `proxy-net-conn` の境界値・異常系単体テストを監査・確認する**
  - 変更箇所: `crates/net-conn/src/`
  - やること: `proxy-net-conn` の境界値・エラー経路・エッジケース試験の網羅性を確認し、欠落があれば単体テストを追加する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.61 `proxy-net-dns` の境界値・異常系単体テストを監査・確認する**
  - 変更箇所: `crates/net-dns/src/`
  - やること: `proxy-net-dns` の境界値・エラー経路・エッジケース試験の網羅性を確認し、欠落があれば単体テストを追加する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.62 `proxy-origin` の境界値・異常系単体テストを監査・確認する**
  - 変更箇所: `crates/origin/src/`
  - やること: `proxy-origin` の境界値・エラー経路・エッジケース試験の網羅性を確認し、欠落があれば単体テストを追加する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.63 `proxy-prom` の境界値・異常系単体テストを監査・確認する**
  - 変更箇所: `crates/prom/src/`
  - やること: `proxy-prom` の境界値・エラー経路・エッジケース試験の網羅性を確認し、欠落があれば単体テストを追加する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.64 `proxy-reload / rrd / run / selfbench / server / sys / sysinfo / tls / tunnel / workers` の境界値・異常系単体テストを監査・確認する**
  - 変更箇所: `crates/`
  - やること: `proxy-reload / rrd / run / selfbench / server / sys / sysinfo / tls / tunnel / workers` の境界値・エラー経路・エッジケース試験の網羅性を確認し、欠落があれば単体テストを追加する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.65 `dashboard.html` (84,285 B / 上限 90,112 B) の容量余裕 (5.69 KiB) と KPI 描画整合を検証する**
  - 変更箇所: `crates/web/src/dashboard.html`
  - やること: 上限 90,112 B に対する 5 KiB 以上余裕と、旧 schema・欠損フィールド時のフォールバック描画を確認する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.66 `dashboard.html` のタブ復帰時ポーリング同時数上限 (<= 4) と `makePoller` 排他制御を検証する**
  - 変更箇所: `crates/web/src/dashboard.html`
  - やること: `visibilitychange` 復帰時の同時 fetch 上限と一時停止・手動強制実行の動作を確認する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.67 `inspect.html` (59,849 B) の大量 `/errors` (500 行)・`local` 403・空 `/events` 描画を検証する**
  - 変更箇所: `crates/web/src/inspect.html`
  - やること: 500 行 `/errors`・`local` 原因行・欠損 `/daily` での描画崩れや例外が無いことを確認する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.68 `inspect.html` の RTT 散布図と異常・解除タイムライン表示整合を検証する**
  - 変更箇所: `crates/web/src/inspect.html`
  - やること: RTT 欠損行の除外・軸スケーリング・異常イベントの時刻昇順表示を確認する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.69 `probe.html` (24,581 B) の HTTP 500/503・10 秒タイムアウト正規化を検証する**
  - 変更箇所: `crates/web/src/probe.html`
  - やること: 異常応答・`AbortController` タイムアウト時に `{ok:false, error}` へ正規化されることを確認する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.70 `probe.html` のプロキシ経由判定 (経由あり / なし / 判定不可) を検証する**
  - 変更箇所: `crates/web/src/probe.html`
  - やること: 3 通りの判定分岐とカーネル RTT 併記の表示整合を確認する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.71 `crates/web/src/` の埋め込み HTML 合計サイズと CSP・XSS 安全性を監査する**
  - 変更箇所: `crates/web/src/`
  - やること: 動的データ挿入箇所の `textContent` / エスケープ徹底と不要外部参照ゼロを確認する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.72 `node scripts/check-dashboard.js` の全検査項目と匿名化実データ読込を確認する**
  - 変更箇所: `scripts/check-dashboard.js`
  - やること: 全検査ケースの通過と `dashboard.html` / `inspect.html` / `probe.html` の煙試験通過を確認する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.73 `scripts/collect-deployed.sh` の `--closeout` 既定 `T48`・`ZERO` 選定の境界試験を確認する**
  - 変更箇所: `scripts/collect-deployed.sh、scripts/_collect_deployed_lib.sh`
  - やること: ホスト再起動跨ぎ・`BEFORE_MIN_HOURS`・`ZERO` 選定の単体試験通過を確認する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.74 `scripts/snapshot-diff.py` の `T48` 判定表 16 項目と凍結判定表の非破壊性を確認する**
  - 変更箇所: `scripts/snapshot-diff.py、scripts/criteria/`
  - やること: 凍結済み判定表 (`phase*`・`t35`〜`t46`) が不変で、`T48` 全 16 項目の判定試験が通ることを確認する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.75 `scripts/snapshot-summary.py` の `/profile?res=60` 欠損・再起動跨ぎ要約を確認する**
  - 変更箇所: `scripts/snapshot-summary.py、scripts/test_snapshot_summary.py`
  - やること: `local` 403 注記・`/profile` 欠損・再起動跨ぎ要約の境界試験通過を確認する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.76 `scripts/anonymize-snapshot.py` の新フィールド・決定的置換・IP/ホスト漏れゼロを確認する**
  - 変更箇所: `scripts/anonymize-snapshot.py、scripts/test_anonymize_snapshot.py`
  - やること: 最新スナップショットスキーマ全キーで IP・ホスト名漏れゼロであることを確認する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.77 `scripts/status-diff.py` の `other` 除外と AAAA 別中央値集計を確認する**
  - 変更箇所: `scripts/status-diff.py`
  - やること: ホスト差分集計で `other` が中央値へ混入しないことと丸め誤差計算を確認する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.78 `scripts/weekly-report.py` の欠損日・1 枚入力時のフォールバックを確認する**
  - 変更箇所: `scripts/weekly-report.py、scripts/test_weekly_report.py`
  - やること: 7 日未満・欠損日ありの週次集計が崩れないことを確認する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.79 `scripts/check-ledger.py` の台帳 1 対 1 検査・リンク検証を確認する**
  - 変更箇所: `scripts/check-ledger.py`
  - やること: `TASKS.md`・`docs/task-index.md`・`docs/tasks/README.md`・`docs/tasks/TNN.md` の整合検査を確認する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.80 `scripts/check-spec-names.py` の環境変数・エンドポイント網羅性を確認する**
  - 変更箇所: `scripts/check-spec-names.py`
  - やること: コード実装と `SPECS.md`・`docs/specs/` の環境変数・エンドポイント 1 対 1 突合を確認する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.81 `scripts/check-position-refs.py` と `scripts/check-words.py` の検査整合を確認する**
  - 変更箇所: `scripts/check-position-refs.py、scripts/check-words.py`
  - やること: 位置参照切れ・表記ゆれ・禁止語検査の誤検知および見逃しゼロを確認する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.82 `scripts/crate-versions.py` の `--check` / `--task` 動作整合を確認する**
  - 変更箇所: `scripts/crate-versions.py`
  - やること: 変更クレートの版上げ検出と `--task T52.90 --fix` の動作整合を確認する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.83 `scripts/framing-probe.py` の HTTP/1.x フレーミング検査項目の最新性を確認する**
  - 変更箇所: `scripts/framing-probe.py`
  - やること: RFC 9112 / 9110 の要求・応答・CONNECT 検査ケース全項目の整合を確認する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.84 `python3 -m unittest discover -s scripts` 全 Python 試験の連続通過を確認する**
  - 変更箇所: `scripts/`
  - やること: 全スクリプト単体試験が警告・スキップ漏れ無く連続通過することを確認する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.85 `SPECS.md`・`docs/specs/` と `0.51.90`〜`T52` 実装の仕様同期を監査する**
  - 変更箇所: `SPECS.md、docs/specs/`
  - やること: T51〜T52 の既定値・閾値・異常検知条件変更が仕様書へ漏れなく同期されていることを確認する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.86 `docs/known-issues.md` の解消済み項目を整理・最新化する**
  - 変更箇所: `docs/known-issues.md`
  - やること: T51〜T52 で解消した項目を整理し、未解消の既知課題のみ簡潔に残す。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.87 `docs/status.md` のテスト件数・バイナリサイズ記録を最新化する**
  - 変更箇所: `docs/status.md`
  - やること: 最新実測のテスト総数・`release` バイナリサイズとの整合を確認する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.88 全 `.rs` ファイルの 700 行上限と `scripts/check-docs.sh` 差分 0 件を確認する**
  - 変更箇所: `crates/、src/、docs/`
  - やること: 全 `.rs` ファイルが 700 行未満かつ `scripts/check-docs.sh` 差分 0 件であることを確認する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.89 `scripts/crate-versions.py --task T52.90 --fix` で `0.52.90` へ版上げし `cargo build --release` 警告ゼロを確認する**
  - 変更箇所: `Cargo.toml、Cargo.lock、crates/*/Cargo.toml`
  - やること: 変更クレートの版上げ整合と `release` ビルド警告 0 件を確認する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.90 `scripts/check-all.sh` (`cargo doc -D warnings` 含む) と全変更クレート単体テストのリリース前ゲートを通す**
  - 変更箇所: `scripts/check-all.sh`
  - やること: `fmt` / `clippy` / `doc` / `docs` / `dashboard` / `unittest` / `versions` 全通過とワークスペース `--lib` 単体テスト全通過を確認する。
  - 受け入れ基準: 該当テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T52.99 締める**
  - 前提: `T52.0`〜`T52.90` の実装・検査・版上げ (`0.52.90`)・`main` 反映・CI 通過・リリース公開後、`tokyo.sorahost.net:60357` へデプロイして 12 時間経過後に `scripts/collect-deployed.sh --closeout tokyo.sorahost.net:60357 status/tokyo` を実行して実測で確かめる。
