# TASKS.md — 未着手のタスク

`rust-http-proxy` の**まだ着手していないタスクだけ**をここに置く (2026-10-22、T24.13)。入り口は [`TODO.md`](TODO.md) (どの文書・台帳に何があるかの索引)。
台帳の決まり (済んだら移す・番号・版・デプロイまでの進め方) と呼び方は [`docs/ledger.md`](docs/ledger.md) にある (T39.1)。

## いま開いているタスク

### タスク 44 (2026-12-14 に起こした: 0.43.1 の 9 並列全面監査で見つけた安全・メモリ・CPU・DNS・道具の改善)

T43.99 で 0.43.1 を締めたあと、継続的な改善方針 (2026-12-14、利用者の指示) に基づき、本番 48 時間スナップショット・Rust 本体・DNS・キャッシュ・HTTP/CONNECT・リングバッファ・ビルドメモリ・道具・試験を 9 並列で全面監査して起こした。

- [ ] **T44.0 HTTP パススルーの `splice(2)` パイプが未読バイトを残したままプールに戻る不具合を直す**
  - 目的: `splice_block` で最大 256 KiB をパイプへ入れたあと、クライアント切断・タイムアウト・`MinRate` 打ち切り等で `out > 0` のまま早期終了しても `Borrowed::drop` が無条件で `POOL` へ返却しており、次の 128 KiB 以上の非キャッシュ HTTP 応答へ前のクライアントの未読本文が混入する恐れがある (`crates/tunnel/src/tunnel/relay/dir.rs` は `pending == 0` を確認している)。
  - 変更箇所: `crates/http/src/http/passthrough.rs` (`Borrowed::drop`・`relay`)
  - やること: パイプ内の未読バイトが 0 (`out == 0`) で完走したときだけ `POOL` に戻し、途中終了したパイプは閉じて破棄する。クライアントを途中で切断して次の応答へ未読バイトが混ざらない再現テストを足す。
  - 受け入れ基準: 再現テストが通り、ホットパスの余計なシステムコールが増えず、全検査が通ること。
  - 値打ち: 最高 (クライアント間のデータ混入とフレーム破壊を防ぐ)。

- [ ] **T44.1 オリジン接続プールの `Pool::total` アンダーフロー競合とロック保持中のシステムコールを直す**
  - 目的: `Pool::put` が `self.idle` ロックを放してから `self.total.fetch_add(1)` を呼ぶため、並行する `Pool::get` や `Pool::sweep` が先に引いて `usize::MAX` へアンダーフローしプールが永久停止する競合がある。また `Pool::sweep` と `Pool::put` が `self.idle` ロック内で `getsockopt(TCP_INFO)`・`Metrics::hosts` 取得・`close(2)` を実行している。
  - 変更箇所: `crates/origin/src/pool.rs` (`Pool::get`・`Pool::put`・`Pool::sweep`)、`crates/server/src/conn.rs` (`attach_origin_rtt`)
  - やること: `self.total` の増減を `self.idle` ロック内で行い、追い出し・期限切れで捨てる接続はローカルの `Vec` に集めてロックを放してから `note_discard` と `drop` を行う。マルチスレッドで `put`/`get`/`sweep` を並行実行する試験を足す。
  - 受け入れ基準: 並行ストレス試験でアンダーフローやデッドロックが起きず、`self.idle` 保持中に `note_discard` や `TcpStream` の破棄を呼ばないこと。
  - 値打ち: 高 (並行バグの解消と 30 秒掃除時のロック停止の排除)。

