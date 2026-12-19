use super::*;

/// 期限の順 (`Order`) の単体試験 (T36.9)。預かりの中身 (`Conn` / `tunnel::Idle`) は要らない。
#[cfg(test)]
mod order_tests {
    use super::Order;
    use std::time::{Duration, Instant};

    /// 一番古いトンネルは、HTTP がどれだけ前に並んでいても選ばれ、消せば次のトンネルになる。
    #[test]
    fn the_oldest_tunnel_is_found_past_any_number_of_http_entries() {
        let t0 = Instant::now();
        let mut o = Order::default();
        for key in 1..=239u64 {
            o.insert(t0 + std::time::Duration::from_millis(key), key, false);
        }
        o.insert(t0 + Duration::from_secs(1), 240, true);
        o.insert(t0 + Duration::from_secs(2), 241, true);
        assert_eq!(o.tunnels(), 2);
        assert_eq!(
            o.first(),
            Some((t0 + std::time::Duration::from_millis(1), 1))
        );
        let oldest = o.oldest_tunnel().unwrap();
        assert_eq!(oldest, (t0 + Duration::from_secs(1), 240));
        o.remove(oldest.0, oldest.1, true);
        assert_eq!(o.oldest_tunnel(), Some((t0 + Duration::from_secs(2), 241)));
        assert_eq!(o.tunnels(), 1);
        // HTTP を消してもトンネルの順は動かない
        o.remove(t0 + std::time::Duration::from_millis(1), 1, false);
        assert_eq!(o.tunnels(), 1);
        assert_eq!(
            o.first(),
            Some((t0 + std::time::Duration::from_millis(2), 2))
        );
        o.clear();
        assert_eq!((o.first(), o.oldest_tunnel(), o.tunnels()), (None, None, 0));
    }

    /// 追い出し 1 回 (一番古いトンネルを探して消し、預け直す) の時間は預かりの本数に比例しない。
    /// HTTP 239 本の後ろにトンネル 1 本 (前の総当たりの一番悪い形) と、HTTP 1 本の後ろにトンネル
    /// 1 本を比べる。総当たりなら 120 倍ほど開く。木の深さぶんしか開かないので 10 倍未満で見る。
    #[test]
    fn evicting_does_not_scale_with_the_parked_count() {
        fn per_evict(http: u64) -> Duration {
            let t0 = Instant::now();
            let mut o = Order::default();
            for key in 1..=http {
                o.insert(t0 + std::time::Duration::from_millis(key), key, false);
            }
            let tunnel = (t0 + Duration::from_secs(3600), http + 1);
            o.insert(tunnel.0, tunnel.1, true);
            const N: u32 = 20_000;
            // 機械の揺れを除くため 5 回測って一番速い回
            (0..5)
                .map(|_| {
                    let started = Instant::now();
                    for _ in 0..N {
                        let (d, k) = std::hint::black_box(o.oldest_tunnel()).unwrap();
                        o.remove(d, k, true);
                        o.insert(d, k, true);
                    }
                    started.elapsed() / N
                })
                .min()
                .unwrap()
        }
        let few = per_evict(1);
        let many = per_evict(239);
        assert!(
            many < few * 10,
            "預かり 240 本で {many:?}、2 本で {few:?} (本数に比例している)"
        );
    }
}

#[cfg(test)]
mod watch_tests {
    use super::*;
    use std::io::Write;
    use std::net::{TcpListener, TcpStream};
    use std::os::fd::AsRawFd;
    use std::time::Duration;

    fn dummy_watch() -> Arc<IdleWatch> {
        IdleWatch::new_unstarted(Arc::new(Workers::new(0)), Arc::new(Metrics::default()))
            .expect("epoll/eventfd should work on Linux")
    }

