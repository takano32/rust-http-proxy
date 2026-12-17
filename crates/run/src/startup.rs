//! 起動の段 (T34.59 で `main` (479 行) を割った)。段の順と、起動ログの文面と順は割る前と同じ。
//!
//! [`run`] が上から順に呼ぶ: malloc の調整 → 実行時の調整値 → 待ち受け → `.env` の監視 →
//! 統計と記録 → TLS → オリジンの接続 → 停止シグナル → 起動ログ → accept。

use std::net::{SocketAddr, TcpListener};
use std::process;
use std::sync::{Arc, OnceLock};
use std::thread;

use proxy_server::cache::Cache;
use proxy_server::config::Config;
use proxy_server::metrics::Metrics;
use proxy_server::net;
use proxy_server::persist::Store;
use proxy_server::pool::Pool;
use proxy_server::reload;
use proxy_server::serve;
use proxy_server::signal;
use proxy_server::tls::TlsClient;
use proxy_server::{Upstream, log_warn};
use proxy_server::{log_debug, log_error, log_info};

mod logging;
mod self_bench;

use logging::{log_startup, log_tls_loaded};
use self_bench::{loopback_target, run_self_bench};

/// オリジンへのアイドル接続を保持する時間 (長いほどプールのヒット率が上がる)。
const ORIGIN_IDLE: std::time::Duration = std::time::Duration::from_secs(60);

/// 接続プールの掃除の相手 (`.env` の監視スレッドの一巡ごとに引く)。作るのはオリジンの接続の段。
type Sweeper = Arc<OnceLock<Arc<Upstream>>>;

/// 設定を読んだあとの起動の全部 ([`crate::main`] から呼ばれる。戻らない)。
pub(crate) fn run(config: Config) {
    tune_malloc(&config);
    apply_runtime_knobs(&config);
    let (listeners, self_bench) = bind_listeners(&config);
    let (live, sweeper) = start_reload(config);
    let config = live.config();
    let (metrics, cache, store) = start_records(&config);
    let tls = build_tls(&config);
    let pool = build_upstream(&config, tls, &metrics, &sweeper);
    install_panic_flush(&cache, &metrics, &store);
    install_shutdown(&config, &cache, &metrics, &store);
    log_startup(&config, &listeners, &cache);
    serve_all(live, config, listeners, self_bench, metrics, cache, pool);
}

/// malloc のアリーナ数と mmap の閾 (**スレッドを作る前**に呼ぶ)。
#[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
fn tune_malloc(config: &Config) {
    // malloc のアリーナ数を絞る。**スレッドを作る前に呼ぶ必要がある**ので、
    // 設定を読んだ直後・待ち受けを立てる前に置く
    #[cfg(target_os = "linux")]
    if config.malloc_arenas > 0 {
        let max = config.malloc_arenas.min(i32::MAX as usize) as i32;
        if proxy_server::sys::limit_malloc_arenas(max) {
            // 掛かった上限を覚えさせる (`/status` の `memory.arenas`。T14.21)
            proxy_server::sysinfo::malloc::set_arena_max(max as usize);
        } else {
            log_debug!(None, "mallopt(M_ARENA_MAX, {}) was refused", max);
        }
    }
    // mmap の閾を固定する (動く閾を止める。T32.3)。これも**スレッドを作る前**
    #[cfg(target_os = "linux")]
    if config.malloc_mmap_threshold_kb > 0 {
        let bytes = config.malloc_mmap_threshold_kb.saturating_mul(1024);
        if !proxy_server::sys::fix_malloc_mmap_threshold(bytes) {
            log_warn!(
                None,
                "mallopt(M_MMAP_THRESHOLD, {} KiB) was refused; the threshold stays dynamic",
                config.malloc_mmap_threshold_kb
            );
        }
    }
}