- [ ] **T44.2 先頭空行の無限ループ・無制限の `1xx` 応答・`obs-fold` 洗浄漏れと逆順化・半閉じトンネルのスレッド占有を塞ぐ**
  - 目的: 先頭 `
` ごとに `HeaderClock` が新規作成され `served` も増えないためヘッダー締め切りと最大要求数を突破してワーカーと `OVERFLOW_SLOTS` (4 枠) を永久占有できる。`read_head_forwarding` は `1xx` 中間応答の回数に上限がなく、悪意あるオリジンが `100`/`103` を送り続けてワーカーを占有できる。`write_response_lines` の `obs-fold` 連結は `clean_value` を通さず `fold_at` も進めないため複数行継続が逆順になる。片側 FIN 後の半閉じ CONNECT トンネルは `IdleWatch` に預けられず最大 300 秒スレッドを占有する。
  - 変更箇所: `crates/server/src/conn/serve_one.rs`、`crates/server/src/conn.rs`、`crates/msg/src/response.rs`、`crates/msg/src/headers/response.rs`、`crates/tunnel/src/tunnel/relay/{dir.rs,mod.rs,wait.rs}`
  - やること: 連続する先頭空行に上限 (例: 8 行超で 400) を設け、`1xx` 中間応答の回数・合計時間に上限 (例: 16 回超で 502) を設け、`obs-fold` 連結に `clean_value` 適用と `fold_at` 更新を入れ、半閉じトンネルに短い締め切り (`PROXY_TUNNEL_HALF_CLOSE_SECS`、既定 15〜30 秒) を入れる。仕様と試験を更新する。
  - 受け入れ基準: 4 件それぞれの再現テストが通り、`scripts/framing-probe.py` と全検査が通ること。
  - 値打ち: 高 (認証なし公開プロキシの DoS 防御と RFC 9112 準拠)。

- [ ] **T44.3 L1 キャッシュ昇格・304 書き換えの OOM 抜け穴と `MemTier::owned` の過大計上を直し、`Body::File` の Range 読飛ばしとページキャッシュ解放を入れる**
  - 目的: `promote_to_memory` と `refresh_with_head` が `reserve_inflight` を通さず最大 32 MiB を確保するため T42.0 の OOM 守りをすり抜ける。`MemTier::owned` が未フォールトの `inflight_bytes` を含むため予算計算に架空の余白と `cgroup_keep_free` の過剰な振れが出る。`into_body_range` が `io::sink()` で O(N) 読み捨てをしており、`Body::File` ストリーミング終了時に `drop_page_cache` が呼ばれない。`SERVER_MEMORY` 設定時は合成エントリが `pressure: None` になり cgroup PSI が見えなくなり、cgroup v2 の `memory.high` も見ていない。
  - 変更箇所: `crates/cache/src/cache/{ops.rs,probe.rs,sink.rs}`、`crates/cachemem/src/{memory.rs,entry.rs}`、`crates/cachedisk/src/disk/{writer.rs,ballast.rs}`、`crates/capacity/src/budget.rs`、`crates/sysinfo/src/sysinfo/mem.rs`
  - やること: `promote_to_memory`・`refresh_with_head` に `reserve_inflight` を通し容量超過時は `stream_from_disk` へ逃がす。`MemTier::owned` を常駐分 (`usage + ballast`) に戻す。`into_body_range` を `seek_relative` の O(1) に替え、`Body::File` の `Drop` で `drop_page_cache` を呼ぶ。`SERVER_MEMORY` 合成エントリへ `pressure` を引き継ぎ、cgroup v2 の `memory.high` も上限に反映し、ディスク `in_flight` 予約を原子的にする。
  - 受け入れ基準: それぞれの単体・結合試験が通り、T42.0 の 256 MiB cgroup 再現でも `oom_kill` 0 であること。
  - 値打ち: 高 (OOM 防御の完全化と大ファイル Range 応答の高速化)。

- [ ] **T44.4 リングバッファの構造体 (`Window`・`ClosedCounts`・`TransferCounts`) を縮めて常駐 RSS を約 3.84 MiB 減らす**
  - 目的: tokyo の常駐メモリ `rss_anon` 27.89 MB のうち先行確保した `rings.total` が 16.33 MiB (53.8%) を占め、その 87.7% が `history` (8.02 MB) と `profile` (7.00 MB)。`Window` (128 B)・`ClosedCounts` (424 B)・`TransferCounts` (272 B) の回数とバケット配列が 1 窓あたり最大 42.9 億で足りるのに `u64` のままになっている。
  - 変更箇所: `crates/metrics-profile/src/window.rs`、`crates/metrics-recent/src/recent/closed.rs`、`crates/metrics-window/src/transfer.rs`
  - やること: 合計 (`ms_sum`・`*_bytes`) は `u64` のまま残し、回数とバケット配列を `u32` (飽和加算) に縮める (`Window` 128 → 72 B)。`.rrd` の `encode`/`decode` と JSON 出力の形は変えない。
  - 受け入れ基準: `rings.total` が約 3.84 MiB (−23.5%) 減り、`.rrd` 互換と JSON スキーマ不変の試験を含む全検査が通ること。
  - 値打ち: 高 (低工数で恒常 RSS を約 10〜14% 削減)。

