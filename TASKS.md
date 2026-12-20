# TASKS.md — 未着手のタスク

`rust-http-proxy` の**まだ着手していないタスクだけ**をここに置く (2026-10-22、T24.13)。入り口は [`TODO.md`](TODO.md) (どの文書・台帳に何があるかの索引)。
台帳の決まり (済んだら移す・番号・版・デプロイまでの進め方) と呼び方は [`docs/ledger.md`](docs/ledger.md) にある (T39.1)。

## いま開いているタスク

### タスク 50 (2026-12-20 に起こした: `0.49.65` 12.5 時間締め実測で見つけた判定表既定昇格・既知ピア/anomaly S/N・高頻度時 CPU 帰属・回転 CDN・並列試験耐性の改善)

- [ ] **T50.0 `scripts/collect-deployed.sh` の既定判定表を `T48` へ昇格し高スループット窓での `T43` 秒ベース誤検知を解消する**
  - 目的: `0.49.65` 12.5h 締めで転送量 2.49 倍・中継秒 0.49 倍の高スループット窓となった際、実態は `T48` 総合 `0.704 倍`（要求 0.94 倍・中継/MiB 0.64 倍・空き/成功要求 0.89 倍）と改善しているにもかかわらず、`--closeout` 既定の `--criteria T43` が秒ベース `2.438 倍` で「届かず」を誤報した。
  - 変更箇所: `scripts/collect-deployed.sh`、`scripts/test_collect_deployed.py`（凍結済みの `scripts/criteria/t43.py` 自体は変更しない）
  - やること: `collect-deployed.sh` の既定 `--criteria` を `T48` へ更新し、既存の `--criteria T43` 明示指定との互換性を維持したうえで単体試験を追従させる。
  - 受け入れ基準: `python3 -m unittest discover -s scripts` と `scripts/check-docs.sh` が全通過すること。

- [ ] **T50.1 `is_known_healthy_peer` の断続失敗ホスト判定精度を改善し `known_peer_web_errors` の外部ノイズを抑える**
  - 目的: `0.48.6`・`0.49.65` の 2 版連続で外部断続ホスト 2 件 (`162.55.14.25:80` 114 件・`ipcheckerapi.com:80` 21 件) が `known_peer_web_errors` (`0.00531`) を押し上げ、T38.1 健全相手エラー率 `0.00000` (0/21,666) と乖離している。
  - 変更箇所: `crates/metrics-core/src/metrics/host_table.rs`、`crates/metrics-core/src/metrics/mod.rs`
  - やること: 既知健全ピア判定に最小成功率閾値（例: 失敗率 5% 超の断続不安定ピアを既知健全から除外）または直近エラー率条件を導入し、境界値テストを追加する。
  - 受け入れ基準: `cargo test -p proxy-metrics-core` が全通過し、健全ピア（エラー率 0〜数% 未満）と断続不安定ピアを分離できること。

- [ ] **T50.2 `/events` `errors` anomaly の非 Web ポート外部 timeout 混入を切り分けて S/N を改善する**
  - 目的: `0.49.65` 12.5h で `errors` anomaly が 5 件 (`0.401 件/時`) 発火したが、いずれも非 Web ポート (`4〜8 not to 443/80`) の外部メールサーバー `timeout` 由来であり、Web ポート健全相手エラーは 0 件だった。
  - 変更箇所: `crates/metrics-watch/src/watch/`、`crates/metrics-window/src/`
  - やること: `errors` anomaly の判定対象を Web ポート (443/80) 主体へ整理するか非 Web ポート分の閾値を分離し、外部メールポート走査による誤発火を抑止する。
  - 受け入れ基準: `cargo test -p proxy-metrics-watch` が全通過し、非 Web ポート単独タイムアウトで不要な `errors` anomaly が立たないこと。

- [ ] **T50.3 `/events` `dns_slow` anomaly の `canary` 正常・`cold` 主体窓での誤発火抑止を検討・実装する**
  - 目的: `0.49.65` 12.5h で `dns_slow` が 3 件 (`0.240 件/時`) 発火したが、いずれも `canary 11〜13 ms` とリゾルバは正常で、新規外部ドメイン `cold 23〜31` 件の一斉問い合わせ（成功ミス平均 219 ms < 500 ms 閾値）によるものだった。
  - 変更箇所: `crates/metrics-watch/src/watch/`
  - やること: `canary` が正常レンジ内かつ `cold` 主体の窓に対する閾値・文面を見直し、単体テストを追加する。
  - 受け入れ基準: `cargo test -p proxy-metrics-watch` が全通過すること。

- [ ] **T50.4 高頻度要求時 (2,592 本/時) の `役割に振れない分` CPU (37 → 66 us/秒) の帰属精度とスレッド再利用を改善する**
  - 目的: 要求数が 1.49 倍 (`1,743 → 2,592 本/時`) に増えた際、`役割に振れない分` が `37 → 66 us/秒` (1.77 倍) に増加した。
  - 変更箇所: `crates/sysinfo/src/sysinfo/proc/tasks.rs`、`crates/metrics-profile/src/profile/`、`crates/workers/src/workers/`
  - やること: `profile_res_60` 実測と `tasks.rs` のスレッド名マッピングを精査し、短命スレッドの未帰属 CPU 発生箇所を特定・削減する。
  - 受け入れ基準: 該当クレートの単体テストおよび `scripts/check-all.sh` が全通過すること。

- [ ] **T50.5 回転 CDN 上位 `login.live.com` (`21.3 回/時`・266 回/12.5h) の `dns-refresh` さらなる削減を検証する**
  - 目的: `dns-refresh` 全体は `204.3 回/時` (0.97 倍) へ低下したが、`login.live.com` が単独トップ（全体の 10.4%）を占め続けている。
  - 変更箇所: `crates/net-dns/src/dns/`
  - やること: 回転 CDN 判定時のバックオフ上限・ジッタ・接続成功率 (`stale_retries = 0`) を検証し、安全な範囲で引き直し頻度をさらに抑える。
  - 受け入れ基準: `cargo test -p proxy-net-dns` が全通過し、既存 TTL・`stale_retries` の安全性を損なわないこと。

- [ ] **T50.6 `proxy-net-dns`・`proxy-metrics` 単体テストの並列実行競合を解消する**
  - 目的: `cargo test --workspace --lib` 並列実行時に `proxy-net-dns`（共有リゾルバフック競合で 5 件）と `proxy-metrics`（共有グローバルログリング競合で 1 件）がフレークし、`--test-threads=1` が必要になっている。
  - 変更箇所: `crates/net-dns/src/dns/tests.rs`、`crates/metrics/src/metrics/persist/`
  - やること: グローバル状態を参照するテストへ直列化ロックを導入するかテスト用独立インスタンスへ分離し、並列 `cargo test --workspace --lib` で 100% 安定通過させる。
  - 受け入れ基準: `cargo test -p proxy-net-dns -p proxy-metrics --lib` がデフォルト並列度で連続 3 回全通過すること。

- [ ] **T50.99 締める**
  - 前提: `T50.0`〜`T50.6` の実装・検査・版上げ・`main` 反映・CI 通過・リリース公開後、`tokyo.sorahost.net:60357` へデプロイして 12 時間経過後に `scripts/collect-deployed.sh --closeout tokyo.sorahost.net:60357 status/tokyo` を実行して実測で確かめる。