/// `--lite` の起動バナーと、要求の経路が読む調整値 (IPv6・Happy Eyeballs・名前解決・canary)。
fn apply_runtime_knobs(config: &Config) {
    if config.lite {
        // ログレベルに依らず必ず出す起動バナー
        // 「統計を取らない」ではない (`/hosts` などはメモリに積む)。止めるものだけを並べる (T28.44)
        println!(
            "profile: lite (no cache, no blocklist, no saved statistics, no per-connection records, warn log level)"
        );
    }
    net::set_ipv6_enabled(config.ipv6);
    // Happy Eyeballs の間隔 (T17.6)。起動時に 1 回だけ (要求の経路は atomic を 1 回読むだけ)
    net::set_stagger(config.he_stagger);
    // 続けて時間切れになった宛先を待たずに断る長さ (T36.8。再読込でも当て直す)
    net::set_connect_negative(config.connect_negative);
    net::set_connect_negative_nonweb_strikes(config.connect_negative_nonweb_strikes);
    proxy_server::dns::set_ttl(config.dns_ttl);
    proxy_server::dns::set_negative_ttl(config.dns_negative);
    proxy_server::dns::set_warm_window(config.dns_warm);
    proxy_server::dns::set_serve_stale(config.dns_stale);
    // 名前解決の締め切りと、引かせるスレッド群の上限 (ワーカーの 1/4。T32.11)
    proxy_server::dns::set_timeout(config.dns_timeout);
    proxy_server::dns::set_resolver_limit(proxy_server::dns::resolver_limit_for_threads(
        config.max_threads,
    ));
    // canary の宛先と周期 (T14.10)。実際に回すのは履歴スレッドの周期から (`--lite` と
    // `PROXY_STATS_PERSIST=off` では履歴スレッドが無いので canary も回らない)
    proxy_server::canary::configure(&config.canary, config.canary_secs, config.canary_ipv6);
}

/// 待ち受けを開く (開けなければ終わる)。2 つ目は自己ベンチの宛先 (`PROXY_SELF_BENCH=on` のときだけ)。
fn bind_listeners(config: &Config) -> (Vec<TcpListener>, Option<SocketAddr>) {
    let listeners = match net::bind_all(&config.bind_addrs, config.port, config.listen_backlog) {
        Ok(l) => l,
        Err(e) => {
            log_error!(None, "failed to bind port {}: {}", config.port, e);
            process::exit(1);
        }
    };

    // `TCP_INFO` が読めるかを試す相手として、待ち受けソケットを 1 本覚えておく (T14.15)。
    // 判定そのものは `.env` の監視スレッドが起動時と 1 時間ごとに行う (要求の経路では触らない)
    if let Some(l) = listeners.first() {
        proxy_server::sysinfo::capabilities::set_listener(l);
    }
    // 起動時の自己ベンチ (`PROXY_SELF_BENCH=on`、既定 off。T14.43) の宛先 = **自分の待ち受け**。
    // `SERVER_PORT=0` でも実際のポートが要るので、待ち受けを開いたここで読む。
    // **既定ではこの `then` の判定 1 回だけ**で、自己ベンチのコードは 1 命令も走らない
    let self_bench = config
        .self_bench
        .then(|| listeners.first().and_then(|l| l.local_addr().ok()))
        .flatten()
        .map(loopback_target);
    (listeners, self_bench)
}

