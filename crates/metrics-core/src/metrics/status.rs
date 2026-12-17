//! `/status` の組み立て (`metrics` の一部。T28.27 で `metrics.rs` から移した)。
//!
//! [`Metrics::to_json_with_cache`] とその部品 (`push_*`・`boot`・`canary`) を置く。`memory` は
//! `memory.rs` に割った (T34.32)。
//!
//! 行を動かしただけで中身は変えていない。外から見える名前は `metrics` の
//! `pub use` でそのまま (T28.27)。

use super::facts::{LiveProcess, ProcessFacts};
use super::*;

impl Metrics {
    pub fn to_json(&self) -> String {
        self.to_json_with_cache(None, StatusExtras::default())
    }

    /// キャッシュ統計と、上の層が用意した部品を含めた `/status` 用 JSON を生成する。
    ///
    /// `settings` / `blocklist` / `state_file` を**呼び出し側から受け取る**のは、
    /// ここで `reload::status_json()` のように直接呼ぶと、下の層 (指標) が上の層を
    /// 呼ぶ形になって依存が輪になるため。`/status` を組み立てるのは `proxy-endpoints`
    /// の仕事で、ここはその部品を並べるだけにする。
    pub fn to_json_with_cache(&self, cache: Option<&Cache>, extra: StatusExtras<'_>) -> String {
        self.to_json_with_facts(cache, extra, &LiveProcess)
    }

    /// [`Metrics::to_json_with_cache`] の本体。このプロセスの値 (`/proc` など) を `facts` から読む
    /// (T34.41。試験は固定の値を渡して欄をバイト単位で縛る)。読む場所と順は前と同じ。
    pub(super) fn to_json_with_facts(
        &self,
        cache: Option<&Cache>,
        extra: StatusExtras<'_>,
        facts: &impl ProcessFacts,
    ) -> String {
        let uptime = self.start_time.elapsed().as_secs();
        let requests = self.total_requests.load(Ordering::Relaxed);
        let active = self.active_connections.load(Ordering::Relaxed);
        let bytes = self.bytes_forwarded.load(Ordering::Relaxed);

        let cache_json = match cache {
            Some(c) => c.to_json(),
            None => "null".to_string(),
        };

        // 上位 50 を切り出す鍵だけが `?sort=` で変わる (JSON の形は変わらない。T13.3)。
        // `?hosts=0` のときは**並べ替えも写しも作らない** (T25.1 段 2): 50 行を組む費用と
        // 応答の 8 割を落とすのがこの口の目的なので、ここで `hosts_sorted_by` を呼ばない
        let hosts_json: Vec<String> = if extra.hosts {
            self.hosts_sorted_by(extra.sort)
                .into_iter()
                .take(50)
                .map(|(h, s)| {
                    format!(
                        "{{\"host\":\"{}\",{}}}",
                        crate::json::escape(&h),
                        stats_json(&s, true)
                    )
                })
                .collect()
        } else {
            Vec::new()
        };
        // ホスト別統計は `.rrd` で再起動をまたいで通算されるので、**いつからの通算か**を出す
        // (`total_requests` は起動から、`hosts[]` は通算という窓の混在が読めなかった)。
        // `hosts[]` を省いても値は同じ (表を 1 回舐めるだけ。T25.1 段 2)
        let restored_since = self.restored_since();
        // `/proc` を読むのはこのパスに来たときだけ (要求ごとには読まない)
        let threads = facts.threads().unwrap_or(0);
        let (fds, max_fds) = facts.fds().unwrap_or((0, 0));
        // RSS は**今読む** (T32.4)。内訳 (`RssAnon`・`RssFile`・`RssShmem`) と同じ 1 回の
        // `/proc/self/status` の読みから出すので、足すと `rss` に合う。T14.21 はキャッシュの
        // プローブの値 (`cache.system.process_rss_bytes`) を使っていたが、起動直後はプローブが
        // 起動中に読んだ古い値 (起動 3 秒で 4.76 MB、VmRSS は 25.9 MB) だった。プローブの値は
        // `cache.system` に `probed_at` 付きで今までどおり出る
        let rss = facts.rss();
        let clients_json: Vec<String> = self
            .clients_top_by(ClientSort::Requests, 50)
            .into_iter()
            .map(|(c, s)| {
                format!(
                    "{{\"client\":\"{}\",{}{}}}",
                    crate::json::escape(&c),
                    stats_json(s.stats(), false),
                    // T14.7 の 4 つは**末尾に足す** (既存の鍵の順は変えない)
                    s.status_json()
                )
            })
            .collect();
        // **部ごとに分けて書く** (T14.55)。1 つの巨大な `format!` (50 引数) は
        // `rustc` がこのクレートを抱える量をひとりで押し上げていたため。
        // **出す JSON は 1 バイトも変えていない**: 書式の並びも引数の順もそのままで、
        // 区切りが `,` のところで切っただけ。
        let mut out = String::with_capacity(4096);
        push_head(&mut out, &extra, uptime, requests, restored_since);
        self.push_capacity(&mut out, &extra, threads, fds, max_fds, active);
        self.push_io(&mut out, bytes);
        push_tables(&mut out, extra.hosts, &hosts_json, &clients_json);
        push_env(&mut out, &extra, &cache_json);
        self.push_tail(
            &mut out,
            rss,
            threads,
            extra.concurrency.live_threads as u64,
            cache,
            // 状態ファイルの「起動 60 秒の heap」(T24.4)。上の層が組んだ JSON をそのまま入れる
            extra.baseline,
            facts,
        );
        out
    }

