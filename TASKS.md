# TASKS.md — 未着手のタスク

`rust-http-proxy` の**まだ着手していないタスクだけ**をここに置く (2026-10-22、T24.13)。入り口は [`TODO.md`](TODO.md) (どの文書・台帳に何があるかの索引)。
台帳の決まり (済んだら移す・番号・版・デプロイまでの進め方) と呼び方は [`docs/ledger.md`](docs/ledger.md) にある (T39.1)。

## いま開いているタスク

### タスク 46 (2026-12-17 に起こした: `0.45.81` 13.4 時間締め実測・過去全履歴・全クレート・Web UI・スクリプトの全面監査)

`T45.99` で `0.45.81+2e2372b9` の 13.4 時間実測を締めた結果 (`T43` 基準 16/16 合格) に加え、過去台帳 (`T1`〜`T45`)・`0.45.81` 本番スナップショット (`status/tokyo/2026-12-17T070916Z-*`)・コア 17 クレート・キャッシュ／メトリクス／RRD／Web UI／スクリプト群を 4 並列で総監査して起こした改善サイクル (`T46.0`〜`T46.80` の 81 本 + `T46.99`。12 時間周期運用・継続改善方針)。

- [ ] **T46.0 `connect_negative::sweep` が `strikes` 指数バックオフ履歴を 1 分で消去する相互作用バグ修正**
  - 目的: `timeout` が 38.00 → 102.54 件/時へ増えたのに `connect_negative` が `entries: 1`・`skipped: 63` (4.7/h) に落ちた主因は、`T45.33` の 1 分掃除が `now >= until` で即削除し `T45.15` の `strikes >= 4` 指数バックオフをリセットするため。
  - 変更箇所: `crates/net-conn/src/net/negative.rs`
  - やること: `sweep()` の削除条件を `until` 満了即削除ではなく猶予窓（例: `MAX_BACKOFF_HOLD = 300s`、単発は `hold * 4`）経過後の無再試行時のみ削除へ改め、満了後の再到達で `strikes` 累積と指数バックオフが効くようにする。
  - 受け入れ基準: 30 秒ブロック満了の 15 秒後に `sweep()` が走っても `strikes` が保持され 3→4 で 60 秒以上へ延長される単体試験が通ること。
  - 値打ち: 高 (非 Web ポート 3 秒待ちの大量発生を直接抑止)。

- [ ] **T46.1 `profile-sample` の低負荷間引き (`T45.4`) による `conn_split.request` 過大計上 (46.4 → 71.4 us/req) の是正**
  - 目的: `T45.4` の `LOW_LOAD_REQ_THRESHOLD = 5`/秒 が本番 0.395 req/s で 5 秒中 4 ティックを間引き、5 秒目の累積 CPU をその瞬間の状態へ一括帰属させるため `conn_split.request` が 1.54 倍へ歪んだ。
  - 変更箇所: `crates/metrics-profile/src/profile/{mod.rs,sampler.rs}`
  - やること: `req_delta > 0` の秒または `Serving`/`Reading` 中は 1 秒刻みサンプリングを維持し、完全無要求秒 (`req_delta == 0`) のみ間引きを適用する。
  - 受け入れ基準: 低負荷＋長寿命中継混在の再現試験で `conn_split.request` / `relay` 配分誤差が非間引き時比 ±10% 以内となり、無要求秒の省 CPU 効果を維持すること。
  - 値打ち: 高 (要求単価指標の正確性回復)。

- [ ] **T46.2 適応的 `malloc_trim` (`T45.9`) の `fordblks` 基準停滞解消と未説明 RSS (15.7 MB) 削減**
  - 目的: `malloc_trim(0)` は `MADV_DONTNEED` で RSS を下げるが `mallinfo2().fordblks` を減らさないため `LAST_TRIMMED_FREE` が 11.4 MB で停滞し、`rss − (heap_used + mmap + cache_memory)` が 15.7 MB へ増えているのに前倒しトリムが止まっている。
  - 変更箇所: `crates/sysinfo/src/sysinfo/malloc.rs`、`crates/metrics-core/src/metrics/memory.rs`
  - やること: 前倒しトリム判定を `rss_anon` 増分 (直近トリム後比 ≥ 2 MiB かつ `heap_free >= 4 MiB`) ベースへ改め、`/status` の `memory.trim` に前倒し回数 (`adaptive_count`) を追加する。
  - 受け入れ基準: `fordblks` 不変でも `rss_anon` 増加で前倒しトリムが発火する単体試験が通ること。
  - 値打ち: 高 (256 MiB cgroup 内の常駐 RSS 抑制)。

- [ ] **T46.3 非 Web ポート (`993`/`995`/`143`/`2083`/`2087`) 向け `connect_negative` 初回ストライク短縮**
  - 目的: `/errors` の `timeout` 354 件中 345 件 (97.5%) が非 443/80 ポートで、13.4 時間で累計約 78 分相当のワーカー待ち時間を消費している。
  - 変更箇所: `crates/net-conn/src/net/negative.rs`、`crates/net-conn/src/net/connect.rs`、`crates/config/src/config.rs`
  - やること: 443/80 は現行どおり `STRIKES = 2` を維持しつつ、成功履歴のない非 443/80 ポートは初回 3 秒タイムアウト (`PROXY_CONNECT_NEGATIVE_NONWEB_STRIKES` 既定 1) で即 `connect_negative` へ登録する。
  - 受け入れ基準: `:993` は 1 回目のタイムアウト後に即 `Skipped`、`:443`/`:80` は 2 回目まで試行する単体・結合試験が通ること。
  - 値打ち: 高 (死んだメールサーバー総当たりによるワーカー・ソケット占有を半減)。

- [ ] **T46.4 SLO `error_rate` 除外ロジックの eTLD+1 集約対応（回転ランダムサブドメインによる SLO 69.4% 崩壊防止）**
  - 目的: `*.skifi-ns.ru:443` や `*.asesoriasnvr.cl:443` の 16 桁 hex サブドメイン連打がホスト単位除外をすり抜け、`00Z`/`01Z` の 2 時間分で SLO が 69.44% へ落ちた。
  - 変更箇所: `crates/metrics-core/src/metrics/host_table/web_dest.rs`、`crates/metrics-slo/src/slo/{tracker.rs,report.rs}`
  - やること: 時間別エラー集計で完全ホスト名に加え親ドメイン (eTLD+1 近似) 単位でも最頻エラー宛先を追跡し、単一親ドメイン群が当該時間の過半 (≥ 50%) を占める場合に `excluded` として除外する。
  - 受け入れ基準: 5 個のランダムサブドメインに分散した 200 件のエラーが 1 ドメイン群として除外され、一般障害は除外されない単体試験が通ること。
  - 値打ち: 高 (SLO の実用的な信号対雑音比を回復)。

- [ ] **T46.5 `history` スレッドの 5 秒周期 `/proc` 走査 (`process_counts` / `is_idle_window`) 軽量化**
  - 目的: `history` 役 CPU が 94.8 us/s で裏スレッド 1 位のまま。`parked_tunnels` 常駐で `active > 0` のため `is_idle_window` が効かず、5 秒ごとに `/proc/self/fd` 全件 `readdir` (524 本) 等が走っている。
  - 変更箇所: `crates/metrics/src/tick.rs`、`crates/sysinfo/src/sysinfo/`、`crates/metrics-watch/src/kernel/`
  - やること: `is_idle_window` を `requests_delta == 0 && bytes_delta == 0 && errors == 0 && connect.count == 0 && forward.count == 0` へ緩和し、`max_fds` を起動時キャッシュ、`/proc/self/fd` 全件走査を 15〜30 秒周期へ間引く。
  - 受け入れ基準: 130 本の parked tunnel 維持中のアイドル試験で `history` 役 CPU が 30% 以上減り、標本連続性と `fds_max` 精度が保たれること。
  - 値打ち: 高 (裏スレッド最大の常時 CPU 源を直接削減)。

- [ ] **T46.6 `canary` の到達不能 IPv6 プローブ指数バックオフ化による `other` 役 CPU 削減**
  - 目的: `other` 役 CPU が 54.2 → 59.6 us/s (1.10 倍) へ微増。筆頭の `canary` (22.4 us/s) が IPv6 不通 (`wins: 0`) なのに 790/790 回毎分プローブを空振りしている。
  - 変更箇所: `crates/metrics-watch/src/canary/{probe.rs,mod.rs}`
  - やること: 3 回連続失敗後に IPv6 プローブ間隔を 1 → 5 → 15 → 最大 60 分へ指数バックオフし、スキップ周回を既存の `ipv6_skipped` へ計上する (成功または設定変更で即 1 分復帰)。
  - 受け入れ基準: IPv6 不通環境 60 周回で `ipv6_runs <= 10`・`ipv6_skipped > 0`・`ipv6.request_probes == 0` となる単体試験が通ること。
  - 値打ち: 中〜高 (`other` 役 CPU の継続削減)。

- [ ] **T46.7 `dns-resolve` プールスレッドの寿命延長 (`IDLE_EXIT` 30s → 120–180s)**
  - 目的: `dns-resolve` CPU が 3.49 → 11.44 us/s (3.28 倍) へ増加。`IDLE_EXIT = 30s` が本番のミス・引き直し間隔に対して短くスレッド生成・破棄が頻発している。
  - 変更箇所: `crates/net-dns/src/dns/pool.rs`、`crates/metrics-profile/src/profile/threads.rs`
  - やること: `IDLE_EXIT` を 120〜180 秒へ延ばし、最小 1 本を長めに保持して `pthread_create` 頻発を抑える。
  - 受け入れ基準: 35 秒間隔の連続 DNS 解決試験でスレッド再生成 0 回となり、アイドル 3 分後に回収される単体試験が通ること。
  - 値打ち: 中〜高 (`other` 役 CPU 増加の主因解消)。