/// 設定をプロセス全体に置き、`.env` の監視スレッドを起こす。
fn start_reload(config: Config) -> (Arc<reload::Live>, Sweeper) {
    // 追跡リングの使用有無を初期設定に合わせる (T45.8)
    proxy_server::trace::set_enabled(config.trace_client.is_some());
    let live = reload::Live::new(config);
    // 接続プールの掃除は専用スレッドを立てず、.env の監視スレッドの一巡ごとに行う
    let sweeper: Arc<std::sync::OnceLock<Arc<Upstream>>> = Arc::new(std::sync::OnceLock::new());
    let _reload = {
        let sweeper = Arc::clone(&sweeper);
        let live_trace = Arc::clone(&live);
        reload::spawn(Arc::clone(&live), move || {
            proxy_server::trace::set_enabled(live_trace.config().trace_client.is_some());
            if let Some(up) = sweeper.get() {
                let n = up.pool.sweep();
                if n > 0 {
                    log_debug!(None, "origin pool: dropped {} idle connections", n);
                }
            }
        })
    };
    if _reload.is_none() {
        // `HOME` が無くて監視スレッドが立たない環境でも、何が読めるかは 1 回測る (T14.15)
        let _ = thread::Builder::new()
            .name("capabilities".into())
            .spawn(proxy_server::sysinfo::capabilities::refresh);
    }
    (live, sweeper)
}

/// 統計・キャッシュ・状態ファイル・記録のリング・履歴スレッド。
fn start_records(config: &Config) -> (Arc<Metrics>, Arc<Cache>, Option<Arc<Store>>) {
    let metrics = Arc::new(Metrics::new());
    // `--lite` では `/connections` に登録しない (空の一覧を返す。T1.4 の方針。T13.4)
    metrics.conns.set_enabled(!config.lite);
    // `--lite` では段階の時計も読まない (`/profile` は off。T14.3)
    proxy_server::profile::set_enabled(!config.lite);
    // CONNECT の最初のバイトから SNI を覗くか (`PROXY_PEEK_SNI`、既定 `on` = 443 だけ。T14.38)
    proxy_server::sni::set_peek(config.peek_sni);
    let _profile = (!config.lite)
        .then(|| proxy_server::profile::spawn(Arc::clone(&metrics), config.profile_sample_ms));
    let cache = Arc::new(Cache::new(config.cache.clone()));
    let _probe = Cache::spawn_probe(&cache);
    let store = if config.stats_persist {
        proxy_server::persist::Store::default_path()
            .and_then(|p| proxy_server::persist::start(p, &metrics))
    } else {
        None
    };
    let store = store.map(|(s, _handle)| s);
    // 記録のリングの置き場を満杯のぶん確保して触る (T17.8)。RSS を起動直後から天井の
    // 近くに置き、そこから増えたらそのまま「増えた」と読めるようにする。状態ファイルを
    // 読み戻したあとに置いたが、読み戻した件はそのまま残る (前でも後でも同じ結果)。
    // `--lite` は「使わないときに一切コストがかからない」の対象なので触らない。
    // Linux 以外は今までどおり (満ちるまで伸びる)
    #[cfg(target_os = "linux")]
    if !config.lite {
        let t = std::time::Instant::now();
        let bytes = metrics.prefault_rings(config.stats_persist);
        log_info!(
            None,
            "record rings prefaulted: {} KiB in {:.1} ms",
            bytes / 1024,
            t.elapsed().as_secs_f64() * 1000.0
        );
    }
    if let Some(s) = &store {
        proxy_server::blocklist::set_store(Arc::clone(s));
    }
    // 日次の要約 (`$HOME/.rust-http-proxy.daily.jsonl`。T14.20)。書くのは履歴スレッドで、
    // `PROXY_STATS_PERSIST=off` ではここを呼ばないので 1 行も書かない
    if config.stats_persist {
        proxy_server::daily::configure_with_build(
            proxy_server::daily::default_path(),
            proxy_server::VERSION,
            proxy_server::BUILD,
        );
        // 日次の `/snapshot` (`$HOME/.rust-http-proxy/snapshots/`。T14.34)。書くのも
        // 履歴スレッドで、組み方は `serve` が預ける。`PROXY_SNAPSHOT_DAYS=0` で止まる
        proxy_server::snapshots::configure(
            proxy_server::snapshots::default_dir(),
            config.snapshot_days,
        );
    }
    // 異常の自動検知の閾 (T14.23)。判定するのは履歴スレッドなので、渡すのは
    // 同時接続の上限と、山と見なす本数 (T14.6 の写真と同じ閾) の 2 つだけ
    proxy_server::anomaly::configure(config.max_conns, config.burst_at);
    // SLO の 4 つの閾 (`PROXY_SLO`。T14.50)。判定するのも履歴スレッドで、
    // 5 秒の標本 1 本ごとに 4 つを当てて時間ごとの達成率に足す (`/slo`)
    proxy_server::slo::configure(proxy_server::slo::Thresholds {
        connect_p50_ms: config.slo.connect_p50_ms,
        connect_p95_ms: config.slo.connect_p95_ms,
        error_rate: config.slo.error_rate,
        dns_miss_per_connect: config.slo.dns_miss_per_connect,
    });
    // 永続化しないなら履歴スレッドも起動しない (/history とダッシュボードのグラフは空になる)
    let _history = config.stats_persist.then(|| {
        proxy_server::history::spawn(Arc::clone(&metrics), Arc::clone(&cache), store.clone())
    });
    (metrics, cache, store)
}

