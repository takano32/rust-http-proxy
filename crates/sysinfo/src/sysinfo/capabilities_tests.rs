//! `capabilities` モジュールの単体試験 (T49.3)。

use super::*;

#[test]
fn finds_the_ipv6_default_route() {
    // 実物の形 (この機械の `/proc/net/ipv6_route`。アドレスは架空)
    let text = "\
20010db8000000000000000000000000 40 00000000000000000000000000000000 00 00000000000000000000000000000000 00000100 00000000 00000000 00000001     eth0
00000000000000000000000000000000 00 00000000000000000000000000000000 00 fe800000000000000000000000000001 00000400 00000009 00000000 00450003     eth0
";
    assert!(parse_ipv6_default_route(text));
    // 既定経路の無い環境 (リンクローカルだけ)
    let only_link = text.lines().next().unwrap();
    assert!(!parse_ipv6_default_route(only_link));
    assert!(!parse_ipv6_default_route(""));
}

#[test]
fn walks_the_cgroup_hierarchy_for_a_file() {
    let root = std::env::temp_dir().join(format!("shp-caps-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("app/inner")).unwrap();
    // 上の階層にだけ `cpu.stat` がある (Pterodactyl のような入れ子)
    fs::write(root.join("app/cpu.stat"), "nr_throttled 0\n").unwrap();
    assert!(cgroup_file_in("0::/app/inner\n", &root, "cpu.stat"));
    assert!(!cgroup_file_in("0::/app/inner\n", &root, "cpu.pressure"));
    // v1 (コントローラ名のディレクトリの下)
    fs::create_dir_all(root.join("cpu/app")).unwrap();
    fs::write(root.join("cpu/app/cpu.stat"), "nr_throttled 0\n").unwrap();
    assert!(cgroup_file_in("4:cpu,cpuacct:/app\n", &root, "cpu.stat"));
    // 関係のないコントローラの行は見ない
    assert!(!cgroup_file_in("5:memory:/app\n", &root, "cpu.stat"));
    let _ = fs::remove_dir_all(&root);
}

/// `cgroup_cpu` は読む側 (`cgroup::cgroup_cpu_and_pressure` の CPU の側) と同じ道で決まる (T28.11)。
/// v1 だけの `/proc/self/cgroup` では、`cpu` コントローラに `cpu.stat` があっても偽
/// (読む側は v2 しか見ないので、[ok] なのに値は `null` になっていた)。
#[test]
fn cgroup_cpu_follows_the_reader() {
    let root = std::env::temp_dir().join(format!("shp-caps-cpu-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("cpu/app")).unwrap();
    fs::write(
        root.join("cpu/app/cpu.stat"),
        "nr_periods 1\nnr_throttled 0\nthrottled_time 0\n",
    )
    .unwrap();
    // v1 だけ (この箱と同じ形の見本)
    let v1 = "4:cpu,cpuacct:/app\n5:memory:/app\n";
    assert!(!cgroup_cpu_in(v1, &root));
    // 古い判定は v1 にも当たっていた (食い違いの元)
    assert!(cgroup_file_in(v1, &root, "cpu.stat"));
    // 混在 (`0::/` があっても、v2 の側に絞りの欄のある `cpu.stat` が無ければ偽)
    let hybrid = format!("{}0::/\n", v1);
    assert!(!cgroup_cpu_in(&hybrid, &root));
    // v2 の側に `cpu.stat` があっても、絞りの欄が無ければ読む側は値を出さないので偽
    fs::create_dir_all(root.join("svc")).unwrap();
    fs::write(root.join("svc/cpu.stat"), "usage_usec 10\n").unwrap();
    assert!(!cgroup_cpu_in("0::/svc\n", &root));
    // v2 で絞りの欄がある (親の階層でもよい) なら真
    fs::create_dir_all(root.join("app/inner")).unwrap();
    fs::write(
        root.join("app/cpu.stat"),
        "usage_usec 10\nnr_periods 1\nnr_throttled 0\nthrottled_usec 0\n",
    )
    .unwrap();
    assert!(cgroup_cpu_in("0::/app/inner\n", &root));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn cgroup_pressure_follows_the_reader() {
    let root = std::env::temp_dir().join(format!("shp-caps-psi-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let sysfs = root.join("cg");
    fs::create_dir_all(sysfs.join("app/inner")).unwrap();
    let none = root.join("no-such-pressure");
    let machine = root.join("pressure-cpu");
    let psi = "some avg10=1.00 avg60=0.50 avg300=0.10 total=123\n";
    fs::write(&machine, psi).unwrap();
    // cgroup に `cpu.pressure` が無くても、機械全体の PSI に落ちて読む側は値を出すので真
    assert!(cgroup_pressure_in("0::/app/inner\n", &sysfs, &machine));
    // 古い判定はここで偽だった (食い違いの元)
    assert!(!cgroup_file_in("0::/app/inner\n", &sysfs, "cpu.pressure"));
    // どちらも無ければ偽
    assert!(!cgroup_pressure_in("0::/app/inner\n", &sysfs, &none));
    // v2 の親の階層にあれば真 (落とし込み無しでも)
    fs::write(sysfs.join("app/cpu.pressure"), psi).unwrap();
    assert!(cgroup_pressure_in("0::/app/inner\n", &sysfs, &none));
    // v1 だけなら読む側は cgroup を見ない (落とし込みが無ければ偽)
    assert!(!cgroup_pressure_in("4:cpu,cpuacct:/app\n", &sysfs, &none));
    let _ = fs::remove_dir_all(&root);
}

/// `tcp_info` の判定は読む側 (`sys::tcp_info`) と同じ答えを出す (T35.6)。TCP の待ち受けは真、
/// TCP でないソケットは偽。
#[cfg(target_os = "linux")]
#[test]
fn tcp_info_follows_the_reader() {
    use std::os::fd::AsRawFd;
    let tcp = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    assert_eq!(
        tcp_info_ok(tcp.as_raw_fd()),
        crate::sys::tcp_info(tcp.as_raw_fd()).is_some()
    );
    assert!(tcp_info_ok(tcp.as_raw_fd()));
    let udp = std::net::UdpSocket::bind(("127.0.0.1", 0)).unwrap();
    assert!(!tcp_info_ok(udp.as_raw_fd()));
}

#[test]
fn the_json_has_all_eight_items() {
    let caps = Capabilities {
        proc_syscall: true,
        tcp_info: true,
        cgroup_cpu: false,
        cgroup_pressure: false,
        ipv6_route: true,
        resolver_ms: Some(9),
        home_writable: true,
        checked_at: 1_700_000_000,
        proc_schedstat: true,
    };
    let json = caps.to_json();
    for key in [
        "proc_syscall",
        "tcp_info",
        "cgroup_cpu",
        "cgroup_pressure",
        "ipv6_route",
        "resolver_ms",
        "home_writable",
        "proc_schedstat",
    ] {
        assert!(json.contains(key), "{} が無い: {}", key, json);
    }
    assert!(json.contains("\"resolver_ms\":9"), "{}", json);
    assert!(!caps.missing().is_empty());
    assert_eq!(caps.missing(), vec!["cgroup_cpu", "cgroup_pressure"]);
    // 名前解決が失敗していても終了コードには効かない
    let ok = Capabilities {
        cgroup_cpu: true,
        cgroup_pressure: true,
        resolver_ms: None,
        ..caps
    };
    assert!(ok.missing().is_empty());
    assert!(ok.to_json().contains("\"resolver_ms\":null"));
    // 新しい欄は**いちばん末尾** (既存の鍵の順は 1 つも動かさない)
    assert!(
        ok.to_json().ends_with(",\"proc_schedstat\":true}"),
        "{}",
        ok.to_json()
    );
    assert_eq!(ok.flags().len(), 7);
    // 読めない環境では `missing()` の末尾に出る (`--check` は 1 で終わる)
    let no_schedstat = Capabilities {
        proc_schedstat: false,
        ..ok
    };
    assert_eq!(no_schedstat.missing(), vec!["proc_schedstat"]);
}

/// 実機で測れること (この機械は全部読める。`--check` が 0 で終わるのと同じ判定)。
#[cfg(target_os = "linux")]
#[test]
fn probes_this_machine() {
    let caps = probe_fast();
    assert!(caps.proc_syscall, "/proc/thread-self/syscall が読めない");
    // `schedstat` は `CONFIG_SCHEDSTATS` の無いカーネルでは**ファイルごと無い**
    // (この開発機がそれ)。値そのものではなく「ファイルの有無と一致すること」を見る
    assert_eq!(
        caps.proc_schedstat,
        Path::new("/proc/thread-self/schedstat").exists(),
        "schedstat の有無と判定が食い違う"
    );
    assert!(caps.tcp_info, "getsockopt(TCP_INFO) が通らない");
    assert!(caps.checked_at > 0);
    // 覚えた結果が読めること (要求の経路はこれを読むだけ)
    assert!(current().is_none() || current().is_some());
    let stored = refresh();
    assert_eq!(current(), Some(stored));
    assert!(status_json().contains("\"proc_syscall\":"));
}