    #[test]
    fn timeout_ms_handles_none_past_and_sub_millisecond_ceil() {
        let now = Instant::now();
        assert_eq!(timeout_ms(None, now), -1);
        assert_eq!(timeout_ms(Some(now), now), 0);
        assert_eq!(
            timeout_ms(Some(now - std::time::Duration::from_millis(5)), now),
            0
        );
        assert_eq!(timeout_ms(Some(now + Duration::from_micros(1)), now), 1);
        assert_eq!(timeout_ms(Some(now + Duration::from_micros(1000)), now), 1);
        assert_eq!(timeout_ms(Some(now + Duration::from_micros(1001)), now), 2);
    }

    /// T45.71: `arm_fds` は初回 ADD、2 回目以降 MOD を使い、`EPOLLONESHOT` により
    /// `EPOLL_CTL_DEL` 無しで自動無効化され、再武装 (`prefer_mod = true`) で再び発火する。
    #[test]
    fn arm_fds_uses_oneshot_and_rearms_via_mod_without_del() {
        let watch = dummy_watch();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let mut client = TcpStream::connect(addr).unwrap();
        let (server, _) = listener.accept().unwrap();
        let fd = server.as_raw_fd();

        // 初回: ADD (prefer_mod = false)
        watch.arm_fds(&[fd], 42, false).unwrap();
        client.write_all(b"x").unwrap();

        let mut evs = [EpollEvent::default(); 4];
        let n = watch.epoll.wait(&mut evs, 100).unwrap();
        assert_eq!(n, 1);
        assert_eq!(evs[0].token(), 42);
        assert_ne!(evs[0].events() & EPOLLIN, 0);

        // EPOLLONESHOT により DEL を呼ばなくても再発火しない
        let n2 = watch.epoll.wait(&mut evs, 0).unwrap();
        assert_eq!(n2, 0);

        // 2 回目: MOD (prefer_mod = true) で新しい鍵に再武装すると即座に発火する
        watch.arm_fds(&[fd], 43, true).unwrap();
        let n3 = watch.epoll.wait(&mut evs, 100).unwrap();
        assert_eq!(n3, 1);
        assert_eq!(evs[0].token(), 43);

        // 未登録 fd に prefer_mod = true で呼んでも ENOENT から ADD にフォールバックする
        let (server2, _) = {
            let _c2 = TcpStream::connect(addr).unwrap();
            listener.accept().unwrap()
        };
        watch.arm_fds(&[server2.as_raw_fd()], 44, true).unwrap();
        watch.del_fds(&[fd, server2.as_raw_fd()]);
    }

    /// T45.6: `wake_if_needed` は未読の通知がある間 `waker_armed` で合流し、
    /// 読み取り・リセット後に再び鳴らせる。
    #[test]
    fn waker_coalesces_until_drained_and_reset() {
        let watch = dummy_watch();
        assert!(!watch.waker_armed.load(Ordering::SeqCst));
        watch.wake_if_needed();
        assert!(watch.waker_armed.load(Ordering::SeqCst));
        // 2 回目は no-op (armed のまま)
        watch.wake_if_needed();
        assert!(watch.waker_armed.load(Ordering::SeqCst));

        let mut evs = [EpollEvent::default(); 4];
        let n = watch.epoll.wait(&mut evs, 100).unwrap();
        assert_eq!(n, 1);
        assert_eq!(evs[0].token(), WAKE_TOKEN);
        watch.waker.drain();
        watch.waker_armed.store(false, Ordering::SeqCst);

        // 読み取り後は空
        assert_eq!(watch.epoll.wait(&mut evs, 0).unwrap(), 0);
        // 再度鳴らせる
        watch.wake_if_needed();
        assert_eq!(watch.epoll.wait(&mut evs, 100).unwrap(), 1);
    }