/// https:// オリジンのための TLS (OpenSSL は最初の https:// オリジンで読む)。
fn build_tls(config: &Config) -> Option<TlsClient> {
    if !config.tls_enabled {
        log_info!(
            None,
            "TLS: disabled (PROXY_TLS=off); https:// origins are unavailable"
        );
        None
    } else {
        // **OpenSSL は最初の https:// オリジンへの取得のときに読む** (T32.5)。CA の束の解析が起動の
        // 主スレッドの 70% (callgrind で 1.77 億 Ir)、dlopen と合わせて RSS 約 5.5 MB で、CONNECT だけの
        // 置き場では使われていなかった。読めるかどうかは `--check` が今ここで読んで確かめる。
        // 指定された CA ファイルが開けないことだけは、今までどおり起動で止める
        if let Some(path) = config.tls_ca_file.as_ref()
            && let Err(e) = std::fs::File::open(path)
        {
            log_error!(None, "TLS setup failed: CA file {}: {}", path.display(), e);
            process::exit(1);
        }
        log_info!(
            None,
            "TLS: OpenSSL will be loaded on the first https:// origin (certificate verification {}{})",
            if config.tls_verify { "on" } else { "OFF" },
            config
                .tls_ca_file
                .as_ref()
                .map(|p| format!(", CA file {}", p.display()))
                .unwrap_or_default()
        );
        Some(TlsClient::deferred(
            config.tls_verify,
            config.tls_ca_file.as_deref(),
            Some(log_tls_loaded),
        ))
    }
}

/// オリジンの接続プールとブロックリスト。
fn build_upstream(
    config: &Config,
    tls: Option<TlsClient>,
    metrics: &Arc<Metrics>,
    sweeper: &Sweeper,
) -> Arc<Upstream> {
    let mut origin_pool = Pool::with_total(
        config.pool_per_host,
        config.pool_total,
        std::time::Duration::from_secs(75).max(ORIGIN_IDLE),
    );
    // 捨てるオリジン接続のカーネルの RTT をホスト別統計に足す (T14.5)
    proxy_server::attach_origin_rtt(&mut origin_pool, Arc::clone(metrics));
    let pool = Arc::new(Upstream {
        pool: origin_pool,
        tls,
    });
    register_origin_pool_stats(&pool);
    proxy_server::blocklist::configure(proxy_server::blocklist::Sources::from_config(config));
    let _ = sweeper.set(Arc::clone(&pool));
    let _blocklist = proxy_server::blocklist::spawn(Arc::clone(&pool), config.timeout);
    pool
}

/// パニックによる異常終了の直前に詳細メモリ内訳と直近ログ末尾を `.recent` へ退避するフックを張る (T45.73)。
fn install_panic_flush(cache: &Arc<Cache>, metrics: &Arc<Metrics>, store: &Option<Arc<Store>>) {
    let Some(st) = store.clone() else {
        return;
    };
    let m = Arc::clone(metrics);
    let c = Arc::clone(cache);
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let loc = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()))
            .unwrap_or_else(|| "unknown".to_string());
        log_error!(None, "panic at {}: {}", loc, info);
        st.emergency_flush(&m, &c, &format!("panic@{loc}"));
        prev(info);
    }));
}

