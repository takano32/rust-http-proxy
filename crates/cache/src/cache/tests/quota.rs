//! `Cache` の結合テスト (quota・disk ballast・自動予算・再検証)。

#![allow(unused_imports)]
use super::{fresh, on_disk_test_dir, test_dir, wire};
use crate::cache::config::{CacheConfig, DiskQuota, Limit, MIB, Reserve};
use crate::cache::key::cache_key;
use crate::cache::memory::{BALLAST_CHUNK, BALLAST_FILL_SLACK, MemTier};
use crate::cache::{Body, Cache, CacheSource, Meta, format};
use std::env;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

#[test]
fn disk_ballast_is_preallocated_and_shrinks_for_writes() {
    let mut cfg = CacheConfig::fixed(MIB, 48 * MIB, on_disk_test_dir("shp-test-disk-ballast"));
    cfg.reserve = Reserve::Eager;
    let cache = Cache::new(cfg);
    if !cache.disk.reserve_active() {
        eprintln!("skipping: fallocate unsupported on this filesystem");
        return;
    }
    let ballast = cache.cfg.dir.join("ballast.reserve");
    let added = cache.disk.fill_ballast(u64::MAX);
    if added == 0 {
        eprintln!("skipping: could not preallocate (probably no space)");
        return;
    }
    assert_eq!(added, 48 * MIB);
    assert_eq!(fs::metadata(&ballast).unwrap().len(), 48 * MIB);

    let key = cache_key("GET", "http://example.com/one");
    cache.put(
        key,
        "http://example.com/one",
        vec![b'y'; 4 * MIB as usize],
        Duration::from_secs(60),
        1,
    );
    let (bytes, _) = cache.disk_usage();
    assert!(bytes > 4 * MIB);
    assert!(cache.disk_reserved() + bytes <= 48 * MIB);
    assert_eq!(fs::metadata(&ballast).unwrap().len(), cache.disk_reserved());
    drop(cache);
    assert!(!ballast.exists(), "ballast is removed on shutdown");
    let _ = fs::remove_dir_all(on_disk_test_dir("shp-test-disk-ballast"));
}

#[test]
fn quota_mode_budgets_against_allocation_minus_others_and_margin() {
    let root = test_dir("shp-test-quota");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("server.jar"), vec![0u8; 10 * MIB as usize]).unwrap();
    let cfg = CacheConfig {
        disk_limit: Limit::Auto { percent: 100 },
        disk_quota: DiskQuota::Fixed(100 * MIB),
        quota_root: Some(root.clone()),
        pterodactyl: true,
        ..CacheConfig::fixed(MIB, 0, root.join("cache"))
    };
    let cache = Cache::new(cfg);
    // 100 MiB − 床 (1/10 = 10 MiB) − 他ファイル 10 MiB = 80 MiB
    assert_eq!(cache.disk_capacity(), 80 * MIB);
    let json = cache.to_json();
    assert!(json.contains("\"quota_bytes\":104857600"), "{}", json);
    assert!(json.contains("\"disk_total_bytes\":104857600"), "{}", json);
    assert!(json.contains("\"keep_free_bytes\":10485760"), "{}", json);
    assert!(json.contains("\"quota_mode\":\"fixed\""), "{}", json);
}

