//! 待ち受けソケットのオプション継承・バックログ回収・クライアント側 TCP keepalive。

use std::io;
use std::net::{TcpListener, TcpStream};

use crate::{config, log_error};
#[cfg(target_os = "linux")]
use crate::{log_debug, sys};
use config::Config;

/// 待ち受けソケットに「accept した接続へ引き継がせるオプション」を当てる。
/// 当たったら継承させた `timeout` を返す (当たらなければ `None` = 接続ごとに設定する)。
///
/// `timeout` が `Duration::ZERO` (= 無期限) でも当たる。Linux の `timeval {0, 0}` が
/// 「タイムアウト無し」そのものなので、無期限のときこそ継承させた方が安い
/// (継承しないと接続ごとに `set_write_timeout(None)` / `set_nodelay` / `set_read_timeout(None)`
/// の 3 回を払う。実測: 1 接続 1 要求 で setsockopt 3.00 → 0.00 回/接続)。
/// 待ち受けソケットへ継承設定したオプションの組 (T9.3 / T28.0 / T45.17)。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Inherited {
    pub(crate) write: std::time::Duration,
    pub(crate) read: std::time::Duration,
    pub(crate) keepalive: Option<config::TcpKeepalive>,
}

pub(crate) fn desired_inherited(cfg: &Config) -> Inherited {
    let (write, read) = listener_timeouts(cfg);
    Inherited {
        write,
        read,
        keepalive: cfg.tcp_keepalive,
    }
}

pub(crate) fn inherit_on_listener(listener: &TcpListener, cfg: &Config) -> Option<Inherited> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        let want = desired_inherited(cfg);
        let fd = listener.as_raw_fd();
        if let Err(e) = sys::inherit_socket_options(fd, want.read, want.write) {
            log_debug!(
                None,
                "listener socket options not inherited ({}); setting them per connection",
                e
            );
            return None;
        }
        let ka = match want.keepalive {
            Some(k) => sys::set_keepalive(fd, k.idle_secs, k.intvl_secs, k.count),
            None => sys::disable_keepalive(fd),
        };
        if let Err(e) = ka {
            log_debug!(
                None,
                "listener TCP keepalive not inherited ({}); setting them per connection",
                e
            );
            return None;
        }
        Some(want)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (listener, cfg);
        None
    }
}

