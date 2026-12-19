# TASKS.md — 未着手のタスク

`rust-http-proxy` の**まだ着手していないタスクだけ**をここに置く (2026-10-22、T24.13)。入り口は [`TODO.md`](TODO.md) (どの文書・台帳に何があるかの索引)。
台帳の決まり (済んだら移す・番号・版・デプロイまでの進め方) と呼び方は [`docs/ledger.md`](docs/ledger.md) にある (T39.1)。

## いま開いているタスク

### タスク 48 (2026-12-19 に起こした: `0.47.5` 13.0 時間締め実測で見つけた `conn_split.idle` / `idle-watch` 要求量連動 CPU・`T43` `conn` CPU 値付け・`profile-sample` 高トラフィック時 CPU・`--closeout` 短命 `BEFORE`・`origin` プール期限切れと全クレート・Web UI・スクリプト・長大ファイル分割・試験拡充)

- [ ] **T48.0 `conn_split.idle` (`332.7 us/要求`・`conn` 全体の 31.0%) と `idle-watch` (`38 → 82 us/秒`) の高頻度要求時 CPU 削減**
  - 目的: `0.47.5` の 13.0 時間実測 (`2,752 本/時` = `0.46.82` の 2.11 倍) で、`conn_split.idle` が `11.86 秒` (`conn` CPU `38.22 秒` の 31.0%、`conn_split.request` `1.40 秒` の 8.5 倍)、`idle-watch` が `38 → 82 us/秒` (2.17 倍)、役割未割当が `32 → 73 us/秒` (2.27 倍) を占めた。時間別相関は `conn_split.idle` と要求数が `r = 0.990` で、接続終了時のスレッドプール復帰・`epoll` パーク／アンパーク・`idle-watch` 起床コストが要求数に比例して増えている。
  - 変更箇所: `crates/server/src/idle/linux.rs`、`crates/workers/src/workers.rs`、`crates/server/src/conn.rs`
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

- [ ] **T48.5 `connect_negative` の `opened: 880 / skipped: 457 / recovered: 8` (`timeout: 106.67/h`) の初回遮断・保持最適化**
  - 目的: `T47.4` で `probes` は `-32.9%`・`timeout` は `-27.1%` 削減できたが、依然として `opened: 880` に対し `recovered: 8` (3.0%) と低水準で、非 Web ポート (`993`/`2083`/`2087`/`143`) の 3 秒タイムアウトが `/recent` 失敗の大半を占める。
  - 変更箇所: `crates/net-conn/src/net/negative.rs`、`crates/net-conn/src/net/negative/tests.rs`
  - やること: `0.47.5` 実測のポート別タイムアウト分布に基づき、常習タイムアウト宛先のバックオフ開始段数・保持時間・エントリ上限 (`evicted: 0`) のバランスを再検討する。
  - 受け入れ基準: ポート別・連続失敗・回復・上限境界の単体試験と `scripts/check-all.sh` が全通過すること。

- [ ] **T48.6 `dns-refresh` の `login.live.com` (`366 回 / 13.0h = 28.2 回/時`) と `gsa.apple.com` (`195 回`) の引き直し間隔再調整**
  - 目的: `0.47.5` の 13.0 時間実測で引き直し合計は `3,057 回` (`236.0 回/時`)、上位 5 名前が全体の 26.9% (`823 回`) を占める。`0.46.82` の 12.1 時間比では `+20.9%` 増加している。
  - 変更箇所: `crates/net-dns/src/dns/`
  - やること: TTL 60 秒・短期間アイドル時の引き直し抑制と `expired` (`18 回`)・`warm_stale` (`0 回`) のトレードオフを検証し、不必要な引き直しを削減する。
  - 受け入れ基準: 単体試験で低頻度・高頻度それぞれの引き直し回数と `stale_retries` 0 維持が確認できること。

- [ ] **T48.7 `dns_slow` / `dns` 負キャッシュ (`negative_hits: 2,679 / misses: 2,550`) の低コスト化とメモリ効率確認**
  - 目的: `0.47.5` で負キャッシュ命中が `2,679 回` (`0.46.82` の `1,370 回` から 1.96 倍) へ増えており、死んだメールサーバーの反復解決を大幅に抑止している。
  - 変更箇所: `crates/net-dns/src/dns/`
  - やること: 負キャッシュ保持 TTL・エントリサイズ・検索パスのヒープ確保ゼロ化を確認・改善し、高負荷時の表膨張を防ぐ。
  - 受け入れ基準: 負キャッシュ命中・期限切れ・追い出しの単体試験と `scripts/check-all.sh` が全通過すること。

- [ ] **T48.8 `connect_p95` 以外の `/events` `errors` anomaly (4 件 / 0.309 件/時) の S/N 比検証**
  - 目的: `0.47.5` で `connect_p95` は 0 件へ解消したが、`errors` anomaly が 4 件発火しすべて `6〜30 分` で自然解除された。発火理由はいずれも非 443/80 ポートや `dns` 多数混入時間帯の `timeout` 5〜6 件だった。
  - 変更箇所: `crates/metrics-watch/src/anomaly/detector.rs`
  - やること: 4 件の時刻周辺 `/history` と `/errors` を突き合わせ、一時的外部メール障害と本体障害を切り分けられる文面・閾値を検討・調整する。
  - 受け入れ基準: 誤検知抑制と真の 443/80 エラー急増検知の単体試験が通過すること。