#[test]
fn quota_mode_shrinks_within_a_minute_when_others_approach_the_allocation() {
    // T32.20: 自分以外の量はふだん 10 分ごとに測り直すが、割当に近づいたら 60 秒以内に予算が縮む
    // 「割当に近づいたか」はファイルシステムの使用量の増えで見積もるので、同じファイルシステムで
    // 並んで走る試験が大きなファイルを消すと増えが打ち消される。ほかの試験が使わない
    // tmpfs (`/dev/shm`) があればそこで測る
    let shm = std::path::Path::new("/dev/shm");
    let root = if shm.is_dir() {
        let r = shm.join(format!("shp-test-quota-near-{}", std::process::id()));
        let _ = fs::remove_dir_all(&r);
        r
    } else {
        test_dir("shp-test-quota-near")
    };
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("server.jar"), vec![1u8; 10 * MIB as usize]).unwrap();
    let cfg = CacheConfig {
        disk_limit: Limit::Auto { percent: 100 },
        disk_quota: DiskQuota::Fixed(100 * MIB),
        quota_root: Some(root.clone()),
        pterodactyl: true,
        probe_interval: Duration::from_secs(5),
        ..CacheConfig::fixed(MIB, 0, root.join("cache"))
    };
    let clock = crate::clock::ManualClock::at(1_000_000);
    let cache = Cache::with_clock(cfg, clock.clone());
    assert_eq!(cache.disk_capacity(), 80 * MIB);
    // 割当の下にほかの誰かが 75 MiB 書いた (自分以外 85 MiB = 割当の 85%)
    fs::write(root.join("world.dat"), vec![1u8; 75 * MIB as usize]).unwrap();
    // 5 秒ごとのプローブ 12 回 (= 60 秒) のうちに測り直して縮む
    for _ in 0..12 {
        clock.advance(Duration::from_secs(5));
        cache.probe_tick();
    }
    // 100 MiB − 床 10 MiB − 他ファイル 85 MiB = 5 MiB 以下 (マージンが育てば 0 まで縮む)
    let cap = cache.disk_capacity();
    assert!(cap <= 5 * MIB, "{} MiB", cap / MIB);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn auto_quota_uses_df_of_the_quota_root_unless_it_is_the_host_disk() {
    // 割当ディレクトリが / と同じファイルシステムなら「ホストディスク」→ 不明扱いで安全上限
    let same_fs = CacheConfig {
        disk_limit: Limit::Auto { percent: 100 },
        disk_quota: DiskQuota::Auto,
        quota_root: Some(PathBuf::from("/")),
        pterodactyl: true,
        ..CacheConfig::fixed(MIB, 0, test_dir("shp-test-quota-auto-host"))
    };
    let cache = Cache::new(same_fs);
    assert_eq!(cache.disk_quota(), DiskQuota::Unknown);
    assert_eq!(
        cache.disk_capacity(),
        crate::cache::config::PTERODACTYL_UNKNOWN_QUOTA_DISK
    );

    // 別のファイルシステム (このテストでは $TMPDIR が / と別のときだけ) なら df の total を割当にする
    let root = env::temp_dir();
    let (Some(df), Some(rootfs)) = (
        crate::sysinfo::fs_info(&root),
        crate::sysinfo::fs_info(std::path::Path::new("/")),
    ) else {
        return;
    };
    if df.total == rootfs.total {
        eprintln!("skipping: temp dir is on the root filesystem");
        return;
    }
    let cfg = CacheConfig {
        disk_limit: Limit::Auto { percent: 100 },
        disk_quota: DiskQuota::Auto,
        quota_root: Some(root),
        pterodactyl: true,
        ..CacheConfig::fixed(MIB, 0, test_dir("shp-test-quota-auto"))
    };
    let cache = Cache::new(cfg);
    assert_eq!(cache.disk_quota(), DiskQuota::Auto);
    let snap = cache.snapshot();
    assert_eq!(snap.fs.map(|f| f.total), Some(df.total));
    assert!(cache.disk_capacity() < df.total);
    assert!(cache.to_json().contains("\"quota_mode\":\"auto\""));
}

