use super::*;
use std::io::Write;
use std::net::TcpListener;
use std::sync::{Arc, OnceLock, Weak};

pub(super) fn pair() -> (TcpStream, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (server, _) = listener.accept().unwrap();
    (client, server)
}

#[test]
fn reuses_live_connections_and_drops_dead_ones() {
    let pool = Pool::new(2, Duration::from_secs(5));
    let (c1, s1) = pair();
    pool.put(
        "h",
        BufReader::new(OriginStream::Plain(c1)),
        Duration::from_secs(5),
    );
    assert_eq!(pool.idle_count(), 1);
    assert!(pool.get("h", Duration::from_secs(5)).is_some());
    assert!(pool.get("h", Duration::from_secs(5)).is_none());
    drop(s1);

    let (c2, s2) = pair();
    pool.put(
        "h",
        BufReader::new(OriginStream::Plain(c2)),
        Duration::from_secs(5),
    );
    drop(s2); // 相手が閉じた
    std::thread::sleep(Duration::from_millis(50));
    assert!(
        pool.get("h", Duration::from_secs(5)).is_none(),
        "dead connection is discarded"
    );
}

#[test]
fn stray_bytes_make_a_connection_unusable() {
    let pool = Pool::new(2, Duration::from_secs(5));
    let (c, mut s) = pair();
    pool.put(
        "h",
        BufReader::new(OriginStream::Plain(c)),
        Duration::from_secs(5),
    );
    s.write_all(b"junk").unwrap();
    std::thread::sleep(Duration::from_millis(50));
    assert!(pool.get("h", Duration::from_secs(5)).is_none());
}

#[test]
fn counts_stay_accurate_and_the_global_cap_holds() {
    // 全体上限 3、ホストあたり 2
    let pool = Pool::with_total(2, 3, Duration::from_secs(5));
    let mut keep = Vec::new();
    for host in ["a", "b"] {
        for _ in 0..2 {
            let (c, s) = pair();
            keep.push(s);
            pool.put(
                host,
                BufReader::new(OriginStream::Plain(c)),
                Duration::from_secs(5),
            );
        }
    }
    // a に 2 本、b は 1 本目まで入って上限 3 に達し、2 本目は入らない
    assert_eq!(pool.idle_count(), 3, "全体上限で頭打ちになる");

    // 取り出すと減る
    assert!(pool.get("a", Duration::from_secs(5)).is_some());
    assert_eq!(pool.idle_count(), 2);
    assert!(pool.get("a", Duration::from_secs(5)).is_some());
    assert_eq!(pool.idle_count(), 1);
    assert!(pool.get("a", Duration::from_secs(5)).is_none());
    assert_eq!(pool.idle_count(), 1, "空振りでは減らない");

    // ホストあたりの上限で押し出されたぶんも数え違えない
    let pool = Pool::with_total(1, 10, Duration::from_secs(5));
    let mut keep = Vec::new();
    for _ in 0..3 {
        let (c, s) = pair();
        keep.push(s);
        pool.put(
            "h",
            BufReader::new(OriginStream::Plain(c)),
            Duration::from_secs(5),
        );
    }
    assert_eq!(pool.idle_count(), 1, "ホストあたり 1 本");

    // 期限切れの掃除でも数え違えない
    let pool = Pool::with_total(4, 10, Duration::from_millis(30));
    let mut keep = Vec::new();
    for _ in 0..3 {
        let (c, s) = pair();
        keep.push(s);
        pool.put(
            "h",
            BufReader::new(OriginStream::Plain(c)),
            Duration::from_secs(5),
        );
    }
    assert_eq!(pool.idle_count(), 3);
    std::thread::sleep(Duration::from_millis(60));
    assert_eq!(pool.sweep(), 3, "3 本とも期限切れ");
    assert_eq!(pool.idle_count(), 0);
    assert_eq!(pool.sweep(), 0, "空なら何も捨てない");
}

