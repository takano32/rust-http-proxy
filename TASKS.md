# TASKS.md — 未着手のタスク

`rust-http-proxy` の**まだ着手していないタスクだけ**をここに置く (2026-10-22、T24.13)。入り口は [`TODO.md`](TODO.md) (どの文書・台帳に何があるかの索引)。
台帳の決まり (済んだら移す・番号・版・デプロイまでの進め方) と呼び方は [`docs/ledger.md`](docs/ledger.md) にある (T39.1)。

## いま開いているタスク

### タスク 52 (2026-12-21 に起こした: `0.51.90` 12.4 時間締め実測に基づく継続改善 — `local` 403 外部 SSRF 分類・`errors` anomaly 低トラフィック時 S/N・`origin` プール `discard_peer_closed` 分析・次点回転 CDN 検証・`connect_negative` 最適化)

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

- [ ] **T52.99 締める**
  - 前提: `T52.0`〜`T52.4` の実装・検査・版上げ・`main` 反映・CI 通過・リリース公開後、`tokyo.sorahost.net:60357` へデプロイして 12 時間経過後に `scripts/collect-deployed.sh --closeout tokyo.sorahost.net:60357 status/tokyo` を実行して実測で確かめる。