#[test]
fn pterodactyl_without_quota_is_capped_and_never_reserves() {
    // quota_root を / にすると「ホストディスク」と判定され、割当不明のまま安全上限になる
    let cfg = CacheConfig {
        disk_limit: Limit::Auto { percent: 100 },
        pterodactyl: true,
        reserve: Reserve::Eager,
        quota_root: Some(PathBuf::from("/")),
        ..CacheConfig::fixed(MIB, 0, test_dir("shp-test-ptero-unknown"))
    };
    let cache = Cache::new(cfg);
    // $TMPDIR は tmpfs のことが多く先行確保が無効になるので、その場合は固定上限
    if cache.disk.reserve_active() {
        assert!(cache.disk_capacity() <= crate::cache::diskprobe::START);
        // プローブの状態は quota_root (= ここでは "/") の下の .rust-http-proxy.state に
        // 置かれるためテストの管理外にある。確認済みの値が既にある機械もあるので、
        // 「まだ確認していない」ではなく「安全上限を超えない」を見る
        assert!(
            cache.disk.entry_capacity() <= crate::cache::diskprobe::START,
            "entry capacity must stay under the safe cap while the allocation is unknown \
             (entry {} MiB, disk {} MiB, cap {} MiB)",
            cache.disk.entry_capacity() / MIB,
            cache.disk_capacity() / MIB,
            crate::cache::diskprobe::START / MIB
        );
    } else {
        assert_eq!(
            cache.disk_capacity(),
            crate::cache::config::PTERODACTYL_UNKNOWN_QUOTA_DISK
        );
    }
    assert!(
        cache.snapshot().fs.is_none(),
        "host filesystem is not used as the denominator"
    );
    cache.probe_tick();
    assert!(cache.disk_capacity() <= crate::cache::diskprobe::START);

    // 割当が分かれば (0 = 無制限でも) 通常どおり
    let cfg = CacheConfig {
        disk_limit: Limit::Auto { percent: 100 },
        pterodactyl: true,
        disk_quota: DiskQuota::Unlimited,
        ..CacheConfig::fixed(MIB, 0, test_dir("shp-test-ptero-known"))
    };
    let cache = Cache::new(cfg);
    assert!(
        cache.snapshot().fs.is_some()
            || cache.disk_capacity() == crate::cache::config::FALLBACK_DISK
    );
}

#[test]
fn auto_mode_measures_the_system() {
    let cfg = CacheConfig {
        mem_limit: Limit::Auto { percent: 100 },
        disk_limit: Limit::Auto { percent: 100 },
        ..CacheConfig::fixed(0, 0, test_dir("shp-test-auto"))
    };
    let cache = Cache::new(cfg);
    let snap = cache.snapshot();
    let mem = snap.mem.expect("memory snapshot on linux");
    assert!(mem.total > 0);
    assert!(snap.mem_keep_free > 0, "dynamic margin is never zero");
    assert!(cache.mem_capacity() <= mem.total - snap.mem_keep_free);
    let json = cache.to_json();
    assert!(json.contains("\"mode\":\"auto\""), "{}", json);
    assert!(json.contains("\"target_percent\":100"), "{}", json);
    // プローブを回しても壊れない
    cache.probe_tick();
    cache.probe_tick();
}

#[test]
fn unknown_quota_is_inferred_from_df_only_when_smaller_than_root() {
    let root = env::temp_dir();
    let (Some(df), Some(rootfs)) = (
        crate::sysinfo::fs_info(&root),
        crate::sysinfo::fs_info(std::path::Path::new("/")),
    ) else {
        return;
    };
    let cfg = CacheConfig {
        disk_limit: Limit::Auto { percent: 100 },
        quota_root: Some(root),
        pterodactyl: true,
        ..CacheConfig::fixed(MIB, 0, test_dir("shp-test-quota-infer"))
    };
    let cache = Cache::new(cfg);
    if df.total != rootfs.total && df.total < rootfs.total {
        assert_eq!(
            cache.disk_quota(),
            DiskQuota::Auto,
            "smaller separate fs is taken as the allocation"
        );
    } else {
        assert_eq!(cache.disk_quota(), DiskQuota::Unknown);
        assert_eq!(
            cache.disk_capacity(),
            crate::cache::config::PTERODACTYL_UNKNOWN_QUOTA_DISK
        );
    }
}