- [ ] **T48.9 `idle-watch` の定期走査と期限到来タイマー精度の見直し**
  - 目的: `0.47.5` で `idle-watch` CPU が `38 → 82 us/秒` (2.17 倍) に増加し、要求量 `2.11 倍` に完全比例している。
  - 変更箇所: `crates/server/src/idle/linux.rs`
  - やること: `idle-watch` が扱う `epoll_wait` タイムアウト計算・期限切れ走査・ロック保持時間を調べ、要求増加時に無駄な起床が起きないよう最適化する。
  - 受け入れ基準: アイドル接続大量登録時の単体試験と `scripts/check-all.sh` が全通過すること。

- [ ] **T48.10 `workers` プールにおけるアイドルスレッド回収・再利用と未割当 CPU (`32 → 73 us/秒`) の削減**
  - 目的: `0.47.5` で役割未割当 CPU が `32 → 73 us/秒` (2.27 倍) に増えており、新規スレッド生成・終了や起動直後の役割未登録時間の影響が疑われる。
  - 変更箇所: `crates/workers/src/workers.rs`
  - やること: ワーカースレッドのアイドル維持時間・生成/終了頻度・役割名登録タイミングを確認し、不要なスレッド生成/破棄を減らす。
  - 受け入れ基準: 負荷スパイク後のスレッド数推移と役割分類の単体試験が通過すること。

- [ ] **T48.11 `conn` スレッド `run_delay_us` (`37.6 ms/h`) と優先度・ロック競合の計測・改善**
  - 目的: `0.47.5` の `/profile` で `run_delay_us` 上位は `conn 37.6 ms`・`idle-watch 6.8 ms`・`profile-sample 4.0 ms` だった。
  - 変更箇所: `crates/server/src/conn.rs`、`crates/workers/src/workers.rs`
  - やること: 同時接続増加時に `conn` スレッドが保持する共有 `Mutex` 区間を点検し、ロック保持時間の短縮やロック外処理への移動を行う。
  - 受け入れ基準: 競合試験と既存ベンチ・`scripts/check-all.sh` が全通過すること。

- [ ] **T48.12 `history` 役の 5 秒周期スナップショット生成コスト (`85.5 us/秒`) の軽量化**
  - 目的: `history` 役は機械速度物差しにも使われる定周期タスクで、現在 `85.5 us/秒` (`286 ms/h`) を消費している。
  - 変更箇所: `crates/metrics-window/src/history/sample.rs`
  - やること: 5 秒サンプル作成時の不要なクローン・集計走査・`Instant::now()` 呼び出しを洗い出し、精度と物差し一貫性を保ったまま軽量化する。
  - 受け入れ基準: 集計結果の一致を検証する単体試験が通過すること。

- [ ] **T48.13 `cache-probe` 役 (`17 us/秒`) とディスクバラスト `165 MiB` の挙動点検**
  - 目的: `0.47.5` 起動直後に `ballast +165 MiB -> 165 MiB (memory 0 MiB, disk 165 MiB)` が記録され、`cache-probe` は `17 us/秒` で安定稼働している。
  - 変更箇所: `crates/cache/src/cache/probe.rs`、`crates/cachedisk/src/disk/ballast.rs`
  - やること: ディスク容量変動時のバラスト確保・解放境界と `probe` の失敗時リトライ処理を確認し、異常時のログと回復性を強化する。
  - 受け入れ基準: ディスクバラスト境界の単体試験が通過すること。

- [ ] **T48.14 `malloc_trim` 後の `heap_free` (`9.2 MB`) と `rss_anon` (`19.4 MB`) の実態分析**
  - 目的: `0.47.5` で `malloc_trim` が 15 回動作し 29.6 MB を返却したが、`rss - (heap_used + mmap + cache_memory)` は `8.2 MB`、`heap_free` は `9.2 MB` 残存している。
  - 変更箇所: `crates/sysinfo/src/sysinfo/malloc.rs`
  - やること: `glibc` アリーナ別の断片化やトリム閾値の影響を調べ、安全性と CPU コストを悪化させずに常駐 RSS を抑える余地を確認する。
  - 受け入れ基準: `malloc.rs` の境界試験と `scripts/check-all.sh` が全通過すること。

- [ ] **T48.15 `stacks_estimate` (`10.5 MB`) vs `stacks_resident` (`0.6 MB`) の集計整合性確認**
  - 目的: `0.47.5` の `/status` でスレッド数 8 本に対し `stacks_estimate` は `10.5 MB`、`stacks_resident` は `0.6 MB` と大きく乖離している。
  - 変更箇所: `crates/sysinfo/src/sysinfo/capabilities.rs`、`crates/sysinfo/src/sysinfo/proc/tasks.rs`
  - やること: 各スレッドの実際のスタックサイズ指定 (`thread::Builder::stack_size`) と `stacks_estimate` 計算式を突き合わせ、実態とのズレを是正または説明を明確化する。
  - 受け入れ基準: スレッドスタック推定値の単体試験が通過すること。

- [ ] **T48.16 `persist` 役 (`14 us/秒`) の `.rrd` / `.recent` フラッシュ間隔・エラー耐性点検**
  - 目的: `0.47.5` で `persist` は安定稼働 (`14 us/秒`) しているが、`crates/metrics/src/persist.rs` は 592 行と上限 (700 行) に近い。
  - 変更箇所: `crates/metrics/src/persist.rs`
  - やること: フラッシュ失敗時・一時ファイルリネーム失敗時のバックオフとエラーログの重複抑止を確認する。
  - 受け入れ基準: 書き込み失敗・復元経路の単体試験が通過すること。

