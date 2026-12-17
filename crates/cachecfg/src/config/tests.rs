//! `config` の単体試験 (T46.72 で `config.rs` から分離)。

use super::dir::{is_writable_dir, pick_default_dir};
use super::*;
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::path::Path;

#[test]
fn parses_limit_forms() {
    assert_eq!(
        Limit::parse("auto", 100),
        Some(Limit::Auto { percent: 100 })
    );
    assert_eq!(Limit::parse("auto", 90), Some(Limit::Auto { percent: 90 }));
    assert_eq!(
        Limit::parse(" AUTO:75 ", 90),
        Some(Limit::Auto { percent: 75 })
    );
    assert_eq!(Limit::parse("80%", 90), Some(Limit::Auto { percent: 80 }));
    assert_eq!(Limit::parse("200", 90), Some(Limit::Fixed(200 * MIB)));
    assert_eq!(Limit::parse("auto:0", 90), None);
    assert_eq!(Limit::parse("auto:101", 90), None);
    assert_eq!(Limit::parse("lots", 90), None);
    assert_eq!(Limit::Fixed(3 * MIB).to_string(), "3 MiB");
    assert!(Limit::Auto { percent: 90 }.to_string().contains("90%"));
    assert!(Limit::Auto { percent: 100 }.to_string().contains("dynamic"));
}

#[test]
fn defaults_are_auto_with_reserve() {
    let d = CacheConfig::default();
    assert_eq!(d.mem_limit, Limit::Auto { percent: 100 });
    assert_eq!(d.disk_limit, Limit::Auto { percent: 100 });
    assert_eq!(d.reserve, Reserve::Staged);
    assert!(d.enabled);
    assert_eq!(d.probe_interval, Duration::from_secs(5));
    assert_eq!(d.mem_keep_free, 0);
}

#[test]
fn env_lookup_overrides() {
    let vars: HashMap<&str, &str> = [
        ("PROXY_MEM_CACHE_MB", "256"),
        ("PROXY_DISK_CACHE_MB", "auto"),
        ("PROXY_DISK_TARGET_PERCENT", "70"),
        ("PROXY_CACHE_RESERVE", "off"),
        ("PROXY_CACHE_PROBE_SECS", "10"),
        ("PROXY_CACHE_DIR", "/tmp/shp-cfg-test"),
        ("PROXY_CACHE_TTL_SECS", "5"),
        ("PROXY_CACHE_MAX_OBJECT_MB", "1"),
        ("PROXY_CACHE_ENABLED", "yes"),
        ("PROXY_DISK_QUOTA_MB", "10240"),
        ("SERVER_MEMORY", "1024"),
        ("P_SERVER_UUID", "abc"),
        ("HOME", "/home/container"),
    ]
    .into_iter()
    .collect();
    let cfg = CacheConfig::from_lookup(|k| vars.get(k).map(|v| v.to_string()));
    assert_eq!(cfg.mem_limit, Limit::Fixed(256 * MIB));
    assert_eq!(cfg.disk_limit, Limit::Auto { percent: 70 });
    assert_eq!(cfg.reserve, Reserve::Off);
    assert!(cfg.enabled);
    assert_eq!(cfg.probe_interval, Duration::from_secs(10));
    assert_eq!(cfg.dir, PathBuf::from("/tmp/shp-cfg-test"));
    // 指定したディレクトリは開けなくても他へ回らない (T36.10)
    assert!(cfg.dir_fallbacks.is_empty());
    assert_eq!(cfg.default_ttl, Duration::from_secs(5));
    assert_eq!(cfg.max_object_size, MIB);
    assert_eq!(cfg.mem_max_object_size, 32 * MIB);
    assert_eq!(cfg.mem_keep_free, 0);
    assert_eq!(cfg.heuristic_percent, 10);
    assert_eq!(cfg.disk_quota, DiskQuota::Fixed(10240 * MIB));
    assert_eq!(cfg.quota_root, Some(PathBuf::from("/home/container")));
    assert_eq!(cfg.mem_alloc, Some(1024 * MIB));
    assert!(cfg.pterodactyl);

    let bad: HashMap<&str, &str> = [
        ("PROXY_MEM_CACHE_MB", "garbage"),
        ("PROXY_MEM_TARGET_PERCENT", "0"),
        ("PROXY_CACHE_DIR", "/tmp/shp-cfg-test"),
        ("PROXY_DISK_QUOTA_MB", "0"),
        ("PROXY_DISK_KEEP_FREE_MB", "512"),
    ]
    .into_iter()
    .collect();
    let cfg = CacheConfig::from_lookup(|k| bad.get(k).map(|v| v.to_string()));
    assert_eq!(cfg.mem_limit, Limit::Auto { percent: 100 });
    assert_eq!(cfg.disk_quota, DiskQuota::Unlimited, "0 は「無制限」の明示");
    assert_eq!(DiskQuota::parse("auto"), Some(DiskQuota::Auto));
    assert_eq!(DiskQuota::parse(" DF "), Some(DiskQuota::Auto));
    assert_eq!(DiskQuota::parse("garbage"), None);
    assert!(!DiskQuota::Unknown.is_known() && DiskQuota::Auto.is_known());
    assert_eq!(cfg.disk_keep_free, 512 * MIB);
    assert_eq!(cfg.mem_alloc, None);
    assert!(!cfg.pterodactyl);
}

