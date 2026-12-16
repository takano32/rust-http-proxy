# TASKS.md — 未着手のタスク

`rust-http-proxy` の**まだ着手していないタスクだけ**をここに置く (2026-10-22、T24.13)。入り口は [`TODO.md`](TODO.md) (どの文書・台帳に何があるかの索引)。
台帳の決まり (済んだら移す・番号・版・デプロイまでの進め方) と呼び方は [`docs/ledger.md`](docs/ledger.md) にある (T39.1)。

## いま開いているタスク

### タスク 45 (2026-12-16 に起こした: 0.44.12 締め実測で見つけた裏スレッド CPU・非 UTF-8 入力・DNS 回転ホスト・中継 CPU 指標の改善と、過去履歴・本番実測・コード監査からの全面改善)

T44.99 で `0.44.12` の 60.7 時間実測を締めた結果から起こし、続いて過去の履歴・本番スナップショット・全クレート・道具類の総監査から `T45.4`〜`T45.80` を追加した改善サイクル (12 時間周期運用、2026-12-14 利用者の指示)。`T45.0`〜`T45.3` は実装・検査済みで [`docs/tasks/T45.md`](docs/tasks/T45.md) にあり、`0.45.2` がリリース済み。`T45.4`〜`T45.80` は未着手。

- [ ] **T45.4 `profile-sample` スレッドの `/proc` 読み取り周期・対象削減**
  - 目的: `0.44.12` の 24 時間実測 (`2026-12-16T140451Z-profile_res_60.json`) で `profile-sample` は **9,617.3 ms (全役割 CPU の 10.68%)** を消費する最大要因であり、`read` 標本 86,335 回・`run_delay` 1,238.3 ms が発生している。`last_whole` 判定が外れた秒に全スレッドの `stat` / `schedstat` / `syscall` を読む負荷を下げる。
  - 変更箇所: `crates/metrics-profile/src/profile/sampler.rs`、`crates/metrics-profile/src/profile/procstat.rs`
  - やること: `last_whole` 判定に加え、前回比で CPU 増分が 0 の休眠スレッドは `schedstat` と `syscall` の再読込を省く、または要求数が閾値未満の低負荷帯ではサンプリング間隔を 1 秒から 2〜5 秒へ間引く。
  - 受け入れ基準: 既定プロファイルで同等負荷時に `profile-sample` の CPU が 50% 以上減少し、`conn_split` と `cpu_source: schedstat` の欠損がないこと。
  - 値打ち: 高 (常時バックグラウンド CPU の約 1 割を占める最大消費源を削り、`run_delay` 干渉を抑える)。

- [ ] **T45.5 `history` スレッドの 5 秒周期処理と状態永続化の軽量化**
  - 目的: `0.44.12` の 24 時間実測で `history` は **8,673.0 ms (全役割 CPU の 9.63%)** を消費する第 2 の CPU 消費源で、5 秒ごとに `sweep_rates`・`roll_windows`・`take_sample`・`publish`・`persist` (`state_file.flushes = 3,641`) を毎回走らせている。
  - 変更箇所: `crates/metrics/src/tick.rs`、`crates/metrics-window/src/history.rs`
  - やること: 変化がない 5 秒窓 (要求増分 0 かつ接続数 0) では `hosts.series`・`slo`・`anomaly` の走査と不要な状態フラッシュをスキップし、`update_rates` も接続数 0 の間は省く。
  - 受け入れ基準: 5 秒標本の連続性を保ったまま `history` 役の CPU/標本 を 30% 以上削減し、`state_file.write_errors == 0` を維持すること。
  - 値打ち: 高 (`profile-sample` と合わせた監視系 2 スレッドの基礎消費を大きく下げられる)。

- [ ] **T45.6 `idle-watch` の起床遅延 (`run_delay_us`) と `conn_split.idle` 比率の改善**
  - 目的: `0.44.12` の 24 時間実測で `idle-watch` は CPU **4,206.2 ms (4.67%)** に加え **`run_delay_us` = 4,013.2 ms** (全役割中最大) を記録している。また `conn` 役 53.34 秒のうち `conn_split.idle` が **16.92 秒 (31.72%)** を占め、`/recent` 2,000 件で `parks = 2,622`・`parked_secs = 14,996` に達している。
  - 変更箇所: `crates/server/src/idle.rs`、`crates/workers/src/lib.rs`
  - やること: 短い時間での預け・起こし直しによる `epoll_ctl` / スレッド起床往復を減らすため、預け入れ前の短い猶予またはワーカー返却時の再登録回数を抑え、`idle-watch` の `epoll_wait` 周回あたりの処理を軽量化する。
  - 受け入れ基準: `idle-watch` の `run_delay_us` と `conn_split.idle` の比率を実測で 20% 以上削減し、CONNECT 確立 p50/p95 が悪化しないこと。
  - 値打ち: 高 (0.5 コア制限環境でのスケジューラ待ちを緩和し、同時接続増時のレイテンシ跳ねを抑える)。

- [ ] **T45.7 `idle-watch` (`park`) 周りのミューテックス競合緩和**
  - 目的: `0.44.12` の 24 時間実測 (`profile_res_60.json`) のロック競合は **`park` が 136 回**で最多であり、`stats` (60 回)・`dns` (58 回)・`workers` (27 回) の 2 倍以上発生している。
  - 変更箇所: `crates/server/src/idle.rs`
  - やること: `IdleWatch` 内部の預かり表ロック保持中に実行している `epoll_ctl` や `ConnSlot` 状態更新・期限計算をロック外へ追い出し、クリティカルセクションを最小化する。
  - 受け入れ基準: `/profile` の `locks.park` 競合回数を 24 時間あたり 50% 以上削減し、既存の単体・結合試験が全通過すること。
  - 値打ち: 高 (全ロック中で最大の競合箇所を解消し、`conn` ワーカーと `idle-watch` 間の引き渡し遅延を減らす)。

- [ ] **T45.8 未使用 `trace` リングと過大リングバッファの確保最適化**
  - 目的: `0.44.12` 実測で `memory.rings.total` = 13,132,540 B (12.5 MiB) が RSS 29.5 MiB の約 42% を占める一方、`trace` は **533,000 B** の枠に対し使用 **0 B**、`bursts` は 127,200 B に対し **48,336 B (38.0%)**、`readers` は 44,288 B に対し **173 B (0.39%)** に留まっている。`history` (5.60 MB) と `profile` (5.43 MB) でリングの 83.9% を占める。
  - 変更箇所: `crates/metrics-core/src/metrics/memory.rs`、`crates/metrics-profile/src/profile/rings.rs`、`crates/metrics-core/src/metrics/readers.rs`
  - やること: `trace` の見積もり・確保を `PROXY_TRACE_CLIENT` 有効時のみに限定し、`readers` の上限 (256 行) や `profile` 5 秒解像度 (720 標本) の構造体サイズを見直す。
  - 受け入れ基準: `memory.rings.total` を 1 MiB 以上削減しつつ、`/status` と `/profile` の既存スキーマおよび `rings_used <= rings` の不変条件を維持すること。
  - 値打ち: 中〜高 (cgroup 256 MiB 制限下で非回収メモリに余裕を作り、キャッシュや接続数の増加耐性を高める)。

- [ ] **T45.9 glibc ヒープ断片化 (`heap_free`) と `malloc_trim` 周期の適応化**
  - 目的: `0.44.12` 実測で `memory.heap_used` = 6,299,168 B (6.0 MiB) に対し **`heap_free` = 8,405,472 B (8.0 MiB、ヒープ全体の 57.2% が空き)** となっており、`trim` は 3,600 秒周期で 60 回実行し累計 90.7 MB を返却している (1 回平均 114 us)。
  - 変更箇所: `crates/sysinfo/src/lib.rs`、`crates/metrics/src/tick.rs`
  - やること: `heap_free` が `heap_used` を一定倍率 (例: 1.0 倍または 4 MiB) 超えたときに前倒しで `malloc_trim(0)` を呼ぶ適応的トリムを導入し、空き 8 MiB の滞留を防ぐ。
  - 受け入れ基準: 60 時間稼働相当で `heap_free` の定常残高を 4 MiB 未満に抑え、`trim` による CPU 増加が 0.1% 未満であること。
  - 値打ち: 中 (1 時間周期の解放待ちで滞留している約 8 MiB の匿名 RSS を早期に OS へ返還できる)。

- [ ] **T45.10 `.rust-http-proxy.recent` の書込みドロップ (`dropped = 3,399`) 解消**
  - 目的: `0.44.12` 実測の `state_file.recent` で総書込み `writes = 36,687`・`records = 147,686` に対し **`dropped = 3,399` (約 2.3%)** が発生している (`max_write_us = 315` us)。バースト時や大量エラー時に個票が欠落している。
  - 変更箇所: `crates/metrics-core/src/metrics/records.rs`、`crates/rrd/src/rrd/mod.rs`
  - やること: `recent` 永続化バッファのキュー容量拡大、または `history` スレッドの 5 秒書き出し時のバッチサイズ上限引き上げにより、バースト時のドロップをなくす。
  - 受け入れ基準: バースト再現試験および本番 12 時間運用で `state_file.recent.dropped == 0` を達成すること。
  - 値打ち: 高 (再起動を跨いだ障害調査や `/recent`・`/errors` の追跡における個票の取りこぼしを防ぐ)。

- [ ] **T45.11 DNS キャッシュの長期未使用エントリ (`idle > 24h`) の定期掃除**
  - 目的: `0.44.12` 実測で `dns.entries` = **3,612 件** (上限 4,096 の 88.2%) のうち、**`idle_secs > 3600` が 3,356 件 (92.9%)、`idle_secs > 86400` が 2,331 件 (64.5%)、`refreshes == 0` が 3,133 件 (86.7%)** 残存している。`serve_stale` 窓 (6 時間) を超えた古いエントリが表と `/snapshot` 容量を圧迫している。
  - 変更箇所: `crates/net-dns/src/dns.rs`、`crates/net-dns/src/dns/entry.rs`
  - やること: `serve_stale` 上限 (21,600 秒) + 猶予を過ぎた未使用エントリを定期掃除または新規挿入時に優先回収し、`last_win_v6` 記憶が必要な場合のみ最小限の別記憶または延長上限で扱う。
  - 受け入れ基準: 60 時間稼働相当で表の件数が定常的に 1,000 件以下に収まり、DNS ミス率 (`0.042` 回/接続) や `stale_hits` が悪化しないこと。
  - 値打ち: 高 (スナップショット JSON サイズの削減と、DNS テーブル走査・メモリ使用量の削減を同時に得られる)。