- [ ] **T48.17 `server/src/conn/header_read.rs` (588 行) の分割とヘッダー読み込み境界テスト拡充**
  - 目的: 700 行上限への余裕を確保しつつ、ヘッダー読み込み処理の可読性と保守性を高める。
  - 変更箇所: `crates/server/src/conn/header_read.rs`
  - やること: 状態機械・行解析・タイムアウト処理をサブモジュールへ分割する。
  - 受け入れ基準: 既存 HTTP 境界・408・414・431 試験と `scripts/check-all.sh` が全通過すること。

- [ ] **T48.18 `server/src/conn/serve_one.rs` (549 行) のサブモジュール分割とエラー応答経路整理**
  - 目的: `serve_one.rs` の肥大化を抑え、CONNECT / forward 分岐の保守性を向上させる。
  - 変更箇所: `crates/server/src/conn/serve_one.rs`
  - やること: 共通の前処理・応答送信ヘルパ・アクセスログ記録を整理・分割する。
  - 受け入れ基準: 結合試験と `scripts/check-all.sh` が全通過すること。

- [ ] **T48.19 `server/src/conn.rs` (589 行) の責務分離と接続寿命管理の明確化**
  - 目的: `conn.rs` を 500 行未満へ整理し、今後の `conn_split.idle` 最適化を安全に行える構造にする。
  - 変更箇所: `crates/server/src/conn.rs`
  - やること: 接続ループ・キープアライブ制御・終了時統計記録を分離する。
  - 受け入れ基準: 全接続系テストと `scripts/check-all.sh` が全通過すること。

- [ ] **T48.20 `http/src/http/fetch.rs` (611 行) の分割とオリジン応答読み取り最適化**
  - 目的: `crates/http` 最大ファイル (`611 行`) を分割し、変更時の見通しを良くする。
  - 変更箇所: `crates/http/src/http/fetch.rs`
  - やること: 送信フェーズ・リトライ判定・1xx 読み飛ばしを責務ごとにサブモジュール化する。
  - 受け入れ基準: `early_hints_test`・`early_response_test` 等が全通過すること。

- [ ] **T48.21 `http/src/http/refresh.rs` (557 行) の分割と条件付き再検証エッジケース補強**
  - 目的: `refresh.rs` の見通しを改善し、RFC 9111 の 304/ETag/Last-Modified 結合境界を固める。
  - 変更箇所: `crates/http/src/http/refresh.rs`
  - やること: ヘッダー結合ロジックを切り出し、エッジケース単体試験を追加する。
  - 受け入れ基準: `cache_revalidate_test` と単体試験が全通過すること。

- [ ] **T48.22 `http/src/http/serve.rs` (522 行) のゼロ確保パス点検と分割**
  - 目的: キャッシュ HIT 経路の CPU/確保コストとコード見通しをさらに改善する。
  - 変更箇所: `crates/http/src/http/serve.rs`
  - やること: 応答ヘッダー整形と Range 配信ロジックを分離し、不要なバッファ複製を排除する。
  - 受け入れ基準: キャッシュ系全テストが通過すること。

- [ ] **T48.23 `metrics-slo/src/slo/tracker.rs` (663 行) の分割 (700 行上限の優先対策)**
  - 目的: 全 `.rs` 中最大ファイル (`663 行`) のため、700 行上限超過前に分割する。
  - 変更箇所: `crates/metrics-slo/src/slo/tracker.rs`
  - やること: バケット計算・SLO 判定・JSON 出力をサブモジュールへ分割する。
  - 受け入れ基準: `metrics-slo` 単体試験と `scripts/check-docs.sh` が全通過すること。

- [ ] **T48.24 `metrics-recent/src/events.rs` (603 行) の分割とイベントリング保持効率確認**
  - 目的: 600 行超の `events.rs` を整理し、異常イベントの検索・フィルタを簡潔にする。
  - 変更箇所: `crates/metrics-recent/src/events.rs`
  - やること: 永続化/復元・フィルタリング・JSON シリアライズを分離する。
  - 受け入れ基準: `events_test` と単体試験が全通過すること。

- [ ] **T48.25 `metrics/src/persist.rs` (592 行) の分割と起動時復元時間計測**
  - 目的: `persist.rs` を分割し、状態ファイル `.rrd` 読み書きの保守性を高める。
  - 変更箇所: `crates/metrics/src/persist.rs`
  - やること: 読み込み・書き込み・ローテーション/検証をサブモジュール化する。
  - 受け入れ基準: 永続化系全テストが通過すること。

- [ ] **T48.26 `cachedisk/src/disk/mod.rs` (591 行) の分割とディスク I/O エラー耐性確認**
  - 目的: `cachedisk` のコアを整理し、ENOSPC / 権限エラー時の安全性を維持する。
  - 変更箇所: `crates/cachedisk/src/disk/mod.rs`
  - やること: 読み取り・削除・メタデータ索引更新を分離する。
  - 受け入れ基準: `cache/tests/disk.rs` が全通過すること。