- [ ] **T46.8 単一 IP 回転 CDN ホスト (`gsa.apple.com` 等) 向け DNS 引き直しバックオフ拡張**
  - 目的: `gsa.apple.com` (418 回引き直し) は毎回単一 IP が切り替わるため `T45.2` の `addrs_overlap` が常に偽になりバックオフが効かない。一方 `stale_hits = 1,986` に対し `stale_retries = 0` で過去 IP でも 100% 接続成功している。
  - 変更箇所: `crates/net-dns/src/dns/{entry.rs,warm.rs}`
  - やること: エントリごとに直近 IP 履歴リング (最大 4〜8 件) を持ち、既知プール内での回転なら `OVERLAP_BACKOFF_CAP` (240 秒) までバックオフを許可する (`stale_retries` 発生時のみ即リセット)。
  - 受け入れ基準: A→B→A→B 交互回転試験で 2 周目以降に間隔が 4 倍へ伸び、新 IP＋失敗時に即リセットされる単体試験が通ること。
  - 値打ち: 中〜高 (DNS 引き直し上位 3 ホスト 32.8% の負荷削減)。

- [ ] **T46.9 `/hosts` テーブルの ASCII 小文字正規化と単発非 Web エラー宛先の表汚染防止 (`hosts_evicted` 2,278 削減)**
  - 目的: 13.4 時間で `hosts_evicted = 2,278` (170/h) が起き `other` へ Δ要求 2,330・Δエラー 2,202 が流出。`imap.SINA.COM:993` 等の大文字キー重複も残存している。
  - 変更箇所: `crates/metrics-core/src/metrics/{host_table.rs,record.rs}`
  - やること: `HostTable` 登録・参照時にホスト部をゼロ確保 `Cow` で ASCII 小文字正規化し、満杯時に初回から `nxdomain`/`timeout` で失敗した新規・非 443/80 宛先は既存行を追い出さず直接 `other` へ計上する。
  - 受け入れ基準: `imap.SINA.COM:993` と小文字が統合され、満杯時の単発メール `nxdomain` 連打で正常ホストが追い出されない単体試験が通ること。
  - 値打ち: 中〜高 (統計精度と `known_peer_web_errors` 母数の保護)。

- [ ] **T46.10 `profile-sample` の保持 FD 上限 (`TASK_FILES_KEPT = 128`) の動的制限と終了 TID 即クローズ**
  - 目的: `fds = 524 / 1,024` のうち `TaskStatFiles` が最大 256 FD (`stat`+`schedstat`) を占有し得るため、バースト時に 1,024 FD 上限を圧迫する。
  - 変更箇所: `crates/metrics-profile/src/profile/sampler.rs`、`crates/sysinfo/src/sysinfo/proc.rs`
  - やること: `TASK_FILES_KEPT` を `min(64, max_fds / 16)` へ動的制限し、終了 TID の FD を毎スキャン末尾で即クローズ・長期休眠ワーカーの FD も解放する。
  - 受け入れ基準: スレッド数が 128 → 33 へ戻った後に `TaskStatFiles` 保持 FD が 64 以下 (終了分 0) となる単体試験が通ること。
  - 値打ち: 中〜高 (高同時接続時の FD 枯渇予防)。

- [ ] **T46.11 `conn_split.idle` (52.0%) 削減のための近傍 RTT 適応 `park_grace` とワーカー返却経路軽量化**
  - 目的: `conn_split.idle` が 9.12 秒 (`conn` CPU の 52.0%) と横ばいで、`PROXY_PARK_GRACE_MS = 3 ms` が近傍クライアント RTT p50 (20.1 ms) の短い往復を吸収できず `parks = 2,905` 回が発生している。
  - 変更箇所: `crates/server/src/idle/linux.rs`、`crates/workers/src/workers.rs`、`crates/tunnel/src/tunnel/relay.rs`
  - やること: ワーカー使用率 50% 未満の余裕時は近傍 RTT (< 30 ms) トンネルの `park_grace` を 25 ms へ適応延長して `park`/`unpark` 往復を削り、返却ループ内の不要計測も省く。
  - 受け入れ基準: RTT 20 ms の間欠トンネル試験で `parks` 回数と `conn_split.idle` が 25% 以上減り、高負荷時は 3 ms へ自動復帰すること。
  - 値打ち: 中〜高 (`conn` 役 CPU 最大構成比の直接削減)。

- [ ] **T46.12 `origin::PoolStats` の `/status`・`/metrics` 露出と 60 秒間隔 HTTP forward 再利用改善 (`pool_hit_ratio` 0.0% 対策)**
  - 目的: `T45.14` で追加した `PoolStats` が未接続のままで、本番の `origin_connections` が `new: 22, reused: 0 (0.0%)` (60 秒間隔の `ipcheckerapi.com:80` も未再利用) になった原因をスナップショットから追えない。
  - 変更箇所: `crates/origin/src/pool.rs`、`crates/server/src/conn/forward.rs`、`crates/metrics-core/src/metrics/status.rs`、`crates/endpoints/src/endpoints/status.rs`、`crates/prom/src/prom.rs`、`docs/specs/S11.md`
  - やること: `Pool::stats()` (破棄理由別カウンタ・`hit_ratio`) を `/status` の `origin_connections` 末尾と `/metrics` へ露出し、`Keep-Alive: timeout` 未指定時のプール保持時間を見直して 60 秒間隔の再利用を可能にする。
  - 受け入れ基準: `/status`・`/metrics` に破棄理由内訳が出力され、60 秒間隔同一オリジン試験で `pool_hit_ratio >= 0.50` となること。
  - 値打ち: 高 (forward の 250–300 ms 毎回接続コストを削減)。

- [ ] **T46.13 `dns_slow` 異常検知 (0.373 件/時) の耐ノイズ化とローカルリゾルバ健全性併記**
  - 目的: `canary.dns_ms` は 12 ms で健全なのに、海外権威 DNS への単発 `cold` ミスが 5 分窓に 3 件重なっただけで `dns_slow` が 5 件発火している。
  - 変更箇所: `crates/metrics-watch/src/anomaly/`、`crates/net-dns/src/dns/lookup.rs`
  - やること: `dns_slow` 文面に `canary.dns_ms` と `cold`/`expired` 内訳を併記し、発火条件を「最低 5 件かつ成功ミス全体の 30% 以上が遅い」へ調整して少数 cold miss の誤報を抑える。
  - 受け入れ基準: cold miss 3 件のみの窓では発火せず、リゾルバ遅延 (5 件以上かつ 30% 以上) で確実に発火する単体試験が通ること。
  - 値打ち: 中〜高 (異常イベントの誤報削減)。

- [ ] **T46.14 `cache-probe` の低利用時他者ディスク走査間引き (`600s → 1,800s`) とディスクバラスト過大占有 (165.6 MiB) の見直し**
  - 目的: `cache.disk` 165.6 MiB の 99.9999% がバラスト (`hits_disk = 0`) なのに 600 秒ごとに `/home/container` 全件 `stat` 走査が走っている。
  - 変更箇所: `crates/cache/src/cache/probe.rs`
  - やること: `disk_used_percent < 60%` かつ `stores` 増分 0 の低利用時は `OTHERS_SLOW_SECS` を 1,800 秒へ延長し、実データ 1 MiB 未満かつ `hits_disk == 0` 継続時は `staged` バラスト上限を小さく抑える (高使用率 ≥ 80% / ENOSPC 時は即 60 秒復帰)。
  - 受け入れ基準: 低利用時の走査間隔 1,800 秒化・バラスト上限抑制と、高使用率時の即時復帰が単体試験で通ること。
  - 値打ち: 中〜高 (`cache-probe` CPU と不要ディスク占有を削減)。

- [ ] **T46.15 `parked_tunnels` 高止まり (130 本・バースト 120 超過) 時の段階的アイドル短縮と先回り回収**
  - 目的: バースト時に `parked_tunnels = 130` (最大寿命 5.8 時間・無通信 225 秒) が接続枠と FD 524/1,024 を占有し、`active_high` 異常が連続発火している。
  - 変更箇所: `crates/server/src/idle/linux.rs`、`crates/config/src/config.rs`
  - やること: `active_connections` が `PROXY_BURST_PERCENT` (50%) 超過時は `parked_tunnels` の実効アイドルタイムアウトを 300s → 120s (75% 超で 60s) へ段階短縮して 503 拒否前に先回り回収する。
  - 受け入れ基準: 50%/75% 超過時に無通信トンネルが段階短縮で優先回収され、通常時 (< 50%) は 300 秒維持となる単体・結合試験が通ること。
  - 値打ち: 中〜高 (バースト時の 503・FD 枯渇回避)。