    /// `/status` の `threads` 〜 `rejected_per_client` (席と、断った数)。
    fn push_capacity(
        &self,
        out: &mut String,
        extra: &StatusExtras<'_>,
        threads: u64,
        fds: u64,
        max_fds: u64,
        active: usize,
    ) {
        let _ = write!(
            out,
            concat!(
                "\"threads\":{},\"fds\":{},\"max_fds\":{},",
                "\"active_connections\":{},\"max_conns\":{},",
                "\"parked_connections\":{},\"parked_tunnels\":{},",
                "\"parking\":{},",
                "\"live_threads\":{},\"idle_threads\":{},\"queued_jobs\":{},\"max_threads\":{},",
                "\"rejected_overload\":{},\"evicted_idle\":{},\"rejected_client_acl\":{},",
                "\"rejected_per_client\":{},"
            ),
            threads,
            fds,
            max_fds,
            active,
            extra.concurrency.max_conns,
            self.parked_connections.load(Ordering::Relaxed),
            self.parked_tunnels.load(Ordering::Relaxed),
            self.park_watcher_alive.load(Ordering::Relaxed),
            extra.concurrency.live_threads,
            extra.concurrency.idle_threads,
            extra.concurrency.queued_jobs,
            extra.concurrency.max_threads,
            self.rejected_overload.load(Ordering::Relaxed),
            self.evicted_idle.load(Ordering::Relaxed),
            self.rejected_client_acl.load(Ordering::Relaxed),
            self.rejected_per_client.load(Ordering::Relaxed)
        );
    }

    /// `/status` の `bytes_forwarded` 〜 `origin_connections` (流した量)。
    fn push_io(&self, out: &mut String, bytes: u64) {
        let pool = origin_pool_stats();
        let _ = write!(
            out,
            concat!(
                "\"bytes_forwarded\":{},",
                "\"cache_hits\":{},\"cache_misses\":{},",
                "\"origin_connections\":{{\"new\":{},\"reused\":{},\"pool_hit_ratio\":{:.4},",
                "\"pool\":{{\"hits\":{},\"misses\":{},\"hit_ratio\":{:.4},",
                "\"discard_expired\":{},\"discard_peer_closed\":{},\"discard_stray_bytes\":{},",
                "\"discard_io_error\":{},\"discard_evicted\":{}}}}},"
            ),
            bytes,
            self.cache_hits.load(Ordering::Relaxed),
            self.cache_misses.load(Ordering::Relaxed),
            self.origin_new.load(Ordering::Relaxed),
            self.origin_reused.load(Ordering::Relaxed),
            self.pool_hit_ratio(),
            pool.hits,
            pool.misses,
            pool.hit_ratio(),
            pool.discard_expired,
            pool.discard_peer_closed,
            pool.discard_stray_bytes,
            pool.discard_io_error,
            pool.discard_evicted
        );
    }

