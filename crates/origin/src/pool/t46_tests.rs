//! T46.32 (空プールロックレス短絡・単一時計) と T46.12 (既定アイドル保持時間・`put_with_idle_timeout`) の単体試験。

use super::*;
use std::net::TcpListener;

fn pair() -> (TcpStream, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let client = TcpStream::connect(addr).unwrap();
    let (server, _) = listener.accept().unwrap();
    (client, server)
}

/// T46.32: 空プール時は `idle` ロックを取らずに `misses` を加算して `None` を返す。
#[test]
fn empty_pool_get_is_lockless_and_counts_miss() {
    let pool = Pool::new(2, Duration::from_secs(60));
    let _guard = pool.idle.lock().unwrap();
    assert!(
        pool.get("http://example.com:80", Duration::from_secs(5))
            .is_none()
    );
    let st = pool.stats();
    assert_eq!(st.hits, 0);
    assert_eq!(st.misses, 1);
    assert_eq!(st.hit_ratio(), 0.0);
}

/// T46.12: `DEFAULT_IDLE_TIMEOUT` は 60 秒間隔の forward 再利用を満たす (>= 65 秒) 値で、
/// サーバー指定の短い `Keep-Alive: timeout` は接続単位で短縮でき、未指定時は既定保持時間で再利用できる。
#[test]
fn default_idle_timeout_and_per_conn_keep_alive_override() {
    assert!(DEFAULT_IDLE_TIMEOUT >= Duration::from_secs(65));

    let pool = Pool::new(2, Duration::from_millis(200));
    let (c1, _s1) = pair();
    let (c2, _s2) = pair();

    // サーバー指定の短い TTL (20ms) は期限切れで破棄される
    pool.put_with_idle_timeout(
        "http://short.example:80",
        BufReader::new(OriginStream::Plain(c1)),
        Duration::from_secs(5),
        Some(Duration::from_millis(20)),
    );
    // 未指定時はプール既定 (200ms) で再利用できる
    pool.put_with_idle_timeout(
        "http://default.example:80",
        BufReader::new(OriginStream::Plain(c2)),
        Duration::from_secs(5),
        None,
    );
    std::thread::sleep(Duration::from_millis(40));

    assert!(
        pool.get("http://short.example:80", Duration::from_secs(5))
            .is_none()
    );
    assert!(
        pool.get("http://default.example:80", Duration::from_secs(5))
            .is_some()
    );

    let st = pool.stats();
    assert_eq!(st.hits, 1);
    assert_eq!(st.misses, 1);
    assert_eq!(st.discard_expired, 1);
    assert!((st.hit_ratio() - 0.5).abs() < 1e-9);
}

/// T52.2: 同一オリジンの LIFO 先頭が相手側クローズ済みでも破棄して残りの生存接続をヒットさせる。
#[test]
fn t52_2_peer_closed_entry_is_discarded_and_live_sibling_hits() {
    let pool = Pool::new(2, Duration::from_secs(60));
    let (live_c, _live_s) = super::tests::pair();
    let (dead_c, dead_s) = super::tests::pair();
    pool.put(
        "http://peer-close.test:80",
        BufReader::new(OriginStream::Plain(live_c)),
        Duration::from_secs(5),
    );
    pool.put(
        "http://peer-close.test:80",
        BufReader::new(OriginStream::Plain(dead_c)),
        Duration::from_secs(5),
    );
    drop(dead_s);
    std::thread::sleep(Duration::from_millis(20));

    let got = pool.get("http://peer-close.test:80", Duration::from_secs(5));
    assert!(
        got.is_some(),
        "dead LIFO entry must be skipped and live sibling returned"
    );
    let st = pool.stats();
    assert_eq!(st.discard_peer_closed, 1);
    assert_eq!(st.hits, 1);
    assert_eq!(st.misses, 0);
}

/// T54.4: 高再利用パターン (命中 75% 相当) でも期限切れ・先閉じ破棄とヒット計上が一致する。
#[test]
fn t54_4_high_reuse_pool_accounts_hits_misses_and_discards() {
    let pool = Pool::new(2, Duration::from_secs(60));
    let origin = "http://reuse.test:80";
    // 3 ヒット
    for _ in 0..3 {
        let (c, _s) = super::tests::pair();
        pool.put(
            origin,
            BufReader::new(OriginStream::Plain(c)),
            Duration::from_secs(5),
        );
        assert!(pool.get(origin, Duration::from_secs(5)).is_some());
    }
    // 1 ミス (相手側クローズ済みのみ)
    let (dead_c, dead_s) = super::tests::pair();
    pool.put(
        origin,
        BufReader::new(OriginStream::Plain(dead_c)),
        Duration::from_secs(5),
    );
    drop(dead_s);
    std::thread::sleep(Duration::from_millis(20));
    assert!(pool.get(origin, Duration::from_secs(5)).is_none());

    let st = pool.stats();
    assert_eq!(st.hits, 3);
    assert_eq!(st.misses, 1);
    assert_eq!(st.discard_peer_closed, 1);
    assert!((st.hit_ratio() - 0.75).abs() < 1e-9);
}