- [ ] **T46.16 非 `conn` 裏スレッドのスタックサイズ明示指定 (2 MiB → 512 KiB) と `stacks_estimate` (35.9 MB) 実態整合**
  - 目的: 固定裏スレッド群が OS 既定の 2 MiB スタックのまま起動され、`he-connect` / `dns-resolve` (256 KiB) も `memory_json()` で一律 2 MiB 扱いとなり `stacks_estimate` が 35.9 MB へ過大計上されている。
  - 変更箇所: `crates/metrics/src/tick.rs`、`crates/cache/src/cache/probe.rs`、`crates/net-dns/src/dns/warm.rs`、`crates/metrics-profile/src/profile/mod.rs`、`crates/metrics-watch/src/canary/mod.rs`、`crates/metrics-core/src/metrics/memory.rs`
  - やること: 固定裏スレッドの `thread::Builder` に `.stack_size(512 * 1024)` を明示し、`stacks_estimate` も 256 KiB 系と 512 KiB 系を実態どおり算出する。
  - 受け入れ基準: `/snapshot` 含む全結合試験が 512 KiB スタックで通り、`stacks_estimate` が実態へ一致すること。
  - 値打ち: 中〜高 (仮想メモリと見積もり精度の改善)。

- [ ] **T46.17 判定表 `T46` 新設: `T45.5` の `history` 役削減に伴う機械速度物差し (`machine_cost`) 跨ぎ比較破綻の対策**
  - 目的: `T43` の機械速度物差し (`history` 役 CPU÷標本、`T36.2`) は `T45.5` の `history` 削減により `T45` 前後の跨ぎ比較で縮み、`conn` 役・裏の役割の正規化値を見かけ上 1.4〜2 倍へ歪める。
  - 変更箇所: `scripts/criteria/{t36.py,t46.py,rules.py}`、`scripts/collect-deployed.sh`、`scripts/test_snapshot_criteria_t46.py` (新規)
  - やること: `T43` までの過去出力を 1 バイトも変えずに `T46` 判定表を新設し、`T45` 以前と以後の跨ぎ比較や `history` 削減版での物差し補正破綻を防ぐルールを定義して回帰試験を通す。
  - 受け入れ基準: `T43` の既存回帰試験が完全一致し、`T46` の新規試験が全通過すること。
  - 値打ち: 高 (12 時間締め判定の信頼性維持)。

- [ ] **T46.18 判定表 `T46`: `conn` 役中継 CPU の転送量 (`us/MiB`) 組み込みと 24 時間×2 日 1.3 倍帯再検証**
  - 目的: `T43.2` の宿題（「同じ版の 24 時間を 2 日ぶん取って確かめ直す」）および `T44.99` の転送量 2.98 倍時に秒単価が 2.34 倍へ跳ねた問題に対し、`T45.3` では備考表示のみに留まっている。
  - 変更箇所: `scripts/criteria/{t46.py,t43.py}`、`scripts/test_snapshot_criteria_t46.py`、`scripts/testdata/`
  - やること: 中継仕事を中継秒と転送 MiB の両面で評価する判定式を `T46` へ組み込み、同一版 schedstat 24 時間×2 日の匿名テストデータで 1.3 倍帯の妥当性を検証する。
  - 受け入れ基準: 24 時間×2 日の匿名データ回帰試験を含む `test_snapshot_criteria_t46.py` が全通過すること。
  - 値打ち: 高 (大転送量日の誤判定防止)。

- [ ] **T46.19 `connect_negative` 実接続タイムアウト (`502`) と負キャッシュ即断 (`504`) のステータス仕様統一と `dns::pool` ゼロ確保エラー判定**
  - 目的: `T45.33` の親引き継ぎメモにある 502/504 の割れを確定・解消し、あわせて `dns::pool::is_timeout` / `is_busy` の `e.to_string()` 確保をなくす。
  - 変更箇所: `crates/net-conn/src/net/negative.rs`、`crates/http/src/http/fetch.rs`、`crates/tunnel/src/tunnel/open.rs`、`crates/net-dns/src/dns/pool.rs`、`tests/connect_negative_test.rs`、`SPECS.md`
  - やること: 実接続 `TimedOut` と `Skipped` の HTTP ステータス契約を確定して実装・試験・`SPECS.md` (S2) を一致させ、`is_timeout` / `is_busy` を `e.get_ref()` 参照ベースへ改める。
  - 受け入れ基準: `tests/connect_negative_test.rs` と `check-docs.sh` が通り、エラー判定でのヒープ確保が 0 になること。
  - 値打ち: 高 (エラー応答仕様の一貫性確立)。

- [ ] **T46.20 `profile::Sample` 構造体の `u32` 圧縮・パディング削減による `memory.rings.profile` (5.43 MiB) の常駐メモリ削減**
  - 目的: `T45.8` で未着手だった `profile` リング (2,160 標本 = 5.43 MiB、全リングの 41%) を圧縮し常駐 RSS を下げる。
  - 変更箇所: `crates/metrics-profile/src/profile/{sample.rs,rings.rs,threads.rs,mod.rs,tests.rs}`
  - やること: 5 秒/60 秒窓の件数・差分系フィールド (`RoleWindow.samples`・`locks`・`queue_waited`・`queue_ms_max` 等) を `u32` 飽和加算へ改め、フィールド順のパディングも削減する。
  - 受け入れ基準: `/profile` JSON 出力を 1 バイトも変えずに `capacity_bytes()` を 500 KiB〜1.5 MiB 以上削減し、`rings_used <= rings` 試験が通ること。
  - 値打ち: 高 (リング最大のメモリ占有源を直接圧縮)。

- [ ] **T46.21 `readers` 表上限 (`MAX_READERS = 256`、44 KiB) の見直しと遅延成長化**
  - 目的: `T45.8` で未着手だった `readers` リングは 44,288 B 確保に対し実使用 173 B (0.39%) に留まっている。
  - 変更箇所: `crates/metrics-core/src/metrics/{readers.rs,memory.rs}`、`docs/specs/S11.md`
  - やること: `MAX_READERS` 上限または事前確保サイズを実運用規模 (例: 64 行または遅延成長) へ見直し、`memory.rings.readers` / `rings_used.readers` 見積もりを実態へ揃える。
  - 受け入れ基準: `readers` 追い出し試験と `rings_used <= rings` 試験が通ること。
  - 値打ち: 中 (常駐メモリ無駄遣いの削減)。

- [ ] **T46.22 `sni_mismatches` から除外した IP リテラル宛て CONNECT の別指標 (`sni_ip_literals`) 露出**
  - 目的: `T45.16` で `sni_mismatches` から IP リテラルを除外したが、別指標での観測が未接続。
  - 変更箇所: `crates/tunnel/src/sni.rs`、`crates/metrics-core/src/metrics/`、`crates/endpoints/src/endpoints/status.rs`、`crates/prom/src/prom.rs`、`tests/sni_test.rs`
  - やること: IP リテラル宛て CONNECT で SNI を覗けた件数を `sni_ip_literals` として `/status` 末尾と `/metrics` へ追加する。
  - 受け入れ基準: domain fronting と IP リテラル経由 TLS を分離観測できる結合試験が通ること。
  - 値打ち: 中〜高 (運用可視性の向上)。

- [ ] **T46.23 `PROXY_BUILD` (`release`/`dist`/`debug`) の起動 INFO ログおよび `/daily` 行への出力追加**
  - 目的: `T28.42` の宿題として起動ログと `/daily` にはビルド種別が出ていない。
  - 変更箇所: `crates/run/src/startup.rs`、`crates/metrics-slo/src/daily/{mod.rs,versions.rs}`、`docs/specs/S20.md`、`tests/daily_test.rs`
  - やること: 起動 INFO ログへ `build=<...>` を出し、`/daily` の `MAX_LINE` (672 B) 上限と後方互換を保った任意フィールドでビルド種別を追えるようにする。
  - 受け入れ基準: 起動ログ・`/daily` 結合試験が通り、既存行上限を超えないこと。
  - 値打ち: 中〜高 (日次履歴での `release`/`dist` 取り違え防止)。

- [ ] **T46.24 `profile-sample` の休眠スレッド (`stat` ticks 不変) に対する `schedstat` `pread` 間引き A/B 検証**
  - 目的: `T32.21`・`T41.2`・`T45.4` の残課題として、毎秒全スレッドへ発行している `schedstat` `pread` の休眠スレッド個別スキップが未検証。
  - 変更箇所: `crates/metrics-profile/src/profile/{sampler.rs,procstat.rs}`
  - やること: `state == 'S'` かつ直近複数秒 `schedstat` 増分 0 の休眠スレッドを間引き (5 秒窓末尾のみ必読)、システムコール数と CPU を A/B 実測して採用または `docs/rejected.md` へ記録する。
  - 受け入れ基準: `cpu_us` / `run_delay_us` 誤差 ±1% 以内で CPU が有意に減れば採用、無効なら実測付きで `docs/rejected.md` へ記録すること。
  - 値打ち: 中〜高 (プロファイラ自身の計測コスト低減)。

- [ ] **T46.25 `T45.73` 異常終了先行退避 (`.recent` 緊急フラッシュ) レコードの `snapshot-summary.py` 自動抜粋表示**
  - 目的: `T45.73` で退避される OOM/異常直前のメモリ内訳・ログ末尾レコードを、`snapshot-summary.py` が無言再起動時に自動抜粋して読めるようにする。
  - 変更箇所: `scripts/snapshot-summary.py`、`scripts/collect-deployed.sh`、`docs/measuring.md`
  - やること: 無言再起動を検知した際に `.recent` 由来の直前メモリ・ログを要約へ自動表示し、作り物スナップショットの単体試験を追加する。
  - 受け入れ基準: `test_snapshot_summary.py` が新規ケース含め全通過すること。
  - 値打ち: 中〜高 (異常停止時の原因即断)。

