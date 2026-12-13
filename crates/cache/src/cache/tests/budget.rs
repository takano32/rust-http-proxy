//! `Cache` の結合テスト (budget)。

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
fn shrinking_budget_evicts_down_to_new_capacity() {
    let cache = fresh("shp-test-shrink", 10 * MIB, 10 * MIB);
    for i in 0..8 {
        let url = format!("http://example.com/{}", i);
        cache.put(
            cache_key("GET", &url),
            &url,
            vec![b'x'; MIB as usize],
            Duration::from_secs(60),
            i,
        );
    }
    assert_eq!(cache.mem_usage().1, 8);
    cache.mem.set_capacity(3 * MIB);
    cache.disk.set_capacity(2 * MIB);
    let evicted = cache.mem.enforce() + cache.disk.enforce();
    assert!(evicted > 0);
    assert!(cache.mem_usage().0 <= 3 * MIB);
    assert!(cache.disk_usage().0 <= 2 * MIB);
    assert_eq!(cache.mem_usage().1, 3);
}

/// プローブの追い出しは、上限を下げられて追い出した回の様子を残し、`/status` に出す (T32.7)。
#[test]
fn budget_eviction_is_recorded_with_its_limit() {
    let cache = fresh("shp-test-budget-evict", 10 * MIB, 0);
    assert!(
        cache
            .to_json()
            .ends_with(",\"budget_evictions\":0,\"last_budget_eviction\":null}")
    );
    for i in 0..4 {
        let url = format!("http://example.com/b/{}", i);
        cache.put(
            cache_key("GET", &url),
            &url,
            vec![b'x'; MIB as usize],
            Duration::from_secs(60),
            i,
        );
    }
    let before = cache.mem_usage().0;
    // 上限が下がっていなければ追い出さず、記録もしない
    assert_eq!(cache.enforce_budget(), 0);
    assert_eq!(cache.budget_evictions(), 0);
    cache.mem.set_capacity(MIB + MIB / 2);
    assert_eq!(cache.enforce_budget(), 3);
    let rec = cache.last_budget_eviction().expect("記録がある");
    assert_eq!(rec.entries, 3);
    assert_eq!(rec.bytes_before, before);
    assert_eq!(rec.bytes_after, cache.mem_usage().0);
    assert_eq!(rec.limit_bytes, MIB + MIB / 2);
    assert_eq!(cache.budget_evictions(), 1);
    let json = cache.to_json();
    assert!(
        json.contains(",\"budget_evictions\":1,\"last_budget_eviction\":{\"at\":"),
        "{}",
        json
    );
    assert!(
        json.contains(&format!(
            "\"limit_bytes\":{},\"keep_free_bytes\":",
            MIB + MIB / 2
        )),
        "{}",
        json
    );
}

#[test]
fn sweep_removes_garbage_from_both_tiers() {
    let cache = fresh("shp-test-sweep", MIB, MIB);
    let plain = cache_key("GET", "http://example.com/plain");
    let keep = cache_key("GET", "http://example.com/keep");
    cache.put(
        plain,
        "http://example.com/plain",
        b"soon".to_vec(),
        Duration::from_secs(0),
        1,
    );
    cache.put_with(
        keep,
        "http://example.com/keep",
        wire(b"k"),
        Duration::from_secs(0),
        true,
        1,
    );
    assert_eq!(cache.mem_usage().1, 2);
    let now = crate::cache::now_epoch() + 1;
    // 再検証できない方だけ消える
    assert_eq!(cache.mem.sweep(now, 3600) + cache.disk.sweep(now, 3600), 2);
    assert_eq!(cache.mem_usage().1, 1);
    assert_eq!(cache.disk_usage().1, 1);
    assert!(cache.disk_path(plain).is_none());
    // max_stale を過ぎれば再検証できるものも消える
    assert_eq!(
        cache.mem.sweep(now + 10, 5) + cache.disk.sweep(now + 10, 5),
        2
    );
    assert_eq!(cache.disk_usage().1, 0);
    assert!(cache.disk_path(keep).is_none());
}

#[test]
fn memory_ballast_gives_way_to_entries_and_budget_cuts() {
    let tier = MemTier::new(true);
    tier.set_capacity(BALLAST_CHUNK as u64 + BALLAST_FILL_SLACK);
    assert_eq!(tier.fill_ballast(u64::MAX), BALLAST_CHUNK as u64);
    assert_eq!(tier.owned(), BALLAST_CHUNK as u64);

    // 予算がちょうど 1 塊のところへ 1 MiB のエントリが入ると、バラストは 1 ブロック解放される
    tier.set_capacity(BALLAST_CHUNK as u64);
    let meta = Meta {
        stored_at: 0,
        expires_at: u64::MAX,
        validators: false,
    };
    let data = Arc::new(vec![1u8; MIB as usize]);
    tier.insert(cache_key("GET", "http://a/"), data, meta, 1);
    assert_eq!(tier.ballast_bytes(), 0);
    assert_eq!(tier.usage(), (MIB, 1));
    assert_eq!(
        tier.fill_ballast(u64::MAX),
        0,
        "63 MiB left is less than one chunk"
    );

    // 予算が増えれば埋め直し、減ればバラストから返す
    tier.set_capacity(2 * BALLAST_CHUNK as u64 + BALLAST_FILL_SLACK + 2 * MIB);
    assert_eq!(tier.fill_ballast(u64::MAX), 2 * BALLAST_CHUNK as u64);
    tier.set_capacity(BALLAST_CHUNK as u64);
    assert_eq!(
        tier.enforce(),
        0,
        "entries still fit; only ballast is released"
    );
    assert_eq!(tier.ballast_bytes(), 0);
    assert_eq!(tier.usage().1, 1);
}