- [ ] **T48.27 `config/src/config/from_env.rs` (574 行) の分割と環境変数検証メッセージ統一**
  - 目的: 設定読み込みコードの肥大化を抑え、不正値時のエラーメッセージを分かりやすくする。
  - 変更箇所: `crates/config/src/config/from_env.rs`
  - やること: ネットワーク/キャッシュ/計測のカテゴリごとにパース関数を分割する。
  - 受け入れ基準: `config_test`・`config_check_test` が全通過すること。

- [ ] **T48.28 `endpoints/src/endpoints/profile.rs` (571 行) の分割と `/profile?res=60` 応答高速化**
  - 目的: `/profile` のページング・集約処理を整理し、スナップショット収集時の負荷を下げる。
  - 変更箇所: `crates/endpoints/src/endpoints/profile.rs`
  - やること: クエリ解釈・JSON 出力・統計集約を分離し、一時 `String` 確保を削る。
  - 受け入れ基準: `/profile` 関連試験が全通過すること。

- [ ] **T48.29 `server/src/idle/linux.rs` (565 行) の分割 (`epoll` 操作とタイマー管理の分離)**
  - 目的: `T48.0` / `T48.9` の改善先を明確にし、プラットフォーム固有処理の保守性を高める。
  - 変更箇所: `crates/server/src/idle/linux.rs`
  - やること: `epoll` 制御・接続スロット管理・定期スイープを分離する。
  - 受け入れ基準: `idle` 単体試験・結合試験が全通過すること。

- [ ] **T48.30 `sysinfo/src/sysinfo/capabilities.rs` (563 行) の分割と起動時プローブ時間短縮**
  - 目的: 機能検出ロジックの整理と不要な重複システムコール削減。
  - 変更箇所: `crates/sysinfo/src/sysinfo/capabilities.rs`
  - やること: カーネル機能検出・cgroup 検出・JSON 出力を分離する。
  - 受け入れ基準: `sysinfo` 単体試験が全通過すること。

- [ ] **T48.31 `metrics-watch/src/anomaly/detector.rs` (561 行) の分割と検知ルール表形式化**
  - 目的: `T47.3` のようなノイズ抑制ルール追加を安全かつ簡潔にする。
  - 変更箇所: `crates/metrics-watch/src/anomaly/detector.rs`
  - やること: `connect_p95`・`dns_slow`・`errors` の各検知器をサブモジュール化する。
  - 受け入れ基準: `anomaly` 単体試験が全通過すること。

- [ ] **T48.32 `metrics-window/src/history/sample.rs` (559 行) の分割と数値オーバーフロー境界検査**
  - 目的: 履歴サンプル生成の保守性向上と長期稼働時の飽和演算保証。
  - 変更箇所: `crates/metrics-window/src/history/sample.rs`
  - やること: 収集・差分計算・JSON 出力を分離し、飽和演算テストを追加する。
  - 受け入れ基準: `metrics-window` 単体試験が全通過すること。

- [ ] **T48.33 `reload/src/reload/merge.rs` (557 行) の分割と熱リロード全項目マトリクス試験**
  - 目的: 設定項目追加時の更新漏れを構造的に防ぐ。
  - 変更箇所: `crates/reload/src/reload/merge.rs`
  - やること: セクション別マージ関数へ分割し、境界テストを拡充する。
  - 受け入れ基準: `reload` 単体試験が全通過すること。

- [ ] **T48.34 `endpoints-explain/src/explain/host.rs` (554 行) の分割と説明文出力のゼロ確保化**
  - 目的: ホスト診断エンドポイントの保守性向上と応答生成時の確保削減。
  - 変更箇所: `crates/endpoints-explain/src/explain/host.rs`
  - やること: データ収集と描画ロジックを分離する。
  - 受け入れ基準: `explain_test` が全通過すること。

- [ ] **T48.35 `sysinfo/src/sysinfo/malloc.rs` (553 行) の分割と `mallinfo2` 非対応環境フォールバック試験**
  - 目的: メモリ統計・トリム制御の整理と移植性確保。
  - 変更箇所: `crates/sysinfo/src/sysinfo/malloc.rs`
  - やること: 取得部・判定部・トリム実行部を分離する。
  - 受け入れ基準: `sysinfo` 単体試験が全通過すること。

- [ ] **T48.36 `metrics-profile/src/profile/sampler.rs` (542 行) の分割**
  - 目的: `T48.2` の CPU 削減作業を見通し良く安全に進めるための整理。
  - 変更箇所: `crates/metrics-profile/src/profile/sampler.rs`
  - やること: 窓管理・FD 保持・スレッド走査をサブモジュール化する。
  - 受け入れ基準: `metrics-profile` 単体試験が全通過すること。

- [ ] **T48.37 `endpoints/src/endpoints/recent/snapshot.rs` (542 行) の分割とサイズ上限警告精度確認**
  - 目的: `/snapshot` 生成 (現在上限 8 MiB の 54.3% = 4.55 MB) の可読性と将来サイズ余裕の確保。
  - 変更箇所: `crates/endpoints/src/endpoints/recent/snapshot.rs`
  - やること: 各セクションの書き出しロジックを整理し、サイズ超過時の縮退挙動を検証する。
  - 受け入れ基準: `/snapshot` 関連試験が全通過すること。