- [ ] **T46.26 `scripts/build-memory.sh --find` による `0.45.x` 最新最小ビルドメモリ実測と `docs/status.md` 基準更新**
  - 目的: `docs/status.md` の最小ビルドメモリ (90 MB) は 2026-09-26 (`v0.17.11`) 時点のままで、`T44.11`・`T45.76` でも cgroup 最小値は未更新。
  - 変更箇所: `docs/status.md`、`scripts/build-memory.sh`、`docs/measuring.md`
  - やること: `systemd-run --user --scope` または CI `build-memory-find` で現行 `cargo build --release` の最小メモリと上位クレート別 `RssAnon` を実測し、S25 の 120 MB 関門に対する最新余裕を反映する。
  - 受け入れ基準: 実測値と日付・コミットが `docs/status.md` と `scripts/build-memory.sh` に記録されること。
  - 値打ち: 中〜高 (ビルドメモリ関門の鮮度維持)。

- [ ] **T46.27 `docs/status.md` のアイドル接続 (`idle-tunnels`・`idle-conns`) と `strace` システムコール数の現行版再計測**
  - 目的: `docs/status.md` の `idle-tunnels`・`idle-conns`・`strace` syscall 行が 2026-09-08 (`T10.11`/`T11.4`) のまま。
  - 変更箇所: `docs/status.md`
  - やること: `docs/measuring.md` に沿い現行版 (`T45.17` 継承 keepalive・`T45.71` `EPOLLONESHOT` 反映後) で再計測し、最新値と日付・コミットを追記する。
  - 受け入れ基準: 実測結果が `docs/status.md` に反映され `check-docs.sh` が通ること。
  - 値打ち: 中 (ベンチマーク基準表の鮮度維持)。

- [ ] **T46.28 `SPECS.md` S10・`README.md`・`persist.rs`・`hostseries.rs` の `.rrd` 版 4 (`SHPRRD04`) 記述同期**
  - 目的: `T45.72` で `.rrd` は版 4 (`SHPRRD04`、2,048 B、予備 129 項目) へ移行済みだが、`SPECS.md`・`README.md`・`persist.rs`・`hostseries.rs` に版 2/3 の記述が残っている。
  - 変更箇所: `SPECS.md`、`README.md`、`crates/metrics/src/persist.rs`、`crates/metrics-types/src/hostseries.rs`
  - やること: 4 箇所すべての `.rrd` 版・サイズ・移行説明を `SHPRRD04` 実態へ統一する。
  - 受け入れ基準: `scripts/check-docs.sh` が差分 0 で通り、版 3 誤記が 0 件になること。
  - 値打ち: 高 (仕様書と永続化実装の食い違い解消)。

- [ ] **T46.29 `docs/specs/{S5,S7,S11,S12}.md`・`SPECS.md` (S2/S6)・`README.md`・`docs/perf.md` の `T45` 変更一括同期**
  - 目的: `T45` で実装した `KnownEvicted`・適応 `malloc_trim`・`trace` 遅延確保・IP リテラル除外・`connect_negative` 指数バックオフ・`dns-refresh` 4s タイムアウト/2h 掃除・キャッシュ最適化・Web UI `makePoller`・12 時間締め運用 (`PROFILE_MIN_HOURS=11.5`) が仕様書・README に未反映。
  - 変更箇所: `docs/specs/{S5,S7,S11,S12}.md`、`SPECS.md`、`README.md`、`docs/perf.md`
  - やること: 上記挙動変更と 12 時間締め運用を各仕様書・README へ反映し、必要なら `REFRESH_TIMEOUT_DEFAULT` と `PROXY_DNS_TIMEOUT_SECS` の上限連動 (`min(4s, dns_timeout)`) も入れる。
  - 受け入れ基準: `scripts/check-docs.sh` と `check-words.py` が差分・警告 0 で通ること。
  - 値打ち: 高 (仕様ドリフトの一掃)。

- [ ] **T46.30 `scripts/check-docs.sh` への `.rs` 700 行上限ガードと `.rrd` マジック (`SHPRRD04`) 自動突合追加**
  - 目的: `T45.75` の 700 行上限超過や `T45.72` の `.rrd` 版印ズレの再発を CI で機械的に防ぐ。
  - 変更箇所: `scripts/check-docs.sh`、`scripts/check-all.sh`、`README.md`
  - やること: `crates/`・`src/`・`tests/` 配下の `.rs` が 700 行超なら NG とする検査、および `codec.rs` の `.rrd` マジック定数と `SPECS.md`・`README.md` の自動突合を追加する。
  - 受け入れ基準: 超過・ズレ時に exit 1 となり、`shellcheck` と `check-docs.sh` が通ること。
  - 値打ち: 中〜高 (再肥大化と仕様ドリフトの自動防止)。

- [ ] **T46.31 `blocklist::check` の無効時・例外 0 件時における `RwLock` 取得の完全ロックレス化**
  - 目的: 既定設定 (ブロックリスト未設定) でも全リクエストが通るホットパスで `SET.read_locked()` を取得している。
  - 変更箇所: `crates/blocklist/src/blocklist/mod.rs`
  - やること: `SET_LEN` / `EXEMPT_LEN` の `AtomicUsize` を設け、`SET_LEN == 0 && overrides::is_empty()` ならロック無しで即 `Verdict::Clear` を返し、`EXEMPT_LEN == 0` なら `EXEMPT` ロックも省く。
  - 受け入れ基準: 無効時・例外 0 件時に `RwLock` を取得せず既存の `blocklist` 試験が全通過すること。
  - 値打ち: 高 (全リクエスト共通ホットパスからロック排除)。

- [ ] **T46.32 `origin::Pool::get` の空プール時ロックレス短絡と二重 `Instant::now()` 削減**
  - 目的: 空プールでも毎回 `Mutex` を取得し、ロック内外で `Instant::now()` / `elapsed()` の 2 回の `clock_gettime` を呼んでいる。
  - 変更箇所: `crates/origin/src/pool.rs`
  - やること: 冒頭で `self.total.load(Ordering::Relaxed) == 0` ならロックせず `misses` 加算して `None` を返し、ロック内で取得した `now` を再利用して 2 回目の `clock_gettime` を廃止する。
  - 受け入れ基準: 空プール時にロックせず既存 `pool/tests.rs` と挙動一致すること。
  - 値打ち: 高 (forward ごとのロックと syscall 削減)。

- [ ] **T46.33 `TlsStream::read` の正常終端 (`SSL_ERROR_ZERO_RETURN`) における二重 `SSL_get_error` と不要 `io::Error` 確保排除**
  - 目的: 全 HTTPS 応答の正常終端で `SSL_get_error` を 2 回呼び `String` 確保付き `io::Error` を作って捨てている。
  - 変更箇所: `crates/tls/src/tls/stream.rs`
  - やること: `ssl_read <= 0` 分岐で `ssl_get_error` を 1 回だけ呼び、`SSL_ERROR_ZERO_RETURN` なら即 `Ok(0)` を返し、それ以外のみ `map_error_code(code)` を呼ぶ。
  - 受け入れ基準: 正常終端時に `io::Error` を生成せず `Ok(0)` を返す単体試験と `proxy-tls` 全試験が通ること。
  - 値打ち: 高 (全 HTTPS 応答終端の FFI・確保削減)。

- [ ] **T46.34 `http::serve::x_cache_lines` のキャッシュヒットごと 2 回 `format!` ヒープ確保廃止**
  - 目的: 最速パスである L1 キャッシュヒットごとに `X-Cache` / `Age` 用 `[String; 2]` を `format!` でヒープ確保している。
  - 変更箇所: `crates/http/src/http/serve.rs`
  - やること: 同ファイルの `put_str` / `put_u64` を用いたスタックバッファ生成へ置き換え、`&str` 借用配列で `write_cached_response` へ渡す。
  - 受け入れ基準: `X-Cache`・`Age` 出力が 1 バイトも変わらずヒープ確保 0 回になること。
  - 値打ち: 高 (L1 キャッシュヒット最速パスの確保削減)。

- [ ] **T46.35 `dns::view::TableRow::to_json` の行ごと多重ヒープ確保廃止と `push_json` 直接書き出し化**
  - 目的: `/dns`・`/snapshot` 出力時に 1 行あたり 6〜10 回のヒープ確保 (`Vec<String>` + `addrs.join` + `clip` + `format!`) が最大 4,096 行分起きている。
  - 変更箇所: `crates/net-dns/src/dns/view.rs`
  - やること: `push_json(&self, out: &mut String)` へ書き換え、`clip(s: &str, max: usize) -> &str` をゼロ確保化する。
  - 受け入れ基準: `/dns`・`/snapshot` の JSON 出力が現行と完全一致し、行ごとの一時確保が 0 になること。
  - 値打ち: 中〜高 (スナップショット生成負荷の大幅削減)。

- [ ] **T46.36 `origin::request::target::map_locations` の全ヘッダー `to_ascii_lowercase()` 排除と大文字スキーム対応**
  - 目的: 全レスポンスヘッダー名ごとに `to_ascii_lowercase()` で `String` を確保しており、`HTTPS://` 等の大文字スキームも未変換。
  - 変更箇所: `crates/origin/src/request/target.rs`
  - やること: `eq_ignore_ascii_case("location")` / `eq_ignore_ascii_case("content-location")` へ置換し、`strip_scheme` で大文字スキームにも対応する。
  - 受け入れ基準: 通常ヘッダーでヒープ確保せず `Location: HTTPS://example.com/a` が正しく変換される単体試験が通ること。
  - 値打ち: 中 (forward 応答処理の確保削減と RFC 準拠向上)。