- [ ] **T44.5 `v4_first` かつ canary 監視中は Happy Eyeballs で黒穴の IPv6 候補を起動しない**
  - 目的: tokyo 48 時間で `ipv6.wins = 0`・`canary.ipv6_runs = 2,833` (到達率 0%) なのに、`v4_0` が 250 ms 以上かかった 1,231 回で毎回 IPv6 候補スレッドを起動して 926 回負け、次の IPv4 候補の試行も 250 ms 遅らせている。
  - 変更箇所: `crates/net-conn/src/net/{happy_eyeballs.rs,addrs.rs,ipv6.rs}`
  - やること: `ipv6_v4_first()` が真かつ `probe_by_canary` が有効かつ `preferred != Some(true)` かつ IPv4 候補が 1 つ以上あるときは、IPv6 候補を混ぜない (IPv6 のみの宛先と canary 復旧時は従来どおり)。
  - 受け入れ基準: 単体・結合試験で IPv4 優先中の不要な IPv6 起動が 0 になり、IPv6 専用宛先と canary 復旧後の挙動が保たれること。
  - 値打ち: 高 (無駄なスレッド起動 1,231 回/48h と 250 ms 遅延の排除)。

- [ ] **T44.6 期限切れの負の DNS エントリを掃除し、永続失敗の TTL 分離・無変化ホストの引き直しバックオフ・同時ミスの統合を入れる**
  - 目的: tokyo 48 時間で `/dns` 3,605 件のうち 1,388 件 (38.5%) が期限切れの負のエントリ (スナップショット JSON 約 557 KB・RAM 約 1.5 MB を占有)、負のミス 1,282 件の 99.9% が永続失敗 (`NXDOMAIN`/`NO_DATA`)。また `changes == 0` の 300 ホストが裏の引き直し 26,194 回の 62.4% (`api.ipinfo.io` 59.6 回/時など) を占め、`refresh_one` は単一スレッドで最大 10,007.5 ms 詰まっている。さらに同時コールドミス時に同一ホストへ `getaddrinfo` が重複投入され、ヒット時にも毎回 `to_ascii_lowercase()` でヒープ確保している。
  - 変更箇所: `crates/net-dns/src/dns/{entry.rs,lookup.rs,warm.rs,pool.rs}`
  - やること: 永続失敗 (`NXDOMAIN`/`NO_DATA`) と一時失敗の負 TTL を分け、期限切れ負エントリを定期掃除し、`unchanged_streak` で無変化ホストの引き直し間隔を段階延長し、`refresh_one` にタイムアウト隔離を入れ、同時ミスの single-flight 統合と小文字済みホスト名の `Cow` ゼロ確保を入れる。
  - 受け入れ基準: 試験が通り、仕様と `docs/perf.md` の整合・全検査が通ること。
  - 値打ち: 高 (スナップショット約 −10%・RAM 約 −1.5 MB・裏の引き直し約 −54%・同時ミス 504 防止)。

- [ ] **T44.7 トンネルの park 猶予・ワーカーの `IDLE_TIMEOUT`・裏スレッド (`cache-probe` / `profile-sample` / `history`) の CPU 消費を削る**
  - 目的: tokyo 24 時間の総 CPU 76.93 秒のうち裏スレッドが 39.02 秒 (50.7%) を占め、`profile-sample` 10.36 秒 (13.5%)・`history` 8.79 秒 (11.4%)・`idle-watch` 6.62 秒 (8.6%、`LOCK_PARK` 競合 611 回)・`cache-probe` 5.16 秒 (6.7%) が上位。また `conn` 役 35.98 秒の 49.1% (17.66 秒) が `idle` で、遠い接続元 (RTT p50 255.8 ms) に対する `MIN_PARK_GRACE = 100 ms` の過剰 park (2,000 本で 7,561 回) と `IDLE_TIMEOUT = 30s` による 1,528 回/24h のワーカー再生成が重なっている。
  - 変更箇所: `crates/tunnel/src/tunnel/relay/mod.rs`、`crates/workers/src/workers.rs`、`crates/cache/src/cache/probe.rs`、`crates/metrics-profile/src/profile/sampler.rs`、`crates/sysinfo/src/sysinfo/proc/tasks.rs`、`crates/metrics-types/src/kernel/read.rs`
  - やること: トンネル park 猶予を接続元 RTT に応じて設定・半減減衰にし、ワーカーの `IDLE_TIMEOUT` を 30s → 300s に伸ばし、`cache-probe` は `mem_used == 0` かつ非圧迫時に 5s → 30s へ間引き、`profile-sample` はスレッド数不変時に `/proc/self/task` の `read_dir` を省いてバッファ・マップを再利用し、`history` の cgroup 経路キャッシュとロール時の不要クローン削減を入れる。
  - 受け入れ基準: 変更前後のベンチ・実測で裏スレッド CPU と `LOCK_PARK` 競合が減り、全検査が通ること。
  - 値打ち: 高 (本番プロセスの総 CPU を大幅に削減)。