- [ ] **T45.12 `dns-refresh` 用リゾルバタイムアウト分離による解決プール占有防止**
  - 目的: `0.44.12` 実測で `dns.refresh_ms_max` が **10,000.4 ms** に達しており、要求経路と同じ 10 秒の上限まで `dns-resolve` プール (上限 32) の枠を占有するケースがある。`dns.miss_avg_ms` は通算 363.75 ms (直近 14 時間窓では 509.1 ms)、`timeouts = 5` を記録している。
  - 変更箇所: `crates/net-dns/src/dns/pool.rs`、`crates/net-dns/src/dns/warm.rs`
  - やること: 裏の引き直し (`refresh`) は既に古い答えで接続を進められるため、要求経路の 10 秒より短い専用タイムアウト (例: 3〜5 秒) を設定し、遅いリゾルバ応答で `dns-resolve` 枠が長期滞留しないようにする。
  - 受け入れ基準: 遅いリゾルバ模擬試験で `refresh` が 3〜5 秒以内に打ち切られ、要求経路の `resolver_busy` が 0 を維持すること。
  - 値打ち: 中〜高 (リゾルバ遅延時に裏の引き直しが解決プールを圧迫して表の要求が `dns_timeout` になる連鎖を防ぐ)。

- [ ] **T45.13 L2 ディスクキャッシュ `hits_disk = 0` 要因解消と `cache-probe` 維持負荷低減**
  - 目的: `0.44.12` 実測で `cache.disk.entries` = **75 件 (173.65 MiB)** 存在するにもかかわらず **`hits_disk = 0`** (`hits_memory = 174`、`misses = 104`)、`not_stored_rotations = 11` となっている一方、`cache-probe` は 24 時間で **5,232.0 ms (5.81%)** を消費している。
  - 変更箇所: `crates/cache/src/cache/ops.rs`、`crates/cache/src/cache/probe.rs`、`crates/cachedisk/src/disk/mod.rs`
  - やること: L2 に 173 MiB 滞留しながらヒット 0 である理由 (期限切れ未掃除・キー不一致・単一オリジン偏り) を踏まえ、`cache-probe` での期限切れ掃除 (`sweep_expired`) や `disk.enforce()` を `stores` 発生後のみ・または長間隔化し、不要な `not_stored_rotations` 記録を見直す。
  - 受け入れ基準: `cache-probe` の CPU を削減しつつ、期限切れ L2 エントリがディスクに滞留し続けないこと。
  - 値打ち: 中 (173 MiB のディスク占有とバックグラウンド CPU のミスマッチを解消する)。

- [ ] **T45.14 オリジン接続プールヒット率 (`pool_hit_ratio = 0.0943`) の原因切り分けと維持改善**
  - 目的: `0.44.12` 実測で `origin_connections` が **`new = 96`、`reused = 10` (`pool_hit_ratio = 0.0943`)** と低く、同一オリジン (`51.210.112.19:80`) への forward で `connect: 0 ms` と `250 ms` に二極化している。
  - 変更箇所: `crates/origin/src/pool.rs`、`crates/server/src/conn/forward.rs`
  - やること: `Pool::get` で破棄された接続の理由 (アイドル期限切れ・オリジン側 EOF・読み残し) をカウンタで切り分け、現在 `idle_timeout` が短すぎる場合や `sweep()` 未実行時の `put` 挙動を最適化して再利用可能な接続の維持時間を調整する。
  - 受け入れ基準: 同一オリジンへの連続 forward 負荷試験および本番計測で `pool_hit_ratio` を 0.30 以上へ改善し、desync 試験が全通過すること。
  - 値打ち: 中〜高 (RTT 250 ms 級の遠方オリジンに対する TCP 確立待ちを大幅に削減できる)。

- [ ] **T45.15 `connect_negative` の表溢れ (`evicted = 1,184`) 解消と連続タイムアウト指数バックオフ**
  - 目的: `0.44.12` 実測で `connect_negative` は上限 `MAX_ENTRIES = 256` が満杯で **`evicted = 1,184`** が発生し、`opened = 956`・`probes = 810` に対し `recovered = 75` (9.3%) と大半が再失敗しているにもかかわらず毎回 30 秒固定でプローブを通している。`/errors` 500 行のうち `:993` 313 件・`:143` 99 件等、非 Web ポートの `timeout` が 201 件 (各 3,000 ms 待ち) を占める。
  - 変更箇所: `crates/net-conn/src/net/negative.rs`
  - やること: `MAX_ENTRIES` を 256 から 1,024 程度へ引き上げて `evicted` を抑え、プローブ 1 本が連続して `TimedOut` になった場合は断る期間を段階的に延長 (例: 30s → 60s → 120s → 最大 300s) する。
  - 受け入れ基準: `connect_negative.evicted` が定常時に 0 付近まで下がり、連続タイムアウト宛先へのプローブ回数が半減すること (非タイムアウトや成功時は即リセット)。
  - 値打ち: 高 (死んだメールサーバー等への 3 秒待ちによるワーカー・接続枠の無駄遣いを抑える)。

- [ ] **T45.16 IP リテラル宛て `sni_mismatches` の分離と `/hosts` 表溢れ (`hosts_evicted = 7,954`) 抑制**
  - 目的: `0.44.12` 実測で `sni_mismatches = 9,794` のうち IP リテラル宛て CONNECT だけで表上位分に **1,836 件** (`other` 内にさらに 4,462 件) が混入し、本来の domain fronting との区別がつかない。また `/hosts` は上限 1,000 行に対し **`hosts_evicted = 7,954` 回** の追い出しが起き、`other` に 1,044,678 要求が畳まれている。
  - 変更箇所: `crates/tunnel/src/sni.rs`、`crates/metrics-core/src/metrics/host_table.rs`
  - やること: `sni::differs` で `host` が IP リテラルの場合は不一致数へ混ぜず別指標 (または SNI 補完のみ) に分け、`HostTable` の追い出し基準を単なる `last_seen` 最古ではなく要求数 1〜2 回の短命エラー宛先を優先して落とすように改める。
  - 受け入れ基準: IP リテラル宛てが `sni_mismatches` に混入せず、高頻度・既知正常ホストが 1 回限りのスキャン宛先で `/hosts` から追い出されないこと。
  - 値打ち: 高 (本来の SNI 不一致監視の精度向上と、`known_peer_errors`・`/hosts` 差分の信頼性向上に繋がる)。

- [ ] **T45.17 TCP keepalive の待ち受けソケット継承による接続あたり `setsockopt` 削減**
  - 目的: 接続ごとの `setsockopt` 4 回を 0 回にし、接続受け入れのシステムコール数を減らす。
  - 変更箇所: `crates/server/src/lib.rs` (`run_with_listener`, `inherit_on_listener`, `set_client_keepalive`)、`crates/sys/src/sys/sockopt.rs` (`set_keepalive`)
  - やること: 待ち受けソケットへ `SO_KEEPALIVE` / `TCP_KEEPIDLE` / `TCP_KEEPINTVL` / `TCP_KEEPCNT` を継承設定する経路へ移し、`.env` 再読込で値 (または `on`/`off`) が変わったときだけ `inherit_on_listener` と `take_backlog` の後処理で当て直す。Linux カーネルでの `accept()` 継承挙動を単体試験で確かめる。
  - 受け入れ基準: 定常時の新規接続で `set_client_keepalive` の `setsockopt` 4 回が呼ばれないこと、および `.env` 切り替え後にバックログ分を含め反映されること。
  - 値打ち: 中〜高 (高頻度接続時のカーネル境界越えを接続あたり 4 回削減できる)。

- [ ] **T45.18 `refresh::revalidate` の応答解析を `Framing::scan_response_head` へ統一**
  - 目的: 背景再検証経路のヘッダー検証漏れ (重複 `Content-Length`・不正値・101 応答) と `Vec<(String, String)>` のヒープ確保を同時に解消する。
  - 変更箇所: `crates/http/src/http/refresh.rs` (`revalidate`, `read_response_head`)、`crates/msg/src/body/framing.rs`、`crates/msg/src/headers/view.rs`
  - やること: `refresh::revalidate` が使っている `read_response_head` + `Framing::of_response` (`response_pairs` による全行 `String` 複製) を、通常経路と同じ `Framing::scan_response_head` とゼロコピーの `headers::response_lines` / `response_names` ベースへ置き換える。
  - 受け入れ基準: 背景再検証で不正・重複不一致の `Content-Length` や 101 応答をエラーとして安全に破棄し、`response_pairs` による `Vec<(String, String)>` 確保が 0 回になること。
  - 値打ち: 高 (キャッシュ再検証時のスマグリング耐性を通常経路と同等に引き上げつつ、CPU・ヒープ割り当てを削れる)。

- [ ] **T45.19 リクエスト本文 `chunked` 転送における 1 チャンク 3 回 `write` の統合**
  - 目的: `OriginStream` へのチャンク送信時のシステムコール／TLS レコード分割を減らす。
  - 変更箇所: `crates/msg/src/body/reader.rs` (`write_chunk`)、`crates/http/src/http/upstream.rs` (`forward_request_body`)
  - やること: `write_chunk` の 3 回分割 (`write!` / `write_all(data)` / `write_all(b"\r\n")`) がバッファ無しの `OriginStream` に対して 3 回の `sendto` または 3 本の TLS レコードを生んでいる点を、`IoSlice` 3 要素の `write_vectored` (またはスタック整形＋一括書き) で 1 回にまとめる。
  - 受け入れ基準: `forward_request_body` の `Framing::Chunked` 経路で 1 チャンクあたりの `OriginStream` 書き込み回数が 3 回から 1 回になり、既存テストが通ること。
  - 値打ち: 中 (chunked リクエスト本文転送のシステムコール数と TLS レコードオーバーヘッドを 1/3 に抑えられる)。

- [ ] **T45.20 `deliver::splice_body` における先読みバッファの一時 `Vec` 複製排除**
  - 目的: `splice` 前に行っている最大 32 KiB の不要なヒープ確保と `memcpy` を無くす。
  - 変更箇所: `crates/http/src/http/deliver.rs` (`splice_body`)
  - やること: `let prefix = server.buffer()[..buffered].to_vec(); client.write_all(&prefix)?; server.consume(buffered);` を、`client.write_all(&server.buffer()[..buffered])?; server.consume(buffered);` に改める。
  - 受け入れ基準: `splice_body` 内の `to_vec()` が消え、ヘッダーと同パケットに載った先頭本文の書き出しでヒープ確保が発生せず、関連テストが通ること。
  - 値打ち: 中 (素通し応答のたびに最大 32 KiB 発生していた一時割り当てとコピーを数行の変更でゼロにできる)。

