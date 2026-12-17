//! selfbench の単体試験 (T34.80 で lib.rs から分けた)。

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use proxy_base::sync::LockExt;

use super::*;
use crate::cpu::{Charge, SB_CPU_US};
use crate::partner::{count_open_to, count_requests};

/// 回していなければ `/status` の `self_bench` は `null`。
#[test]
fn status_is_null_before_the_first_run() {
    // このテストは `run` を呼ばない (呼ぶテストと同じプロセスだと順序に依るので、
    // 実バイナリでの確認は `tests/selfbench_test.rs` に置いてある)
    // 同じプロセスの別の試験が途中で `publish` しうるので、読む前と後の両方で空だったときだけ
    // 縛る (前だけ見ると、その間に書かれた 1 件で落ちる。T35.12)
    let before = last().is_none();
    let json = status_json();
    if before && last().is_none() {
        assert_eq!(json, "null");
    }
}

/// 数字が出たときの形 (`/status` の `self_bench`)。
#[test]
fn status_json_has_the_documented_shape() {
    let r = Report {
        at: 1_700_000_000,
        forward_us: Some(45.25),
        connect_us: None,
        cores: 4,
        requests: 12_345,
        connects: 0,
        secs: 3,
        note: Some("the proxy refused all 3 CONNECTs".to_string()),
    };
    *LAST.locked() = Some(r);
    let json = status_json();
    assert!(json.contains("\"at\":1700000000"), "{}", json);
    assert!(json.contains("\"forward_us\":45.2"), "{}", json);
    assert!(json.contains("\"connect_us\":null"), "{}", json);
    assert!(json.contains("\"cores\":4"), "{}", json);
    assert!(json.contains("\"requests\":12345"), "{}", json);
    assert!(json.contains("\"connects\":0"), "{}", json);
    assert!(json.contains("\"secs\":3"), "{}", json);
    assert!(json.contains("refused all 3 CONNECTs"), "{}", json);
    *LAST.locked() = None;
}

/// 要求の終わりは、読みが途中で切れても数えられる。
#[test]
fn requests_are_counted_across_reads() {
    let mut m = 0usize;
    assert_eq!(
        count_requests(&mut m, b"GET / HTTP/1.1\r\nHost: x\r\n\r\n"),
        1
    );
    // 2 つ続けて届いた場合
    assert_eq!(count_requests(&mut m, b"A\r\n\r\nB\r\n\r\n"), 2);
    // 境目で切れた場合 (`\r\n\r` までで 1 回目が終わる)
    assert_eq!(count_requests(&mut m, b"C\r\n\r"), 0);
    assert_eq!(count_requests(&mut m, b"\nD"), 1);
    // 途中まで一致してから崩れたら数えない
    assert_eq!(count_requests(&mut m, b"E\r\nF\r\n"), 0);
}

/// プロセスとスレッドの CPU が読めること (この環境で読めなければ数字は出さない)。
#[cfg(target_os = "linux")]
#[test]
fn cpu_of_the_process_and_of_this_thread_is_readable() {
    // スレッドを先に読む: 後で読んだプロセスの値は、先に読んだこのスレッドの値を必ず含む
    // (逆の順だと、2 回の読みの間にこのスレッドが走った分だけ `p < t` になりうる。T28.37)
    let t = thread_cpu_us().expect("このスレッドの CPU");
    let p = process_cpu_us().expect("プロセスの CPU");
    assert!(
        p >= t,
        "プロセスの CPU は 1 本のスレッドより多い ({} < {})",
        p,
        t
    );
}