- [ ] **T44.8 `/snapshot` の `/status` 3 重計算と `/profile?res=60` の行ごと再確保をなくし、`dns_slow` の単発外れ値誤検知を減らす**
  - 目的: `/snapshot` 生成で `status_body` を 3 回呼んで `/proc/self/smaps` や `mallinfo2` 等を 3 重実行している。`/profile?res=60` (1,440 行・1.68 MB) では 1 行あたり 160 B 初期容量から 3〜4 回再確保し、`TopThread::comm_str` が最大 11,520 回ヒープ確保している。また tokyo 24 時間の `dns_slow` 13 件中 10 件は 3 ミス中 1 件だけの遅い権威 DNS (`www.tendanceflam.fr` 1,319 ms + 35 ms + 23 ms、`canary_dns_ms` は 11〜18 ms) による単発外れ値だった。
  - 変更箇所: `crates/endpoints/src/endpoints/{recent/snapshot.rs,status.rs,profile.rs}`、`crates/metrics-profile/src/profile/{rings.rs,threads.rs}`、`crates/metrics-watch/src/anomaly/detector.rs`、`crates/metrics-core/src/metrics/record.rs`
  - やること: `/snapshot` 内の `/status` 共通部を 1 回だけ組んで 3 種の `hosts[]` を差し替え、`profile` 整形の事前確保とゼロ確保 `comm` 書き込み (および opt-in 全件取得 `?all=1`) を入れる。`web_dns_slow_misses` (100 ms 以上の成功ミス数) を数え、`Detector::hits` で `>= 3` を条件に足す。
  - 受け入れ基準: `/snapshot`・`/profile?res=60` の生成時間と確保回数が減り、単発外れ値で `dns_slow` が立たず本物の遅い窓では立つ試験が通ること。
  - 値打ち: 中〜高 (重い口の負荷軽減と `dns_slow` ノイズ低減)。

- [ ] **T44.9 ダッシュボード (`dashboard.html`) と `snapshot-summary.py` に T43.0・T43.2 の指標を出し、埋め込み HTML の空白・コメントをビルド時に削る**
  - 目的: `dashboard.html` (現在 90,865 / 98,304 B) と `snapshot-summary.py` が T43.0 の `cgroup_unreclaimable_bytes`・`cache.memory.limit_bytes` を出しておらず、T43.99 で生の JSON を手で確認する必要があった。`dashboard.html` の `/profile` 表示にも `conn_split` と `cpu_source` が無い。また埋め込み HTML 3 本が 173,775 B (`.rodata` の 38.2%、配布バイナリの 7.6〜8.3%) を占める。
  - 変更箇所: `crates/web/src/dashboard.html`、`crates/web/build.rs` (新設)、`crates/web/src/lib.rs`、`scripts/check-dashboard/*.js`、`scripts/snapshot-summary.py`、`scripts/test_snapshot_summary.py`
  - やること: `dashboard.html` に `cgroup_unreclaimable_bytes`・`conn_split`・`cpu_source` を表示し (古い版でも壊れない)、`snapshot-summary.py` の要点に `cache.memory.limit_bytes` と `cgroup_unreclaimable_bytes` を足す。`crates/web/build.rs` (標準ライブラリのみ) でコメント・先頭インデントを削り `.rodata` を約 28.3 KiB 縮める。
  - 受け入れ基準: `node scripts/check-dashboard.js` (`98,304 B` 上限内) と `scripts/test_snapshot_summary.py` を含む全検査が通ること。
  - 値打ち: 中〜高 (運用時の目視確認を自動化し、配布バイナリも縮小)。