    /// `/status` の末尾 (**鍵を足すときはここの末尾に足す**。既存の鍵の順は変えない)。
    ///
    /// `kernel` は T14.12、`memory` は T14.21、`recent_quantiles` は T14.31、
    /// `rate_bps_total` は T14.39、`rejected_requests` は T14.28、`sni_mismatches` は
    /// T14.38、`self_bench` は T14.43、`readers` は T14.53、`syn_retrans_total` は
    /// T14.46、`records` は T14.41、`heavy_rejected` は T14.51、`slow_transfer_closed` は
    /// T29.34、`hosts_evicted` は T32.10、`silent_closes` は T33.0、`known_peer_errors` は T41.1 で末尾に足したもの。
    /// `boot` は T24.0 で `kernel` の隣 (直後) に足した (**既存の鍵の順は動かさない**)。
    #[allow(clippy::too_many_arguments)]
    fn push_tail(
        &self,
        out: &mut String,
        rss: Option<crate::sysinfo::ProcessRss>,
        threads: u64,
        conn_threads: u64,
        cache: Option<&Cache>,
        baseline: &str,
        facts: &impl ProcessFacts,
    ) {
        let _ = write!(
            out,
            concat!(
                "\"kernel\":{},\"boot\":{},\"memory\":{},\"recent_quantiles\":{},\"rate_bps_total\":{},",
                "\"rejected_requests\":{},\"sni_mismatches\":{},\"self_bench\":{},",
                "\"readers\":{},\"syn_retrans_total\":{},\"records\":\"{}\",",
                "\"heavy_rejected\":{},\"slow_transfer_closed\":{},\"hosts_evicted\":{},\"silent_closes\":{},",
                "\"known_peer_errors\":{},\"sni_ip_literals\":{}}}"
            ),
            // カーネルと cgroup の統計 (5 秒の標本で読んだ最新の値。T14.12)。
            // ここから直に呼べるのは `dns` / `ipv6` と同じ**下の層**だから
            // (`settings` のような上の層の部品は `extra` で受け取る)
            crate::kernel::status_json(),
            // ホストの起動ごとに変わる `boot_id` と、このプロセスの `pid` (T24.0)
            facts.boot_json(),
            // RSS の内訳 (T14.21)。`mallinfo2` を読むのはこの経路だけ。
            // `baseline` は状態ファイルが持っている「起動 60 秒の heap」(T24.4)
            super::memory::memory_json(self, rss, threads, conn_threads, cache, baseline, facts),
            // 直近 1,024 本の正確な分位点 (T14.31)。区間の補間ではない実測の並び
            self.recent_quantiles_json(),
            // いま流れているバイト/秒の合計 (T14.39)。history スレッドが 5 秒ごとに
            // 書いた値を原子 1 回読むだけ (`/connections` の `rate_bps` の和)
            self.conns.rate_bps_total(),
            // 読めずに断った要求の理由別 (T14.28)。原子 7 本を読むだけ
            self.rejected_requests_json(),
            // CONNECT のホストと SNI が食い違った本数 (T14.38)
            self.sni_mismatches.load(Ordering::Relaxed),
            // 起動直後に loopback だけで測った CPU/要求 と CPU/本 (T14.43)。
            // `PROXY_SELF_BENCH=off` (既定) なら `null` (覚えている結果が無い)
            crate::selfbench::status_json(),
            // 内部エンドポイントを引いた接続元の上位 20 (T14.53)。全部は `/readers`。
            // **プロキシとして通した要求は入らない** (`clients[]` とは別の表)
            self.readers_json(),
            // 確立までに SYN を送り直した回数の合計 (T14.46)
            self.syn_retrans_total.load(Ordering::Relaxed),
            // 記録の一括 off とハッシュ化 (T14.41)。旗を原子 1 回読むだけ
            crate::records::mode().name(),
            // 重い口が 1 本走っている最中に来て 503 で断った数 (T14.51)
            self.heavy_rejected.load(Ordering::Relaxed),
            // 転送中の最小の速さを下回って切った本数 (向きごと。T29.34)。原子 3 本を読むだけ
            slow_transfer_closed_json(),
            // 満杯のホスト別統計から古い行を捨てた数 (T32.10)。ホスト表の鍵 1 回
            self.hosts_evicted(),
            // 1 バイトも来ないまま締め切りを過ぎ、408 を返さずに閉じた接続 (T33.0)
            self.silent_closes.load(Ordering::Relaxed),
            // 前に一度でもつながった相手への失敗の、起動からの通算 (T41.1)。ホスト表の鍵 1 回
            known_peer_errors_json(&self.totals()),
            // IP リテラル宛て CONNECT で SNI を覗けた本数 (T46.22)
            self.sni_ip_literals.load(Ordering::Relaxed)
        );
    }
}

/// `/status` の `known_peer_errors` (T41.1)。`{"by_cause":[8 つ],"web":N}`。
///
/// `by_cause` は前に一度でもつながった相手 (ホスト別の表のその鍵の行で `misses + bypass` が 1 以上) への
/// 失敗の原因別 (`errors_by_cause` の先頭 8 つと同じ並び。全部のポート)、`web` はそのうち 443・80 宛ての、
/// 名前解決に成功した (原因 `dns` 以外の) もの (`/history` の `known_peer_web_errors` の通算)。
pub(super) fn known_peer_errors_json(t: &Interval) -> String {
    let mut out = String::from("{\"by_cause\":[");
    for (i, n) in t.known_errors_by_cause.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "{}", n);
    }
    let _ = write!(out, "],\"web\":{}}}", t.known_web_errors);
    out
}

