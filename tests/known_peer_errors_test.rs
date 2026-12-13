//! 前に一度でもつながった相手への失敗を、つながったことのない相手への失敗と分けて数える結合テスト (T41.1)。
//!
//! 判定表 `T41` の接続のエラーの行は、利用者が死んでいる相手に繰り返しつないだだけで跳ねないように、
//! 「前に一度でもつながった相手 (ホスト別の表のその鍵の行で `misses + bypass` が 1 以上)」への失敗だけを
//! 分子にする。ここで見るのは実際に通した CONNECT が口にどう出るか:
//!
//! - 一度トンネルが確立して閉じた宛先を、待ち受けを閉じてから CONNECT すると拒まれる (502) → 数える
//! - 一度もつながったことのない宛先 (`RefusedPort`) への CONNECT も拒まれる (502) → 数えない
//!
//! `/status` の `known_peer_errors.by_cause` の `refused` が 1 で合計も 1、`errors_by_cause` の合計は 2。
//! 宛先は 443・80 ではないので `web` と `/history` の `known_peer_web_errors` は 0 (443・80 の見分けは
//! `crates/metrics-core` の単体試験が見る)。`/metrics` の `known_peer_errors_total{cause="refused"}` も 1。

use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::time::Duration;

mod common;
use common::*;

/// history スレッドの周期 (本番は 5 秒)。
const TICK: Duration = Duration::from_millis(100);

/// CONNECT を 1 本送り、応答の先頭行を返す (接続はすぐ閉じる)。
fn connect_once(proxy_port: u16, target_port: u16) -> String {
    let mut t = TcpStream::connect(format!("127.0.0.1:{}", proxy_port)).unwrap();
    t.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    t.write_all(connect_request(target_port).as_bytes())
        .unwrap();
    read_connect_response(&mut t)
}

/// `/status` の `known_peer_errors.by_cause` (8 つ)。
fn known_by_cause(status: &str) -> Vec<u64> {
    let obj = json::object(status, "known_peer_errors");
    let start = obj.find("\"by_cause\":[").expect("by_cause") + 12;
    let end = start + obj[start..].find(']').unwrap();
    obj[start..end]
        .split(',')
        .map(|v| v.trim().parse::<u64>().unwrap())
        .collect()
}

/// **受け入れ基準 (T41.1)**: つながったことのある相手への失敗と、ない相手への失敗が分けて数えられる。
#[test]
fn test_integration_failures_to_known_peers_are_counted_apart() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let known_port = listener.local_addr().unwrap().port();
    let dead = RefusedPort::reserve();
    let (proxy_port, metrics) = start_test_proxy_with_history(proxy_config(), TICK);

    // 1 本目はつながる: 待ち受けが受けてすぐ閉じるので、トンネルが終わって行に `bypass` が 1 つ付く
    let accepter = std::thread::spawn(move || {
        let (s, _) = listener.accept().unwrap();
        drop(s);
        // ここで待ち受けごと閉じる (この後の CONNECT は拒まれる)
    });
    let head = connect_once(proxy_port, known_port);
    assert!(head.starts_with("HTTP/1.1 200"), "{}", head);
    accepter.join().unwrap();

    let known_key = format!("connect://127.0.0.1:{}", known_port);
    let dead_key = format!("connect://127.0.0.1:{}", dead.port());
    let row = |key: &str| {
        metrics
            .hosts_sorted()
            .into_iter()
            .find(|(h, _)| h == key)
            .map(|(_, s)| s)
            .unwrap_or_default()
    };
    wait_until(
        || row(&known_key).bypass == 1,
        "the first tunnel to be counted",
    );

    // 2 本目は同じ宛先で拒まれる (つながったことのある相手への失敗)、3 本目はつながったことのない相手
    let head = connect_once(proxy_port, known_port);
    assert!(head.starts_with("HTTP/1.1 502"), "{}", head);
    let head = connect_once(proxy_port, dead.port());
    assert!(head.starts_with("HTTP/1.1 502"), "{}", head);
    wait_until(
        || row(&known_key).errors == 1 && row(&dead_key).errors == 1,
        "the two failures to be counted",
    );

    let status = status_json(proxy_port);
    let by = known_by_cause(&status);
    assert_eq!(by.len(), 8, "{}", status);
    assert_eq!(
        by[1], 1,
        "refused はつながったことのある相手の 1 件だけ: {:?}",
        by
    );
    assert_eq!(by.iter().sum::<u64>(), 1, "{:?}", by);
    let obj = json::object(&status, "known_peer_errors");
    assert_eq!(json::uint(&obj, "web"), 0, "443・80 ではない: {}", obj);
    // 全部の失敗は 2 件 (行の原因別を足す)
    let all: u64 = [&known_key, &dead_key]
        .iter()
        .map(|k| row(k).errors_by_cause.iter().sum::<u64>())
        .sum();
    assert_eq!(all, 2);

    let prom = raw_get(
        proxy_port,
        &format!(
            "GET /metrics HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
            proxy_port
        ),
    );
    assert!(
        prom.contains("sorahost_known_peer_errors_total{cause=\"refused\"} 1\n"),
        "{}",
        prom
    );
    assert!(
        prom.contains("sorahost_known_peer_errors_total{cause=\"timeout\"} 0\n"),
        "{}",
        prom
    );
    assert!(
        prom.contains("sorahost_known_peer_web_errors_total 0\n"),
        "{}",
        prom
    );

    // `/history` に `known_peer_web_errors` の列がある (T44.8 で末尾に `web_dns_slow_misses` が増えたため存在で確かめる)
    let h = endpoint_json(proxy_port, "/history?res=5");
    let keys = json::string_array(&h, "keys");
    assert!(
        keys.iter().any(|k| k == "known_peer_web_errors"),
        "{:?}",
        keys
    );
}