- [ ] **T44.10 0.43.1 の 2 日間 `conn_split` 回帰データ追加・`scripts/` の `ResourceWarning` 解消・Python 試験の高速化・最近の機能の Rust 結合試験追加**
  - 目的: `scripts/testdata/` に 0.43.1 の定常 24 時間 2 日どうし (`0.961 / 1.041 倍`) の抜粋が無い。`python3 -W default -m unittest discover -s scripts` で 13 件の `ResourceWarning` (`check-position-refs.py:152`・`check-spec-names.py:41,70`) が出る。Python 試験 1,047 本に約 80〜107 秒かかり、うち `test_collect_deployed.py` (35.9 秒、単一メソッドで 18 判定表を直列実行する 10.3 秒を含む) と `test_mx.sh` (固定 `sleep` で 16.6 秒) が 66% を占める。また `tests/` に T42.0・T43.0・T41.2 (live sampler) の結合試験が不足している。
  - 変更箇所: `scripts/testdata/deployed-2026-12-{12,13}-conn_split.json`、`scripts/test_snapshot_criteria_t43.py`、`scripts/check-position-refs.py`、`scripts/check-spec-names.py`、`scripts/collect_follow.py`、`scripts/memory-replay.py`、`scripts/test_collect_deployed.py`、`scripts/test_mx.sh`、`tests/{cache_test.rs,profile_test.rs}`
  - やること: 0.43.1 の 2 日間 `conn_split` 抜粋と回帰試験を足し、未クローズ `open()` をすべて `with` 化し、`test_collect_deployed.py` と `test_mx.sh` の直列・固定待ちを改善し、T42.0・T43.0・T41.2 の Rust 結合試験を足す。
  - 受け入れ基準: Python 試験が警告 0 かつ 30〜40% 短縮され、追加した Rust 結合試験を含む全検査が通ること。
  - 値打ち: 中〜高 (開発サイクル高速化と回帰防止)。

- [ ] **T44.11 未使用依存 `proxy-metrics` の削除・`build-memory.sh` の 0.43.1 再計測・コールド関数の単相化削減・`docs/status.md` の古い数値更新**
  - 目的: `crates/endpoints/Cargo.toml` と `crates/endpoints-explain/Cargo.toml` に未使用の `proxy-metrics` 依存が残っている。`build-memory.sh` の基準 (90 MB) は 2026-09-26 (v0.17.11) のまま、上位クレートが +51%〜+121% 肥大化している。`proxy_server::serve`・`Writer::{put,write_moment}`・`refuse` 等に 47.6 KiB のコールド単相化重複がある。`docs/status.md` のテスト本数 (`1,068 + 734` → 実測 `1,516 + 1,047`) と配布バイナリ (`v0.32.39` → `v0.43.1`) も古い。
  - 変更箇所: `crates/endpoints/Cargo.toml`、`crates/endpoints-explain/Cargo.toml`、`crates/server/src/{lib.rs,conn/header_read.rs,conn/first_line.rs}`、`crates/metrics-slo/src/snapshots/writer.rs`、`crates/prom/src/prom.rs`、`crates/selfbench/src/load.rs`、`docs/status.md`、`scripts/build-memory.sh`
  - やること: 未使用依存 2 件を外し、`build-memory.sh --find` で S25 (120 MB 関門) の最新余裕を測り直し、コールド関数のクロージャ・ジェネリクスを `&dyn` 化し、`docs/status.md` のテスト本数・バイナリサイズ・最小ビルドメモリを最新値へ更新する。
  - 受け入れ基準: S25 の 120 MB 関門に十分な余裕があることを確認し、全検査が通ること。
  - 値打ち: 中 (ビルドメモリ防衛と文書の鮮度維持)。

- [ ] **T44.99 締める**
  - 前提: タスク 44 で本体を変えた最後の小タスクの番号を版にし、main の CI が通ったらタグを打つ (デプロイそのものは利用者が決める)。デプロイ後に起動・48 時間経過後の締め (`scripts/collect-deployed.sh --closeout tokyo.sorahost.net:60357 status/tokyo`、判定表 `T43`) を実行し、T44.4 の RSS 削減・T44.5 の IPv6 無駄起動ゼロ・T44.6 の DNS 引き直し削減・T44.7 の裏スレッド CPU と `conn_split.idle` 削減を実測で確かめる。