/// `/status` の `slow_transfer_closed` (T29.34)。`{"response":N,"request_body":N,"tunnel":N}`。
fn slow_transfer_closed_json() -> String {
    let counts = crate::minrate::closed_counts();
    let mut out = String::from("{");
    for (i, (name, n)) in crate::minrate::SIDE_NAMES.iter().zip(counts).enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "\"{}\":{}", name, n);
    }
    out.push('}');
    out
}

/// `/status` の `boot` (T24.0)。**ホストの起動ごとに変わる `id`** と、このプロセスの `pid`。
///
/// `id` (`/proc/sys/kernel/random/boot_id`) が**前の起動と変わっていればホストの再起動**、
/// 同じならプロセスだけの再起動。2026-10-21 の 2 回の無言の再起動は、`/events` の `start` に
/// `shutdown` が無いという事実だけでは外からの再起動と自分の落ちを区別できなかった
/// (利用者に聞いてホストの管理者によるものと分かった)。
///
/// **値はプロセスの生存中に変わらない**ので起動に 1 回だけ読み ([`OnceLock`])、読めない環境
/// (procfs が無い) は `id` を `null` にする (**`/status` は落とさない**)。`/events` の `start` の
/// 文面にも先頭 12 文字を載せる (`crates/run/src/startup.rs`。1 件 128 B の枠に収めるため)。
pub(super) fn boot_json() -> String {
    static BOOT: OnceLock<Option<String>> = OnceLock::new();
    let pid = std::process::id();
    match BOOT.get_or_init(boot_id) {
        Some(id) => format!("{{\"id\":\"{}\",\"pid\":{}}}", crate::json::escape(id), pid),
        None => format!("{{\"id\":null,\"pid\":{pid}}}"),
    }
}

/// `boot_id` を読む口 (Linux 以外は `None`。`crates/sys` の実装をそのまま使う)。
#[cfg(target_os = "linux")]
fn boot_id() -> Option<String> {
    crate::sys::boot_id()
}

#[cfg(not(target_os = "linux"))]
fn boot_id() -> Option<String> {
    None
}

/// `/status` の先頭 (版と、起動からの窓の目印)。
///
/// **応答の形の版は先頭の鍵** (T14.49)。読む道具が先頭 64 バイトで分岐できる。
/// 窓の目印 (T12.4) は、`since_start_secs` から下が起動から、`restored_since` が
/// `hosts[]` / `clients[]` の通算の始まり (epoch 秒、`0` = 無し)。
fn push_head(
    out: &mut String,
    extra: &StatusExtras<'_>,
    uptime: u64,
    requests: u64,
    restored_since: u64,
) {
    let _ = write!(
        out,
        concat!(
            "{{\"schema\":{},\"status\":\"ok\",\"version\":\"{}\",\"uptime_secs\":{},\"total_requests\":{},",
            "\"since_start_secs\":{},\"restored_since\":{},"
        ),
        SCHEMA,
        crate::json::escape(extra.version),
        uptime,
        requests,
        uptime,
        restored_since
    );
}

/// `/status` の `hosts[]` と `clients[]` (どちらも上位 50 を組み終えたもの)。
///
/// `hosts` が偽 (`/status?hosts=0`。T25.1 段 2) のときは **`hosts` の鍵ごと省く**:
/// `"clients":[…]` だけを書く。既定 (真) の応答は 1 バイトも変わらない。
fn push_tables(out: &mut String, hosts: bool, hosts_json: &[String], clients_json: &[String]) {
    if hosts {
        let _ = write!(out, "\"hosts\":[{}],", hosts_json.join(","));
    }
    let _ = write!(out, "\"clients\":[{}],", clients_json.join(","));
}