/// 自己ベンチが回っている 3 秒だけ、相手役と打ち手を統計から外せること (T14.43)。
#[test]
fn the_partners_are_recognised_only_while_the_bench_runs() {
    assert!(!active(), "回していないときは旗が下りている");
    assert!(!is_target("http://127.0.0.1:41234"));
    assert!(!is_client("127.0.0.1"));
    arm([41234, 41235]);
    assert!(is_target("http://127.0.0.1:41234"), "forward の鍵");
    assert!(is_target("connect://127.0.0.1:41235"), "CONNECT の鍵");
    assert!(is_target("127.0.0.1:41235"), "接続元の個票が持つ宛先");
    assert!(!is_target("http://127.0.0.1:41236"), "覚えていないポート");
    assert!(
        !is_target("http://example.com:41234"),
        "ポートだけの一致では外さない"
    );
    assert!(!is_target("http://example.com"), "ポートが無い鍵");
    assert!(
        is_client("127.0.0.1") && is_client("::1"),
        "打ち手は自分の中"
    );
    assert!(!is_client("203.0.113.9"), "外から来た接続元はそのまま");
    disarm();
    assert!(!is_target("http://127.0.0.1:41234"), "3 秒で閉じる");
    assert!(!is_client("127.0.0.1"));
}

/// 本数の上限は打ち手 8 本で分け合っても、超えも足りなくもしない。
#[test]
fn the_budget_is_shared_by_all_the_workers() {
    let budget = Arc::new(Budget {
        used: AtomicU64::new(0),
        cap: 100,
    });
    let mut handles = Vec::with_capacity(CONC);
    for _ in 0..CONC {
        let budget = Arc::clone(&budget);
        handles.push(thread::spawn(move || {
            let mut n = 0u64;
            while budget.take() {
                n += 1;
            }
            n
        }));
    }
    let total: u64 = handles.into_iter().map(|h| h.join().unwrap()).sum();
    assert_eq!(total, 100, "8 本で分け合っても合計は上限ちょうど");
    assert!(budget.spent(), "上限に当たったことが読める");
}

/// 自己ベンチのスレッドの取り分は、Drop のたびに足される。
#[cfg(target_os = "linux")]
#[test]
fn a_self_bench_thread_charges_its_own_cpu() {
    let before = SB_CPU_US.load(Ordering::Relaxed);
    let h = thread::Builder::new()
        .name("sb-test".into())
        .spawn(|| {
            let _charge = Charge;
            // 1 tick (10 ms) 以上は確実に使う
            let t0 = Instant::now();
            let mut n = 0u64;
            while t0.elapsed() < Duration::from_millis(30) {
                n = n.wrapping_add(t0.elapsed().as_nanos() as u64);
            }
            n
        })
        .expect("spawn");
    let _ = h.join();
    assert!(
        SB_CPU_US.load(Ordering::Relaxed) > before,
        "スレッドの CPU が自己ベンチの取り分に入っていない"
    );
}

/// 段階の結果を手で組む (`note_for` の試験用)。
fn phase(ok: u64, bad: u64, capped: bool) -> Phase {
    Phase {
        ok,
        bad,
        capped,
        cpu_us: 0,
    }
}

/// `note` の文面は 7 通り (T34.80)。
#[test]
fn the_note_names_each_of_its_seven_cases() {
    assert_eq!(
        note_for(&phase(0, 5, false), &phase(0, 3, false)),
        "the proxy refused all 5 requests and all 3 CONNECTs (host ACL? per-client limit?)"
    );
    assert_eq!(
        note_for(&phase(0, 5, false), &phase(9, 0, true)),
        "the proxy refused all 5 requests (host ACL?)"
    );
    assert_eq!(
        note_for(&phase(9, 0, true), &phase(0, 3, false)),
        "the proxy refused all 3 CONNECTs (PROXY_CONNECT_PORTS?)"
    );
    assert_eq!(
        note_for(&phase(9, 0, true), &phase(9, 0, true)),
        "stopped early at the caps (20000 requests, 2000 CONNECTs)"
    );
    assert_eq!(
        note_for(&phase(9, 1, true), &phase(9, 0, false)),
        "stopped early at the 20000-request cap"
    );
    assert_eq!(
        note_for(&phase(9, 0, false), &phase(9, 1, true)),
        "stopped early at the 2000-CONNECT cap"
    );
    assert_eq!(
        note_for(&phase(9, 1, false), &phase(9, 1, false)),
        "",
        "上限に当たらず全部通れば書くことは無い"
    );
}