- [ ] **T48.38 `sysinfo/src/sysinfo/proc/tasks.rs` (541 行) の分割と `/proc` パース軽量化**
  - 目的: `profile-sample` の基盤である `/proc/<pid>/task` 読み取りの保守性と速度を上げる。
  - 変更箇所: `crates/sysinfo/src/sysinfo/proc/tasks.rs`
  - やること: `stat` / `schedstat` パースとディレクトリ走査を分離する。
  - 受け入れ基準: `tasks.rs` 単体試験が全通過すること。

- [ ] **T48.39 `cache/src/cache/mod.rs` (534 行) の整理と統計更新ロック競合低減**
  - 目的: キャッシュ本体コードの可読性向上と高並列時ロック競合の点検。
  - 変更箇所: `crates/cache/src/cache/mod.rs`
  - やること: 補助関数・ステータス集計を整理し、不要なロック取得を削減する。
  - 受け入れ基準: `cache/tests/` 全試験が通過すること。

- [ ] **T48.40 `server/src/lib.rs` (533 行) の整理と起動・停止シーケンスの明確化**
  - 目的: サーバーエントリポイントの見通し向上とグレースフルシャットダウン境界の確認。
  - 変更箇所: `crates/server/src/lib.rs`
  - やること: リスナ初期化・シグナル処理・スレッド終了待ちを整理する。
  - 受け入れ基準: 既存統合テストが全通過すること。

- [ ] **T48.41 `prom/src/prom/process.rs` (533 行) の分割と Prometheus 指標名整合性テスト**
  - 目的: `/metrics` 出力の整理とメトリクス命名・HELP/TYPE の整合性保証。
  - 変更箇所: `crates/prom/src/prom/process.rs`
  - やること: 指標グループごとに書き出し関数を分離する。
  - 受け入れ基準: `prom` 単体試験が全通過すること。

- [ ] **T48.42 `endpoints/src/endpoints/health.rs` (530 行) の分割と `/healthz`・`/slo` 応答軽量化**
  - 目的: 監視エンドポイントの保守性向上と応答生成時の確保削減。
  - 変更箇所: `crates/endpoints/src/endpoints/health.rs`
  - やること: `/healthz`・`/readyz`・`/slo` 出力を整理する。
  - 受け入れ基準: 監視エンドポイント試験が全通過すること。

- [ ] **T48.43 `tunnel/src/tunnel/relay/mod.rs` (528 行) の分割と `splice` 短書き・半閉じ境界確認**
  - 目的: トンネル中継のコアを整理し、高スループット時の CPU/MiB 効率をさらに改善する。
  - 変更箇所: `crates/tunnel/src/tunnel/relay/mod.rs`
  - やること: 状態遷移と I/O ループを分離し、半閉じ・タイムアウト境界試験を補強する。
  - 受け入れ基準: トンネル系全テストが通過すること。

- [ ] **T48.44 `run/src/startup.rs` (511 行) の分割と起動ログ情報の整備**
  - 目的: 起動シーケンスを整理し、デプロイ直後の異常検知を容易にする。
  - 変更箇所: `crates/run/src/startup.rs`
  - やること: 設定検証・永続データ復元・ワーカー起動を関数分割する。
  - 受け入れ基準: 起動・`--check` 試験が全通過すること。

- [ ] **T48.45 `workers/src/workers.rs` (505 行) の整理とスレッド上限時エラー処理点検**
  - 目的: `max_threads` 到達時・熱リロード時の境界挙動を固める。
  - 変更箇所: `crates/workers/src/workers.rs`
  - やること: スレッド数上限・アイドル回収ロジックを整理し、境界試験を追加する。
  - 受け入れ基準: `workers` 単体試験が全通過すること。

- [ ] **T48.46 `net-conn/src/net/ipv6.rs` (505 行) の整理と Happy Eyeballs 状態遷移テスト拡充**
  - 目的: IPv6 到達不能環境での余計な 250 ms 待ちや無駄なプローブ再発を防ぐ。
  - 変更箇所: `crates/net-conn/src/net/ipv6.rs`
  - やること: `v4_first`・canary 連携・回復条件のテストを拡充する。
  - 受け入れ基準: `canary_test`・`ipv6` 単体試験が全通過すること。

- [ ] **T48.47 `http/src/http/mod.rs` (503 行) と `metrics-window/src/transfer.rs` (499 行) の整理**
  - 目的: 500 行前後の主要モジュールを簡潔にし、責務境界を明確化する。
  - 変更箇所: `crates/http/src/http/mod.rs`、`crates/metrics-window/src/transfer.rs`
  - やること: 公開 API と内部実装を切り分け、不要な `pub` 可視性を絞る。
  - 受け入れ基準: `scripts/check-all.sh` が全通過すること。

- [ ] **T48.48 `crates/base` の時刻・HTTP 日付・JSON エスケープ高速経路の点検とベンチ整備**
  - 目的: 全要求が通る `base` ユーティリティの微小オーバーヘッドを確認する。
  - 変更箇所: `crates/base/src/{httpdate.rs,json.rs,hostport.rs}`
  - やること: 不要な境界チェックや再計算がないか点検し、ベンチ/単体試験を補強する。
  - 受け入れ基準: `base` 単体試験が全通過すること。