/// `MemTier::insert` は実際に保持できたかを返し、`StoreSink::finish` はそれを `out.memory` に反映する (T44.3)。
#[test]
fn mem_insert_and_store_sink_report_retention_accurately() {
    let tier = MemTier::new(false);
    tier.set_capacity(4 * MIB);
    let meta = Meta {
        stored_at: 0,
        expires_at: u64::MAX,
        validators: false,
    };
    let k1 = cache_key("GET", "http://example.com/r1");
    let k2 = cache_key("GET", "http://example.com/r2");
    assert_eq!(
        tier.insert(k1, Arc::new(vec![1u8; MIB as usize]), meta, 1),
        (0, true)
    );
    // inflight が 3 MiB を占めると空きは 1 MiB しかないので 2 MiB の挿入は保持されず既存も追い出さない
    assert_eq!(tier.reserve_inflight(3 * MIB), Some(0));
    assert_eq!(
        tier.insert(k2, Arc::new(vec![2u8; (2 * MIB) as usize]), meta, 2),
        (0, false)
    );
    assert!(tier.peek(k1).is_some());
    assert!(tier.peek(k2).is_none());
    tier.release_inflight(3 * MIB);

    // StoreSink::finish でも、別の inflight が埋めていて L1 に残せなかったら out.memory = false
    let cache = fresh("shp-test-sink-retained", 2 * MIB, 4 * MIB);
    let k3 = cache_key("GET", "http://example.com/sink");
    let mut sink = cache.begin_store(
        k3,
        "http://example.com/sink",
        Duration::from_secs(60),
        0,
        false,
        Some(MIB),
        1,
    );
    sink.write(&wire(&vec![b's'; (MIB as usize) - 64]));
    // 別の保存が残り 1 MiB を予約し、さらに上限が縮んだ状況を作る
    assert!(cache.mem.reserve_inflight(MIB).is_some());
    cache.mem.set_capacity(MIB + 16);
    let out = sink.finish();
    assert!(!out.memory, "L1 に保持できなければ out.memory は false");
    assert!(out.disk);
    cache.mem.release_inflight(MIB);
}

/// L2 からの L1 昇格は、予算超過や inflight 予約失敗時に RAM へ読み切らずディスクから流す (T44.3)。
#[test]
fn disk_hit_falls_back_to_streaming_when_mem_budget_or_inflight_is_full() {
    let cache = fresh("shp-test-promote-fallback", 2 * MIB, 10 * MIB);
    let url = "http://example.com/big";
    let key = cache_key("GET", url);
    let body = wire(&vec![b'b'; MIB as usize]);
    let expected = body.clone();
    cache.put(key, url, body, Duration::from_secs(60), 1);
    // L1 から消して L2 のみにする
    cache.mem.remove(key);
    assert!(!cache.peek(key).unwrap().memory);

    // 1) mem.capacity() がサイズ未満 → Body::File にフォールバックし L1 へ昇格しない
    cache.mem.set_capacity(512 * 1024);
    let (resp, src) = cache.get(key, 2).expect("disk hit");
    assert_eq!(src, CacheSource::Disk);
    assert!(matches!(resp.body, Body::File(_)));
    assert_eq!(resp.read_all().unwrap(), expected);
    assert!(!cache.peek(key).unwrap().memory);
    assert_eq!(cache.mem.inflight_bytes(), 0);

    // 2) capacity は足りるが inflight が埋まっていて予約できない → Body::File にフォールバック
    cache.mem.set_capacity(2 * MIB);
    assert!(cache.mem.reserve_inflight(2 * MIB).is_some());
    let (resp, src) = cache.get(key, 3).expect("disk hit");
    assert_eq!(src, CacheSource::Disk);
    assert!(matches!(resp.body, Body::File(_)));
    assert_eq!(resp.read_all().unwrap(), expected);
    assert!(!cache.peek(key).unwrap().memory);
    cache.mem.release_inflight(2 * MIB);
    assert_eq!(cache.mem.inflight_bytes(), 0);

    // 3) 予算が空けば正常に L1 へ昇格する
    let (resp, src) = cache.get(key, 4).expect("disk hit");
    assert_eq!(src, CacheSource::Disk);
    assert!(matches!(resp.body, Body::Memory { .. }));
    assert_eq!(resp.read_all().unwrap(), expected);
    assert!(cache.peek(key).unwrap().memory);
    assert_eq!(cache.mem.inflight_bytes(), 0);
}