/// 預かっていないときに `/status` の `canary` に出す文字列 (T15.12)。
///
/// **canary が `off` で 1 回も回っていないときの `canary::status_json()` と 1 バイト同じ**
/// (`secs` は `canary::SECS` = 60 の既定)。縛っているのは
/// `proxy-metrics-watch` の単体テスト
/// `canary::tests::the_default_canary_status_is_byte_identical_to_off`。
///
/// **canary 側の静的な既定は `Mode::Auto`** (`canary.rs` の `static MODE`) なので、誰も預けないまま
/// `/status` を組む処理系では、`auto` ではなくここの `off` の形が出る (製品のバイナリは
/// `crates/run/src/startup.rs` が待ち受けを立てる前に必ず `canary::configure` を呼ぶので `/status` は変わらない)。
pub const CANARY_STATUS_UNSET: &str = concat!(
    "{\"mode\":\"off\",\"secs\":60,\"runs\":0,\"failures\":0,",
    "\"at\":0,\"host\":\"\",\"dns_ms\":0,\"connect_ms\":0,\"ipv6_connect_ms\":null,\"error\":null,",
    // IPv6 側の 1 本を試した回数と試さなかった回数 (T18.1。末尾に足しただけ)
    "\"ipv6_runs\":0,\"ipv6_skipped\":0}"
);

/// `/status` の `canary` を組む口 (**上の層 `canary` が 1 回だけ預ける**。T15.12)。
///
/// canary はクレートを割って 1 つ上の層 (`proxy-metrics-watch`) へ上げたので、下のここからは
/// 直に呼べない (`kernel::set_state_file_errors` と同じ形)。**預ける前は
/// [`CANARY_STATUS_UNSET`]** = canary が `off` のときと同じ文字列。
static CANARY_STATUS: std::sync::OnceLock<fn() -> String> = std::sync::OnceLock::new();

/// 上の層が組み立ての口を預ける (`canary::configure` / `canary::tick` から)。
pub fn set_canary_status(f: fn() -> String) {
    let _ = CANARY_STATUS.set(f);
}

/// `/status` の `canary` の中身 (預かっていなければ [`CANARY_STATUS_UNSET`])。
pub(super) fn canary_status_json() -> String {
    match CANARY_STATUS.get() {
        Some(f) => f(),
        None => CANARY_STATUS_UNSET.to_string(),
    }
}

/// `/status` の「この環境で何が読めるか」(T14.15) と canary (T14.10)。
///
/// `settings` / `blocklist` / `state_file` は**上の層が組んだものを受け取る**
/// ([`StatusExtras`])。ここから直に呼べるのは下の層だけ。
pub(super) fn push_env(out: &mut String, extra: &StatusExtras<'_>, cache_json: &str) {
    let _ = write!(
        out,
        "\"log_level\":\"{}\",\"settings\":{},\"dns\":{},\"canary\":{},\"ipv6\":{},\"connect_negative\":{},\"blocklist\":{},\"state_file\":{},\"capabilities\":{},\"cache\":{},",
        crate::log::current_level().as_str().trim(),
        extra.settings,
        crate::dns::status_json(),
        // 利用者の要求が無い時間帯の名前解決と TCP 接続 (最後の 1 回。T14.10)
        canary_status_json(),
        crate::net::ipv6_status_json(),
        // 続けて時間切れになった宛先を待たずに断る表 (T36.8)
        crate::net::connect_negative_status_json(),
        extra.blocklist,
        extra.state_file,
        crate::sysinfo::capabilities::status_json(),
        cache_json
    );
}

/// オリジン接続プールの破棄理由内訳とヒット率 (`proxy-origin::PoolStats` と 1 対 1。T46.12)。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OriginPoolStats {
    pub hits: u64,
    pub misses: u64,
    pub discard_expired: u64,
    pub discard_peer_closed: u64,
    pub discard_stray_bytes: u64,
    pub discard_io_error: u64,
    pub discard_evicted: u64,
}

impl OriginPoolStats {
    /// プールヒット率 (`hits / (hits + misses)`)。試行 0 回なら `0.0`。
    pub fn hit_ratio(&self) -> f64 {
        let total = self.hits.saturating_add(self.misses);
        if total == 0 {
            0.0
        } else {
            self.hits as f64 / total as f64
        }
    }
}

static ORIGIN_POOL_STATS: std::sync::OnceLock<fn() -> OriginPoolStats> = std::sync::OnceLock::new();

/// 上の層 (`crates/run` 等) がオリジン接続プールの統計読み出し口を 1 回だけ登録する (T46.12)。
pub fn set_origin_pool_stats(f: fn() -> OriginPoolStats) {
    let _ = ORIGIN_POOL_STATS.set(f);
}

/// 登録済みオリジン接続プールの統計を返す (未登録ならすべて 0。T46.12)。
pub fn origin_pool_stats() -> OriginPoolStats {
    ORIGIN_POOL_STATS
        .get()
        .map_or_else(OriginPoolStats::default, |f| f())
}