- [ ] **T48.49 `crates/base/src/log/` のスロットル・リングバッファ境界試験拡充**
  - 目的: オリジン WARN 抑止 (1 分最大 4 行) の信頼性をさらに固める。
  - 変更箇所: `crates/base/src/log/{throttle.rs,ring.rs,format.rs}`
  - やること: 時計巻き戻り・大量バースト・非 UTF-8 入力時の境界テストを追加する。
  - 受け入れ基準: `log` 単体試験が全通過すること。

- [ ] **T48.50 `crates/base/src/minrate/` の低速転送検知精度と誤切断防止テスト拡充**
  - 目的: 高 RTT クライアント (`≥ 100 ms`) を誤って切断しない保証を強める。
  - 変更箇所: `crates/base/src/minrate.rs`、`crates/base/src/minrate/guarded.rs`
  - やること: 立ち上がり・バースト・一時停止後の再開パターンを試験する。
  - 受け入れ基準: `minrate` 単体試験が全通過すること。

- [ ] **T48.51 `crates/blocklist` のリロード原子性と大容量リスト解析速度の点検**
  - 目的: ブロックリスト有効化時のメモリ・CPU 影響と競合安全性を保つ。
  - 変更箇所: `crates/blocklist/src/blocklist/{fetch.rs,loader.rs,parse.rs}`
  - やること: 重複行・コメント・改行揺れ・更新失敗時の旧リスト保持を試験する。
  - 受け入れ基準: `blocklist` 単体試験が全通過すること。

- [ ] **T48.52 `crates/cachecfg` の環境変数境界・ディレクトリ検証テスト拡充**
  - 目的: 不正なキャッシュ設定に対する起動時エラーの明確化。
  - 変更箇所: `crates/cachecfg/src/config/{dir.rs,env.rs}`
  - やること: 権限不足・相対パス・極端な上限値のテストを追加する。
  - 受け入れ基準: `cache_dir_env_test` と単体試験が全通過すること。

- [ ] **T48.53 `crates/cachekey` の正規化エッジケース (大文字小文字・デフォルトポート・クエリ順序) 確認**
  - 目的: キャッシュキー衝突防止とヒット率維持。
  - 変更箇所: `crates/cachekey/src/{key.rs,format.rs}`
  - やること: 特殊 URL・IPv6 リテラル・ポート省略時の単体試験を補強する。
  - 受け入れ基準: `cachekey` 単体試験が全通過すること。

- [ ] **T48.54 `crates/cachemem` の LRU 追い出し・admission 判定・`inflight` 合流境界テスト**
  - 目的: 同時要求合流時や予算上限到達時のメモリ安全性強化。
  - 変更箇所: `crates/cachemem/src/{admission.rs,inflight.rs,lru.rs,memory.rs}`
  - やること: 中断・エラー伝播・サイズ上限超過時の試験を追加する。
  - 受け入れ基準: `cache_coalesce_test` と `cachemem` 単体試験が全通過すること。

- [ ] **T48.55 `crates/capacity` の PSI / cgroup メモリ圧判定の境界テスト拡充**
  - 目的: コンテナ環境 (`256 MiB` 上限) での過負荷検知精度を維持する。
  - 変更箇所: `crates/capacity/src/`
  - やること: cgroup v1/v2 欠損・読み取り失敗・極端値入力の単体試験を拡充する。
  - 受け入れ基準: `capacity` 単体試験が全通過すること。

- [ ] **T48.56 `crates/diskprobe` のプローブ失敗・読み取り専用 FS 時のフォールバック検証**
  - 目的: 制限環境下でのディスクキャッシュ判定を堅牢にする。
  - 変更箇所: `crates/diskprobe/src/`
  - やること: 異常系シナリオの単体試験を補強する。
  - 受け入れ基準: `diskprobe` 単体試験が全通過すること。

- [ ] **T48.57 `crates/endpoints-core` の共通 JSON・エラー応答・HTTP ヘッダー生成の簡素化**
  - 目的: 管理エンドポイント群の重複削減と確保量低減。
  - 変更箇所: `crates/endpoints-core/src/`
  - やること: 共通レスポンスビルダーの重複を整理する。
  - 受け入れ基準: `endpoints-core` 単体試験が全通過すること。

- [ ] **T48.58 `crates/freshness` の RFC 9111 `Age` / `Cache-Control` / `Expires` 境界テスト補強**
  - 目的: キャッシュ鮮度計算の正確性をさらに固める。
  - 変更箇所: `crates/freshness/src/`
  - やること: 負の `max-age`・`s-maxage` 優先・不正日付ヘッダーの試験を追加する。
  - 受け入れ基準: `age_passthrough_test` と `freshness` 単体試験が全通過すること。

- [ ] **T48.59 `crates/metrics-core` のホスト表追い出し (`hosts_evicted`) と `known_peer_web_errors` の境界試験**
  - 目的: `T47.1` の `is_known_healthy_peer` 導入後の長期稼働時挙動を保証する。
  - 変更箇所: `crates/metrics-core/src/metrics/host_table.rs`
  - やること: 大量ユニーク宛先からの追い出し・再登録・回復遷移の試験を追加する。
  - 受け入れ基準: `metrics-core` 単体試験が全通過すること。

- [ ] **T48.60 `crates/metrics-types` の共通構造体サイズ・パディング点検**
  - 目的: ホットパスで扱う型やリングバッファ要素のメモリ効率を維持する。
  - 変更箇所: `crates/metrics-types/src/`
  - やること: 主要構造体の `size_of` アサートと配置見直しを実施する。
  - 受け入れ基準: 単体試験が全通過すること。

