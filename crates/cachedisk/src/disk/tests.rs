use super::*;

fn temp_tier(name: &str, max_entries: usize) -> (PathBuf, DiskTier) {
    let dir = std::env::temp_dir().join(format!(
        "rust-http-proxy-cachedisk-{}-{}",
        name,
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    let tier = DiskTier::new(dir.clone(), false, max_entries);
    let clock = AtomicU64::new(1);
    tier.init(&clock, 1_000, 3600).expect("init");
    tier.set_capacity(4 * 1024 * 1024);
    (dir, tier)
}

fn write_entry(tier: &DiskTier, key: CacheKey, url: &str, meta: Meta, body: &[u8], seq: u64) {
    let mut w = tier
        .begin(key, url, meta, seq, Some(body.len() as u64), 1024 * 1024)
        .expect("begin")
        .expect("writer");
    w.write(body).expect("write");
    let out = w.finish(seq).expect("finish");
    assert!(out.stored);
}

#[test]
fn sweep_skips_until_earliest_expiry_and_cleans_up_once_due() {
    let (dir, tier) = temp_tier("sweep-fastpath", 64);
    let k1 = CacheKey(1);
    let k2 = CacheKey(2);
    write_entry(
        &tier,
        k1,
        "http://example.com/1",
        Meta {
            stored_at: 1_000,
            expires_at: 1_100,
            validators: false,
        },
        b"HTTP/1.1 200 OK

aaa",
        1,
    );
    write_entry(
        &tier,
        k2,
        "http://example.com/2",
        Meta {
            stored_at: 1_000,
            expires_at: 1_050,
            validators: true,
        },
        b"HTTP/1.1 200 OK

bbb",
        2,
    );
    // 期限前は掃除対象 0
    assert_eq!(tier.sweep(1_040, 100), 0);
    assert_eq!(tier.usage().1, 2);
    // k2 は期限切れだが validators あり + max_stale=100 なので残る; k1 はまだ有効
    assert_eq!(tier.sweep(1_060, 100), 0);
    assert_eq!(tier.usage().1, 2);
    // k1 が期限切れ (1100) で即座に掃除される
    assert_eq!(tier.sweep(1_100, 100), 1);
    assert_eq!(tier.usage().1, 1);
    assert!(tier.lookup(k1).is_none());
    assert!(tier.lookup(k2).is_some());
    // max_stale が短くなった呼び出しでも k2 を見落とさない
    assert_eq!(tier.sweep(1_100, 10), 1);
    assert_eq!(tier.usage().1, 0);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn contains_batch_and_open_servable_work_consistently() {
    let (dir, tier) = temp_tier("open-servable", 64);
    let k1 = CacheKey(11);
    let k2 = CacheKey(22);
    let k3 = CacheKey(33);
    write_entry(
        &tier,
        k1,
        "http://example.com/11",
        Meta {
            stored_at: 1_000,
            expires_at: 1_200,
            validators: false,
        },
        b"HTTP/1.1 200 OK

hello",
        1,
    );
    write_entry(
        &tier,
        k2,
        "http://example.com/22",
        Meta {
            stored_at: 1_000,
            expires_at: 1_050,
            validators: false,
        },
        b"HTTP/1.1 200 OK

old",
        2,
    );
    assert_eq!(tier.contains_batch(&[k1, k2, k3]), vec![true, true, false]);
    // 有効エントリは 1 回のロックで開き LRU 更新も済む
    let hit = tier
        .open_servable(k1, 1_100, 10)
        .expect("open")
        .expect("hit");
    assert_eq!(
        hit.size,
        b"HTTP/1.1 200 OK

hello"
            .len() as u64
    );
    // 期限切れエントリは削除されて None
    assert!(tier.open_servable(k2, 1_100, 11).expect("open").is_none());
    assert!(tier.lookup(k2).is_none());
    // 存在しないキーは None
    assert!(tier.open_servable(k3, 1_100, 12).expect("open").is_none());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn try_reserve_room_and_enospc_note_io_track_correctly() {
    let (dir, tier) = temp_tier("reserve-enospc", 64);
    let (reserved, evicted) = tier.try_reserve_room(1024, 4096).expect("room reserved");
    assert!(reserved >= 1024);
    assert_eq!(evicted, 0);
    assert_eq!(tier.in_flight_bytes(), reserved);
    tier.release_in_flight(reserved);
    assert_eq!(tier.in_flight_bytes(), 0);

    // ENOSPC は note_io 経由で take_enospc() に計上される (T45.57)
    let enospc = io::Error::from_raw_os_error(ENOSPC);
    assert!(tier.note_io::<()>(Err(enospc)).is_err());
    assert_eq!(tier.take_enospc(), 1);
    assert_eq!(tier.take_enospc(), 0);
    let _ = fs::remove_dir_all(&dir);
}