- [ ] **T46.37 `http::lookup::consult` のキャッシュヒット経路における重複 `cache.now()` 呼び出し削減**
  - 目的: 取得済みの `now` を渡さず `HIT` / `REFRESHING` の `serve_cached` 内で再度 `cache.now()` を呼んでいる。
  - 変更箇所: `crates/http/src/http/lookup.rs`
  - やること: 取得済み `now` をそのまま `serve_cached` へ渡す。
  - 受け入れ基準: `Age`・`ttl_left` 計算および既存キャッシュ試験が全通過すること。
  - 値打ち: 中 (ヒット経路の不要 syscall 削減)。

- [ ] **T46.38 `conn` 初回リクエスト時の `Scratch::reset()` 二重実行解消**
  - 目的: `Scratch::take()` が `reset()` を実行した直後に `serve_one` が再度 `scratch.reset()` (最大 32 本ループ) を回している。
  - 変更箇所: `crates/server/src/conn/{header_read.rs,serve_one.rs}`
  - やること: `conn.scratch` が `None` のときは `take()` の結果をそのまま使い、既存 `Some` (keep-alive 2 要求目以降) のみ `reset()` する。
  - 受け入れ基準: 初回リクエストの `reset()` が 1 回のみとなり、keep-alive 2 要求目以降も前ヘッダーが残らないこと。
  - 値打ち: 中 (1 接続 1 要求パスの無駄ループ削減)。

- [ ] **T46.39 `dns::lookup::resolve_host_marked` の待機者 0 件時 `addrs.clone()` 排除と解決完了時刻記録**
  - 目的: 待機者 0 件の通常 DNS ミスでも `flight_guard.finish` 用に `addrs.clone()` を実行し、`store_answer` へ解決前時刻を渡しているため遅延解決時に TTL が目減りする。
  - 変更箇所: `crates/net-dns/src/dns/lookup.rs`
  - やること: 待機者がいる場合のみ複製し、`store_answer` には解決完了後の `Instant::now()` を渡す。
  - 受け入れ基準: 待機者なしミスで余分な `Vec<IpAddr>` 複製が起きず、遅延解決後の初期 `age_secs` が 0 付近となる単体試験が通ること。
  - 値打ち: 中〜高 (DNS ミス処理の正確性・効率向上)。

- [ ] **T46.40 `http::refresh` と `server::conn::access` の残存 `format!` / `to_ascii_lowercase()` 確保削減**
  - 目的: 304 背景再検証の `not_modified_forbids_storing_head` / `revalidate` と `access.rs` の `blocked://{}` / `loop://{}` に不要な `String` 確保が残っている。
  - 変更箇所: `crates/http/src/http/refresh.rs`、`crates/server/src/conn/access.rs`
  - やること: 大文字小文字無視ディレクティブ判定とスタックバッファ組み立てへ置き換える。
  - 受け入れ基準: 304 再検証・403・508 応答のログと統計キーが現行一致し、通常入力でヒープ確保が起きないこと。
  - 値打ち: 中 (ホットパス・防御パスの確保削減)。

- [ ] **T46.41 `http::admission::decrement_max_forwards` の全ヘッダー `to_vec()` 複製廃止**
  - 目的: `Max-Forwards: N` を 1 減らすためだけに全ヘッダー `Vec<String>` を複製している。
  - 変更箇所: `crates/http/src/http/{admission.rs,mod.rs}`
  - やること: 差し替え対象 `(index, n - 1)` のみ返してリクエスト先頭構築時に直接書き出す。
  - 受け入れ基準: `OPTIONS`/`TRACE` の `Max-Forwards` 減算で全ヘッダー複製が起きず既存試験が通ること。
  - 値打ち: 中 (不要な全ヘッダー複製排除)。

- [ ] **T46.42 `Workers::counts` による 3 回 `Mutex` 統合・ロック内ログ排除・スナップショット閉包の `max_conns` 熱リロード追随修正**
  - 目的: `live`/`idle`/`queued` 取得で 3 回ロックを取り、`worker_loop_with` がロック保持中に `log_debug!` を呼び、`server/src/lib.rs` のスナップショット閉包が起動時の `cfg.max_conns` を値コピーして熱リロードに追随していない。
  - 変更箇所: `crates/workers/src/workers.rs`、`crates/server/src/lib.rs`
  - やること: `Workers::counts(&self) -> (usize, usize, usize)` を追加し、`log_debug!` をロック解放後へ移し、スナップショット閉包を `config_of().max_conns` 動的参照へ直す。
  - 受け入れ基準: `Workers::counts` 試験と `.env` で `PROXY_MAX_CONNS` 変更後のスナップショット追随試験が通ること。
  - 値打ち: 高 (ロック競合低減と熱リロード不具合修正)。

- [ ] **T46.43 `reload::merge` の未分類 `Config` 12 フィールドの網羅と無言無視ゼロ保証テスト**
  - 目的: `park_idle`・`park_grace`・`malloc_arenas`・`malloc_mmap_threshold_kb`・`snapshot_days`・`slo`・`profile_sample_ms`・`self_bench`・`max_requests_per_conn`・`burst_percent`・`burst_at`・`peek_sni` の 12 項目が `merge_live` にも `restart_required` にも無く、`.env` 変更時に無言無視される。
  - 変更箇所: `crates/reload/src/reload/merge.rs`、`crates/config/src/config.rs`
  - やること: 動的反映可能項目は `merge_live` へ、起動時固定項目は `restart_required` へ全 12 項目を分類登録する。
  - 受け入れ基準: 12 項目変更時に必ず「即時反映」または「要再起動」へ分類され無言無視 0 件となる単体試験が通ること。
  - 値打ち: 高 (運用時の設定反映漏れ根絶)。

- [ ] **T46.44 `net::acl::local` の SSRF 防御エッジケース補強 (`0.0.0.0/8`・マルチキャスト・ブロードキャスト・`*.localhost`)**
  - 目的: `is_local_ip` に `0.0.0.0/8`・マルチキャスト・ブロードキャストが抜けており、解決失敗時フォールバックも `localhost.` や `*.localhost` (RFC 6761) を漏らす。
  - 変更箇所: `crates/net/src/acl/local.rs`
  - やること: 上記 IP 範囲と `localhost.` / `*.localhost` を拒否対象に追加する。
  - 受け入れ基準: `0.1.2.3`・`224.0.0.1`・`255.255.255.255`・`ff02::1`・`localhost.`・`sub.localhost` が `PROXY_ALLOW_LOCAL=off/private` で拒否される単体試験が通ること。
  - 値打ち: 高 (SSRF 防御の抜け穴解消)。

- [ ] **T46.45 `server::conn::access` の 508 ループ検知応答書き込み失敗時の統計・個票記録欠落修正**
  - 目的: `loop_detected` で `reject(client, 508, ...)?` が失敗すると `record_host_detail` / `record_error` がスキップされる (`refuse_blocked` と順序が逆)。
  - 変更箇所: `crates/server/src/conn/access.rs`
  - やること: 先に統計・個票を記録してから 508 応答を書き込む順序へ揃える。
  - 受け入れ基準: 508 書き込み中にクライアント切断しても `ErrCause::Loop` が統計・個票に残る単体試験が通ること。
  - 値打ち: 中 (異常系観測漏れ防止)。

- [ ] **T46.46 スレッドローカル計測値 (`take_family`/`take_syn_retrans`/`take_resolve_cost`) の共通 RAII リセットガード化**
  - 目的: `T14.46` の残課題として、早期失敗時に 3 つの thread-local 値をクリアし忘れて次接続へ持ち越す穴を塞ぐ。
  - 変更箇所: `crates/net-dns/src/dns/cost.rs`、`crates/metrics-types/src/metrics/detail.rs`、`crates/server/src/conn/access.rs`
  - やること: `dns::clear_thread_cost()` / RAII ガードで 3 値をまとめてリセットする。
  - 受け入れ基準: `Detail` 構築前の早期失敗でも次接続の `family_v6`・`syn_retrans`・`dns_ms` が汚染されない単体試験が通ること。
  - 値打ち: 中 (統計汚染の構造的防止)。

- [ ] **T46.47 `sys::peek` の `EINTR` 再試行漏れ修正**
  - 目的: `splice_move`/`splice_block` と異なり `peek()` が `EINTR` を再試行せず、シグナル割り込みで健全なオリジン接続を破棄したり SNI 覗き見を落とす恐れがある。
  - 変更箇所: `crates/sys/src/sys/io.rs`
  - やること: `peek()` に `loop` と `Some(EINTR) => continue` を追加する。
  - 受け入れ基準: `proxy-sys`・`proxy-origin`・`proxy-tunnel` の全試験が通ること。
  - 値打ち: 高 (シグナル耐性と接続再利用の安定化)。

- [ ] **T46.48 `sys::epoll::EventFd::wake` / `drain` の `EINTR` 耐性強化**
  - 目的: `EventFd::drain` の `read` や `wake` の `write` が `EINTR` で中断すると `EPOLLIN` が下りず `watch_loop` が空回りする恐れがある。
  - 変更箇所: `crates/sys/src/sys/epoll.rs`
  - やること: `wake`・`drain` 双方に `EINTR` 再試行ループを入れる。
  - 受け入れ基準: 既存の `idle` / `epoll` 試験がすべて通ること。
  - 値打ち: 中 (epoll ループの空回り予防)。