- [ ] **T48.61 `crates/msg` のエラーメッセージ・定数文言の整合性点検**
  - 目的: `/errors`・`/log`・`/` 案内の文言ゆれを防ぐ。
  - 変更箇所: `crates/msg/src/`
  - やること: 重複・未使用文言の整理と仕様表記との同期。
  - 受け入れ基準: `scripts/check-docs.sh` と全試験が通過すること。

- [ ] **T48.62 `crates/net` のソケットオプション・IPv4/IPv6 アドレス判定ユーティリティ整理**
  - 目的: ネットワーク層の基本操作を一貫させ、`EINTR` 等への耐性を確認する。
  - 変更箇所: `crates/net/src/`
  - やること: 共通エラー処理と境界テストを補強する。
  - 受け入れ基準: `net` 単体試験が全通過すること。

- [ ] **T48.63 `crates/net-conn` の接続タイムアウト・リトライ・エラー原因分類の網羅確認**
  - 目的: `dns_cause_test`・`connect_timeout_test` 周辺のエッジケースを固める。
  - 変更箇所: `crates/net-conn/src/net/`
  - やること: 各 `io::ErrorKind` の分類マッピングとログ出力の一貫性を確認する。
  - 受け入れ基準: `net-conn` 単体試験と結合試験が全通過すること。

- [ ] **T48.64 `crates/net-dns` の同時同一ホスト解決合流 (single-flight) の境界テスト**
  - 目的: バースト時の重複 DNS クエリ抑制を確実にする。
  - 変更箇所: `crates/net-dns/src/dns/`
  - やること: 待機者キャンセル・タイムアウト時の合流解除を試験する。
  - 受け入れ基準: `dns_test`・`dns_timeout_test` が全通過すること。

- [ ] **T48.65 `crates/origin` のリクエストヘッダー再構築・接続再利用判定の境界点検**
  - 目的: HTTP/1.0・`Connection: close`・hop-by-hop ヘッダー除去の完全性維持。
  - 変更箇所: `crates/origin/src/`
  - やること: `framing-probe.py` と重複しない細かい境界テストを追加する。
  - 受け入れ基準: `origin` 単体試験が全通過すること。

- [ ] **T48.66 `crates/rrd` の v3→v4 マイグレーション・破損ファイル復旧境界テスト**
  - 目的: 状態ファイル破損や途中切断時でもプロキシが安全に起動できることを保証する。
  - 変更箇所: `crates/rrd/src/rrd/`
  - やること: 末尾切り詰め・マジック不一致・チェックサム不一致の試験を拡充する。
  - 受け入れ基準: `rrd` 単体試験が全通過すること。

- [ ] **T48.67 `crates/selfbench` の結果 JSON 再現性と CPU 割り当て検出テスト**
  - 目的: 置いた先の自己ベンチマーク信頼性を維持する。
  - 変更箇所: `crates/selfbench/src/`
  - やること: 上限到達時・短時間打ち切り時の統計整合性を検証する。
  - 受け入れ基準: `selfbench` 単体試験が全通過すること。

- [ ] **T48.68 `crates/sys` の低レベル `epoll`・`pipe2`・`splice` ラッパーの `EINTR`/非ブロッキング耐性監査**
  - 目的: シグナル割り込みや高負荷時の取りこぼし・ハングを防ぐ。
  - 変更箇所: `crates/sys/src/`
  - やること: 戻り値処理と `WouldBlock` 分岐を監査し、不足テストを追加する。
  - 受け入れ基準: `sys` 単体試験が全通過すること。

- [ ] **T48.69 `crates/tls` の OpenSSL/TLS ストリーム境界・半閉じ・エラー分類点検**
  - 目的: TLS 接続異常終了時のログノイズとリークを防ぐ。
  - 変更箇所: `crates/tls/src/`
  - やること: ハンドシェイク失敗・即時 EOF・部分書き込みの境界試験を確認する。
  - 受け入れ基準: `tls` 単体試験が全通過すること。

- [ ] **T48.70 `crates/web` の `dashboard.html` サイズ予算・UI 可読性・アクセシビリティ点検**
  - 目的: `dashboard.html` のサイズ上限余裕 (現在 ~86.9 KiB / 90 KiB) と表示品質を維持する。
  - 変更箇所: `crates/web/`、`scripts/check-dashboard.js`
  - やること: `T47` 以降の追加指標 (`origin` プール命中率・`connect_negative` 統計等) の表示可否とサイズ影響を点検する。
  - 受け入れ基準: `scripts/check-dashboard.js` が全通過すること。

- [ ] **T48.71 `crates/web` の `inspect.html` で `conn_split.idle`・`origin` プール・`connect_negative` 可視化検討**
  - 目的: 12 時間締め時と同じ判断材料をブラウザ上でも即座に確認できるようにする。
  - 変更箇所: `crates/web/`、`scripts/check-dashboard.js`
  - やること: 既存 API 応答のみで完結する軽量表示を追加または整理する。
  - 受け入れ基準: `scripts/check-dashboard.js` の煙試験が全通過すること。

- [ ] **T48.72 `crates/bench` の `replay` モード再現精度向上と未カバー分岐の単体試験追加**
  - 目的: `0.47.5` のような高トラフィック (`2,750+ req/h`) を手元で安定再現できるようにする。
  - 変更箇所: `crates/bench/src/replay/`、`crates/bench/src/syscost.rs`
  - やること: 時間スケーリング・統計出力の境界テストを追加する。
  - 受け入れ基準: `crates/bench` 単体試験が全通過すること。

