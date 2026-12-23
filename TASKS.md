# TASKS.md — 未着手のタスク

`rust-http-proxy` の**まだ着手していないタスクだけ**をここに置く (2026-10-22、T24.13)。入り口は [`TODO.md`](TODO.md) (どの文書・台帳に何があるかの索引)。
台帳の決まり (済んだら移す・番号・版・デプロイまでの進め方) と呼び方は [`docs/ledger.md`](docs/ledger.md) にある (T39.1)。

## いま開いているタスク

### タスク 53 (2026-12-23 に起こした: `0.52.90` 14.8 時間締め実測に基づく継続改善 — `dns_slow` anomaly S/N・`login.microsoftonline.com` DNS 引き直し・低転送量窓の `conn` CPU・`silent_closes` 増加要因・`gh-push-api.py` 仕上げ。`T53.0`〜`T53.4` + `T53.99`)

- [ ] **T53.0 `/events` の `dns_slow` anomaly で `canary` 健全時の軽微な冷え込み発火 (`128 ms avg` / `0.067 件/時`) の S/N を検証・調整する**
  - 目的: `0.52.90` 14.8 時間締めで `errors` anomaly は 0 件へ完全解消したが、唯一の anomaly として `dns_slow` が 1 件発火した (`dns miss 128 ms avg over 5m; 18 misses, 2301 ms total, canary 12ms, cold 8 expired 6, 3 not to 443/80`、6 分で自然解除、T37.1 成功ミス平均は 99 ms < 500 ms)。
  - 変更箇所: `crates/metrics-watch/src/anomaly/detector.rs`、`crates/metrics-watch/src/anomaly/tests/`
  - やること: `canary` が健全 (例: < 50 ms) なときに 5 分平均 100〜150 ms 程度の冷え込みで誤発火しないガード条件を検証し、実 DNS 障害の検出力を落とさない範囲で調整・単体テストを追加する。
  - 受け入れ基準: `cargo test -p proxy-metrics-watch` および `scripts/check-all.sh` が全通過すること。

- [ ] **T53.1 `dns-refresh` 最上位ホスト `login.microsoftonline.com` (178 回 / 14.8h = 12.0 回/時) の回転挙動と不要引き直し削減余地を検証する**
  - 目的: `T51.3` (`RECENT_IP_CAP = 16`) により `login.live.com` は 7.4 回/時 (110 回 / 14.8h) まで低下した一方、今回の引き直し最上位は `login.microsoftonline.com` (178 回 / 14.8h = 12.0 回/時) となった。
  - 変更箇所: `crates/net-dns/src/dns/`
  - やること: AAAA + A 混在の回転 CDN ホストに対する重複判定・バックオフ段数の最適点を検証し、`stale_retries = 0.00%` を維持しつつ不要な再引き直しを抑えられる余地があればテスト付きで反映する。
  - 受け入れ基準: `cargo test -p proxy-net-dns` および `scripts/check-all.sh` が全通過すること。

- [ ] **T53.2 低転送量窓 (転送量 0.22 倍) における `conn` 役 `conn_split.relay` (`24.8 → 48.8 us/MiB`) と `idle` の挙動を検証する**
  - 目的: `0.52.90` 14.8 時間締めでは転送量が前 24.0h 比 0.22 倍 (2,005.5 → 441.3 GB) と少なかったため、`T48` の `conn` CPU 判定は 1.160 倍で「判定できず」(日ごとのぶれ帯 1.1〜1.3 倍内) となった。
  - 変更箇所: `crates/tunnel/src/`、`crates/metrics-profile/src/`
  - やること: 細切れパケット・小転送量の中継ループおよびアイドル監視切替時のオーバーヘッドをプロファイリング・境界テストで検証し、無駄なシステムコールや待機復帰コストがあれば削減する。
  - 受け入れ基準: `cargo test -p proxy-tunnel -p proxy-metrics-profile` および `scripts/check-all.sh` が全通過すること。

- [ ] **T53.3 `silent_closes` (1,025 本 / 14.8h = 1,656.8 本/24h、前 656.7 本/24h から 2.5 倍) の早期回収効率と接続スロット占有への影響を検証する**
  - 目的: 要求行前の無通信切断 (`silent_closes`) が 2.5 倍に増加しており、今後の走査増加に備えて先張り接続のスロット・スレッド占有を最小限に保てるか再点検する。
  - 変更箇所: `crates/server/src/conn/header_read.rs`、`crates/server/src/admit.rs`
  - やること: 1 バイト目到着前のタイムアウト回収と `admit` スロット解放の境界条件・高同時先張り時の耐性を単体テストで確認する。
  - 受け入れ基準: `cargo test -p proxy-server` および `scripts/check-all.sh` が全通過すること。

- [ ] **T53.4 `scripts/gh-push-api.py` のエッジケース試験 (空コミット・軽量タグ・非 fast-forward 検知) と `README.md` 索引同期を整える**
  - 目的: `T52` 公開時に導入した GitHub Git Data API 経由プッシュ用スクリプト `scripts/gh-push-api.py` を運用道具として定着させる。
  - 変更箇所: `scripts/gh-push-api.py`、`scripts/test_gh_push_api.py`、`README.md`
  - やること: 軽量タグ作成・差分 0 ファイルコミット・リモート先行時のエラー処理の境界テストを追加し、必要に応じ `README.md` の道具一覧と整合させる。
  - 受け入れ基準: `python3 -m unittest discover -s scripts` および `scripts/check-all.sh` が全通過すること。

- [ ] **T53.99 締める**
  - 前提: `T53.0`〜 の実装・検査・版上げ・`main` 反映・CI 通過・リリース公開後、`tokyo.sorahost.net:60357` へデプロイして 12 時間経過後に `scripts/collect-deployed.sh --closeout tokyo.sorahost.net:60357 status/tokyo` を実行して実測で確かめる。