/// 304 の `refresh_with_head` は複製前に inflight を予約し、取れなければ確保せず L1 から外す (T44.3)。
#[test]
fn refresh_with_head_reserves_inflight_and_evicts_l1_when_budget_is_full() {
    let cache = fresh("shp-test-refresh-inflight", 2 * MIB, 10 * MIB);
    let url = "http://example.com/r304";
    let key = cache_key("GET", url);
    let old_head = b"HTTP/1.1 200 OK
Cache-Control: max-age=1

";
    let body = vec![b'z'; MIB as usize];
    let mut initial = old_head.to_vec();
    initial.extend_from_slice(&body);
    cache.put_with(key, url, initial, Duration::from_secs(60), true, 1);
    assert!(cache.peek(key).unwrap().memory);

    let new_head = b"HTTP/1.1 200 OK
Cache-Control: max-age=600

";
    // inflight が埋まっていて複製を予約できないときは L1 から外し、L2 は書き換える
    assert!(cache.mem.reserve_inflight(2 * MIB).is_some());
    cache.refresh_with_head(key, url, new_head, Duration::from_secs(600), 0, 2);
    assert!(
        !cache.peek(key).unwrap().memory,
        "古いヘッダーのまま L1 に残さない"
    );
    assert!(cache.peek(key).unwrap().disk);
    cache.mem.release_inflight(2 * MIB);
    assert_eq!(cache.mem.inflight_bytes(), 0);

    // L2 から引くと新しいヘッダーで昇格し、本文も壊れていない
    let (resp, src) = cache.get(key, 3).expect("disk hit after refresh");
    assert_eq!(src, CacheSource::Disk);
    assert_eq!(resp.head, new_head);
    let mut expected = new_head.to_vec();
    expected.extend_from_slice(&body);
    assert_eq!(resp.read_all().unwrap(), expected);
}

/// プローブ間隔が 5 秒から 30 秒へ延びても、実経過秒数で 30 秒ごとに期限切れ掃除が走り
/// L2 の期限切れエントリが滞留しない (T45.13・T45.46)。
#[test]
fn probe_tick_sweeps_expired_l2_entries_on_wall_clock_interval() {
    use crate::clock::ManualClock;
    let clock = ManualClock::at(10_000);
    let cfg = CacheConfig {
        probe_interval: Duration::from_secs(5),
        ..CacheConfig::fixed(MIB, 4 * MIB, test_dir("shp-test-probe-sweep-clock"))
    };
    let cache = Cache::with_clock(cfg, clock.clone());
    let url = "http://example.com/expire-l2";
    let key = cache_key("GET", url);
    cache.put(key, url, wire(b"expire-soon"), Duration::from_secs(10), 1);
    assert_eq!(cache.disk_usage().1, 1);

    // 20 秒時点では SWEEP_INTERVAL_SECS (30 秒) 未満なので掃除は走らない
    clock.advance(Duration::from_secs(20));
    cache.probe_tick();
    assert_eq!(cache.disk_usage().1, 1);

    // さらに 10 秒進んで計 30 秒: プローブ間隔が 30 秒に延びた 1 回目のティックでも即座に掃除される
    clock.advance(Duration::from_secs(10));
    cache.probe_tick();
    assert_eq!(cache.disk_usage().1, 0);
    assert_eq!(cache.mem_usage().1, 0);

    // 無効キャッシュでは remember_not_stored が回転カウンタを増やさない (T45.13)
    let disabled = Cache::new(CacheConfig {
        enabled: false,
        ..CacheConfig::fixed(MIB, MIB, test_dir("shp-test-disabled-not-stored"))
    });
    disabled.remember_not_stored(key, 10_000);
    assert!(disabled.may_coalesce(key, 10_500));
    assert_eq!(disabled.not_stored_rotations(), 0);
}