- [ ] **T45.21 `httpdate::parse` のゼロアロケーション化**
  - 目的: `Date` / `Expires` / `Last-Modified` / `If-Modified-Since` 解析ごとの最大 3 回のヒープ確保を無くす。
  - 変更箇所: `crates/base/src/httpdate.rs` (`parse`, `civil`, `month`)
  - やること: `tokens: Vec<&str>` を固定長スタック配列 `[&str; 8]` へ、`month()` の `s.to_ascii_lowercase()` を `eq_ignore_ascii_case` 比較へ、RFC 850 分岐の `civil(&year.to_string(), ...)` を `y: i64` 直接渡しへ変更する。
  - 受け入れ基準: `httpdate::parse` 内で `Vec` / `String` のヒープ確保が 0 回であり、IMF-fixdate・RFC 850・asctime および境界年の既存テストがすべて通ること。
  - 値打ち: 中 (キャッシュ鮮度判定や条件付きリクエストのたびに走る日付パーサーの CPU・メモリ負荷を下げられる)。

- [ ] **T45.22 `chunk_size` 先頭空白許容の是正と `frame_line` バッファ使い回し**
  - 目的: RFC 9112 §7.1 (`chunk-size = 1*HEXDIG`) 違反の空白許容を閉じ、チャンク行ごとの `Vec` 確保を無くす。
  - 変更箇所: `crates/msg/src/body/reader.rs` (`BodyReader::frame_line`, `chunk_size`)
  - やること: `chunk_size` の `line.trim()` による先頭空白許容を改め、先頭は即 `1*HEXDIG`・末尾は `;` 拡張または `\r\n` / `\n` のみを受理する。また `BodyReader` に作業用 `Vec<u8>` を 1 本持たせて `frame_line` で再利用する。
  - 受け入れ基準: `" 5\r\n"` や `"\t5\r\n"` のような先頭空白付きチャンクサイズを `InvalidData` で拒否する単体試験が通り、チャンクごとの `frame_line` 確保が初回のみになること。
  - 値打ち: 高 (チャンク境界解釈の食い違いによる smuggling 余地を塞ぎつつ、細かいチャンクの割り当てを削減できる)。

- [ ] **T45.23 `Range` ヘッダーの単位名大文字小文字区別 (`bytes=`) の是正**
  - 目的: RFC 9110 §14.1.2 に従い、大文字・混在表記の `Range: Bytes=0-10` を正しく 206 部分応答として扱う。
  - 変更箇所: `crates/msg/src/body/range.rs` (`parse_range`)
  - やること: `header.trim().strip_prefix("bytes=")` を大文字小文字を区別しない接頭辞一致 (`=` で分割して左辺を `eq_ignore_ascii_case("bytes")` で判定) に変更する。
  - 受け入れ基準: `Range: Bytes=0-9` や `Range: BYTES=-5` が `RangeSpec::Bytes` として解釈される単体試験が通ること。
  - 値打ち: 低〜中 (仕様準拠でありながら `RangeSpec::Ignore` へ落ちていたクライアントの帯域浪費を防げる)。

- [ ] **T45.24 `response::write_response_lines` の `obs-fold` 畳み込みにおける `Vec` 確保と `splice` 排除**
  - 目的: 複数行に折り返された応答ヘッダー処理での毎行ヒープ確保と配列シフトを無くす。
  - 変更箇所: `crates/msg/src/headers/response.rs` (`write_response_lines`)
  - やること: `fold_at` が設定されているとき `pos` は常に直前に書き出した `\r\n` の直前 (`out.len() - 2`) を指すため、`Vec::with_capacity` と `out.splice(pos..pos, piece)` を使わず、`out.truncate(pos)` してから `b' '`・`clean.as_bytes()`・`b"\r\n"` を末尾へ追記する形に書き換える。
  - 受け入れ基準: `obs-fold` 継続行 (複数行連続含む) を畳む際に中間 `Vec` 確保が発生せず、出力バイト列が従来と完全一致すること。
  - 値打ち: 中 (折り返しヘッダーを含む応答で不要なメモリ確保と `splice` コストをなくし、コードも簡潔になる)。

- [ ] **T45.25 `Max-Forwards: 0` 応答のエラー処理・ログ・統計補完と `format!` 削減**
  - 目的: `Max-Forwards: 0` で自前応答を返したときに書き込みエラーが握りつぶされず、アクセスログと統計も欠落しないようにする。
  - 変更箇所: `crates/http/src/http/mod.rs` (`forward`)、`crates/http/src/http/respond.rs` (`write_max_forwards_zero`)
  - やること: `let _ = write_max_forwards_zero(...)` を `?` 伝播に改め、応答成功時にはアクセスログ (`access`) と `metrics` への計上を行う。あわせて `write_max_forwards_zero` 内の応答先頭組み立てを `format!` からスタックバッファ書き込みへ切り替える。
  - 受け入れ基準: `Max-Forwards: 0` の `OPTIONS`/`TRACE` 応答時にアクセスログ 1 行と接続統計が残り、書き込み失敗時にエラーが伝播すること。
  - 値打ち: 中 (観測性の穴とエラー握りつぶしを同時に塞げる)。

- [ ] **T45.26 `signal::install` 自己パイプへの `O_CLOEXEC` 付与とスレッド起動失敗時 FD リーク修正**
  - 目的: シグナル用自己パイプの FD 漏洩と、スレッド起動失敗時のリソースリークを防ぐ。
  - 変更箇所: `crates/sys/src/signal.rs` (`install`)
  - やること: `imp::pipe(fds.as_mut_ptr())` を `pipe2(fds.as_mut_ptr(), O_CLOEXEC)` (または同等の `CLOEXEC` 付与) に改め、`shutdown` スレッドの `spawn` が失敗した分岐で `fds[0]` と `fds[1]` を確実に `close` する。
  - 受け入れ基準: 生成された自己パイプの両端に `FD_CLOEXEC` が立っており、`spawn` 失敗時に両 FD が閉じられ `PIPE_WR` が `-1` に戻ること。
  - 値打ち: 低〜中 (スレッド上限逼迫時にも FD を漏らさず安全に終了経路を保てる)。

- [ ] **T45.27 `not_modified::merge_not_modified` の二重走査・$O(N \times M)$ 照合改善**
  - 目的: 304 再検証ヘッダーのマージ時に毎回 `fresh` を線形走査し直す非効率を解消する。
  - 変更箇所: `crates/msg/src/headers/not_modified.rs` (`merge_not_modified`)
  - やること: `stored` の各行ごとに `response_lines(&fresh)` を先頭から全走査するのをやめ、`fresh` のヘッダーを 1 回だけ走査してスタック配列／小規模スライスへ集約し、UTF-8 再検証と行分割の反復をなくす。
  - 受け入れ基準: ヘッダー数の多い 304 応答でも `response_lines(&fresh)` の走査が定数回で済み、既存の `merge_not_modified` 試験がすべて通ること。
  - 値打ち: 中 (キャッシュ再検証のホットパスでヘッダー数増加に対する二次時間劣化を防げる)。

- [ ] **T45.28 `tunnel::open::fail` の重複 `elapsed()` 削減と `connect://` キー生成ゼロ確保化**
  - 目的: CONNECT 失敗時・終了時の不要な `clock_gettime` 4 回呼び出しと文字列 `format!` / `to_string()` を無くす。
  - 変更箇所: `crates/tunnel/src/tunnel/open.rs` (`fail`)、`crates/tunnel/src/tunnel/report.rs` (`record_stats`)
  - やること: `open::fail` 内で 4 回呼ばれている `a.started.elapsed()` を冒頭で 1 回だけ読んで使い回し、`&code.to_string()` をスタック上の 10 進変換へ置き換える。さらに `connect://{}` の組み立てを短い通常ケースではスタック配列上で行えるヘルパーへ寄せる。
  - 受け入れ基準: `open::fail` 内の `elapsed()` 呼び出しが 1 回になり、統計・個票・アクセスログが同一の経過時間を使い、`code.to_string()` のヒープ確保が消えること。
  - 値打ち: 中 (トンネルの通常終了・エラー終了経路でのシステムコールと小さなヒープ確保をまとめて削れる)。

- [ ] **T45.29 `upstream::request_head` の `format!` 連鎖排除と事前容量確保**
  - 目的: 背景再検証 (`refresh`) 等で使われる要求先頭組み立てでの複数回 `String` / `Vec` 再確保を無くす。
  - 変更箇所: `crates/http/src/http/upstream.rs` (`request_head`)
  - やること: `format!("{} {} HTTP/1.1\r\n", ...)` と `format!("Host: {}\r\n", ...)` による 2 回の `String` 確保をやめ、同じファイル内の `build_request_head` と同様に全要素の長さ合計から `Vec::with_capacity` を計算し、`extend_from_slice` のみで直接書き込む。
  - 受け入れ基準: `request_head` 内で `format!` による中間 `String` 確保が 0 回になり、既存試験が通ること。
  - 値打ち: 低〜中 (背景再検証のリクエスト組み立てで不要なメモリ確保をなくせる)。

- [ ] **T45.30 `workers::worker_loop_with` タイムアウト終了時の `inner.idle` 死んだ `Sender` 回収改善**
  - 目的: ワーカータイムアウト終了時に `Workers::inner.idle` へ死んだ `Sender<Job>` が溜まり続けるのを防ぐ。
  - 変更箇所: `crates/workers/src/workers.rs` (`worker_loop_with`)
  - やること: `rx.recv_timeout(idle_timeout)` でタイムアウト／チャネル断により抜ける際、`inner.idle` 内の死んだ口を掃除するか自 `tx` を識別して取り除くことで、アイドル増減を繰り返した際の無効エントリ滞留と再試行ループを抑える。
  - 受け入れ基準: `idle_timeout` でワーカーが終了した直後に `inner.idle` に無効な `Sender` が残らないこと。
  - 値打ち: 中 (トラフィックの波でワーカーの生成・タイムアウト消滅が繰り返されても、次の新規接続が死んだワーカーを引く無駄な再試行を無くせる)。

- [ ] **T45.31 `pool::is_busy` 時の DNS ミス誤計上除外と `store_late` の状態不整合解消**
  - 目的: 解決上限 (`busy`) で `getaddrinfo` を実行しなかった回がグローバルのミス統計・解決時間に混入する不整合と、遅延完了 (`store_late`) 時に `unchanged_streak` や `changes` が更新されない問題を直す。
  - 変更箇所: `crates/net-dns/src/dns/lookup.rs` (`resolve_host_marked`, `store_answer`)、`crates/net-dns/src/dns/pool.rs` (`store_late`)
  - やること: `resolve_host_marked` で `pool::is_busy` 時は `MISSES`・`miss_kind`・`RESOLVE_US_SUM` への加算をスキップする。`store_late` でも `lowercase_host` を使って不要な確保をなくし、`addrs_changed` の判定・`CHANGES` / `slot.changes`・`unchanged_streak`・`refreshing = false` を `store_answer` と揃える。
  - 受け入れ基準: `busy` 返却時に `MISSES` 等が増えないこと、および `store_late` 実行後に `changes` と `unchanged_streak` が正しく更新される単体試験が通ること。
  - 値打ち: 中〜高 (`/status` の `dns.misses` 整合性と、遅延応答時の TTL バックオフ状態の正確性を保てる)。