/// 鍵の判定は旗を見ずに、渡したポートだけで決まる (T34.80)。
#[test]
fn a_target_matches_on_a_known_port_of_a_loopback_host() {
    let ports = [41234, 41235];
    assert!(target_matches("http://127.0.0.1:41234", &ports));
    assert!(target_matches("connect://127.0.0.1:41235", &ports));
    assert!(target_matches("127.0.0.1:41235", &ports));
    assert!(target_matches("http://[::1]:41234", &ports));
    assert!(!target_matches("http://127.0.0.1:41236", &ports));
    assert!(!target_matches("http://example.com:41234", &ports));
    assert!(!target_matches("http://example.com", &ports));
    assert!(!target_matches("http://127.0.0.1:port", &ports));
    // 覚えていない欄 (0) とポート 0 は一致させない
    assert!(!target_matches("http://127.0.0.1:0", &[0, 0]));
    assert!(!target_matches("http://127.0.0.1:41234", &[0, 0]));
}

/// 1 本も通らなかった段階は CPU/操作 を出さない (0 で割らない。T34.80)。
#[test]
fn a_phase_with_no_operations_has_no_per_op_figure() {
    let empty = Phase {
        ok: 0,
        bad: 7,
        capped: false,
        cpu_us: 1_234,
    };
    assert_eq!(empty.per_op(), None);
    assert_eq!(Phase::default().per_op(), None);
    let some = Phase {
        ok: 4,
        bad: 0,
        capped: false,
        cpu_us: 100,
    };
    assert_eq!(some.per_op(), Some(25.0));
}

/// `/proc/net/tcp` の形の表から、相手のポートが sink で、まだ閉じていない記述子だけを数える (T36.22)。
#[test]
fn count_open_to_counts_only_live_sockets_whose_peer_is_the_port() {
    // 相手のポート 0xA00C = 40972。状態 01・02・08 は数え、04・06・09・0A は数えない。
    // 自分のポートが 40972 (= sink の側の記述子) の行も数えない
    let table = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:9C40 0100007F:A00C 01 00000000:00000000 00:00000000 00000000     0        0 1 1 0000000000000000 20 4 30 10 -1
   1: 0100007F:9C41 0100007F:A00C 08 00000000:00000000 00:00000000 00000000     0        0 2 1 0000000000000000 20 4 30 10 -1
   2: 0100007F:9C42 0100007F:A00C 02 00000000:00000000 00:00000000 00000000     0        0 3 1 0000000000000000 20 4 30 10 -1
   3: 0100007F:9C43 0100007F:A00C 04 00000000:00000000 00:00000000 00000000     0        0 4 1 0000000000000000 20 4 30 10 -1
   4: 0100007F:9C44 0100007F:A00C 06 00000000:00000000 00:00000000 00000000     0        0 5 1 0000000000000000 20 4 30 10 -1
   5: 0100007F:9C45 0100007F:A00C 09 00000000:00000000 00:00000000 00000000     0        0 6 1 0000000000000000 20 4 30 10 -1
   6: 0100007F:A00C 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 7 1 0000000000000000 20 4 30 10 -1
   7: 0100007F:A00C 0100007F:9C46 01 00000000:00000000 00:00000000 00000000     0        0 8 1 0000000000000000 20 4 30 10 -1
   8: 0100007F:9C47 0100007F:1F90 01 00000000:00000000 00:00000000 00000000     0        0 9 1 0000000000000000 20 4 30 10 -1
";
    assert_eq!(count_open_to(table, 40972), 3);
    assert_eq!(count_open_to(table, 8080), 1, "別のポート宛ては別に数える");
    assert_eq!(count_open_to(table, 1), 0);
    assert_eq!(count_open_to("", 40972), 0, "見出しも無い表");
}