- [ ] **T48.73 未試験スクリプト `scripts/cgroup-run.sh` の安全性点検と `scripts/test_cgroup_run.py` 新設**
  - 目的: 運用スクリプト 3 本のうち未試験の `cgroup-run.sh` に回帰テストを追加する。
  - 変更箇所: `scripts/cgroup-run.sh`、`scripts/test_cgroup_run.py`
  - やること: 引数検証・環境変数チェック・異常終了ハンドリングを点検し、単体試験を作成する。
  - 受け入れ基準: `shellcheck` と `python3 -m unittest` が全通過すること。

- [ ] **T48.74 未試験スクリプト `scripts/cpu-per-request.sh` の引数検証強化と `scripts/test_cpu_per_request.py` 新設**
  - 目的: 性能計測スクリプトの再現性と安全性向上。
  - 変更箇所: `scripts/cpu-per-request.sh`、`scripts/test_cpu_per_request.py`
  - やること: `--only` 分岐・CWD 非依存化・エラー処理を確認し、単体試験を作成する。
  - 受け入れ基準: `shellcheck` と `python3 -m unittest` が全通過すること。

- [ ] **T48.75 未試験スクリプト `scripts/deployed-like.sh` のクリーンアップ確認と `scripts/test_deployed_like.py` 新設**
  - 目的: 再現環境構築スクリプトの堅牢化。
  - 変更箇所: `scripts/deployed-like.sh`、`scripts/test_deployed_like.py`
  - やること: 一時ファイル・名前空間失敗時の終了処理を確認し、単体試験を作成する。
  - 受け入れ基準: `shellcheck` と `python3 -m unittest` が全通過すること。

- [ ] **T48.76 `scripts/snapshot-diff.py` の `conn_split.idle` 要求あたり・`origin` プール差分サマリ出力強化**
  - 目的: 締め時に毎回 Python ワンライナーで抽出していた主要指標を標準出力に含める。
  - 変更箇所: `scripts/snapshot-diff.py`、`scripts/_snapshot_diff_data.py`、`scripts/test_snapshot_diff.py`
  - やること: `conn_split` の要求あたり・`origin_connections.pool`・`connect_negative` の前後比較行を追加する。
  - 受け入れ基準: `test_snapshot_diff.py` が全通過すること。

- [ ] **T48.77 `scripts/anonymize-snapshot.py` の新設フィールド網羅性・匿名化漏れ検査拡充**
  - 目的: 公開用スナップショットに実ドメインや IP が残らない保証を維持する。
  - 変更箇所: `scripts/anonymize-snapshot.py`、`scripts/test_anonymize_snapshot.py`
  - やること: `0.47.5` の新フィールド (`known_peer_errors` 等) を含めた匿名化テストを追加する。
  - 受け入れ基準: `test_anonymize_snapshot.py` が全通過すること。

- [ ] **T48.78 `scripts/check-docs.sh` / `scripts/check-ledger.py` の検査速度改善とエラーメッセージ明確化**
  - 目的: 開発ループの検査時間短縮と、今回の「`デプロイ済み` 表記漏れ」のような失敗時の即時原因把握。
  - 変更箇所: `scripts/check-ledger.py`、`scripts/test_check_ledger.py`
  - やること: 版不一致エラーに該当ファイル・期待書式のヒントを添え、単体試験を更新する。
  - 受け入れ基準: `test_check_ledger.py` と `scripts/check-docs.sh` が全通過すること。

- [ ] **T48.79 `docs/specs/`・`SPECS.md`・`README.md` と `0.47.5` 実挙動の同期監査**
  - 目的: `T47.0`〜`T47.5` の変更点 (`is_known_healthy_peer`・`DEFAULT_IDLE_TIMEOUT = 180s`・`CONNECT_FLOOR_P90_MIN_MS`・`MAX_BACKOFF_HOLD = 600s`・`--zero-current-boot`) を仕様書へ正確に反映する。
  - 変更箇所: `SPECS.md`、`docs/specs/`、`README.md`
  - やること: コードの実値と仕様書記述を突合し、差分を同期する。
  - 受け入れ基準: `scripts/check-docs.sh` が全通過すること。

- [ ] **T48.80 `docs/status.md` の現行版 `0.47.x` ベンチマーク・最小ビルドメモリ再計測準備と `release`/`dist` 比較記録**
  - 目的: `T48` 実装完了後のバイナリサイズ・CPU/要求・RSS の変化を基準値と比較できるようにする。
  - 変更箇所: `docs/status.md`、`scripts/build-memory.sh`
  - やること: `release`/`dist` バイナリサイズ・テスト件数・主要ベンチ指標を再計測して記録する。
  - 受け入れ基準: `scripts/check-all.sh` が全通過し、計測結果が `docs/status.md` に記録されていること。

- [ ] **T48.99 締める**
  - 前提: `T48.0`〜`T48.80` の実装・検査・版上げ・`main` 反映・CI 通過・リリース公開後、`tokyo.sorahost.net:60357` へデプロイして 12 時間経過後に `scripts/collect-deployed.sh --closeout tokyo.sorahost.net:60357 status/tokyo` を実行して実測で確かめる。