/// 停止シグナルの後始末 (`/snapshot` を 1 枚撮り、統計と個票を書き、`/profile?res=60` を隣に書き、ballast を空にする)。
fn install_shutdown(
    config: &Config,
    cache: &Arc<Cache>,
    metrics: &Arc<Metrics>,
    store: &Option<Arc<Store>>,
) {
    // 停止シグナルで統計を状態ファイルに書き、まだ書いていない個票も落とし、
    // ballast.reserve を空にしてから終わる (Wings のディスク計測に残さない)
    let ballast =
        (config.cache.enabled && config.cache.reserve.is_on()).then(|| cache.ballast_path());
    let store = store.clone();
    let m = Arc::clone(metrics);
    let c = Arc::clone(cache);
    signal::install(
        ballast.as_deref(),
        Box::new(move || {
            // 出来事の時系列に 1 件 (シグナルハンドラではなく後始末のスレッドで走る。T14.11)
            proxy_server::events::push(
                proxy_server::events::EventKind::Shutdown,
                "stop signal received; saving statistics",
            );
            // 状態ファイルを書く前に `/snapshot` を 1 枚 (T28.20。締めの「前」)。
            // `recent` は切らずに全部入れる。後始末の上限 (`signal::GRACE` = 3 秒) の中に
            // 収まるよう、組んで書くまでにかかった時間をログに出す
            let t = std::time::Instant::now();
            let stop = proxy_server::snapshots::take_shutdown(&c);
            if let Some(path) = &stop {
                log_info!(
                    None,
                    "shutdown snapshot {} built and written in {:.1} ms",
                    path.display(),
                    t.elapsed().as_secs_f64() * 1000.0
                );
            }
            if let Some(st) = store {
                st.flush_stats(&m);
                // 最後の 5 秒ぶんの個票も書いてから終わる (T14.9)
                let n = st.write_recent(&m);
                log_info!(
                    None,
                    "statistics saved to {} ({} individual records appended)",
                    st.path.display(),
                    n
                );
            }
            // 停止の 1 枚の隣に `/profile?res=60` の全部 (T40.0。締めの「前」の CPU の材料)。
            // 状態ファイルより後にするのは、後始末の上限 (3 秒) を越えたときに失うのをこちらにするため
            let t = std::time::Instant::now();
            if let Some(path) = proxy_server::snapshots::take_shutdown_profile(&c, stop.as_deref())
            {
                log_info!(
                    None,
                    "shutdown profile {} built and written in {:.1} ms",
                    path.display(),
                    t.elapsed().as_secs_f64() * 1000.0
                );
            }
        }),
    );
}