/// 足すときは余り ([`BALLAST_FILL_SLACK`]) を残すので、予算が返す境目の近くで揺れても
/// 取っては返すを繰り返さない (T42.0。0.40.0 の tokyo で、エントリ 81.4 MiB・予算 145〜153 MiB の
/// 揺れのあいだに 64 MiB を 7 回取って 7 回返した)。
#[test]
fn memory_ballast_does_not_flap_when_the_budget_wobbles_at_the_edge() {
    let tier = MemTier::new(true);
    let meta = Meta {
        stored_at: 0,
        expires_at: u64::MAX,
        validators: false,
    };
    for i in 0..81 {
        let url = format!("http://a/{}", i);
        tier.set_capacity(u64::MAX);
        tier.insert(
            cache_key("GET", &url),
            Arc::new(vec![1u8; MIB as usize]),
            meta,
            i,
        );
    }
    let held = tier.held();
    let edge = held + BALLAST_CHUNK as u64;
    let mut fills = 0;
    for step in 0..40u64 {
        // 返す境目 (エントリ + 1 塊) の上下 4 MiB を行き来する
        let cap = if step % 2 == 0 {
            edge + 4 * MIB
        } else {
            edge - 4 * MIB
        };
        tier.set_capacity(cap);
        tier.enforce();
        if tier.fill_ballast(u64::MAX) > 0 {
            fills += 1;
        }
    }
    assert_eq!(fills, 0, "境目の近くでは足さない");
    // 余りぶん広がれば 1 度だけ足し、そのあと境目を割るまでは返さない
    tier.set_capacity(edge + BALLAST_FILL_SLACK);
    assert_eq!(tier.fill_ballast(u64::MAX), BALLAST_CHUNK as u64);
    tier.set_capacity(edge + MIB);
    assert_eq!(tier.enforce(), 0);
    assert_eq!(tier.fill_ballast(u64::MAX), 0);
    assert_eq!(tier.ballast_bytes(), BALLAST_CHUNK as u64);
}

/// 保存中の本文も予算に数える (T42.0)。数える前にバラスト → LRU の古い方の順に空け、
/// 保存中だけで予算を越えるものは数えない。
#[test]
fn memory_inflight_bodies_count_toward_the_budget() {
    let tier = MemTier::new(true);
    let meta = Meta {
        stored_at: 0,
        expires_at: u64::MAX,
        validators: false,
    };
    tier.set_capacity(10 * MIB);
    for i in 0..8 {
        let url = format!("http://a/{}", i);
        tier.insert(
            cache_key("GET", &url),
            Arc::new(vec![1u8; MIB as usize]),
            meta,
            i,
        );
    }
    assert_eq!(tier.reserve_inflight(4 * MIB), Some(2));
    assert_eq!(tier.usage(), (6 * MIB, 6));
    assert_eq!(tier.inflight_bytes(), 4 * MIB);
    assert_eq!(tier.held(), 10 * MIB);
    // owned は未フォールトの inflight を含めない (エントリ + バラストのみ。T44.3)
    assert_eq!(tier.owned(), 6 * MIB);
    // 保存中の 4 MiB と合わせて 11 MiB になるものは数えない (エントリも追い出さない)
    assert_eq!(tier.reserve_inflight(7 * MIB), None);
    assert_eq!(tier.inflight_bytes(), 4 * MIB);
    assert_eq!(tier.usage().1, 6);
    // 予算が縮めば、プローブは保存中を差し引いてエントリを追い出す
    tier.set_capacity(8 * MIB);
    assert_eq!(tier.enforce(), 2);
    assert_eq!(tier.usage(), (4 * MIB, 4));
    // 置くときは、保存中を返してから入れる
    tier.release_inflight(4 * MIB);
    assert_eq!(tier.inflight_bytes(), 0);
    tier.release_inflight(MIB);
    assert_eq!(tier.inflight_bytes(), 0, "返しすぎても 0 で止まる");
}