    /// T45.7: `epoll_ctl` をロック外で実行中に発火した事象は `in_flight > 0` の間
    /// `early_events` に退避され、取りこぼされない。
    #[test]
    fn early_events_capture_wakeup_while_park_is_in_flight() {
        let watch = dummy_watch();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let mut client = TcpStream::connect(addr).unwrap();
        let (server, _) = listener.accept().unwrap();

        // `park_any` のロック外 epoll_ctl 区間を模擬
        watch.in_flight.fetch_add(1, Ordering::SeqCst);
        let key = watch.next_key.fetch_add(1, Ordering::Relaxed);
        watch.arm_fds(&[server.as_raw_fd()], key, false).unwrap();
        client.write_all(b"ping").unwrap();

        let mut evs = [EpollEvent::default(); 4];
        let n = watch.epoll.wait(&mut evs, 100).unwrap();
        assert_eq!(n, 1);

        let mut ready = Vec::new();
        let mut expired = Vec::new();
        let (next_dl, counts) =
            watch.drain_events_and_expired(&evs[..n], Instant::now(), &mut ready, &mut expired);
        assert!(next_dl.is_none());
        assert!(counts.is_none());
        assert!(ready.is_empty());

        // `early_events` に退避されている
        {
            let mut inner = watch.inner.locked();
            let mask = inner.early_events.remove(&key);
            assert!(mask.is_some());
            assert_ne!(mask.unwrap() & EPOLLIN, 0);
        }
        watch.in_flight.fetch_sub(1, Ordering::SeqCst);
        watch.del_fds(&[server.as_raw_fd()]);
    }
}

#[test]
fn effective_tunnel_idle_tightens_under_burst_load() {
    use std::time::Duration;
    let base = Duration::from_secs(300);
    // 50% 未満は元の 300 秒を維持
    assert_eq!(
        effective_tunnel_idle(base, 49, 100, 50),
        Duration::from_secs(300)
    );
    // 50% 以上〜75% 未満は 120 秒へ短縮
    assert_eq!(
        effective_tunnel_idle(base, 50, 100, 50),
        Duration::from_secs(120)
    );
    assert_eq!(
        effective_tunnel_idle(base, 74, 100, 50),
        Duration::from_secs(120)
    );
    // 75% 以上は 60 秒へ短縮
    assert_eq!(
        effective_tunnel_idle(base, 75, 100, 50),
        Duration::from_secs(60)
    );
    assert_eq!(
        effective_tunnel_idle(base, 100, 100, 50),
        Duration::from_secs(60)
    );
    // 元から短い設定や上限無制限 (0) はそのまま
    assert_eq!(
        effective_tunnel_idle(Duration::from_secs(30), 90, 100, 50),
        Duration::from_secs(30)
    );
    assert_eq!(effective_tunnel_idle(base, 90, 0, 50), base);
}

#[test]
fn adaptive_park_grace_extends_only_when_low_load_and_low_rtt() {
    use std::time::Duration;
    let base = std::time::Duration::from_millis(3);
    assert_eq!(
        adaptive_park_grace(base, true, Some(15_000)),
        std::time::Duration::from_millis(25)
    );
    assert_eq!(adaptive_park_grace(base, true, Some(30_000)), base);
    assert_eq!(adaptive_park_grace(base, false, Some(5_000)), base);
    assert_eq!(adaptive_park_grace(base, true, None), base);
    assert_eq!(
        adaptive_park_grace(Duration::ZERO, true, Some(1_000)),
        Duration::ZERO
    );
}

#[test]
fn t49_6_bulk_order_maintains_earliest_deadline() {
    let now = Instant::now();
    let mut order = Order::default();
    for i in 1..=1_000u64 {
        let d = now + std::time::Duration::from_millis(1_000 + (1_001 - i));
        order.insert(d, i, i % 2 == 0);
    }
    assert_eq!(order.tunnels(), 500);
    let (first_d, first_k) = order.first().unwrap();
    assert_eq!(first_k, 1_000);
    assert_eq!(timeout_ms(Some(first_d), now), 1_001);
    assert_eq!(timeout_ms(None, now), -1);
}
