//! 起動時の自己ベンチ (`PROXY_SELF_BENCH=on`。T45.75 で `startup.rs` から分けた)。

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::thread;

use proxy_server::log;
use proxy_server::log_info;

/// 待ち受けアドレスを「自分に繋ぎに行けるアドレス」に直す (T14.43)。
///
/// `0.0.0.0` / `[::]` で待っているときはループバックに読み替える。特定のアドレスで
/// 待っているならそのアドレスへ繋ぐ (そこが唯一の入口なので、loopback では届かない)。
pub(super) fn loopback_target(addr: SocketAddr) -> SocketAddr {
    if !addr.ip().is_unspecified() {
        return addr;
    }
    match addr {
        SocketAddr::V4(_) => SocketAddr::from((Ipv4Addr::LOCALHOST, addr.port())),
        SocketAddr::V6(_) => SocketAddr::from((Ipv6Addr::LOCALHOST, addr.port())),
    }
}

/// 起動時の自己ベンチを 1 回だけ回す (`PROXY_SELF_BENCH=on`。T14.43)。
///
/// 待ち受けが accept を始めるのを少しだけ待ってから、**loopback だけで 3 秒**
/// (内蔵のオリジンへ forward 8 並列 1.5 秒 + CONNECT 8 並列 1.5 秒)。外へは 1 バイトも出さない。
/// 結果は `/status` の `self_bench` と `/events` の `start` に残る。
///
/// **測っている間だけログ水準を warn に下げる**: 既定プロファイル (info) のままだと
/// アクセスログが数万行出て、コンソールにも CPU/要求 にも乗ってしまう (1 行 7.2 us。T10.10)。
/// `docs/status.md` の表も warn で測ってあるので、下げた方が**同じ物差し**になる。
pub(super) fn run_self_bench(addr: SocketAddr) {
    // accept ループが回り出すのを待つ (待ち受けは既に開いているので、繋ぎに行っても
    // 取りこぼしはしない。測る前の 100 ms は起動直後のばたつきを避けるためのもの)
    thread::sleep(std::time::Duration::from_millis(100));
    let level = log::current_level();
    if level > log::Level::Warn {
        log::set_level(log::Level::Warn);
    }
    let report = proxy_server::selfbench::run(addr, &|ports| {
        proxy_server::acl::set_self_bench_ports(ports)
    });
    log::set_level(level);
    log_info!(None, "{}", report.summary());
    // 出来事の時系列にも 1 件 (種類は増やさず、起動の `start` に添える。T14.11 / T14.43)
    proxy_server::events::push(proxy_server::events::EventKind::Start, &report.summary());
}

#[cfg(test)]
mod tests {
    use super::loopback_target;
    use std::net::SocketAddr;

    fn addr(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    /// T34.59: 全部のアドレスで待っているときだけループバックに読み替え、ポートは保つ。
    #[test]
    fn an_unspecified_listener_is_reached_over_loopback() {
        assert_eq!(
            loopback_target(addr("0.0.0.0:8080")),
            addr("127.0.0.1:8080")
        );
        assert_eq!(loopback_target(addr("[::]:8443")), addr("[::1]:8443"));
    }

    #[test]
    fn a_specific_listener_is_reached_at_its_own_address() {
        for a in [
            "192.0.2.7:3128",
            "127.0.0.2:80",
            "[2001:db8::1]:8080",
            "[::1]:1",
        ] {
            assert_eq!(loopback_target(addr(a)), addr(a), "{a}");
        }
    }
}
