//! 起動ログの出力 (`log_startup` と補助関数。T45.75 で `startup.rs` から分けた)。

use std::net::TcpListener;

use proxy_server::cache::{Cache, MIB};
use proxy_server::config::Config;
use proxy_server::log;
use proxy_server::net;
use proxy_server::{log_error, log_info, log_warn};

/// 起動ログ (待ち受け・出来事の `start`・設定ファイル・キャッシュ・締め切りと上限・許可の一覧)。
pub(super) fn log_startup(config: &Config, listeners: &[TcpListener], cache: &Cache) {
    log_listening(config, listeners);
    log_cache(cache);
    log_limits(config);
}

/// 待ち受けの 1 行、出来事の時系列の 1 件目、設定ファイル。
fn log_listening(config: &Config, listeners: &[TcpListener]) {
    log_info!(
        None,
        // 版を先頭に出す: デプロイ先でどのコミットが動いているかをログだけでも
        // 追えるようにするため (同じ文字列が `-V` と `/status` の `version` に出る。T12.6)。
        // 待ち受けのあとの backlog は T14.47 (128 では足りないことがあるので、効いている値が
        // ログだけで分かるようにする。カーネルは somaxconn で頭打ちにする)
        "rust-http-proxy {} (build={}) listening on {} (backlog {}, log level: {})",
        proxy_server::VERSION,
        proxy_server::BUILD,
        listeners
            .iter()
            .map(net::describe_listener)
            .collect::<Vec<_>>()
            .join(", "),
        config.listen_backlog,
        log::current_level().as_str().trim()
    );
    // 出来事の時系列の 1 件目 (`/events`。T14.11)。再デプロイの時刻を
    // `since_start_secs` から逆算しなくて済むように、版と設定の要約をここで残す。
    // **ホストの起動ごとに変わる `boot_id` の先頭 12 文字も載せる** (T24.0): 1 件の枠は 128 B で
    // 全体 (36 文字) は入らず末尾の設定が切れてしまうので、同じ起動かどうかが分かる先頭だけにする
    // (全体と、ホストの再起動の切り分けは `/status` の `boot.id`)。
    let boot = match server_boot_id() {
        Some(id) => format!(" boot {}", id.chars().take(12).collect::<String>()),
        None => String::new(),
    };
    proxy_server::events::push(
        proxy_server::events::EventKind::Start,
        &format!(
            "version {} on port {}{} (profile {}, cache {}, timeout {}s, max conns {})",
            proxy_server::VERSION,
            config.port,
            boot,
            if config.lite { "lite" } else { "default" },
            if config.cache.enabled { "on" } else { "off" },
            config.timeout.as_secs(),
            config.max_conns,
        ),
    );
    if let Some(path) = proxy_server::envfile::loaded_path() {
        log_info!(
            None,
            "settings file {} loaded ({} variables; file values override the real environment)",
            path.display(),
            proxy_server::envfile::loaded_count()
        );
    }
}

/// キャッシュの予算 (と Pterodactyl の割り当て)。
fn log_cache(cache: &Cache) {
    // 設定ではなくキャッシュの側から読む (既定の候補を開けずに次の候補へ回ったとき、
    // `dir` は開けた方になっている。T36.10)
    let c = cache.config();
    log_info!(
        None,
        "cache: {} (memory {}, disk {}, reserve {}, probe every {}s, dir {}, default TTL {}s, max object {} MiB)",
        if c.enabled { "enabled" } else { "disabled" },
        c.mem_limit,
        c.disk_limit,
        c.reserve,
        c.probe_interval.as_secs(),
        c.dir.display(),
        c.default_ttl.as_secs(),
        c.max_object_size / MIB
    );
    if c.pterodactyl {
        log_info!(
            None,
            "Pterodactyl detected (memory allocation {}, disk quota {})",
            c.mem_alloc
                .map(|m| format!("{} MiB", m / MIB))
                .unwrap_or_else(|| "unknown".to_string()),
            format!(
                "{} under {}",
                cache.disk_quota(),
                c.quota_root
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default()
            )
        );
    }
}

/// 締め切り・上限・許可の一覧。
fn log_limits(config: &Config) {
    log_info!(
        None,
        "timeout: {}s, keep-alive: {}s, origin pool: {} per host, DNS cache: {}s (keep-warm {}), canary: {} (every {}s), IPv6: {}",
        config.timeout.as_secs(),
        config.keepalive.as_secs(),
        config.pool_per_host,
        config.dns_ttl.as_secs(),
        if config.dns_warm.is_zero() {
            "off".to_string()
        } else {
            format!("{}s", config.dns_warm.as_secs())
        },
        if config.stats_persist {
            config.canary.clone()
        } else {
            format!("{} (no history thread)", config.canary)
        },
        config.canary_secs.as_secs(),
        if config.ipv6 {
            "on"
        } else {
            "off (PROXY_IPV6=on to enable)"
        }
    );
    // 上限の根拠を追えるように、決まった値と元になった記述子の上限を出す (T8.5)
    log_info!(
        None,
        "max connections: {} (open file limit {}, {} descriptors per connection)",
        if config.max_conns == 0 {
            "unlimited".to_string()
        } else {
            config.max_conns.to_string()
        },
        nofile_limit()
            .map(|n| n.to_string())
            .unwrap_or_else(|| "unknown".to_string()),
        proxy_server::config::FDS_PER_CONN
    );
    // 生きている接続スレッドの上限 (T10.5)。上限に達したら仕事は待たせる (捨てない)。
    // `.env` の再読込で変えられる (T11.6) ので、これは起動時の値
    log_info!(
        None,
        "max connection threads: {}",
        if config.max_threads == 0 {
            "unlimited".to_string()
        } else {
            config.max_threads.to_string()
        }
    );
    if !config.acl.allow_hosts.is_empty() {
        log_info!(None, "allowed hosts: {:?}", config.acl.allow_hosts);
    }
    if !config.acl.deny_hosts.is_empty() {
        log_info!(None, "denied hosts: {:?}", config.acl.deny_hosts);
    }
    // 読めた項目をそのまま出す (書き損じた項目は消えているので、ここで気づける。T14.18)
    if !config.allow_clients.is_empty() {
        log_info!(None, "allowed clients: {}", config.allow_clients);
    }
}

/// 起動ログ用に `RLIMIT_NOFILE` の soft limit を引く (読めない環境では `None`)。
fn nofile_limit() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        proxy_server::sys::max_open_files()
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// ホスト (カーネル) の起動ごとに変わる識別子 (`/proc/sys/kernel/random/boot_id`。T24.0)。
///
/// **ホストの再起動とプロセスだけの再起動を切り分ける**ために、起動の出来事の文面と
/// `/status` の `boot.id` に載せる。読めない環境は `None` (どちらも `null` / 文面から省く)。
fn server_boot_id() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        proxy_server::sys::boot_id()
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// 最初の https:// オリジンで OpenSSL を読んだ結果を 1 行 (T32.5)。起動で読んでいたときと同じ文面。
pub(super) fn log_tls_loaded(r: &Result<Option<String>, String>) {
    match r {
        Ok(Some(version)) => log_info!(None, "TLS: {} loaded", version),
        Ok(None) => log_warn!(
            None,
            "TLS: libssl not found; https:// origins are unavailable"
        ),
        Err(e) => log_error!(
            None,
            "TLS setup failed: {}; https:// origins are unavailable",
            e
        ),
    }
}