/// 保存の受け口は、メモリに溜める本文の確保を育てる前に予算に数え、終えたら・諦めたら・
/// 捨てられたら返す (T42.0)。
#[test]
fn store_sink_reserves_its_memory_buffer_and_gives_it_back() {
    let cache = fresh("shp-test-inflight-sink", 4 * MIB, 0);
    for i in 0..3 {
        let url = format!("http://example.com/old/{}", i);
        cache.put(
            cache_key("GET", &url),
            &url,
            vec![b'o'; MIB as usize],
            Duration::from_secs(60),
            i,
        );
    }
    assert_eq!(cache.mem_usage(), (3 * MIB, 3));
    // 長さの分からない本文: 64 KiB から倍々に育てるたびに数え、足りなければ古いエントリを追い出す
    let url = "http://example.com/chunked";
    let mut sink = cache.begin_store(
        cache_key("GET", url),
        url,
        Duration::from_secs(60),
        0,
        false,
        None,
        1,
    );
    assert_eq!(cache.mem.inflight_bytes(), 64 * 1024);
    for _ in 0..24 {
        sink.write(&[b'c'; 64 * 1024]);
    }
    let reserved = cache.mem.inflight_bytes();
    assert_eq!(reserved, 2 * MIB, "64 KiB から倍々で 2 MiB");
    assert!(cache.mem_usage().0 + reserved <= 4 * MIB);
    assert_eq!(cache.mem_usage().1, 2, "古い方から 1 件追い出した");
    let out = sink.finish();
    assert!(out.memory);
    assert_eq!(cache.mem.inflight_bytes(), 0);
    assert_eq!(
        cache.mem.alloc_bytes(),
        cache.mem_usage().0,
        "余りは返してから置く"
    );
    assert!(cache.mem_usage().0 <= 4 * MIB);

    // 途中で諦めても、捨てられても返す
    let url = "http://example.com/aborted";
    let mut sink = cache.begin_store(
        cache_key("GET", url),
        url,
        Duration::from_secs(60),
        0,
        false,
        Some(MIB),
        1,
    );
    sink.write(&[b'a'; 1024]);
    assert_eq!(cache.mem.inflight_bytes(), MIB);
    sink.abort();
    assert_eq!(cache.mem.inflight_bytes(), 0);
    let sink = cache.begin_store(
        cache_key("GET", url),
        url,
        Duration::from_secs(60),
        0,
        false,
        Some(MIB),
        1,
    );
    assert_eq!(cache.mem.inflight_bytes(), MIB);
    drop(sink);
    assert_eq!(cache.mem.inflight_bytes(), 0);

    // 予算より大きくなる本文はメモリに溜めるのをやめ、数えた分を返す (ディスクの層は別)
    let url = "http://example.com/too-big";
    let mut sink = cache.begin_store(
        cache_key("GET", url),
        url,
        Duration::from_secs(60),
        0,
        false,
        None,
        1,
    );
    for _ in 0..80 {
        sink.write(&[b'b'; 64 * 1024]);
    }
    assert_eq!(cache.mem.inflight_bytes(), 0);
    let out = sink.finish();
    assert!(!out.memory);
    assert_eq!(cache.mem.inflight_bytes(), 0);
}

#[test]
fn staged_reservation_waits_until_the_cache_is_actually_used() {
    // T12.5: 既定 (staged) は「使われるまで確保しない」。デプロイ先は 1 件 798 B の
    // キャッシュのために 192 MiB を押さえていた
    let mut cfg = CacheConfig::fixed(4 * BALLAST_CHUNK as u64, 0, test_dir("shp-test-staged"));
    cfg.reserve = Reserve::Staged;
    let cache = Cache::new(cfg);
    cache.probe_tick();
    assert_eq!(
        cache.mem_reserved(),
        0,
        "保存が 0 件なら 1 バイトも押さえない"
    );

    // 小さいものを 1 件保存しても、実使用量の 2 倍は 1 ブロック (64 MiB) に届かない
    let url = "http://example.com/small";
    cache.put(
        cache_key("GET", url),
        url,
        vec![b'z'; 798],
        Duration::from_secs(60),
        1,
    );
    cache.probe_tick();
    assert_eq!(cache.mem_usage().1, 1);
    assert_eq!(
        cache.mem_reserved(),
        0,
        "798 B の 2 倍では 64 MiB のブロックは取れない"
    );

    // eager は従来どおり、保存 0 件でも予算いっぱいまで押さえる (余りの半塊は残す。T42.0)
    let mut cfg = CacheConfig::fixed(
        2 * BALLAST_CHUNK as u64 + BALLAST_FILL_SLACK,
        0,
        test_dir("shp-test-eager"),
    );
    cfg.reserve = Reserve::Eager;
    let eager = Cache::new(cfg);
    eager.probe_tick();
    assert_eq!(eager.mem_reserved(), 2 * BALLAST_CHUNK as u64);
}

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
    let cache = Cache::new(cfg);
    assert_eq!(cache.disk_capacity(), 80 * MIB);
    // 割当の下にほかの誰かが 75 MiB 書いた (自分以外 85 MiB = 割当の 85%)
    fs::write(root.join("world.dat"), vec![1u8; 75 * MIB as usize]).unwrap();
    // 5 秒ごとのプローブ 12 回 (= 60 秒) のうちに測り直して縮む
    for _ in 0..12 {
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