/// 接続の受け口を立てて回す (最後の 1 つの待ち受けはこのスレッドで回すので、戻らない)。
fn serve_all(
    live: Arc<reload::Live>,
    config: Arc<Config>,
    listeners: Vec<TcpListener>,
    self_bench: Option<SocketAddr>,
    metrics: Arc<Metrics>,
    cache: Arc<Cache>,
    pool: Arc<Upstream>,
) {
    let limiter = proxy_server::Limiter::new();
    // 接続スレッドを使い回す (生成・破棄の約 16 システムコールを接続ごとに払わない)。
    // 上限は起動時の値から始め、`.env` の再読込で変わったら `serve` が当て直す (T11.6)
    let workers = Arc::new(proxy_server::workers::Workers::new(config.max_threads));
    let park = start_park(&config, &workers, &metrics);
    // 起動時の自己ベンチ (T14.43)。**待ち受けが accept を始める直前**に起こし、
    // 中で少し待ってから loopback だけで 3 秒回す (`off` ならここは `None`)
    if let Some(addr) = self_bench {
        let _ = thread::Builder::new()
            .name("selfbench".into())
            .spawn(move || run_self_bench(addr));
    }
    // 待ち受けソケットごとに accept スレッドを持つ (最後の 1 つはこのスレッドで回す)
    let mut listeners = listeners.into_iter();
    let Some(last) = listeners.next_back() else {
        log_error!(None, "no listening sockets available");
        return;
    };
    for listener in listeners {
        let shared = (
            Arc::clone(&live),
            Arc::clone(&limiter),
            Arc::clone(&workers),
            Arc::clone(&metrics),
            Arc::clone(&cache),
            Arc::clone(&pool),
            park.clone(),
        );
        if let Err(e) = thread::Builder::new().name("accept".into()).spawn(move || {
            let live = shared.0;
            serve(
                listener,
                || live.config(),
                shared.1,
                shared.2,
                shared.3,
                shared.4,
                shared.5,
                shared.6,
            )
        }) {
            log_error!(None, "failed to spawn accept thread: {}", e);
        }
    }
    drop(config);
    let l = Arc::clone(&live);
    serve(
        last,
        || l.config(),
        limiter,
        workers,
        metrics,
        cache,
        pool,
        park,
    );
}

/// アイドルな keep-alive 接続を epoll に預ける監視スレッド (作れなければ `None`)。
fn start_park(
    config: &Config,
    workers: &Arc<proxy_server::workers::Workers>,
    metrics: &Arc<Metrics>,
) -> Option<Arc<proxy_server::idle::IdleWatch>> {
    // アイドルな keep-alive 接続をスレッドから外して epoll に預ける監視スレッド。
    // 作れなければ何もせず、接続ごとにスレッドが待つ元の動きのままになる
    if config.park_idle {
        match proxy_server::idle::IdleWatch::start(Arc::clone(workers), Arc::clone(metrics)) {
            Ok(w) => {
                log_info!(
                    None,
                    "parking idle keep-alive connections (grace {}ms)",
                    config.park_grace.as_millis()
                );
                Some(w)
            }
            Err(e) if e.kind() == std::io::ErrorKind::Unsupported => {
                // Linux 以外。接続ごとにスレッドが待つ元の動きになるだけ
                log_debug!(None, "not parking idle connections: {}", e);
                None
            }
            Err(e) => {
                log_warn!(None, "cannot park idle connections: {}", e);
                None
            }
        }
    } else {
        None
    }
}

static ORIGIN_POOL_REF: std::sync::OnceLock<std::sync::Mutex<std::sync::Weak<Upstream>>> =
    std::sync::OnceLock::new();

fn register_origin_pool_stats(upstream: &Arc<Upstream>) {
    let slot = ORIGIN_POOL_REF.get_or_init(|| std::sync::Mutex::new(std::sync::Weak::new()));
    if let Ok(mut guard) = slot.lock() {
        *guard = Arc::downgrade(upstream);
    }
    proxy_server::metrics::set_origin_pool_stats(|| {
        let Some(slot) = ORIGIN_POOL_REF.get() else {
            return proxy_server::metrics::OriginPoolStats::default();
        };
        let weak = match slot.lock() {
            Ok(g) => g.clone(),
            Err(_) => return proxy_server::metrics::OriginPoolStats::default(),
        };
        let Some(up) = weak.upgrade() else {
            return proxy_server::metrics::OriginPoolStats::default();
        };
        let st = up.pool.stats();
        proxy_server::metrics::OriginPoolStats {
            hits: st.hits,
            misses: st.misses,
            discard_expired: st.discard_expired,
            discard_peer_closed: st.discard_peer_closed,
            discard_stray_bytes: st.discard_stray_bytes,
            discard_io_error: st.discard_io_error,
            discard_evicted: st.discard_evicted,
        }
    });
}