- [ ] **T45.32 `relookup_sync` への `join_flight` 統合と `is_busy` / 失敗時の表更新是正**
  - 目的: serve-stale の古い答えが繋がらない宛先へ複数スレッドが同時に接続した際、同じホストの同期 `getaddrinfo` が多重発行されるのを防ぎ、引き直し失敗時の扱いを通常経路と揃える。
  - 変更箇所: `crates/net-dns/src/dns/lookup.rs` (`relookup_after_stale`, `relookup_sync`)
  - やること: `relookup_sync` 内で `join_flight` / `wait_flight` を通して同時引き直しを 1 本に束ね、`pool::is_busy` 時はミス統計を増やさず、通常の解決失敗時は `e.failed_at` を更新する。
  - 受け入れ基準: 同一ホストへの同時 `relookup_after_stale` で `system_resolve` が 1 回しか呼ばれない単体試験が通り、`busy` / 失敗時の挙動が正しいこと。
  - 値打ち: 中〜高 (オリジン障害とキャッシュ期限切れが重なった際の DNS リゾルバへのスパイク負荷を抑えられる)。

- [ ] **T45.33 `Negative` 接続拒否表の期限切れ掃除・宛先キー小文字統一・502/504 整理**
  - 目的: `Negative` に 1 度でもタイムアウトエントリが入ると期限切れ後も `self.len` が 0 に戻らず全接続で `admit_slow` (`Mutex`) を踏み続ける問題と、`T36.8` からの持ち越しである大文字小文字区別およびタイムアウト時 (502) とスキップ時 (504) の不統一を解消する。
  - 変更箇所: `crates/net-conn/src/net/negative.rs` (`Negative::admit_slow`, `Negative::strike`, 新設 `Negative::sweep`)、`crates/net-conn/src/net.rs`、`crates/server/src/conn/connect.rs`、`crates/http/src/http/upstream.rs`
  - やること: `Negative` のキー参照・登録時にホスト部を ASCII 小文字正規化し、`Negative::sweep(&self, now: Instant)` を追加して期限切れエントリを定期 `tick` で掃除する。あわせて同一宛先へのタイムアウトとスキップで 502 / 504 が混ざる扱いを仕様として整理する。
  - 受け入れ基準: 掃除後に `entries == 0` となり高速ロックレスパスへ戻ること、大文字小文字同一視の単体試験と `tests/connect_negative_test.rs` が通ること。
  - 値打ち: 高 (一過性タイムアウト後に通常接続経路がロックレス状態へ復帰し、負キャッシュすり抜けも防げる)。

- [ ] **T45.34 Happy Eyeballs `Race::launch` の `thread::Builder` 化 (256 KiB スタック・`spawn` 失敗耐性)**
  - 目的: Happy Eyeballs の試行スレッドが OS 既定の 2〜8 MiB スタックを予約することによる仮想メモリ消費と、`thread::spawn` 失敗時のプロセスパニックを防ぐ。
  - 変更箇所: `crates/net-conn/src/net/happy_eyeballs.rs` (`Race::launch`, `Race::run`)
  - やること: `thread::spawn` を `thread::Builder::new().name("he-connect".into()).stack_size(256 * 1024).spawn(...)` に置き換え、`spawn` が `Err(e)` を返したときはパニックせず `self.last_err = Some(e)` として次の候補または終了判定へ進める。
  - 受け入れ基準: スレッド起動失敗を模擬した場合でもパニックせずエラーまたは別候補の結果を返し、既存 `race_tests` / `ipv6_tests` が通ること。
  - 値打ち: 中 (高並列接続時の仮想アドレス空間の膨張と資源逼迫時のクラッシュリスクを排除できる)。

- [ ] **T45.35 `connect_resolved` における IPv6 無効設定 (`PROXY_IPV6=off`) の遵守**
  - 目的: `connect_with` 経路では `PROXY_IPV6=off` 時に IPv6 候補が除外される一方、解決済みアドレスを受ける `connect_resolved` は `usable_family` を通さず IPv6 へ接続試行してしまう不整合を直す。
  - 変更箇所: `crates/net-conn/src/net/connect.rs` (`connect_resolved`)
  - やること: `connect_resolved` の先頭で `usable_family(addrs, ipv6_enabled())` を通し、IPv6 無効時は IPv4 候補のみを残し、IPv4 候補が無ければ `NotFound` エラーを返す。
  - 受け入れ基準: `ipv6_enabled() == false` 状態で `connect_resolved` に IPv6・IPv4 混在候補を渡すと IPv4 のみ試行され、IPv6 のみならエラーになる単体試験が通ること。
  - 値打ち: 中 (IPv6 無効環境における `connect_resolved` 経由の不要な接続失敗と遅延をなくせる)。

- [ ] **T45.36 `origin::Pool::sweep` の先頭切り出し (`pop_front`) 化による $O(\text{期限切れ数})$ 掃除**
  - 目的: `Pool` は LIFO 運用で `since` が古い順に先頭 (`front`) から並んでいるにもかかわらず、`sweep()` が全要素を走査して中間の `VecDeque::remove(i)` を呼んでいる非効率を解消する。
  - 変更箇所: `crates/origin/src/pool.rs` (`Pool::sweep`)
  - やること: `while let Some(front) = q.front()` で先頭の経過時間を確認し、期限切れなら `q.pop_front()` して `expired` に積み、期限内の要素に到達した時点で即座にループを抜ける。
  - 受け入れ基準: 先頭側のみが期限切れ・後続が期限内のキューに対して `sweep` が正しく期限切れ分だけを削除し、`idle_count()` と `actual_idle_count()` が一致する単体試験が通ること。
  - 値打ち: 中 (`Pool::idle` の `Mutex` 保持時間を短縮し、ホスト数・プール本数が増えた際の定期掃除コストを下げる)。

- [ ] **T45.37 `check_authority` の IPv6 リテラル厳密検証とポート 0 の拒否**
  - 目的: `[:::1]` のような不正な IPv6 リテラルや `example.com:0` のようなポート 0 の要求が構文検査を通過し、下流の DNS 解決・接続まで進んでしまう問題を塞ぐ。
  - 変更箇所: `crates/origin/src/request/authority.rs` (`check_authority`, `check_authority_slow`)
  - やること: 括弧付き `[...]` および括弧なし IPv6 リテラルの判定で `std::net::Ipv6Addr` によるパース成功を必須にし、速い道・遅い道の双方でポート番号 `0` を `invalid port in request target` (`InvalidInput`) として拒否する。
  - 受け入れ基準: `[:::1]`・`[::1::2]`・`example.com:0` が `InvalidInput` で拒否され、`[::1]:443`・`[2001:db8::1]`・`example.com:80` が通る単体試験が通ること。
  - 値打ち: 中 (不正なターゲットに対する無駄な名前解決・ソケット接続を減らし、RFC 準拠の 400 応答を返せる)。

- [ ] **T45.38 `RequestHeaders::note` の `Cache-Control` / `Pragma` 処理におけるゼロ確保化**
  - 目的: `Cache-Control` や `Pragma` ヘッダーを含むすべてのリクエストで、`v_trim.to_ascii_lowercase()` による一時 `String` のヒープ確保が発生している点を解消する。
  - 変更箇所: `crates/origin/src/request/headers.rs` (`RequestHeaders::note`)
  - やること: `v_trim` に ASCII 大文字が含まれない場合はそのまま `self.cache_control.push_str(v_trim)` し、含まれる場合のみ `self.cache_control.reserve(v_trim.len())` のうえバイト単位で小文字化して追記する。
  - 受け入れ基準: 既存の `RequestHeaders` 関連試験がすべて通り、小文字の `Cache-Control` 値で余分な中間 `String` 確保を行わないこと。
  - 値打ち: 中 (熱いリクエスト解析経路のヒープ確保回数を削減できる)。

- [ ] **T45.39 `tls`: OpenSSL アイドルバッファ解放 (`SSL_MODE_RELEASE_BUFFERS`) と `WANT_READ`/`WANT_WRITE` 対応**
  - 目的: 接続プールに保持された HTTPS アイドル接続 1 本あたり約 34 KiB の OpenSSL 内部バッファが解放されずに残る問題と、`SSL_ERROR_WANT_READ` / `WANT_WRITE` が汎用エラーになる問題を解消する。
  - 変更箇所: `crates/tls/src/tls/api.rs`、`crates/tls/src/tls.rs` (`TlsClient::open`)、`crates/tls/src/tls/stream.rs` (`TlsStream::map_error`, `describe_error`)
  - やること: `TlsClient::open` で `SSL_CTX_ctrl(ctx, SSL_CTRL_MODE, SSL_MODE_RELEASE_BUFFERS | SSL_MODE_AUTO_RETRY, null)` を呼び、`map_error` で `SSL_ERROR_WANT_READ` / `SSL_ERROR_WANT_WRITE` を `io::ErrorKind::WouldBlock` に変換する。
  - 受け入れ基準: `TlsClient` の初期化と通信の既存試験が通り、`SSL_ERROR_WANT_READ`/`WANT_WRITE` が `WouldBlock` として扱われる単体試験が通ること。
  - 値打ち: 中〜高 (HTTPS 接続プールを多数保持する運用での RSS メモリを大幅に抑え、TLS 通信エラー時の診断性と再試行性を高められる)。

- [ ] **T45.40 `tls`: `Api::load` の `OnceLock` キャッシュ化による多重 `dlopen`・`Box::leak` 防止**
  - 目的: `TlsClient::load` や `deferred` から `TlsClient::open` が複数回呼ばれた際に、毎回 `dlopen` / `dlsym` と `Box::leak(Box::new(api))` が走るのを防ぐ。
  - 変更箇所: `crates/tls/src/tls/api.rs` (`Api::load` / `Api::get`)、`crates/tls/src/tls.rs` (`TlsClient::open`)
  - やること: `static API: OnceLock<Option<Api>> = OnceLock::new();` を用意し、`Api::get() -> Option<&'static Api>` 経由でプロセスにつき 1 回だけ `dlopen` / `dlsym` を実行するように変更する。
  - 受け入れ基準: `TlsClient::load` を複数回呼んでも `Api` の初期化が 1 回しか走らず、既存の `tls` クレート試験がすべて通ること。
  - 値打ち: 低〜中 (`Box::leak` によるメモリリークと複数クライアント生成時のシンボル解決コストをなくせる)。