/// 既定のディレクトリの候補の順 (T34.85)。
///
/// ふだんは `/var/cache` → XDG (無ければ `~/.cache`)、Pterodactyl では XDG を無視して
/// `~/.cache` → `/var/cache`。どれも書けなければ一時ディレクトリ。
#[cfg(unix)]
#[test]
fn the_default_dir_candidates_come_in_order() {
    use std::cell::RefCell;
    let vars = |home: Option<&'static str>, xdg: Option<&'static str>| {
        move |k: &str| match k {
            "HOME" => home.map(OsString::from),
            "XDG_CACHE_HOME" => xdg.map(OsString::from),
            _ => None,
        }
    };
    // 書けるかを聞かれた順を記録し、どれも書けないと答える
    let tried = |pterodactyl, home, xdg| {
        let asked = RefCell::new(Vec::new());
        let got = pick_default_dir(pterodactyl, vars(home, xdg), |p: &Path| {
            asked.borrow_mut().push(p.to_path_buf());
            false
        });
        assert_eq!(
            got,
            (CacheConfig::default().dir, Vec::new()),
            "どれも書けなければ一時ディレクトリ (残りは無い)"
        );
        asked.into_inner()
    };
    let p = PathBuf::from;
    assert_eq!(
        tried(false, Some("/h"), Some("/x")),
        [p("/var/cache/rust-http-proxy"), p("/x/rust-http-proxy")]
    );
    assert_eq!(
        tried(false, Some("/h"), None),
        [
            p("/var/cache/rust-http-proxy"),
            p("/h/.cache/rust-http-proxy")
        ]
    );
    // 空の値は書いていないのと同じ
    assert_eq!(
        tried(false, Some(""), Some("")),
        [p("/var/cache/rust-http-proxy")]
    );
    assert_eq!(
        tried(true, Some("/home/container"), Some("/x")),
        [
            p("/home/container/.cache/rust-http-proxy"),
            p("/var/cache/rust-http-proxy")
        ]
    );
    // 最初に書けた候補で止まる (その先は聞かない)
    let asked = RefCell::new(0);
    let got = pick_default_dir(true, vars(Some("/home/container"), None), |_: &Path| {
        *asked.borrow_mut() += 1;
        true
    });
    assert_eq!(got.0, p("/home/container/.cache/rust-http-proxy"));
    assert_eq!(asked.into_inner(), 1);
    // 開けなかったときの残りは、後ろの候補と一時ディレクトリ (聞かずに並べる。T36.10)
    assert_eq!(
        got.1,
        [p("/var/cache/rust-http-proxy"), CacheConfig::default().dir]
    );
    // 2 番目で書けたら、残りは 3 番目から
    let got = pick_default_dir(false, vars(Some("/h"), None), |c: &Path| {
        c != Path::new("/var/cache/rust-http-proxy")
    });
    assert_eq!(
        got,
        (
            p("/h/.cache/rust-http-proxy"),
            vec![CacheConfig::default().dir]
        )
    );
}

/// 書けるかの判定は何も作らない (T35.8)。無いディレクトリは在る祖先で答え、
/// ファイルの下は偽。
#[cfg(unix)]
#[test]
fn the_writable_check_creates_nothing() {
    let root = std::env::temp_dir().join(format!("shp-cfg-writable-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let deep = root.join("a/b/rust-http-proxy");
    assert!(is_writable_dir(&deep));
    assert!(!root.join("a").exists(), "判定だけで作った");
    assert!(is_writable_dir(&root));
    assert!(fs::read_dir(&root).unwrap().next().is_none(), "印を残した");
    let file = root.join("plain");
    fs::write(&file, b"").unwrap();
    assert!(!is_writable_dir(&file.join("below")));
    let _ = fs::remove_dir_all(&root);
}

/// `HOME` と `XDG_CACHE_HOME` は `lookup` (`.env` 込み) から読む (T35.8)。
#[cfg(unix)]
#[test]
fn the_default_dir_reads_home_from_the_lookup() {
    let root = std::env::temp_dir().join(format!("shp-cfg-home-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let home = root.display().to_string();
    let cfg = CacheConfig::from_lookup(|k| match k {
        "HOME" => Some(home.clone()),
        "P_SERVER_UUID" => Some("t358".to_string()),
        _ => None,
    });
    assert_eq!(cfg.dir, root.join(".cache/rust-http-proxy"));
    assert_eq!(
        cfg.dir_fallbacks.first(),
        Some(&PathBuf::from("/var/cache/rust-http-proxy"))
    );
    assert_eq!(cfg.quota_root, Some(root.clone()));
    assert!(!root.join(".cache").exists());
    let _ = fs::remove_dir_all(&root);
}