- [ ] **T46.49 非 Linux 向け `tunnel::portable::copy_both_ways` のデッドコード削除・`thread::Builder` 化・Linux CI 単体試験化**
  - 目的: 未使用 `Arc<AtomicU64>` とパニックし得る裸 `thread::spawn` が残っており、Linux CI ではテストされていない。
  - 変更箇所: `crates/tunnel/src/tunnel/portable.rs`
  - やること: 未使用 `total` を削除し `thread::Builder::new().name("tunnel-copy").stack_size(256 * 1024)` 化（失敗時は `io::Error` 返却）、`#[cfg(test)]` で Linux でも双方向転送・片側 EOF 単体試験を回す。
  - 受け入れ基準: Linux `cargo test` で `portable::copy_both_ways` の単体試験が通ること。
  - 値打ち: 中 (非 Linux 移植性と資源逼迫時のクラッシュ防止)。

- [ ] **T46.50 `run::startup` およびコア 4 箇所のプロダクション `.expect(...)` と無名 `thread::spawn` 排除**
  - 目的: `startup.rs` の無名 `thread::spawn` / `next_back().expect`、および `deliver.rs`・`idle/linux.rs`・`workers.rs`・`serve_one.rs` の `.expect(...)` を型安全に置換する。
  - 変更箇所: `crates/run/src/startup.rs`、`crates/http/src/http/deliver.rs`、`crates/server/src/idle/linux.rs`、`crates/workers/src/workers.rs`、`crates/server/src/conn/serve_one.rs`
  - やること: 追加リスナーに `"accept"` 名と失敗ログを付け、各 `.expect(...)` を `let Some(...) else` / `get_or_insert_with` 等へ置換する。
  - 受け入れ基準: 対象 5 ファイルの非テストコードから該当 `.expect(...)`・無名 `thread::spawn` が 0 件になり全試験が通ること。
  - 値打ち: 中 (プロダクションパニック面の縮小)。

- [ ] **T46.51 `Cache::invalidate` における `HEAD` バリアント (`Vary: Accept-Encoding`) の削除漏れ解消**
  - 目的: `T45.48` 後も `HEAD` 応答が `Vary: Accept-Encoding` 付きで保存された場合のバリアントキーが `invalidate` で取り残される。
  - 変更箇所: `crates/cache/src/cache/ops.rs`、`crates/cache/src/cache/tests/basic.rs`
  - やること: `remember_variant` / `invalidate` で `GET`・`HEAD` 両方のバリアントキーを追跡・削除する。
  - 受け入れ基準: `GET`+`HEAD` の `gzip`/`br` 混在状態に対する `invalidate` 後に残存件数 0 となる単体試験が通ること。
  - 値打ち: 高 (RFC 9111 キャッシュ無効化の正確性確保)。

- [ ] **T46.52 L1 メモリヒット・L2→L1 昇格時の `CachedResponse.head` 複製廃止**
  - 目的: L1 ヒットごとに `Arc<Vec<u8>>` 内にあるヘッダー部分を `hit.data[..offset].to_vec()` で毎回複製している。
  - 変更箇所: `crates/cache/src/cache/ops.rs`、`crates/cachemem/src/entry.rs`
  - やること: `CachedResponse` のヘッダーを共有スライス参照可能な `Head::Shared { data: Arc<Vec<u8>>, len: usize }` / `Owned(Vec<u8>)` へ改め、L1 ヒット経路の複製をゼロにする。
  - 受け入れ基準: L1 ヒット時の `to_vec()` が消え、`proxy-cache`・`proxy-cachemem`・`tests/cache_test.rs` が全通過すること。
  - 値打ち: 高 (L1 キャッシュヒット最速パスのゼロコピー化)。

- [ ] **T46.53 `CachedResponse::into_body_range` のシーク失敗黙殺と 32bit 切り詰め修正**
  - 目的: `Body::File` の `skip_relative` 失敗を `let _ =` で黙殺しており、短縮ファイル時に誤った先頭バイトを 206 で返す恐れがある。`start as usize` 切り詰めもある。
  - 変更箇所: `crates/cachemem/src/entry.rs`（および呼び出し元）
  - やること: 戻り値を `io::Result<Box<dyn Read + Send>>` へ改めて失敗時は安全にミス/500 へ落とし、`usize::try_from` を用いる。
  - 受け入れ基準: 短縮ファイルに対する Range シーク失敗を検知する単体試験と既存 Range 結合試験が通ること。
  - 値打ち: 高 (206 応答のデータ破損防止)。

- [ ] **T46.54 `MemoryTier::sweep` への `next_sweep_at` 原子スキップ導入**
  - 目的: `T45.13` で `DiskTier::sweep` はロック無しスキップが入ったが、`MemoryTier::sweep` は毎回ロックと全走査・`Vec<CacheKey>` 確保を行っている。
  - 変更箇所: `crates/cachemem/src/memory.rs`
  - やること: `DiskTier` 同等の `next_sweep_at` / `next_sweep_max_stale` と空時即 return を導入する。
  - 受け入れ基準: 期限未到達時にロックせず 0 を返し、`max_stale` 短縮時に再走査する単体試験が通ること。
  - 値打ち: 中〜高 (`cache-probe` 負荷のさらなる削減)。

- [ ] **T46.55 `Cache::to_json` / `BudgetEviction::to_json` の多重 `String` 確保廃止**
  - 目的: 2 秒おきに呼ばれる `/status` のたびに `Cache::to_json` 内で 25 回以上の一時 `String` を生成している。
  - 変更箇所: `crates/cache/src/cache/status.rs`
  - やること: ゼロ確保の `Display` ラッパ (`Opt<T>` / `OptDec`) を用意し `String::with_capacity(1024)` へ `write!` で直接書き出す。
  - 受け入れ基準: JSON 出力が完全一致し中間 `String` 確保が 0 になること。
  - 値打ち: 中 (`/status` 描画負荷削減)。

- [ ] **T46.56 `DiskTier::path_for` のシャードパス組み立てにおける二重 `format!` 削減**
  - 目的: パス生成ごとに `String` 2 本＋`PathBuf` 2 本を確保している。
  - 変更箇所: `crates/cachedisk/src/disk/mod.rs`
  - やること: スタック配列 `[u8; 48]` に `xx/<32hex>.vcache` を整形し 1 回の `self.dir.join(rel)` へまとめる。
  - 受け入れ基準: 生成パスが 1 バイトも変わらず `proxy-cachedisk` 全試験が通ること。
  - 値打ち: 中 (L2 ディスク操作の細粒度確保削減)。

- [ ] **T46.57 `freshness::directives` の引用符内カンマ対応 (RFC 9111 §5.2) と `accept_encoding_variant` ゼロ確保高速経路**
  - 目的: `Cache-Control: private="X-A, max-age=10"` で引用符内カンマを区切りと誤認し、複数トークン `Accept-Encoding` (`gzip, deflate, br`) で毎回ヒープ確保している。
  - 変更箇所: `crates/freshness/src/freshness/directives.rs`
  - やること: 引用符内カンマ (`\"` 含む) を無視する分割へ直し、`accept_encoding_variant` に `[&str; 8]` スタック高速経路を追加する。
  - 受け入れ基準: 引用符付きディレクティブと複数トークン `Accept-Encoding` (`q=0`・重複・大文字含む) の単体試験が通ること。
  - 値打ち: 中〜高 (RFC 9111 準拠と毎リクエスト確保削減)。

- [ ] **T46.58 `capacity::MemSnapshot::max_pressure` の `full_avg10` 優先判定修正**
  - 目的: `is_hot` は `full_avg10 >= 5.0` でも発火するのに `max_pressure()` が `some_avg10` のみ比較するため、圧迫中の cgroup より非圧迫ホスト PSI が誤報告される。
  - 変更箇所: `crates/capacity/src/budget.rs`
  - やること: `is_hot` 優先、次に閾値比で比較するよう修正する。
  - 受け入れ基準: `full_avg10` 単独超過の cgroup が優先返却される単体試験が通ること。
  - 値打ち: 中 (メモリ圧迫診断の正確性向上)。

- [ ] **T46.59 `persist_recent::write_new` のレコードごと `Vec<u8>` 確保廃止と `scratch` 64 KiB 縮退**
  - 目的: `T45.10` の 1 MiB 化後、バースト書き込みで最大 2,576 回の個別 `Vec<u8>` 確保と `Rings.scratch` の 640 KiB 常駐が起きる。
  - 変更箇所: `crates/metrics/src/persist_recent.rs`、`crates/rrd/src/rrd/{mod.rs,ring.rs}`
  - やること: `scratch` へ直接エンコードする `push_batch_with` を導入し、書込後に `scratch.capacity() > 64 KiB` なら 64 KiB へ縮退させる。
  - 受け入れ基準: バースト書込で個別 `Vec<u8>` 確保 0、アイドル復帰後に `scratch <= 64 KiB` となる単体試験が通ること。
  - 値打ち: 高 (バースト時の永続化ピークメモリと常駐バッファ削減)。

