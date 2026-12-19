//! シャットダウン・パニック時フラッシュ・待受ループ起動 (T49.32)。

use super::*;

/// パニックによる異常終了の直前に詳細メモリ内訳と直近ログ末尾を `.recent` へ退避するフックを張る (T45.73)。
pub(super) fn install_panic_flush(
    cache: &Arc<Cache>,
    metrics: &Arc<Metrics>,
    store: &Option<Arc<Store>>,
) {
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
pub(super) fn install_shutdown(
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
pub(super) fn serve_all(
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
pub(super) fn start_park(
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

pub(super) fn register_origin_pool_stats(upstream: &Arc<Upstream>) {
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