/// 行を空にしてもエントリは残り、`sweep()` が掃除すること (T10.7 / T9.5 のやり残し)。
///
/// 残すのは、消すと次の `put` が鍵の `String` を作り直すため
/// (キープアライブが効いている素通しの経路で要求あたり 0.2 回の確保)。
#[test]
fn draining_a_row_keeps_the_entry_and_sweep_removes_it() {
    let pool = Pool::new(2, Duration::from_secs(5));
    let (c1, s1) = pair();
    pool.put(
        "h",
        BufReader::new(OriginStream::Plain(c1)),
        Duration::from_secs(5),
    );
    assert_eq!(pool.host_rows(), 1);
    assert!(pool.get("h", Duration::from_secs(5)).is_some());
    assert_eq!(pool.idle_count(), 0, "接続は出ていった");
    assert_eq!(
        pool.host_rows(),
        1,
        "行が空になってもエントリは残る (次の put が鍵を作り直さない)"
    );
    drop(s1);

    // 空振りの get でもエントリは消えない (`?` で抜けるだけ)
    assert!(pool.get("h", Duration::from_secs(5)).is_none());
    assert_eq!(pool.host_rows(), 1);

    // 掃除が空のエントリを片づける
    assert_eq!(pool.sweep(), 0, "捨てた接続は 0 本 (空の行しか無い)");
    assert_eq!(pool.host_rows(), 0, "空のエントリは sweep で消える");
}

/// 掃除が来なくても行は溜まり続けないこと (行数 > 持てる本数 なら空行をその場で消す)。
#[test]
fn empty_rows_do_not_pile_up_without_a_sweep() {
    // 全体で 1 本しか持てない = 行が 2 つ以上あれば必ずどれかは空
    let pool = Pool::with_total(1, 1, Duration::from_secs(5));
    let mut keep = Vec::new();
    for host in ["a", "b", "c", "d"] {
        let (c, s) = pair();
        keep.push(s);
        pool.put(
            host,
            BufReader::new(OriginStream::Plain(c)),
            Duration::from_secs(5),
        );
        assert!(pool.get(host, Duration::from_secs(5)).is_some());
        assert!(
            pool.host_rows() <= 2,
            "行は max_total + 1 で頭打ち: {}",
            pool.host_rows()
        );
    }
}

#[test]
fn respects_limits_and_expiry() {
    let pool = Pool::new(1, Duration::from_millis(30));
    let (c1, _s1) = pair();
    let (c2, _s2) = pair();
    pool.put(
        "h",
        BufReader::new(OriginStream::Plain(c1)),
        Duration::from_secs(5),
    );
    pool.put(
        "h",
        BufReader::new(OriginStream::Plain(c2)),
        Duration::from_secs(5),
    );
    assert_eq!(pool.idle_count(), 1, "max per host");
    std::thread::sleep(Duration::from_millis(60));
    pool.sweep();
    assert_eq!(pool.idle_count(), 0);
    let disabled = Pool::new(0, Duration::from_secs(1));
    let (c3, _s3) = pair();
    disabled.put(
        "h",
        BufReader::new(OriginStream::Plain(c3)),
        Duration::from_secs(1),
    );
    assert!(!disabled.enabled() && disabled.get("h", Duration::from_secs(1)).is_none());
}

/// `on_discard` が `self.idle` ロックの外で呼ばれることを確かめる (T44.1)。
///
/// ロックを持ったまま呼ぶと、コールバック内からの `pool.get()` で即デッドロックする。
/// `put` の押し出し・`sweep` の期限切れ・`get` の死んだ接続の 3 経路すべてを検証する。
#[test]
fn on_discard_runs_outside_lock_without_deadlock() {
    let pool_ref: Arc<OnceLock<Weak<Pool>>> = Arc::new(OnceLock::new());
    let discarded = Arc::new(Mutex::new(Vec::<String>::new()));

    let mut raw = Pool::with_total(1, 4, Duration::from_millis(30));
    let ref_cb = Arc::clone(&pool_ref);
    let disc_cb = Arc::clone(&discarded);
    raw.on_discard(Box::new(move |host, _tcp| {
        // ロックの外で呼ばれていれば `get()` (`self.idle.locked()`) はデッドロックしない
        if let Some(p) = ref_cb.get().and_then(Weak::upgrade) {
            let _ = p.idle_count();
            let _ = p.get("nonexistent", Duration::from_secs(1));
        }
        disc_cb.locked().push(host.to_string());
    }));
    let pool = Arc::new(raw);
    let _ = pool_ref.set(Arc::downgrade(&pool));

    // 1. put() のホスト上限による押し出し
    let (c1, _s1) = pair();
    let (c2, _s2) = pair();
    pool.put(
        "evict",
        BufReader::new(OriginStream::Plain(c1)),
        Duration::from_secs(5),
    );
    pool.put(
        "evict",
        BufReader::new(OriginStream::Plain(c2)),
        Duration::from_secs(5),
    );
    assert_eq!(pool.idle_count(), 1);
    assert_eq!(pool.actual_idle_count(), 1);
    assert_eq!(discarded.locked().as_slice(), ["evict"]);

    // 2. sweep() の期限切れ
    std::thread::sleep(Duration::from_millis(60));
    assert_eq!(pool.sweep(), 1);
    assert_eq!(pool.idle_count(), 0);
    assert_eq!(pool.actual_idle_count(), 0);
    assert_eq!(discarded.locked().as_slice(), ["evict", "evict"]);

    // 3. get() で相手が閉じた接続を拾ったとき
    let (c3, s3) = pair();
    pool.put(
        "dead",
        BufReader::new(OriginStream::Plain(c3)),
        Duration::from_secs(5),
    );
    drop(s3);
    std::thread::sleep(Duration::from_millis(10));
    assert!(pool.get("dead", Duration::from_secs(5)).is_none());
    assert_eq!(pool.idle_count(), 0);
    assert_eq!(pool.actual_idle_count(), 0);
    assert_eq!(discarded.locked().as_slice(), ["evict", "evict", "dead"]);
}