/// いま accept 待ちの列に載っている接続を、待たずに全部引き取る (T28.30)。
///
/// 待ち受けを一時だけ非ブロッキングにして `WouldBlock` まで accept する。accept した接続は
/// 非ブロッキングを引き継がない (`accept4` に `SOCK_NONBLOCK` を渡していない)。
/// 非ブロッキングにできなければ何も引き取らない (今までどおり)。
pub(crate) fn take_backlog(
    listener: &TcpListener,
) -> std::collections::VecDeque<(TcpStream, std::net::SocketAddr)> {
    let mut out = std::collections::VecDeque::new();
    if listener.set_nonblocking(true).is_err() {
        return out;
    }
    loop {
        match listener.accept() {
            Ok(v) => out.push_back(v),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    if let Err(e) = listener.set_nonblocking(false) {
        log_error!(None, "could not make the listener blocking again: {}", e);
    }
    out
}

/// 待ち受けに継承させる `(書き, 読み)` のタイムアウト (T28.0)。
///
/// 書きは `PROXY_TIMEOUT_SECS`、読みは 1 要求目の要求行の 1 バイト目を待つ長さ
/// ([`config::first_read_timeout`])。読みを継承させておけば、黙った接続を
/// `PROXY_HEADER_TIMEOUT_SECS` で切るのに接続ごとの `setsockopt` が要らない。
pub(crate) fn listener_timeouts(cfg: &Config) -> (std::time::Duration, std::time::Duration) {
    (
        cfg.timeout,
        config::first_read_timeout(cfg.timeout, cfg.header_timeout),
    )
}

/// accept したクライアント側のソケットに TCP keepalive を当てる (T14.52)。
///
/// `setsockopt` 4 回 (`SO_KEEPALIVE` / `TCP_KEEPIDLE` / `TCP_KEEPINTVL` / `TCP_KEEPCNT`)。
/// 失敗しても接続は続ける (当たらなければ「消えた相手」が今までどおり
/// `idle_timeout` になるだけで、中継そのものには関係がない) が、**毎接続 warn を
/// 出すと溢れる**ので `debug` に落とす。Linux 以外では何もしない。
fn set_client_keepalive(stream: &TcpStream, k: config::TcpKeepalive) {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        if let Err(e) = sys::set_keepalive(stream.as_raw_fd(), k.idle_secs, k.intvl_secs, k.count) {
            log_debug!(
                None,
                "could not set TCP keepalive on the client socket: {}",
                e
            );
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (stream, k);
}

/// 非継承経路・バックログ・`.env` 切替直後の接続に TCP keepalive (または無効化) を当て直す (T45.17)。
pub(crate) fn apply_client_keepalive(
    stream: &TcpStream,
    want: Option<config::TcpKeepalive>,
    listener_inherited: bool,
) {
    match want {
        Some(k) => set_client_keepalive(stream, k),
        None if listener_inherited => {
            #[cfg(target_os = "linux")]
            {
                use std::os::fd::AsRawFd;
                if let Err(e) = sys::disable_keepalive(stream.as_raw_fd()) {
                    log_debug!(
                        None,
                        "could not disable TCP keepalive on the client socket: {}",
                        e
                    );
                }
            }
            #[cfg(not(target_os = "linux"))]
            let _ = stream;
        }
        None => {}
    }
}

#[cfg(all(test, target_os = "linux"))]
mod keepalive_inherit_tests {
    use super::*;
    use std::os::fd::AsRawFd;

    /// T45.17: `inherit_on_listener` で待ち受けへ載せた TCP keepalive が accept 接続へ継承され、
    /// `.env` 相当の変更時にバックログ分も `apply_client_keepalive` で反映されること。
    #[test]
    fn listener_keepalive_inheritance_and_backlog_reapply() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let mut cfg =
            config::Config::new("8080", None, None, std::time::Duration::from_secs(5)).unwrap();
        cfg.tcp_keepalive = Some(config::TcpKeepalive {
            idle_secs: 15,
            intvl_secs: 4,
            count: 2,
        });

        let inherited = inherit_on_listener(&listener, &cfg).expect("Linux listener inheritance");
        assert_eq!(inherited, desired_inherited(&cfg));

        // 定常時の新規接続: `set_client_keepalive` を呼ばなくても継承済み
        let _c1 = TcpStream::connect(addr).unwrap();
        let (a1, _) = listener.accept().unwrap();
        assert_eq!(
            sys::keepalive_of(a1.as_raw_fd()).unwrap(),
            sys::Keepalive {
                on: true,
                idle_secs: 15,
                intvl_secs: 4,
                count: 2,
            }
        );

        // 切替前に握手を終えてバックログに載った接続を作る
        let _c_backlog = TcpStream::connect(addr).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(10));

        // `.env` 再読込で off へ切り替えた想定: 待ち受けを更新し、バックログ分を回収して当て直す
        cfg.tcp_keepalive = None;
        let updated = inherit_on_listener(&listener, &cfg).expect("disable keepalive on listener");
        assert_eq!(updated.keepalive, None);
        let mut backlog = take_backlog(&listener);
        let (bl_stream, _) = backlog.pop_front().expect("backlogged connection");
        // バックログ分は切替前の on を継承しているので、apply_client_keepalive で off に落とす
        assert!(sys::keepalive_of(bl_stream.as_raw_fd()).unwrap().on);
        apply_client_keepalive(&bl_stream, cfg.tcp_keepalive, true);
        assert!(!sys::keepalive_of(bl_stream.as_raw_fd()).unwrap().on);

        // 切替後の新規接続は setsockopt なしで off を継承する
        let _c2 = TcpStream::connect(addr).unwrap();
        let (a2, _) = listener.accept().unwrap();
        assert!(!sys::keepalive_of(a2.as_raw_fd()).unwrap().on);
    }
}