/// 本物の `/proc/net/tcp` で、閉じていない記述子が数えられ、閉じると数から消えること (T36.22)。
#[cfg(target_os = "linux")]
#[test]
fn wait_for_tunnels_to_returns_once_the_sockets_to_the_port_are_closed() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let client = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    let table = std::fs::read_to_string("/proc/net/tcp").unwrap();
    assert_eq!(count_open_to(&table, port), 1, "繋いだ 1 本: {}", table);
    drop(client);
    let t0 = Instant::now();
    crate::partner::wait_for_tunnels_to(port);
    assert!(
        t0.elapsed() < Duration::from_secs(1),
        "閉じたのに待ち続けた: {:?}",
        t0.elapsed()
    );
    drop(listener);
}

/// `Window::end_with` は `self_delta + own_delta > proc_delta` や時計逆行でも 0 で飽和する (T46.70)。
#[test]
fn window_end_saturates_when_self_plus_own_exceeds_proc_delta() {
    // 正常ケース: proc=1000, self=300, own=50 -> 650
    let w = Window::from_parts(100, 200, 300);
    assert_eq!(w.end_with(1_100, 500, 350), 650);

    // self_delta + own_delta > proc_delta (競合境界) -> 0 に飽和
    let w = Window::from_parts(100, 200, 300);
    assert_eq!(w.end_with(200, 280, 350), 0);

    // self_delta 単体で proc_delta 超過 -> 0 に飽和
    let w = Window::from_parts(100, 200, 300);
    assert_eq!(w.end_with(150, 400, 300), 0);

    // 開始より小さい値が返ってもアンダーフローしない -> 0
    let w = Window::from_parts(500, 500, 500);
    assert_eq!(w.end_with(100, 100, 100), 0);
}

/// `Charge` はパニックによる巻き戻し時の `Drop` でも `SB_CPU_US` へ加算される (T46.70)。
#[cfg(target_os = "linux")]
#[test]
fn charge_drop_adds_cpu_even_on_panic_unwind() {
    let before = SB_CPU_US.load(Ordering::Relaxed);
    let h = thread::spawn(|| {
        let _charge = Charge;
        let t0 = Instant::now();
        let mut n = 0u64;
        while t0.elapsed() < Duration::from_millis(20) {
            n = n.wrapping_add(t0.elapsed().as_nanos() as u64);
        }
        panic!("intentional unwind ({})", n);
    });
    assert!(h.join().is_err());
    assert!(SB_CPU_US.load(Ordering::Relaxed) > before);
}

/// `Report::to_json` のエスケープと `null` 出力が `proxy_base::json::quote_opt` と一致する (T46.70)。
#[test]
fn report_to_json_matches_exact_format_and_escaping() {
    let r = Report {
        at: 1_700_000_001,
        forward_us: Some(12.34),
        connect_us: Some(56.78),
        cores: 8,
        requests: 100,
        connects: 20,
        secs: 3,
        note: Some("a\"b\\c\nd".to_string()),
    };
    assert_eq!(
        r.to_json(),
        concat!(
            "{\"at\":1700000001,\"forward_us\":12.3,\"connect_us\":56.8,\"cores\":8,",
            "\"requests\":100,\"connects\":20,\"secs\":3,\"note\":\"a\\\"b\\\\c\\nd\"}"
        )
    );
    let r_none = Report {
        at: 1,
        forward_us: None,
        connect_us: None,
        cores: 2,
        requests: 0,
        connects: 0,
        secs: 3,
        note: None,
    };
    assert_eq!(
        r_none.to_json(),
        concat!(
            "{\"at\":1,\"forward_us\":null,\"connect_us\":null,\"cores\":2,",
            "\"requests\":0,\"connects\":0,\"secs\":3,\"note\":null}"
        )
    );
}