/// 複数スレッドから `put` / `get` / `sweep` を同時に叩いても `total` が
/// アンダーフローせず、実エントリ数と一致し続けることを確かめる (T44.1)。
#[test]
fn concurrent_put_get_sweep_never_underflows_total() {
    const MAX_PER_HOST: usize = 2;
    const MAX_TOTAL: usize = 6;
    let pool = Arc::new(Pool::with_total(
        MAX_PER_HOST,
        MAX_TOTAL,
        Duration::from_millis(3),
    ));
    let hosts = ["h0", "h1", "h2", "h3"];
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));

    // 掃除スレッドを 2 本走らせ、put / get と同時に total を減らす競合を作る
    let mut sweepers = Vec::new();
    for _ in 0..2 {
        let p = Arc::clone(&pool);
        let d = Arc::clone(&done);
        sweepers.push(std::thread::spawn(move || {
            while !d.load(Ordering::Relaxed) {
                let _ = p.sweep();
                let n = p.idle_count();
                assert!(
                    n <= MAX_TOTAL,
                    "total underflowed or exceeded cap during sweep: {n}"
                );
                std::thread::yield_now();
            }
        }));
    }

    // ワーカー 4 本が put / get を繰り返す
    let mut workers = Vec::new();
    for tid in 0..4 {
        let p = Arc::clone(&pool);
        workers.push(std::thread::spawn(move || {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let mut peers = Vec::new();
            for iter in 0..80 {
                let host = hosts[(tid + iter) % hosts.len()];
                let stream = match p.get(host, Duration::from_secs(5)) {
                    Some(s) => s,
                    None => {
                        let client = TcpStream::connect(addr).unwrap();
                        let (server, _) = listener.accept().unwrap();
                        // ソケット数を抑えるため古い相手側を適宜捨てる
                        if peers.len() >= 16 {
                            peers.clear();
                        }
                        peers.push(server);
                        BufReader::new(OriginStream::Plain(client))
                    }
                };
                p.put(host, stream, Duration::from_secs(5));
                let n = p.idle_count();
                assert!(
                    n <= MAX_TOTAL,
                    "total underflowed or exceeded cap during put/get: {n}"
                );
            }
        }));
    }

    for w in workers {
        w.join().unwrap();
    }
    done.store(true, Ordering::Relaxed);
    for s in sweepers {
        s.join().unwrap();
    }

    assert_eq!(
        pool.idle_count(),
        pool.actual_idle_count(),
        "idle_count must match actual entries after stress"
    );
    std::thread::sleep(Duration::from_millis(10));
    let _ = pool.sweep();
    assert_eq!(pool.idle_count(), 0);
    assert_eq!(pool.actual_idle_count(), 0);
    assert_eq!(pool.host_rows(), 0);
}