- [ ] **T45.41 `blocklist`: `check()` の二重ロック・文字列確保解消と `parse()` の行ごと `Vec` 廃止**
  - 目的: ブロックリスト有効時に全リクエストが通る `check()` で `SET.read_locked()` を 2 回取り毎回 `String` を確保している点と、数十万行のリストを解析する `parse()` で行ごとに `Vec<&str>` を確保している点を改善する。
  - 変更箇所: `crates/blocklist/src/blocklist/mod.rs` (`check`)、`crates/blocklist/src/blocklist/overrides.rs` (`is_empty`)、`crates/blocklist/src/blocklist/parse.rs` (`parse`)
  - やること: `check()` で `SET.read_locked()` を 1 回だけ取得し `host` の末尾 `.` 除去と小文字化を `Cow<'_, str>` にし、`overrides` の空判定用に `AtomicUsize` 長さを保持して上書き 0 件時の `RwLock` 取得を省く。`parse()` の `hosts: Vec<&str>` 構築もイテレータ処理へ書き換える。
  - 受け入れ基準: 既存のブロックリスト・オーバーライド・パースの単体試験がすべて通り、小文字ホストの `check` で中間 `String` 確保が起きないこと。
  - 値打ち: 中 (ブロックリスト有効時のリクエストあたり遅延・ヒープ確保とリスト再構築負荷を削減できる)。

- [ ] **T45.42 `blocklist`: `fetch()` のリダイレクト検証・上限超過検知と原子的ファイル保存**
  - 目的: `fetch()` がリダイレクト先のスキームやローカル宛てを検証せず、64 MiB 超過時に不完全なリストを正常扱いしてしまい、`std::fs::write` でキャッシュファイルを直接上書きして破損リスクがある点を直す。
  - 変更箇所: `crates/blocklist/src/blocklist/fetch.rs` (`fetch`)、`crates/blocklist/src/blocklist/mod.rs` (`load_url`)
  - やること: リダイレクト先 URL のスキーム (`http://` / `https://`) を検証し、非 `/` 相対パスやローカル/私設 IP 宛てへのリダイレクトを拒否する。`take((MAX_DOWNLOAD + 1) as u64)` で読み `body.len() > MAX_DOWNLOAD` ならエラーを返し、`load_url` の保存を一時ファイル＋`fs::rename` にする。
  - 受け入れ基準: 不正スキームやローカル宛てリダイレクトの拒否、64 MiB 超でのエラー、原子的保存の単体試験が通ること。
  - 値打ち: 中〜高 (外部 URL からのブロックリスト取得に伴う SSRF リスクと不完全リスト適用・ファイル破損を防げる)。

- [ ] **T45.43 `net`・`config`: `AclConfig::is_allowed` のゼロ確保化と `ClientAcl`/`PortSet` 不正項目の `EnvProblems` 通知**
  - 目的: `PROXY_ALLOW_HOSTS`/`DENY_HOSTS` 有効時に `is_allowed` が毎回 `to_ascii_lowercase()` で `String` を確保している点と、`PROXY_ALLOW_CLIENTS` / `PROXY_CONNECT_PORTS` の書き損じがサイレントに無視され `EnvProblems` に出ない点を解消する。
  - 変更箇所: `crates/net/src/acl.rs` (`AclConfig::is_allowed`, `eq_lowered`)、`crates/net/src/acl/clients.rs`、`crates/net/src/acl/ports.rs`、`crates/config/src/config/from_env.rs` (`read_access`)
  - やること: `AclConfig::is_allowed` の `to_ascii_lowercase()` を外し `match_pattern` / `eq_lowered` 側でバイト単位の小文字化比較を行う。`ClientAcl` / `PortSet` に無効項目を返す補助関数を追加し、`Config::from_env` で `bad.note(...)` と `WARN` を記録する。
  - 受け入れ基準: 大文字小文字混在ホストで確保ゼロのまま `is_allowed` が一致すること、不正 CIDR やポート範囲を書いたときに `EnvProblems::invalid` へ載りつつ有効項目が生きること。
  - 値打ち: 中 (ACL 有効時の遅延削減と、運用者の設定ミスを `--check` や `/status` で即座に検知可能にする)。

- [ ] **T45.44 `config`・`reload`: `PROXY_HEADER_TIMEOUT_SECS` 検証漏れと `restart_required` / `merge_dns` 不整合解消**
  - 目的: `from_env.rs` で `PROXY_HEADER_TIMEOUT_SECS` だけ不正値が黙殺されている不整合、`restart_required` に `PROXY_ORIGIN_POOL_TOTAL` が抜けている漏れ、`PROXY_DNS_TTL_SECS` 変更時に `dns::clear()` で全ホストの `last_win_v6` まで消去してしまう過剰リセットを直す。
  - 変更箇所: `crates/config/src/config/from_env.rs` (`read_timeouts`)、`crates/reload/src/reload/merge.rs` (`merge_dns`, `restart_required`)
  - やること: `read_timeouts` の `PROXY_HEADER_TIMEOUT_SECS` を `bad.num::<u64>` に統一し、`restart_required` に `fresh.pool_total != boot.pool_total` を追加し、`merge_dns` では `fresh.dns_ttl.is_zero()` のときだけ `dns::clear()` を呼ぶ。
  - 受け入れ基準: `PROXY_HEADER_TIMEOUT_SECS=abc` で `EnvProblems` に記録されること、`PROXY_ORIGIN_POOL_TOTAL` 変更で `restart_required` に含まれること、TTL 変更時に `last_win_v6` が消えないことの単体試験が通ること。
  - 値打ち: 中 (設定エラーの見逃しと再起動要否の誤判定を防ぎ、DNS TTL 調整時の Happy Eyeballs 学習やり直しをなくせる)。

- [ ] **T45.45 `revalidated_policy` における 304 ヘッダー名の大小文字無視比較への統一**
  - 目的: 304 再検証応答に大文字を含むヘッダー名 (`"Cache-Control"` 等) が渡された際、保存済みの古い鮮度ヘッダーが誤って補完されるバグを防ぐ。
  - 変更箇所: `crates/freshness/src/freshness/policy.rs` (`revalidated_policy`)、`crates/freshness/src/freshness/tests.rs`
  - やること: `revalidated_policy` 内の `has` クロージャの比較 `k == name` を `k.eq_ignore_ascii_case(name)` に改め、大小文字混在の 304 ヘッダーでも古い鮮度が混入しない単体試験を追加する。
  - 受け入れ基準: `"Cache-Control: max-age=600"` を含む 304 応答に対し、保存済みの `"max-age=1"` が引き継がれず新しい TTL 600 秒が選ばれること。
  - 値打ち: 高 (304 再検証による延命の正確性を保ち、意図しない早期失効を防ぐ)。

- [ ] **T45.46 可変プローブ間隔に追従する `cache-probe` と `Margin` の時間ベース周期判定**
  - 目的: アイドル時のプローブ間隔延長 (5 秒 → 30 秒) に伴い、ティック回数基準の掃除・他者使用量計測・圧迫バックオフ・マージン減衰が実時間より 6 倍間延びする不整合を解消する。
  - 変更箇所: `crates/cache/src/cache/probe.rs` (`probe_tick_inner`, `others_due`, `others_due_at`, `refresh_other_disk_usage`)、`crates/capacity/src/margin.rs` (`Margin::with_interval`, `observe`, `on_pressure`, `on_calm`)
  - やること: `SWEEP_INTERVAL_SECS`・`PRESSURE_BACKOFF_SECS`・`OTHERS_INTERVAL_SECS`・`OTHERS_SLOW_SECS` の判定を `self.now()` (epoch 秒) 基準に改め、`Margin` も実経過秒数で窓・減衰・エスカレーションを評価するよう更新する。
  - 受け入れ基準: プローブ間隔が 5 秒から 30 秒に変化しても、期限切れ掃除が約 30 秒ごと、圧迫バックオフが約 60 秒間、他者走査が 60 秒 / 600 秒ごとに実行されること。
  - 値打ち: 高 (アイドル時の省 CPU 動作と、資源変動・メモリ圧迫への即応性を両立できる)。

- [ ] **T45.47 `StoreSink::finish` における `shrink_to_fit` 用二重予約の緩和**
  - 目的: 不定長 (chunked) レスポンス確定時に `buf.capacity() > buf.len()` であるだけで `buf.len()` 分の追加 `inflight` 予約が走り、L1 予算の半分超のオブジェクトが確定直前に破棄される問題をなくす。
  - 変更箇所: `crates/cache/src/cache/sink.rs` (`StoreSink::finish`)、`crates/cachemem/src/memory.rs` (`MemTier::reserve_inflight`)
  - やること: 余剰容量が一定の割合またはバイト数未満なら `shrink_to_fit` をスキップし、縮小が必要な場合も `capacity` 上限による即失敗を避ける予約・解放手順へ見直す。
  - 受け入れ基準: L1 予算 100 MiB の状態で 60 MiB の chunked レスポンスを `StoreSink` 経由で保存したとき、確定時に破棄されず L1 に保持されること。
  - 値打ち: 中 (大きな chunked 応答の L1 収容率を上げ、受信済みデータの無駄な破棄を防ぐ)。

- [ ] **T45.48 `Cache::invalidate` における `HEAD` キーおよびバリアントの確実な無効化**
  - 目的: `POST` / `PUT` / `DELETE` 等の成功時に `GET` だけでなく `HEAD` のキャッシュエントリも確実に削除し、古い応答の配信を防ぐ。
  - 変更箇所: `crates/cache/src/cache/ops.rs` (`Cache::invalidate`, `Cache::remember_variant`)
  - やること: `invalidate` で `cache_key("GET", url)` に加えて `cache_key("HEAD", url)` および `HEAD` 用バリアントも対象に含めてメモリ・ディスク両層から削除する。
  - 受け入れ基準: 同一 URL に `GET` と `HEAD` の両方が保存された状態で `invalidate` を呼ぶと、両方のエントリが 0 件になること。
  - 値打ち: 中〜高 (RFC 9111 のキャッシュ無効化要件を満たし、更新後の `HEAD` リクエストで古いメタデータを返す不整合をなくす)。

- [ ] **T45.49 `DiskProbe` 状態ファイルのアトミック保存と再学習時の下限保護**
  - 目的: 状態ファイル保存中の強制終了 (SIGTERM / ENOSPC) によるファイル破損と、7 日後の再学習開始時に `confirmed` が 512 MiB に戻って既存キャッシュが大量追い出しされる問題を解消する。
  - 変更箇所: `crates/diskprobe/src/diskprobe.rs` (`DiskProbe::save`)、`crates/diskprobe/src/diskprobe/state.rs` (`learn`)
  - やること: `DiskProbe::save` を一時ファイル書き込み＋`fs::rename` のアトミック置換に改め、`learn` で `RELEARN_SECS` 経過後に再学習する際は前回の `learned` 値を `confirmed` 側の起点として引き継ぐ。
  - 受け入れ基準: 保存途中の失敗で既存状態ファイルが壊れず、7 日経過後の再学習開始時にも既存の学習済み容量分のキャッシュが即座に追い出されないこと。
  - 値打ち: 中〜高 (強制終了耐性を高め、週次再学習に伴うキャッシュ消失スパイクを防ぐ)。

