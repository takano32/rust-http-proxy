use super::*;
use std::sync::Mutex;

static ENV_LOCK: Mutex<()> = Mutex::new(());

/// T45.43 / T45.44: `PROXY_ALLOW_CLIENTS` / `PROXY_CONNECT_PORTS` の不正項目と
/// `PROXY_HEADER_TIMEOUT_SECS=abc` が `EnvProblems::invalid` に載り、有効項目は生きること。
#[test]
fn from_env_records_invalid_client_acl_ports_and_header_timeout() {
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    envfile::set_overrides(vec![
        (
            "PROXY_ALLOW_CLIENTS".into(),
            "127.0.0.1, bad-cidr/99".into(),
        ),
        ("PROXY_CONNECT_PORTS".into(), "443, nope, 8080-8090".into()),
        ("PROXY_HEADER_TIMEOUT_SECS".into(), "abc".into()),
    ]);
    let cfg = Config::from_env().unwrap();
    envfile::set_overrides(Vec::new());

    // 有効な項目は生きている
    assert!(cfg.allow_clients.allows("127.0.0.1".parse().unwrap()));
    assert!(!cfg.allow_clients.allows("10.0.0.1".parse().unwrap()));
    assert!(cfg.connect_ports.allows(443));
    assert!(cfg.connect_ports.allows(8085));
    assert!(!cfg.connect_ports.allows(22));

    // 不正項目は EnvProblems::invalid に載る
    assert!(
        cfg.problems
            .invalid
            .iter()
            .any(|v| v.key == "PROXY_ALLOW_CLIENTS" && v.value.contains("bad-cidr/99")),
        "{:?}",
        cfg.problems.invalid
    );
    assert!(
        cfg.problems
            .invalid
            .iter()
            .any(|v| v.key == "PROXY_CONNECT_PORTS" && v.value.contains("nope")),
        "{:?}",
        cfg.problems.invalid
    );
    assert!(
        cfg.problems
            .invalid
            .iter()
            .any(|v| v.key == "PROXY_HEADER_TIMEOUT_SECS" && v.value == "abc"),
        "{:?}",
        cfg.problems.invalid
    );
}