/// T45.14: 破棄理由 (期限切れ・相手 EOF・読み残し・上限押し出し) とヒット率を正確に切り分ける。
#[test]
fn stats_distinguish_discard_reasons_and_reclaim_expired_on_put() {
    // 1. ヒット / 相手 EOF / 読み残し / 期限切れの切り分け
    let pool = Pool::with_total(4, 8, Duration::from_millis(60));
    let (c_live, _s_live) = pair();
    pool.put(
        "h",
        BufReader::new(OriginStream::Plain(c_live)),
        Duration::from_secs(5),
    );
    assert!(pool.get("h", Duration::from_secs(5)).is_some());
    assert_eq!(pool.stats().hits, 1);

    // 相手 EOF
    let (c_eof, s_eof) = pair();
    pool.put(
        "h",
        BufReader::new(OriginStream::Plain(c_eof)),
        Duration::from_secs(5),
    );
    drop(s_eof);
    std::thread::sleep(Duration::from_millis(15));
    assert!(pool.get("h", Duration::from_secs(5)).is_none());
    assert_eq!(pool.stats().discard_peer_closed, 1);

    // 読み残し (カーネル受信キュー)
    let (c_stray, mut s_stray) = pair();
    pool.put(
        "h",
        BufReader::new(OriginStream::Plain(c_stray)),
        Duration::from_secs(5),
    );
    s_stray.write_all(b"x").unwrap();
    std::thread::sleep(Duration::from_millis(15));
    assert!(pool.get("h", Duration::from_secs(5)).is_none());
    assert_eq!(pool.stats().discard_stray_bytes, 1);

    // 期限切れ (末尾が期限切れなら一括破棄)
    let (c_exp1, _s_exp1) = pair();
    let (c_exp2, _s_exp2) = pair();
    pool.put(
        "h",
        BufReader::new(OriginStream::Plain(c_exp1)),
        Duration::from_secs(5),
    );
    pool.put(
        "h",
        BufReader::new(OriginStream::Plain(c_exp2)),
        Duration::from_secs(5),
    );
    std::thread::sleep(Duration::from_millis(80));
    assert!(pool.get("h", Duration::from_secs(5)).is_none());
    assert_eq!(pool.stats().discard_expired, 2);
    assert_eq!(pool.idle_count(), 0);
    assert_eq!(pool.actual_idle_count(), 0);

    // 2. sweep 未実行で全体上限が期限切れに塞がれていても、put が回収して新しい接続を保持できる
    let pool2 = Pool::with_total(2, 2, Duration::from_millis(40));
    let (c1, _s1) = pair();
    let (c2, _s2) = pair();
    pool2.put(
        "old1",
        BufReader::new(OriginStream::Plain(c1)),
        Duration::from_secs(5),
    );
    pool2.put(
        "old2",
        BufReader::new(OriginStream::Plain(c2)),
        Duration::from_secs(5),
    );
    assert_eq!(pool2.idle_count(), 2);
    std::thread::sleep(Duration::from_millis(60));
    let (c_new, _s_new) = pair();
    pool2.put(
        "fresh",
        BufReader::new(OriginStream::Plain(c_new)),
        Duration::from_secs(5),
    );
    assert_eq!(pool2.idle_count(), 1);
    assert_eq!(pool2.actual_idle_count(), 1);
    assert_eq!(pool2.stats().discard_expired, 2);
    assert!(pool2.get("fresh", Duration::from_secs(5)).is_some());
    assert!(pool2.stats().hit_ratio() > 0.5);
}

/// T45.36: 先頭側のみが期限切れ・後続が期限内のキューに対し、sweep が期限切れ分だけを削除し
/// `idle_count()` と `actual_idle_count()` が一致すること。
#[test]
fn sweep_pops_expired_prefix_and_keeps_fresh_suffix() {
    let pool = Pool::with_total(4, 8, Duration::from_millis(80));
    let mut keep = Vec::new();
    // 先頭 2 本 (古い)
    for _ in 0..2 {
        let (c, s) = pair();
        keep.push(s);
        pool.put(
            "h",
            BufReader::new(OriginStream::Plain(c)),
            Duration::from_secs(5),
        );
    }
    std::thread::sleep(Duration::from_millis(55));
    // 後続 2 本 (新しい)
    for _ in 0..2 {
        let (c, s) = pair();
        keep.push(s);
        pool.put(
            "h",
            BufReader::new(OriginStream::Plain(c)),
            Duration::from_secs(5),
        );
    }
    assert_eq!(pool.idle_count(), 4);
    assert_eq!(pool.actual_idle_count(), 4);

    // 先頭 2 本だけが 80ms を超え、後続 2 本はまだ 80ms 未満のタイミングで sweep
    std::thread::sleep(Duration::from_millis(40));
    assert_eq!(pool.sweep(), 2);
    assert_eq!(pool.idle_count(), 2);
    assert_eq!(pool.actual_idle_count(), 2);
    assert_eq!(pool.stats().discard_expired, 2);
    // 残った 2 本は再利用できる
    assert!(pool.get("h", Duration::from_secs(5)).is_some());
    assert!(pool.get("h", Duration::from_secs(5)).is_some());
    assert_eq!(pool.idle_count(), 0);
    assert_eq!(pool.actual_idle_count(), 0);
}