- [ ] **T45.50 `accept_encoding_variant` の `q=0` パラメータ解析強化**
  - 目的: `q=0` 判定が大文字 `Q=` や空白付き `q = 0` を見落とすことで不要なバリアントが生成されるのを防ぐ。
  - 変更箇所: `crates/freshness/src/freshness/directives.rs` (`accept_encoding_variant`)、`crates/freshness/src/freshness/tests.rs`
  - やること: パラメータ分割後に `=` で区切ってキーを `eq_ignore_ascii_case("q")` で判定し、値の前後の空白を落として数値比較する。
  - 受け入れ基準: `"gzip, br; Q = 0"` が `"gzip"` に正規化され、既存の正規化試験がすべて通ること。
  - 値打ち: 低〜中 (クライアントのヘッダー表記揺れによるキャッシュキー分裂と重複保存を抑える)。

- [ ] **T45.51 `etag_list_matches` の引用符付きカンマ対応とゼロアロケーション化**
  - 目的: ETag 値内にカンマを含む場合に `split(',')` で誤分割されるバグを直し、判定ごとの不要な `String` ヒープ確保をなくす。
  - 変更箇所: `crates/freshness/src/freshness/cached_head.rs` (`etag_list_matches`)、`crates/freshness/src/freshness/tests.rs`
  - やること: ダブルクォート内のカンマを区切りとみなさないスキャナを実装し、`W/` 除去を `strip_prefix("W/")` によるスライス比較へ置き換える。
  - 受け入れ基準: `ETag: "a,b"` に対する `If-None-Match: "x", "a,b"` が正しく一致し、ヒープ確保なしで判定できること。
  - 値打ち: 中 (条件付きリクエストの 304 応答の正確性を向上させつつ、ホットパスのメモリ確保を減らす)。

- [ ] **T45.52 `cachekey::format::read_header` の過剰先読みと二度読み解消**
  - 目的: SHPC2 ヘッダー読み込み時に毎回最大 16 KiB まで `read_to_end` してから先頭付近へシークで巻き戻す無駄をなくし、`Vec` 再確保と余分な `read` を減らす。
  - 変更箇所: `crates/cachekey/src/format.rs` (`read_header`)
  - やること: まず小さな固定バッファ (例: 512 バイト) で読んで 3 行の終端を探し、収まらない長い URL のときだけ `HEADER_MAX` まで追加読み込みする。
  - 受け入れ基準: ヘッダーが 512 バイト未満のエントリで `read_header` の `read` 呼び出しが 1 回・不要な `Vec` 拡張なしで完了し、ペイロード先頭へ正しく位置づけられること。
  - 値打ち: 中 (ディスクキャッシュヒット時および起動スキャン時の読み込みオーバーヘッドを削減する)。

- [ ] **T45.53 `Cache::open_disk_hit`〜`DiskTier::open` 間のインデックスロック重複解消**
  - 目的: L2 キャッシュヒット 1 回あたりに `disk.index` の `Mutex` を 3 回 (`lookup` → `open` 内 `lookup` → `touch`) 取得している重複を統合する。
  - 変更箇所: `crates/cachedisk/src/disk/mod.rs` (`DiskTier::open`)、`crates/cache/src/cache/ops.rs` (`Cache::open_disk_hit`, `Cache::get_from_disk`)
  - やること: `DiskTier` に期限切れ判定を含めてメタ情報を返すオープン関数を用意し、`open_disk_hit` からの重複 `lookup` 呼び出しをなくす。
  - 受け入れ基準: L2 ヒット 1 回あたりの `disk.index` ロック取得回数が減り、既存の L2 ヒット・失効・削除試験がすべて通ること。
  - 値打ち: 中 (高並列アクセス時の L2 読み出しにおける `Mutex` 競合を緩和する)。

- [ ] **T45.54 `Cache::prune_variants` におけるバッチ存在確認によるロック競合緩和**
  - 目的: バリアント表の掃除時に登録済みキーごとに L1/L2 の `Mutex` を数千〜数万回個別にロックし直すことによる他スレッドのブロックを解消する。
  - 変更箇所: `crates/cachemem/src/memory.rs`、`crates/cachedisk/src/disk/mod.rs`、`crates/cache/src/cache/ops.rs` (`Cache::prune_variants`)
  - やること: `MemTier` と `DiskTier` にキー群を受け取り 1 回のロック内で存在確認を行うバッチメソッドを追加し、`prune_variants` から呼ぶ。
  - 受け入れ基準: 4,096 件以上のバリアント掃除でも L1・L2 のロック取得が各 1 回で完了し、残存エントリの判定結果が従来と同一であること。
  - 値打ち: 中 (多数の URL を扱う環境での定期掃除によるリクエスト遅延スパイクを防ぐ)。

- [ ] **T45.55 `disk_budget_for` のクォータ側と実ファイルシステム側マージンの分離**
  - 目的: `DiskQuota::Fixed` モードで実ファイルシステム空きを併用チェックする際、クォータ内の他者使用量から算出した変動幅・バックオフを実ファイルシステム側の計算にも流用している不整合を直す。
  - 変更箇所: `crates/cache/src/cache/probe.rs` (`disk_budget_for`, `decide_probed_disk`)
  - やること: クォータ側の動的マージンと実ファイルシステム側の安全床 (`floor_for`) を分離し、`real` 側へ不要な変動幅・バックオフを乗せない計算に改める。
  - 受け入れ基準: クォータ内の他者変動が大きいときに実ファイルシステム予算が二重に縮小されず、実ファイルシステム空き不足時には安全床が確実に効くこと。
  - 値打ち: 中 (コンテナ環境でのディスク予算の過剰縮退による不要な追い出しを防ぎ、割り当て容量を有効活用する)。

- [ ] **T45.56 `DiskTier::scan_shard` における `max_entries` 到達時の無条件削除の回避**
  - 目的: 起動時スキャンで `PROXY_DISK_MAX_ENTRIES` に達した際、後半シャードの有効なキャッシュファイルがシャード番号順で無条件に `remove_file` されるデータ損失を防ぐ。
  - 変更箇所: `crates/cachedisk/src/disk/scan.rs` (`DiskTier::scan_shard`)、`crates/cachedisk/src/disk/mod.rs`
  - やること: スキャン中に `index.len() >= self.max_entries()` へ達したときは `index` 内の最古エントリと期限・利用順を比較して入れ替えるか、期限切れ以外のファイルを無条件削除せず上限到達を報告するよう改める。
  - 受け入れ基準: `max_entries` を超えるファイルが存在する状態で起動しても、後半シャードの新しい有効ファイルが一方的に消えず、`ScanReport` が正確に出ること。
  - 値打ち: 中 (大容量ディスクキャッシュの再起動時に特定のシャード帯のキャッシュが全滅するのを防ぐ)。

- [ ] **T45.57 `DiskTier::try_reserve_room` のロック再取得削減と `commit` 時 ENOSPC 計測**
  - 目的: `try_reserve_room` 内の `index` ロック多重取得 (最大 3 回) を減らし、さらに `DiskWriter::commit` の `fs::rename` で発生した ENOSPC がプローブのバックオフに伝わらない漏れを塞ぐ。
  - 変更箇所: `crates/cachedisk/src/disk/mod.rs` (`DiskTier::try_reserve_room`)、`crates/cachedisk/src/disk/writer.rs` (`DiskWriter::commit`)
  - やること: `try_reserve_room` 内で `index` ロック中に得た `index.bytes()` を使って後続のバラスト超過量を計算し、`commit` の `fs::rename` を `self.tier.note_io(...)` 経由にする。
  - 受け入れ基準: `try_reserve_room` 1 回あたりの `index` ロック取得回数が減り、`commit` の `rename` で ENOSPC が起きた際に `take_enospc()` がカウントアップされること。
  - 値打ち: 中 (L2 書き込み時のロック競合を抑え、ディスク満杯時のバックオフ制御を確実にする)。

- [ ] **T45.58 `Cache::peek` の破損エントリ誤報告修正とページキャッシュ解放**
  - 目的: `/lookup` 等が呼ぶ `Cache::peek` が、ディスク上の途中切れ・破損ファイルに対して「キャッシュあり」と誤報告する問題と、ヘッダー確認後にページキャッシュを解放しない問題を直す。
  - 変更箇所: `crates/cache/src/cache/ops.rs` (`Cache::peek`)
  - やること: `peek` 内で `self.disk.open(key)` が `Ok(None)` (破損・途中切れ) を返した場合は `None` を返すようにし、開いたファイルの `drop_page_cache` を呼ぶ。
  - 受け入れ基準: ペイロード長不一致の破損ファイルに対して `peek` が `None` を返し、正常ファイルでは正確な `size` を返してページキャッシュを残留させないこと。
  - 値打ち: 低〜中 (`/lookup` によるキャッシュ状態確認の信頼性を高め、大きなファイル確認時のページキャッシュ汚染を防ぐ)。

- [ ] **T45.59 `endpoints` HTTP 応答書き出しでの `reply.body` 全コピー廃止**
  - 目的: `/snapshot` (最大 8 MiB) や `/history`・`/profile` (数 MiB) の返却時に発生している `String` の二重確保とメモリコピーを解消する。
  - 変更箇所: `crates/endpoints/src/endpoints/mod.rs` (`handle`)、`crates/endpoints/src/endpoints/respond.rs` (`render`)
  - やること: 状態行とヘッダー群だけを小さいスタック／スクラッチバッファに書いて `client.write_all` し、`head` でない場合のみ `reply.body.as_bytes()` を直接書き出す `respond::write_to` を追加して `handle` から呼ぶ。
  - 受け入れ基準: 既存の `respond` 試験の HTTP ヘッダー順・204/HEAD 挙動が完全一致し、`/snapshot` 応答時の最大ヒープ確保量が約半分になること。
  - 値打ち: 高 (最大 8 MiB のピークメモリ確保とコピーを 1 リクエストにつき 1 回削減できる)。

- [ ] **T45.60 `metrics-core` の接続元上位取得 (`visit_top_clients` / `clients_top_by`) 無複製化**
  - 目的: `.rrd` フラッシュ (60 秒ごと)・`/metrics`・`/status` のたびに最大 1,000 件の `ClientStats` (`targets` 集合等を含む) を全件複製して捨てている負荷とロック保持時間を減らす。
  - 変更箇所: `crates/metrics-core/src/metrics/client_table.rs`、`crates/metrics-core/src/metrics/status.rs`、`crates/metrics/src/persist.rs`、`crates/prom/src/prom.rs`
  - やること: `visit_top_hosts` と同様に、ロック内で上位 N 件の `(String, HostStats)` だけを渡す `visit_top_clients` と上位 50 件のみ複製する `clients_top_by` を実装する。
  - 受け入れ基準: `/status`・`/metrics`・`.rrd` 永続化の出力が現行と完全一致し、`flush_stats` および `/metrics` 描画で `targets` / `agents` の不要複製が 0 回になること。
  - 値打ち: 高 (高頻度な定期処理と監視スクレイプでの不要なアロケーションと `clients` ロック保持時間を大幅に削減できる)。