- [ ] **T46.60 `rrd::Fixed::read_all` の起動時 2 倍ピーク RSS 削減と v3→v4 変換のバッチ書込化**
  - 目的: 起動・移行時に 8 MiB 領域全体を一括確保した上で全レコードを `payload.to_vec()` 複製するため、一時的に 2 倍のピーク RSS を消費する。
  - 変更箇所: `crates/rrd/src/rrd/mod.rs`
  - やること: 64 KiB チャンク単位でストリーミング検証する `visit_valid` を設け、`Rrd::open` の移行書込もバッチ化する。
  - 受け入れ基準: v2/v3→v4 移行・破損読み飛ばし試験が全通過し、起動読込バッファが 64 KiB 固定になること。
  - 値打ち: 中〜高 (256 MiB 環境での起動時 OOM リスク低減)。

- [ ] **T46.61 個票エンドポイント 7 口の `array_within_fn` 内 `to_json()` 一時 `String` 確保の完全撤廃**
  - 目的: `T45.62` で 4 口は移行したが、`/recent`・`/errors`・`/connections`・`/clients`・`/trace`・`/bursts`・`/events` の 7 口は依然 `o.push_str(&x.to_json())` で `/snapshot` ごとに数千回ヒープ確保している。
  - 変更箇所: `crates/endpoints/src/endpoints/{recent.rs,recent/closed.rs}`、`crates/metrics-recent/src/{recent/{entry.rs,errors.rs,conn_slot.rs,burst.rs},events.rs}`、`crates/metrics-core/src/metrics/client_table.rs`
  - やること: 各型に `push_json(&self, out: &mut String)` を実装し、`array_within_fn` から直接書き込む。
  - 受け入れ基準: 7 口の JSON 出力・`truncated` 境界が 1 バイトも変わらず、`array_within_fn` 内 `to_json()` が 0 件になること。
  - 値打ち: 高 (`/snapshot` 取得時のヒープ確保と断片化を大幅削減)。

- [ ] **T46.62 `crates/prom` `/metrics` 生成時のクライアント全件クローン廃止とラベル `format!` 削減**
  - 目的: `prom.rs:156` の `s.clone()` が `T45.60` の無複製 API の利点を打ち消しており、ラベル・小数ごとの一時 `format!` も多数残っている。
  - 変更箇所: `crates/prom/src/{prom.rs,prom/{tables.rs,process.rs,kernel_stats.rs}}`
  - やること: クライアント出力の不要クローンを廃止し、`line()` を `fmt::Arguments` / 直接 `write!` ベースへ拡張して一時 `String` 確保を無くす。
  - 受け入れ基準: `crates/prom/src/prom/tests.rs` の全出力比較が 1 バイトも違わず通ること。
  - 値打ち: 中〜高 (Prometheus スクレイプ時のヒープ確保削減)。

- [ ] **T46.63 `/profile` と `/healthz` の一時 `String` / `format!` 確保削減**
  - 目的: 高頻度ヘルスチェック (`/healthz`) の 7 回の `format!` と `/profile` の `Option<f64>` 書式化確保を省く。
  - 変更箇所: `crates/endpoints/src/endpoints/{profile.rs,health.rs}`
  - やること: ゼロ確保 `Display` ラッパおよび直接 `write!` 方式へ置き換える。
  - 受け入れ基準: `/profile`・`/healthz` の既存試験が全通過し JSON 出力が完全一致すること。
  - 値打ち: 中 (監視エンドポイントの軽量化)。

- [ ] **T46.64 `write_request_headers` における複数 `X-Forwarded-For` ヘッダーの上書き消失修正 (RFC 9110 §5.3)**
  - 目的: 複数行の `X-Forwarded-For` が届くと最後の 1 行以外を上書きして前段プロキシ IP 連鎖を失う。
  - 変更箇所: `crates/msg/src/headers/request.rs`、`crates/msg/src/headers/write_request_tests.rs`
  - やること: 0〜1 行はゼロ確保のまま、2 行目以降が来たときのみ全値を `, ` 結合して末尾へ `client_ip` を追加する。
  - 受け入れ基準: 単一行・複数行・空値混在の `X-Forwarded-For` 単体試験が全通過すること。
  - 値打ち: 高 (多段プロキシ構成での RFC 違反・IP 連鎖消失修正)。

- [ ] **T46.65 `dashboard.html` サイズ予算逼迫 (93,421 / 98,304 B = 95.0%) 解消と埋め込みサイズ上限アサート追加**
  - 目的: `dashboard.html` が上限 96 KiB の 95% に達しており今後の機能追加余地がほぼ無い。
  - 変更箇所: `crates/web/src/{dashboard.html,lib.rs}`、`crates/web/build.rs`、`scripts/check-dashboard/16-size-boot-settings.js`
  - やること: 重複ヘルパ・冗長記述を整理して生ファイル 88 KiB 以下へ圧縮し、`build.rs` の `strip_html` を強化、`crates/web/src/lib.rs` に埋め込み後サイズ上限アサートを追加する。
  - 受け入れ基準: 生 88 KiB 以下・埋め込み後 76 KiB 以下となり、`check-dashboard.js` と `cargo test -p proxy-web` が通ること。
  - 値打ち: 高 (Web UI の保守余白とバイナリサイズ防衛)。

- [ ] **T46.66 `probe.html` の未処理 Promise 拒否バグ修正と `AbortController` 10 秒タイムアウト導入**
  - 目的: `timedJson` が `.then(onFulfilled, onRejected)` の第 2 引数で受けているため `if (!res.ok) throw ...` が捕捉されず Unhandled Promise Rejection になり、到達不能 URL で UI が固まる。
  - 変更箇所: `crates/web/src/probe.html`、`scripts/check-dashboard/12-probe.js`
  - やること: `.catch(...)` へ直し、`timedJson`・`timedProbe` に `AbortController` 10 秒タイムアウト (非対応環境フォールバック付き) を導入する。
  - 受け入れ基準: HTTP 500/503・タイムアウト時の `{ok: false, error}` 正規化を `12-probe.js` 回帰試験で検証・通過すること。
  - 値打ち: 高 (診断画面の明確なバグ修正)。

- [ ] **T46.67 `dashboard.html` / `inspect.html` の一時停止中・通信中における `makePoller` 手動操作取りこぼし修正**
  - 目的: `makePoller` が `pause || hidden || inFlight` で一律 return するため、一時停止中や通信中の `#range` / `#by` / `#clientsort` 変更が黙って無視されグラフが空になる。`$('range')` リスナーも重複している。
  - 変更箇所: `crates/web/src/{dashboard.html,inspect.html}`
  - やること: 手動操作用の強制実行・`inFlight` 完了後 1 回再実行予約 (`pending`) を追加し、重複リスナーを統合する。
  - 受け入れ基準: 一時停止中・通信中の窓切替でも最新描画され `check-dashboard.js` が通ること。
  - 値打ち: 高 (`T45.70` で入った操作性退行の修正)。

- [ ] **T46.68 `dashboard.html` の `pollBad` `/hosts` 化 (転送量 -70%) とタブ復帰時 8 並列バースト平準化**
  - 目的: `pollBad` がホスト 2 表のために `/status` 全文を 2 回取得しており、タブ復帰時に 8 本の `fetch` が同時発火する。
  - 変更箇所: `crates/web/src/dashboard.html`
  - やること: `pollBad` を `/hosts?sort=errors&limit=50`・`/hosts?sort=dns&limit=50` へ切り替え (旧版フォールバック確認)、タブ復帰時は主要口先行・重い口を数百 ms ずらして同時 4 本以下へ平準化する。
  - 受け入れ基準: `pollBad` 転送量 70% 以上削減・タブ復帰時同時 `fetch <= 4` で `check-dashboard.js` が通ること。
  - 値打ち: 中〜高 (管理画面の帯域と接続枠消費を削減)。

- [ ] **T46.69 `bench::http::read_response` の要求ごと 64 KiB 確保廃止と `crates/bench` 未試験モジュールの単体試験追加**
  - 目的: ベンチ測定器が 1 要求ごとに 64 KiB 確保して CPU 測定を歪めており、`http.rs`・`syscost.rs` に単体試験が無い。
  - 変更箇所: `crates/bench/src/{http.rs,syscost.rs}`
  - やること: `http_load` から再利用 `&mut [u8]` を渡す形に改め、`read_response` (Content-Length・`Connection: close`・EOF 異常) と `syscost.rs` 計算関数の単体試験を追加する。
  - 受け入れ基準: `read_response` 内ヒープ確保 0 回となり `cargo test -p proxy-bench` が全通過すること。
  - 値打ち: 中 (ベンチ測定精度と品質向上)。

- [ ] **T46.70 `crates/selfbench` の JSON 生成 `format!` 削減と `cpu::Window` 飽和減算・`Charge` 境界試験追加**
  - 目的: レポート JSON の一時 `String` 確保削減と、競合境界 (`self_delta + own_delta > proc_delta`) の回帰防止。
  - 変更箇所: `crates/selfbench/src/{lib.rs,cpu.rs,tests.rs}`
  - やること: `write!` 出力へ整理し、`cpu::Window::end` 飽和減算と `Charge` の `Drop` 加算単体試験を追加する。
  - 受け入れ基準: `cargo test -p proxy-selfbench` が全通過し JSON 出力が一致すること。
  - 値打ち: 中 (自己ベンチ基盤の堅牢化)。

