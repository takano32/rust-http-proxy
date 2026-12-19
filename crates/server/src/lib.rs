//! 認証なしの HTTP/HTTPS(CONNECT) フォワードプロキシ本体。
//!
//! 下の層は別クレートに分けてある ([`proxy_base`] / [`proxy_cache`] / [`proxy_metrics`])。
//! **外部クレートは 1 つも使っていない** — 分けているのは、1 クレートが大きいと
//! `rustc` が全部を一度に抱えてビルドの最大 RSS がそのまま増えるため
//! (実測: 18,276 行 1 クレートで 330 MB、動作環境の上限は 120 MB)。

mod admit;
use admit::{ACCEPT_ERROR_BACKOFF, Admission, Parts, admit, reject_overloaded, spawn_connection};

mod conn;
pub mod idle;
mod listener;

pub use conn::{Conn, Step, attach_origin_rtt, run_conn};
use conn::{OpenGuard, OverflowGuard};

use listener::{apply_client_keepalive, desired_inherited, inherit_on_listener, take_backlog};
// 下の層をこのクレートの名前空間にも出す (`rust_http_proxy::config` のような書き方が、
// 本体でも結合テストでもそのまま通るようにするため)。
pub use proxy_base::{
    cli, clock, envfile, httpdate, json, log, log_at, log_debug, log_error, log_info, log_trace,
    log_warn, minrate, sync, timeout, via,
};
pub use proxy_blocklist::blocklist;
pub use proxy_cache::cache;
pub use proxy_config::config;
pub use proxy_endpoints::endpoints;
pub use proxy_http::{freshness, http};
pub use proxy_metrics::{
    anomaly, canary, daily, events, history, hostseries, kernel, metrics, persist, persist_recent,
    profile, recent, rrd, slo, snapshots, trace,
};
pub use proxy_msg::{body, clientio, headers, response};
pub use proxy_net::{acl, dns, net};
pub use proxy_origin::{Upstream, origin, pool, request, tls};
pub use proxy_prom::prom;
pub use proxy_reload::reload;
pub use proxy_selfbench as selfbench;
pub use proxy_sys::signal;
#[cfg(target_os = "linux")]
pub use proxy_sys::sys;
pub use proxy_sysinfo::sysinfo;
pub use proxy_tunnel::{sni, tunnel};
pub use proxy_workers::workers;