- [ ] **T45.61 `/explain/client` と `/explain/host` の全表複製・全件ソート廃止**
  - 目的: 1 件の IP や 1 ホストの説明を組み立てるためだけに最大 1,000 件のホスト表／接続元表や 4,096 件の DNS 表を全件複製・ソートしている無駄をなくす。
  - 変更箇所: `crates/endpoints-explain/src/explain/client.rs`、`crates/endpoints-explain/src/explain/host.rs`、`crates/metrics-core/src/metrics/client_table.rs`、`crates/metrics-core/src/metrics/host_table.rs`
  - やること: `Metrics::client_stats(ip)` と `Metrics::hosts_matching(predicate)` を追加し、一致する要素だけを複製して `ClientFacts::gather` と `HostFacts::gather` から呼ぶ。
  - 受け入れ基準: `/explain/client` と `/explain/host` の返却 JSON が全項目一致し、無関係な `ClientStats` / `HostStats` の複製が起きないこと。
  - 値打ち: 中 (トラブル調査時に叩く `/explain/*` の応答遅延とメモリスパイクを小さくできる)。

- [ ] **T45.62 `array_within_budget` 系の要素ごと `String` 確保削減**
  - 目的: `/hosts`・`/clients`・`/recent`・`/errors`・`/connections`・`/dns` 等で 1 行あたり 1〜2 回の `String` 確保と、256 KiB 上限超過後に捨てる行の無駄な文字列確保をなくす。
  - 変更箇所: `crates/endpoints/src/endpoints/recent.rs`、`crates/endpoints/src/endpoints/recent/closed.rs`、`crates/endpoints-core/src/core.rs` (`array_within_budget`)
  - やること: `Profile::rows_within_page` と同様のパターンで、出力先 `&mut String` と予算残量を受け取り長さを確認しながら直接 `push_json` するヘルパへ移行する。
  - 受け入れ基準: すべての配列エンドポイントの JSON 出力・`truncated` 境界が現行と 1 バイトも変わらず、行ごとのヒープ確保がゼロになること。
  - 値打ち: 中〜高 (2,000 件走査する `/recent` や 1,000 件走査する `/hosts`・`/dns` の CPU 負荷とアロケータ負荷を下げられる)。

- [ ] **T45.63 `endpoints-core` の 1 リクエスト内クエリ文字列多重パース解消**
  - 目的: `recent_within` や `hosts_within` などが `num_param`・`offset_param`・`str_param` を 1 リクエストで 4〜6 回呼び、そのたびに `parse_query` で `&` 分割と `Vec<(String, String)>` を確保している重複をなくす。
  - 変更箇所: `crates/endpoints-core/src/core.rs` (`num_param`, `str_param`, `offset_param`, `parse_query`, `param`)、`crates/endpoints/src/endpoints/recent.rs`、`crates/endpoints/src/endpoints/recent/closed.rs`
  - やること: `parse_query` の結果スライスを受け取る `_in` ヘルパを用意し、各ハンドラの入口で 1 回だけパースする。
  - 受け入れ基準: パラメータ解釈が既存試験と完全一致し、1 リクエストあたりの `parse_query` 呼び出しが 1 回になること。
  - 値打ち: 低〜中 (全エンドポイントの前処理アロケーションを減らし、クエリ解析の記述も簡潔になる)。

- [ ] **T45.64 `/snapshot` 上限超過時の `fit_whole_parts` 重複ロック・再整形の削減**
  - 目的: `build_snapshot` で全体サイズが 8 MiB を超えた際、`fit_whole_parts` が `cut_part` を呼んで `hosts`・`dns`・`recent`・`profile` のロックを再取得し最初から組み直している二重処理を解消する。
  - 変更箇所: `crates/endpoints/src/endpoints/recent/snapshot.rs` (`build_snapshot`, `collect_parts`, `fit_whole_parts`, `cut_part`)
  - やること: `collect_parts` 時点で全量文字列を組み立てる際、256 KiB 分の位置オフセットを控えて再利用するか取得済み JSON から `MAX_BODY` 境界までの有効要素へ切り詰めることで再ロックを不要にする。
  - 受け入れ基準: 既存のスナップショット試験がすべて通り、上限超過時のロック再取得がゼロになること。
  - 値打ち: 中 (高負荷で 8 MiB 境界に当たる状態での `/snapshot` および終了時スナップショット保存の所要時間を短縮できる)。

- [ ] **T45.65 `/config` の設定行ごと一時 `String` 確保と `Config::clone()` 解消**
  - 目的: `live_config()` が `cfg.settings()` を読むためだけに `Config` 全体を `clone()` している点と、`body_for` が約 60 項目のループ内で毎回 `format!` で `String` を確保している点を改善する。
  - 変更箇所: `crates/endpoints/src/endpoints/config.rs` (`live_config`, `body_for`)
  - やること: `reload::global()` から得たガードを複製せずに参照し、`body_for` では `body` 末尾へ直接 `write!` して `budget` を超えたら直前の長さへ `truncate` する。
  - 受け入れ基準: `/config` の返却 JSON・`truncated` 境界が現行と完全一致し、ループ内の `format!` 確保と `Config::clone()` がなくなること。
  - 値打ち: 低 (`/config` 呼び出し時の不要なメモリコピーを解消できる)。

- [ ] **T45.66 `History::roll` の `Vec<Sample>` 一時確保廃止**
  - 目的: 1 分・1 時間解像度へのロール時に `src.iter().filter(...).copied().collect()` で最大 720 要素の `Vec<Sample>` を毎回確保している処理を、`Profile::roll` と同じ無確保方式へ揃える。
  - 変更箇所: `crates/metrics-window/src/history.rs` (`History::roll`)
  - やること: `VecDeque` 内の対象範囲を特定し、`as_slices()` または連続スライス上で直接 `Sample::downsample` 相当の畳み込みを行う。
  - 受け入れ基準: `History::roll` の集約結果が既存試験と完全一致し、ロール時のヒープ確保が 0 回になること。
  - 値打ち: 中 (1 分ごと・1 時間ごとの定期ロール時のアロケーションをなくせる)。

- [ ] **T45.67 `prom` `/metrics` 生成時のヒストグラム `le` 境界文字列静的化と直接 `writeln!` 化**
  - 目的: `/metrics` スクレイプごとに `window_histogram` (156 回以上) と `host_duration_metrics` (最大 1,200 回) がループ内で `format!` により境界ラベルを毎回ヒープ確保しているのを防ぐ。
  - 変更箇所: `crates/prom/src/prom.rs` (`window_histogram`)、`crates/prom/src/prom/tables.rs` (`host_duration_metrics`)
  - やること: `WINDOW_BOUNDS_MS` と `LATENCY_BOUNDS_MS` に対応する秒文字列表記を静的スライスとして定義し、`writeln!(out, ...)` で直接出力する。
  - 受け入れ基準: `/metrics` の出力テキストが現行と 1 バイトも変わらず、ヒストグラム生成中の文字列確保が約 1,350 回/回削減されること。
  - 値打ち: 中 (Prometheus 定期スクレイプ時のアロケータ負荷と応答時間を軽減できる)。

- [ ] **T45.68 `rrd` `Fixed::write` / `Fixed::clear` のレコードごと `Vec<u8>` 確保廃止**
  - 目的: 5 秒ごとの履歴書き込みや 60 秒ごとのテーブルフラッシュのたびに `vec![0u8; region.record_size]` を確保・解放しているのをなくす。
  - 変更箇所: `crates/rrd/src/rrd/mod.rs` (`Fixed::write`, `Fixed::clear`)
  - やること: 既知の最大レコード長 (4,096 B) まではスタック配列 `[0u8; 4096]` のスライスを使い、それを超えるサイズのみ `Vec` にフォールバックする (`clear` 用にはゼロ配列スライスを再利用)。
  - 受け入れ基準: `rrd` のファイルフォーマット・CRC32 計算・既存試験が完全一致し、通常レコード書込時のヒープ確保が 0 回になること。
  - 値打ち: 中 (5 秒周期で必ず走る永続化スレッドの常時ヒープ確保を完全にゼロにできる)。

- [ ] **T45.69 `BurstShot` 集計時の `Slot::target` 文字列重複複製削減**
  - 目的: 接続数ピーク時に `ShotTally::of` が全アクティブ接続ごとに `slot.target.locked().clone()` を実行し、`HashMap<String, u32>` の既存キーでも毎回 `String` を確保・破棄している無駄を減らす。
  - 変更箇所: `crates/metrics-recent/src/recent/burst.rs` (`ShotTally::of`)
  - やること: `slot.target.locked()` のガードから `&str` を借りた状態でまず `by_target.get_mut(t.as_str())` を確認し、未登録の宛先だったときだけ `t.to_string()` して挿入する。
  - 受け入れ基準: `BurstShot` の集計結果が完全一致し、同一宛先への多数接続時に `String` 複製が宛先種類数分に抑えられること。
  - 値打ち: 中 (バースト発生時のメモリ負荷と `target` ロック保持時間を抑えられる)。

- [ ] **T45.70 Web UI (`dashboard.html` / `inspect.html`) 非表示タブでのポーリング停止と多重発火防止**
  - 目的: ブラウザでタブを背面に回しても最短 2 秒間隔の `setInterval` が `/status` や `/history` を叩き続け、応答が遅延すると前の `fetch` 完了前に次のリクエストが重なる問題を防ぐ。
  - 変更箇所: `crates/web/src/dashboard.html`、`crates/web/src/inspect.html`
  - やること: 各ポーラーに `inFlight` ガードを入れて重複送信を抑止し、`document.hidden` が真の間はタイマー発火をスキップ、`visibilitychange` で可視状態に戻った直後に即時 1 回再取得する。
  - 受け入れ基準: タブ非表示中はプロキシへの HTTP リクエストが止まり、表示復帰時に即座に最新表示へ更新され、`node scripts/check-dashboard.js` が通ること。
  - 値打ち: 中〜高 (ダッシュボードを開きっぱなしにした際のプロキシ側負荷と不要な通信を削減できる)。