- [ ] **T46.71 700 行上限超過の `crates/base/src/minrate.rs` (701 行) と 600 行超の `negative.rs`・`deliver.rs` 分割**
  - 目的: `minrate.rs` が 701 行で上限を 1 行超過、`negative.rs` (674 行)・`deliver.rs` (600 行) も上限間近。
  - 変更箇所: `crates/base/src/minrate.rs`、`crates/net-conn/src/net/negative.rs`、`crates/http/src/http/deliver.rs`
  - やること: `minrate.rs`・`negative.rs` のテストを `tests.rs` へ分離し、`deliver.rs` をヘッダー構築と本文リレーへサブモジュール分割する。
  - 受け入れ基準: 全ファイルが 450 行以下に収まり既存試験・120 MB ビルド関門が通ること。
  - 値打ち: 中 (`T34` / `T45.75` 700 行基準の回復・維持)。

- [ ] **T46.72 600〜700 行帯の `cachecfg/config.rs`・`conn_slot.rs`・`cache/probe.rs`・`endpoints/recent.rs`・`hostseries.rs` 先行分割**
  - 目的: 上記 5 本が 602〜673 行に達しており、タスク 46 の機能追加で即 700 行を超える。
  - 変更箇所: `crates/cachecfg/src/config.rs`、`crates/metrics-recent/src/recent/conn_slot.rs`、`crates/cache/src/cache/probe.rs`、`crates/endpoints/src/endpoints/recent.rs`、`crates/metrics-types/src/hostseries.rs`
  - やること: インラインテストを `tests.rs` へ分離し、`conn_slot.rs` の JSON 出力や `recent.rs` の各口をサブモジュール化して各 450 行以下へ収める。
  - 受け入れ基準: 5 ファイル群すべて 500 行未満で全試験・ビルドメモリ関門が通ること。
  - 値打ち: 中 (保守性維持)。

- [ ] **T46.73 コア長大関数 (`serve_one` 311 行・`examine_head` 174 行・`consult` 134 行・`read_access` 107 行) の責務フェーズ分割**
  - 目的: 1 関数に複数フェーズが混在し見通しと単体試験容易性を下げている長大 4 関数を整理する。
  - 変更箇所: `crates/server/src/conn/serve_one.rs`、`crates/http/src/http/{reply.rs,lookup.rs}`、`crates/config/src/config/from_env.rs`
  - やること: 各関数を責務ごとの小関数 (80〜100 行未満) へ分割し、`read_access` の重複パターンを共通ヘルパー化する。
  - 受け入れ基準: ホットパスのアロケーション増加なく既存試験が全通過すること。
  - 値打ち: 中 (可読性と変更容易性の向上)。

- [ ] **T46.74 `reload::merge`・`first_line`・`serve_one` の熱リロード・不正 HTTP/CONNECT 入力境界単体試験新設**
  - 目的: いずれも 296〜414 行ありながらインライン単体試験が 0 件の重要モジュールに境界試験を新設する。
  - 変更箇所: `crates/reload/src/reload/merge.rs`、`crates/server/src/conn/{first_line.rs,serve_one.rs}`
  - やること: `sources.adopt`・タイムアウト連動・DNS TTL 0/非 0 切替・先頭空行 8/9 行境界・1 バイト目未着 408 非返却 (`silent_closes`) vs 1 バイト後 408・不正 CONNECT 拒否を網羅する。
  - 受け入れ基準: 新設単体試験がすべて通過すること。
  - 値打ち: 高 (設定リロードとパーサ入口の退行防止)。

- [ ] **T46.75 `idle::linux::watch`・`sysinfo::proc::tasks`・`base::log::format` の単体試験新設**
  - 目的: インライン試験 0 件の 3 モジュール (epoll 切断判定・`/proc` TID キャッシュ・日付フォーマット) の境界を保護する。
  - 変更箇所: `crates/server/src/idle/linux/watch.rs`、`crates/sysinfo/src/sysinfo/proc/tasks.rs`、`crates/base/src/log/format.rs`
  - やること: `EPOLLERR`/`EPOLLHUP` 判定、擬似 `/proc` による `TaskStatFiles` キャッシュ・TID 再利用掃除、`civil_from_epoch` (うるう年・2038 年超) の単体試験を追加する。
  - 受け入れ基準: 3 モジュールすべての新設単体試験が通ること。
  - 値打ち: 中 (低層基盤の退行防止)。

- [ ] **T46.76 `tests/recent_errors_test.rs`・`tests/recent_tables_test.rs` の高負荷並列実行時の時間依存フレーキー解消**
  - 目的: `T32.99` / `T38.2` で報告された並列負荷時の単発失敗 (`errors_records_a_refused_connect`・`recent_records_the_kernel_rtt_of_both_sides`) を根治する。
  - 変更箇所: `tests/{recent_errors_test.rs,recent_tables_test.rs}`
  - やること: 固定 `sleep` や単発読み取りをポーリング待機へ置換する。
  - 受け入れ基準: 高 CPU 負荷下で各 30 回連続実行して失敗 0 回であること。
  - 値打ち: 中 (CI フレーキー撲滅)。

- [ ] **T46.77 `scripts/collect-deployed.sh` の `BASH_SOURCE[0]` 化と `probe-deployed.sh` 絶対パス解決**
  - 目的: `T45.99` 実行時に `scripts/probe-deployed.sh: No such file or directory` が実際に発生した相対パス依存と `$0` 依存を直す。
  - 変更箇所: `scripts/collect-deployed.sh`
  - やること: `dirname "$0"` を `${BASH_SOURCE[0]}` ベースの `SCRIPT_DIR` / `REPO_ROOT` へ改め、`scripts/probe-deployed.sh` 等のサブスクリプト呼び出しをすべて `"$SCRIPT_DIR/..."` に統一する。
  - 受け入れ基準: 任意のカレントディレクトリ・シンボリックリンク経由から呼んでも `probe-deployed.sh` が動作し、`shellcheck`・`test_collect_deployed.py` が通ること。
  - 値打ち: 高 (12 時間締めスクリプトの実障害修正)。

- [ ] **T46.78 `scripts/probe-deployed.sh` の `curl` 失敗 `000` 誤判定修正・URL 正規化と `test_probe_deployed.py` 新設**
  - 目的: `curl` 失敗時も `-w` 出力が空にならないため `code=000` が `fail` にならない不具合があり、単体試験も無い。
  - 変更箇所: `scripts/probe-deployed.sh`、`scripts/test_probe_deployed.py` (新規)
  - やること: `curl` 終了コードまたは `code == 000` を `fail` 扱い、`set -o pipefail` 追加、`http://` 接頭辞除去・コメント整理を行い、偽 `curl` を差し込む `test_probe_deployed.py` を新設する。
  - 受け入れ基準: `test_probe_deployed.py` と `shellcheck` が全通過すること。
  - 値打ち: 高 (デプロイ先プローブの誤判定解消)。

- [ ] **T46.79 `scripts/build-memory.sh` の CWD 固定・割り込み `trap` 回収・`test_build_memory.py` 新設と `scripts/bench.py` 修正・`test_bench.py` 新設**
  - 目的: `build-memory.sh` はリポジトリ外起動や `SIGINT` 時の裏プロセス/一時ファイル孤児化に弱く、`bench.py` は全失敗時 `IndexError` と IPv6 リテラル `[::1]:8080` 未対応があり、両者とも単体試験が無い。
  - 変更箇所: `scripts/build-memory.sh`、`scripts/test_build_memory.py` (新規)、`scripts/bench.py`、`scripts/test_bench.py` (新規)
  - やること: `build-memory.sh` に `BASH_SOURCE[0]` CWD 固定と `trap` 回収を追加し、`bench.py` の 0 件保護・`parse_proxy_addr()` IPv6 対応を行い、双方の単体試験を新設する。
  - 受け入れ基準: `test_build_memory.py`・`test_bench.py`・`shellcheck` が全通過すること。
  - 値打ち: 中〜高 (計測・ビルド関門ツールの堅牢化)。

- [ ] **T46.80 未試験運用スクリプト 3 本 (`memory-replay.py`・`ci-snapshot.sh`・`check-docs.sh`) の単体試験新設・肥大スクリプト分割・`ci.yml` `check-dashboard.js` 組み込み準備**
  - 目的: 運用スクリプト 3 本の単体試験欠如、1,000 行超の `snapshot-diff.py` (1,660 行) / `snapshot-summary.py` (1,137 行) / `collect-deployed.sh` (895 行) の肥大化、および `T14.20` 以来の `ci.yml` への `node scripts/check-dashboard.js` 未組み込みを解消する。
  - 変更箇所: `scripts/test_{memory_replay,ci_snapshot,check_docs}.py` (新規)、`scripts/{snapshot-diff.py,snapshot-summary.py,collect-deployed.sh}`、`.github/workflows/ci.yml`、`docs/handoff.md`
  - やること: 3 本のモック単体試験を新設し、肥大スクリプトからセクション生成補助モジュールを分離して各エントリ 600 行以下へ整理、`ci.yml` への `check-dashboard.js` 組み込みパッチを確定する。
  - 受け入れ基準: `python3 -m unittest discover -s scripts`・`shellcheck`・`check-docs.sh` が既存試験を 1 件も壊さず全通過すること。
  - 値打ち: 中〜高 (分析・検査基盤の長期保守性確保)。

- [ ] **T46.99 締める**
  - 前提: `T46.0`〜`T46.80` の全実装・検査・版上げ・`main` 反映・CI 通過・リリース公開後、`tokyo.sorahost.net:60357` へデプロイして 12 時間経過後に `scripts/collect-deployed.sh --closeout tokyo.sorahost.net:60357 status/tokyo` (判定表 `T46` または `T43`) を実行して実測で確かめる。