use std::io::{self, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use cache::Cache;
use config::Config;
use metrics::Metrics;

/// 動いているバイナリの版 (`build.rs` が作る `PROXY_VERSION`)。
///
/// `CARGO_PKG_VERSION` + git の短いハッシュ (`0.18.0+144b992`、作業ツリーが汚れていれば
/// `-dirty`)。git や `.git` の無い環境でビルドしたときは `0.18.0+unknown`。
/// **デプロイ先でどのコミットが動いているかを知るため**のもので、起動ログ・`-V`・
/// `/status` の 3 か所に同じ文字列を出す (T12.6)。
pub const VERSION: &str = env!("PROXY_VERSION");

/// ビルドの種類 = cargo のプロファイル名 (`build.rs` が作る `PROXY_BUILD`。T28.42)。
///
/// `cargo build --release` なら `release`、`--profile dist` なら `dist`、`cargo build` /
/// `cargo test` なら `debug`。どの最適化で作ったバイナリかを外から見るためのもので、
/// `-V`・`--check`・`/status` の `build` に出す。
pub const BUILD: &str = env!("PROXY_BUILD");

// `build.rs` の読み方の単体の試験 (ビルドスクリプトは自分の試験を持てない)
#[cfg(test)]
#[path = "../build_profile.rs"]
mod build_profile;

const FORBIDDEN_RESPONSE: &[u8] = b"HTTP/1.1 403 Forbidden\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
Content-Length: 13\r\n\
Connection: close\r\n\
\r\n\
403 Forbidden";

/// accept したときに分かる接続の素性 (要求ごとにも接続ごとにも引き直さない)。
#[derive(Clone, Copy)]
pub struct Accepted {
    /// 相手のアドレス (`accept` の戻り値。`getpeername` を呼ばない)
    pub peer: std::net::SocketAddr,
    /// 受けた待ち受けポート (自分宛て判定に使う。`getsockname` を呼ばない)
    pub local_port: u16,
}

/// 接続の通し番号。
static CONN_COUNTER: AtomicUsize = AtomicUsize::new(1);

/// 同時接続数の見張り (待ち受けソケット全体で 1 つ共有する)。
#[derive(Default)]
pub struct Limiter {
    open: AtomicUsize,
    /// 上限の外で受けている「自分宛てかもしれない」接続の数 (T13.2)
    overflow: AtomicUsize,
    /// 上限に当たったことを最後に警告した時刻 (epoch 秒)。1 分に 1 回だけ出す
    warned: AtomicUsize,
}

impl Limiter {
    pub fn new() -> Arc<Limiter> {
        Arc::new(Limiter::default())
    }

    /// 今開いている接続の数。
    pub fn open(&self) -> usize {
        self.open.load(Ordering::Relaxed)
    }
}

const OVERLOAD_RESPONSE: &[u8] = b"HTTP/1.1 503 Service Unavailable\r\n\
Retry-After: 1\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
Content-Length: 23\r\n\
Connection: close\r\n\
\r\n\
503 Service Unavailable";

/// 上限に当たっていても受ける「自分宛てかもしれない」接続の本数 (T13.2)。
///
/// accept の時点では要求が読めないので、上限に当たって席も作れないときは、この本数までは
/// 受けてスレッドを起こし、**要求行と `Host` を読んでから**決める (内部エンドポイント =
/// T12.3 の自分宛て判定なら普通に応答、それ以外は 503 で閉じる)。狙いは
/// 「上限に当たっている最中でも `/status` が取れる」ことだけなので枠は小さくてよい
/// (1 本では、監視が取りに来たときに他の接続が枠を使っていると空振りする)。
const OVERFLOW_SLOTS: usize = 4;

/// 上限の外で受けた接続が要求行を送ってくるのを待つ上限 (T13.2)。
///
/// 枠は [`OVERFLOW_SLOTS`] 本しかないので、黙ったままの接続に長く占領させない
/// (占領されると監視が `/status` を取れない)。`PROXY_TIMEOUT_SECS` の方が短ければそちら。
const OVERFLOW_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// 待ち受けソケットから接続を受け、1 本ごとにスレッドを起こす。
/// `config_of` は接続ごとに最新の設定を取り出す (`.env` の再読込に追従するため)。
#[allow(clippy::too_many_arguments)]
pub fn serve(
    listener: TcpListener,
    config_of: impl Fn() -> Arc<Config>,
    limiter: Arc<Limiter>,
    workers: Arc<workers::Workers>,
    metrics: Arc<Metrics>,
    cache: Arc<Cache>,
    upstream: Arc<Upstream>,
    park: Option<Arc<idle::IdleWatch>>,
) {
    // 本体は単相化せず 1 本にまとめる (起動時に 1 回しか呼ばれない冷たい経路)
    serve_inner(
        listener, &config_of, limiter, workers, metrics, cache, upstream, park,
    );
}

#[allow(clippy::too_many_arguments)]
fn serve_inner(
    listener: TcpListener,
    config_of: &dyn Fn() -> Arc<Config>,
    limiter: Arc<Limiter>,
    workers: Arc<workers::Workers>,
    metrics: Arc<Metrics>,
    cache: Arc<Cache>,
    upstream: Arc<Upstream>,
    park: Option<Arc<idle::IdleWatch>>,
) {
    // 待ち受けポートは接続ごとに引かない (accept したソケットのローカルポートは待ち受けと同じ)
    let local_port = listener
        .local_addr()
        .map(|a| a.port())
        .unwrap_or_else(|_| config_of().port);
    // Linux では accept したソケットが待ち受けの TCP_NODELAY / SO_RCVTIMEO / SO_SNDTIMEO を
    // 引き継ぐ。待ち受けに 1 回当てておけば、接続ごとの setsockopt 3 回が要らない (T9.3)。
    // 当たらなかった環境では None のままで、従来どおり接続ごとに設定する。
    // timeout 0 (= 無期限、T10.6) も `timeval {0, 0}` としてそのまま継承させる。
    // 読みは 1 要求目の要求行を待つ長さ (`PROXY_HEADER_TIMEOUT_SECS` との小さい方。T28.0)、
    // 書きは `PROXY_TIMEOUT_SECS`。持つのは `(書き, 読み)` の組
    let mut inherited = inherit_on_listener(&listener, &config_of());
    // 当てる前に握手を終えて accept 待ちの列に載っている接続は、待ち受けのオプションを
    // 継承していない (Linux は握手が済んだ時点で待ち受けを写す)。起動直後に再接続してくる
    // クライアントがこれを踏むと無期限のまま扱われるので、いま列にある分を先に引き取り、
    // その接続だけ接続ごとに設定する (T28.30)。費用は起動時と当て直したときの数回だけ
    let mut backlog = take_backlog(&listener);
    // 日付の変わり目に `/snapshot` を 1 枚組む閉包を履歴スレッドへ預ける (T14.34)。
    // 組み立ては要求で来たときと同じ関数で、**下の層 (`proxy-metrics`) から上の層を
    // 呼ばない**ためにここで預ける。書くかどうかを決めるのは `snapshots::configure`
    // (`PROXY_STATS_PERSIST=off` では呼ばれないので、預けても 1 ファイルも書かない)
    let live_max_conns = Arc::new(AtomicUsize::new(config_of().max_conns));
    {
        let cfg = config_of();
        if live_max_conns.load(Ordering::Relaxed) != cfg.max_conns {
            live_max_conns.store(cfg.max_conns, Ordering::Relaxed);
        }
        if let Some(p) = park.as_ref() {
            p.update_burst_limits(cfg.max_conns, cfg.burst_percent);
        }
        if let Some(p) = park.as_ref() {
            p.update_burst_limits(cfg.max_conns, cfg.burst_percent);
        }
        let workers = Arc::clone(&workers);
        let max_conns = Arc::clone(&live_max_conns);
        endpoints::register_snapshot(endpoints::SnapshotSource {
            metrics: Arc::clone(&metrics),
            cache: Arc::clone(&cache),
            port: local_port,
            version: VERSION,
            build: BUILD,
            lite: cfg.lite,
            readonly: cfg.endpoints_readonly,
            concurrency: Box::new(move || {
                let (live_threads, idle_threads, queued_jobs) = workers.counts();
                crate::metrics::Concurrency {
                    max_conns: max_conns.load(Ordering::Relaxed),
                    max_threads: workers.max_threads(),
                    live_threads,
                    idle_threads,
                    queued_jobs,
                }
            }),
        });
    }
    let parts = Parts {
        limiter: &limiter,
        workers: &workers,
        metrics: &metrics,
        cache: &cache,
        upstream: &upstream,
        park: park.as_ref(),
        local_port,
    };
    loop {
        // incoming() は accept() の戻り値のアドレスを捨てるので accept() を直接呼ぶ
        // (接続ごとの getpeername が 1 回減る)
        let from_backlog = !backlog.is_empty();
        let accepted = match backlog.pop_front() {
            Some(v) => Ok(v),
            None => listener.accept(),
        };
        let (mut stream, peer) = match accepted {
            Ok(v) => v,
            // 待ち受けに載せた SO_RCVTIMEO は accept() にも効くので、接続が来ないまま
            // timeout 秒たつと WouldBlock で戻ってくる。これは異常ではないので
            // ログも待ちも無しに待ち直す (下の「その他のエラー」より必ず先に拾うこと)。
            // timeout 0 (= 無期限) なら accept は戻ってこないが、このループが空振りの
            // 合間にしていることは無い (設定は接続ごとに config_of() で引き直す) ので、
            // 無期限に待って構わない。
            // 割り込みと「相手が accept 前に切った」も同じくすぐ次へ
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                        | io::ErrorKind::ConnectionAborted
                ) =>
            {
                continue;
            }
            Err(e) => {
                // 記述子を使い切ったとき (EMFILE/ENFILE) は何度呼んでも同じ失敗が返る。
                // そのまま回すと 1 コアを 100% 使いながらログを溢れさせるので少し待つ
                log_error!(None, "accept failed: {}", e);
                // 出来事の時系列に 1 件 (**1 時間に初めて起きたときだけ**。T14.11)
                events::note_accept_error(&e);
                std::thread::sleep(ACCEPT_ERROR_BACKOFF);
                continue;
            }
        };
        let cfg = config_of();
        // 接続元の ACL (`PROXY_ALLOW_CLIENTS`。T14.18)。**要求を読まずにここで閉じる**ので、
        // 内部エンドポイントも含めて何も見せない (公開ポートで個票を出さないため)。
        // 断るのに応答は返さない — 誰が叩いているか分からない相手に、ここに何が居るかを
        // 教えないため (503 を返す上限のときとは目的が違う)。
        // T13.2 の「上限の外の枠」より**前**に置く (枠は自分宛ての要求のためのもので、
        // そもそも繋がせない相手には要らない)。**認証ではない**。
        // 既定 (空) の費用は `is_empty()` の分岐 1 回だけで、照合には入らない
        if !cfg.allow_clients.is_empty() && !cfg.allow_clients.allows(peer.ip()) {
            metrics
                .rejected_client_acl
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            log_debug!(
                None,
                "closing connection from {} (not in PROXY_ALLOW_CLIENTS)",
                peer.ip()
            );
            drop(stream);
            continue;
        }
        // この接続が継承したのは「今 待ち受けに当たっている値」(タイムアウト + TCP keepalive。T45.17)。
        // 定常時は待ち受けからの継承だけで完結し、接続あたりの `setsockopt` は 0 回になる。
        // 非継承環境・起動/再読込直後のバックログ・.env の再読込で値が変わった直後だけは
        // 食い違うので、その接続だけ従来どおり接続ごとに当て直す。
        let want = desired_inherited(&cfg);
        let matched = inherited.is_some_and(|cur| !from_backlog && cur == want);
        let conn_inherited = matched.then_some(want.read);
        if !matched {
            apply_client_keepalive(&stream, cfg.tcp_keepalive, inherited.is_some());
        }
        if !matched && inherited.is_some() && !from_backlog {
            // 待ち受けに当て直す (次の接続から効く)。その前に握手を終えた分は古い値のままなので、
            // 起動時と同じく先に引き取って接続ごとに設定する
            inherited = inherit_on_listener(&listener, &cfg);
            backlog.extend(take_backlog(&listener));
        }
        // 生きているスレッドの上限も `.env` の再読込で変わる (T11.6)。当て直すのは
        // 食い違ったときだけで、接続ごとにかかるのは `Relaxed` の読みが 1 回
        // (`PROXY_MAX_CONNS` と同じく、接続ごとに引いた設定をそのまま使う)
        if cfg.max_threads != workers.max_threads() {
            workers.set_limit(cfg.max_threads);
        }
        let overflow = match admit(&parts, &cfg, peer) {
            Admission::Accept { overflow } => overflow,
            Admission::Overloaded => {
                reject_overloaded(&mut stream, conn_inherited.is_none(), &cfg);
                continue;
            }
        };
        // 接続元 1 つの追跡 (`PROXY_TRACE_CLIENT`。T14.27)。**接続元を見るのはここだけ**で、
        // 一致した接続には `Conn::new` が枠 (`ConnSlot`) に旗を立てる。以降は
        // 要求ごとにその旗を読む分岐 1 回で済む (文字列の比較も設定の引き直しもしない)。
        // 既定 (空) の費用は `is_some_and` の分岐 1 回だけで、照合にも入らない。
        // `.env` で書き換えると**次に来る接続から**効く (開いている接続の旗は動かない)
        let traced = cfg
            .trace_client
            .is_some_and(|ip| ip == net::canonical_addr(peer).ip());
        spawn_connection(&parts, stream, peer, overflow, cfg, conn_inherited, traced);
    }
}