- [ ] **T45.71 `idle-watch` の `EPOLLONESHOT` + `EPOLL_CTL_MOD` 化による epoll 操作半減**
  - 目的: `T32.19` (`docs/tasks/T32.md`) で未着手のまま持ち越された `EPOLLONESHOT` + `EPOLL_CTL_MOD` 化により、出し入れ 4 回の `epoll_ctl` を 2 回へ減らす。
  - 変更箇所: `crates/server/src/idle.rs`
  - やること: 接続ごとに初回のみ `EPOLL_CTL_ADD` (`EPOLLONESHOT` 付き) で登録し、再預け入れ時は `EPOLL_CTL_MOD` で再武装、切断時のみ `EPOLL_CTL_DEL` する設計へ改め、HTTP keep-alive と CONNECT トンネルの双方で安全性を検証する。
  - 受け入れ基準: 頻繁に往復するトンネル・keep-alive 負荷で `epoll_ctl` 呼び出し回数が約半分になり、既存の idle / tunnel / overload 結合試験がすべて通ること。
  - 値打ち: 中 (高頻度 keep-alive やチャット的トンネル時のシステムコール・ロック競合削減)。

- [ ] **T45.72 `.rrd` 版 3 予備枠枯渇 (残り 1 項目) に備えた版 4 移行設計**
  - 目的: `T41.1`・`T44.8` を経て `.rrd` 履歴レコードは `SAMPLE_ITEMS = 126`・`SAMPLE_SPARE_ITEMS = 1` (残り 1 項目) となっており、次の履歴項目追加で上限に到達する。
  - 変更箇所: `crates/metrics-window/src/history/codec.rs`、`crates/metrics/src/persist.rs`、`docs/specs/HISTORY.md`
  - やること: 版 3 の 1 項目残りのうちに版 4 のレコード長と版 3 → 版 4 自動変換パスを設計・実装し、`docs/specs/HISTORY.md` の項目数記述も最新化する。
  - 受け入れ基準: 版 3 の `.rrd` ファイルを起動時に自動で版 4 へ詰め直して通算統計・履歴が欠損なく引き継がれる単体・結合試験が通ること。
  - 値打ち: 高 (今後の監視項目追加がブロックされるのを防ぐ先行投資)。

- [ ] **T45.73 異常終了・OOM 直前のメモリ内訳とログ末尾の先行退避**
  - 目的: `T41.99` および `T42.0` (`docs/tasks/T42.md`) で残った「無言の再起動・強制終了の瞬間は 5 秒 `/history` では中から見えなかった」盲点を埋める。
  - 変更箇所: `crates/metrics/src/persist.rs`、`crates/run/src/startup.rs`、`crates/base/src/log.rs`
  - やること: cgroup メモリ使用率や PSI 圧力が危険域に達したとき、または異常検知時に、直近ログ末尾と詳細メモリ内訳を `.recent` 等へ即時フラッシュする仕組みを追加する。
  - 受け入れ基準: 高メモリ負荷・強制終了模擬試験で再起動後に直前のログ末尾とメモリ内訳が読み戻せ、平常時の I/O・CPU 増が誤差範囲内であること。
  - 値打ち: 中〜高 (本番環境での原因不明の無言再起動の切り分け時間を短縮する)。

- [ ] **T45.74 `/hosts` 追い出し済み既知宛先の `known_peer_errors` 集計漏れ対策**
  - 目的: `T41.1` (`docs/tasks/T41.md`) で「既知の相手」を `/hosts` (上位 1,000 件で追い出しあり) で判定する仕様としたため、表から追い出された既知宛先への失敗が数えられなくなる割り切りを解消する。
  - 変更箇所: `crates/metrics-core/src/metrics/host_table.rs`、`crates/metrics-core/src/metrics/dest_tests.rs`
  - やること: 接続成功履歴だけを軽量に保持する補助構造 (小容量の集合または LRU キーのみ保持) を足し、`/hosts` から追い出された宛先でも「既知の接続先」としてエラー集計できるよう改善する。
  - 受け入れ基準: `/hosts` が 1,000 件で飽和して追い出された既知宛先への再接続失敗が `known_peer_errors` に計上される単体試験が通り、ホットパスのメモリ・命令数増が許容範囲内であること。
  - 値打ち: 中 (接続エラー率監視 `known_peer_web_errors` の取りこぼし防止)。

- [ ] **T45.75 700 行超えの実装・試験ファイル 11 本の再分割 (`T34` 基準の回復)**
  - 目的: `T34` (`docs/tasks/T34.md`) で 700 行以下へ揃えたファイルのうち、その後の機能追加で再び 700 行を超えている 11 ファイル (最大 `snapshot.rs` 965 行) を分割する。
  - 変更箇所: `crates/endpoints/src/endpoints/recent/snapshot.rs`、`crates/cache/src/cache/probe.rs`、`crates/server/src/conn.rs`、`crates/net-conn/src/net/ipv6_tests.rs`、`crates/server/src/idle.rs`、`crates/cache/src/cache/tests/budget.rs`、`crates/http/src/http/deliver.rs`、`crates/net-dns/src/dns/tests.rs`、`crates/cache/src/cache/ops.rs`、`crates/run/src/startup.rs`、`crates/metrics-window/src/history/codec_tests.rs`
  - やること: 責務ごとにサブモジュールへ分割し、全 `.rs` ファイルを 700 行以下に収める。
  - 受け入れ基準: `crates/` 配下の `.rs` ファイルの最大行数が 700 行以下になり、既存試験とビルドメモリ関門が通ること。
  - 値打ち: 中 (保守性と並列コンパイル・低メモリビルドの安定性向上)。

- [ ] **T45.76 `docs/status.md` のベンチマーク表 (`T10.11` / `v0.32.39`) の最新化**
  - 目的: `T44.11` で `release` バイナリサイズとテスト本数は更新されたが、`docs/status.md` のスループット・CPU/要求・システムコール表が `T10.11` (2026-09-08)、`dist` サイズが `v0.32.39`、最小ビルドメモリが `T17.11` のまま古い数字になっているのを最新化する。
  - 変更箇所: `docs/status.md`、`docs/specs/HISTORY.md`
  - やること: `docs/measuring.md` の手順どおりに現行 `0.45.x` の `release` / `dist` を再計測し、`docs/status.md` の表と `dist` バイナリサイズ・ビルドメモリ上限を更新する。
  - 受け入れ基準: `docs/status.md` の全数値が現行版での実測値 (日付・コミット明記) に揃い、`scripts/check-docs.sh` が通ること。
  - 値打ち: 中 (`T34`〜`T45` を経た現在の実力値の正確な把握)。

- [ ] **T45.77 `collect_follow.py` の 12 時間閾値ジッタ耐性と実時間ベース計測への改善**
  - 目的: 12 時間周期デプロイ後の `--closeout` 実行時に、取得タイミングや起動直後のわずかな欠損で標本数が 720 未満 (例: 718 標本 = 11.97 時間) になった場合、`choose_profile_before()` が `side_h >= 12` で弾いて古いスナップショットや `None` へフォールバックするのを防ぐ。
  - 変更箇所: `scripts/collect_follow.py` (`profile_hours()`, `local_long_profile()`, `choose_profile_before()`)
  - やること: `samples` の最初と最後の `at` 時刻差も加味しつつ、12 時間運用の許容下限 (例: 11.5 時間) または停止時刻近傍の欠損許容を設け、境界値試験を追加する。
  - 受け入れ基準: 715〜720 標本の `-shutdown-profile_res_60.json` を渡したときに正しく前資料として選ばれ、極端に短い (3 時間等) ものは従来どおり弾かれること。
  - 値打ち: 高 (12 時間周期の締めごとに `conn` 役 CPU 行が「判定できず」へ落ちる事故を防ぐ)。

- [ ] **T45.78 `scripts/collect_follow.py` の単体試験新設 (`test_collect_follow.py`)**
  - 目的: 590 行にわたり `--closeout` の前スナップショット選定 (`pick()`)・連結 (`follow_join()`・`profile_join()`)・`choose_profile_before()` を担う `collect_follow.py` に専用単体試験が 1 本も無い状態を解消する。
  - 変更箇所: `scripts/test_collect_follow.py` (新規)
  - やること: `pick()` の同系列スキップとフォールバック、`restart_kind()` の無言再起動切り分け、`choose_profile_before()` の優先順位、ページネーション連結の重複排除と `truncated` フラグ更新を検証する単体試験を書く。
  - 受け入れ基準: `python3 -m unittest discover -s scripts` で `test_collect_follow.py` がすべて通過すること。
  - 値打ち: 高 (12 時間締めの要である追尾・前資料選定ロジックの退行を自動検知できる)。

- [ ] **T45.79 `scripts/proxydata.py` の境界単体試験新設 (`test_proxydata.py`)**
  - 目的: `snapshot-diff.py`・`snapshot-summary.py`・`status-diff.py` が共有する基礎モジュール `proxydata.py` に専用試験が無く、変換仕様の境界が間接試験頼りになっている状態を解消する。
  - 変更箇所: `scripts/test_proxydata.py` (新規)
  - やること: `quantile_ms()` の空・単一・端数補間、`group_by_domain()` の eTLD+1 集約、`host_rotation()` の回転判定、`pad_causes()` / `causes_text()` / `fmt_bytes()` / `schema_of()` の境界ケースを網羅する単体試験を追加する。
  - 受け入れ基準: `python3 -m unittest discover -s scripts` で新設試験が全件通過すること。
  - 値打ち: 中〜高 (分析ツール全体の共通基盤に対する退行防止)。

- [ ] **T45.80 `scripts/cpu-per-request.sh` と `scripts/deployed-like.sh` の JSON 解析堅牢化**
  - 目的: `cpu-per-request.sh` は `/status` JSON を `sed` の正規表現で抜き、`deployed-like.sh` は `--hosts-from` を `grep -ho '"target":"[^"]*"'` で抜いており、JSON の整形空白・改行や `/hosts` 形式 (`"host":"..."`) で取りこぼす恐れがある。
  - 変更箇所: `scripts/cpu-per-request.sh`、`scripts/deployed-like.sh`
  - やること: 両スクリプトの JSON 抽出部を標準ライブラリの `python3 -c` (`json.load`) に置き換え、整形差やスキーマ差 (`target` / `host` 両対応) を安全に読めるようにし、`shellcheck` を通す。
  - 受け入れ基準: 整形済み・非整形の `/status` や `/hosts`・`/recent` JSON に対して正しく値が抽出され、`shellcheck scripts/*.sh` が通ること。
  - 値打ち: 中 (プロキシ側の JSON 整形変更やエンドポイント組み合わせで計測スクリプトが静かに空振りするのを防ぐ)。

- [ ] **T45.99 締める**
  - 前提: `0.45.2` (`T45.0`〜`T45.3`) は `main` に push・CI 通過・`v0.45.2` リリース済み。今回追加した未着手の小タスク (`T45.4`〜`T45.80`) を順次実装するか、区切りの良いところで `T45.0`〜実施済み小タスクを含む最新版のタグ・配布物を作り、`tokyo.sorahost.net:60357` へデプロイして 12 時間経過後に `scripts/collect-deployed.sh --closeout tokyo.sorahost.net:60357 status/tokyo` (判定表 `T43`) を実行して実測で確かめる。
