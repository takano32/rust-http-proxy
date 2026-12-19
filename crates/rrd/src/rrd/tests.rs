use super::layout::{V2_FILE_SIZE, V3_FILE_SIZE};
use super::*;

fn tmp(name: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!("shp-rrd-{}-{}", name, std::process::id()));
    let _ = std::fs::remove_file(&p);
    p
}

#[test]
fn creates_fixed_size_file_and_round_trips_records() {
    let path = tmp("basic");
    let (rrd, opened) = Rrd::open(&path).unwrap();
    assert!(opened.created);
    assert_eq!(opened.converted_from, None, "新規は変換ではない");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), rrd.layout.total);
    assert_eq!(rrd.layout.total, FILE_SIZE, "8 MiB 固定");
    assert_eq!(FILE_SIZE, 8_388_608);
    assert!(
        rrd.layout.used <= rrd.layout.total,
        "領域が余白に食い込まない"
    );
    let r = rrd.layout.overrides;
    assert!(rrd.read_all(r).unwrap().is_empty());
    let mut e = Enc::new();
    e.u64(42).str("ads.example.com", 128);
    rrd.write(r, 3, &e.0).unwrap();
    rrd.write(r, 0, &Enc::new().u64(1).str("a", 128).0).unwrap();
    let all = rrd.read_all(r).unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[1].0, 3);
    let mut d = Dec(&all[1].1);
    assert_eq!(d.u64(), 42);
    assert_eq!(d.str(128), "ads.example.com");
    // 再オープンで残っている / サイズも変わらない
    let (rrd2, opened) = Rrd::open(&path).unwrap();
    assert!(!opened.created);
    assert_eq!(rrd2.read_all(r).unwrap().len(), 2);
    rrd2.clear(r, 3).unwrap();
    assert_eq!(rrd2.read_all(r).unwrap().len(), 1);
    assert_eq!(std::fs::metadata(&path).unwrap().len(), rrd.layout.total);
    let _ = std::fs::remove_file(&path);
}

/// `baseline` 領域が末尾に並び、再オープンでも読み戻せること (T24.4 / T45.72)。
#[test]
fn the_baseline_region_sits_at_the_end_and_round_trips() {
    let path = tmp("baseline");
    let (rrd, opened) = Rrd::open(&path).unwrap();
    assert!(opened.created);
    let l = rrd.layout;
    assert_eq!(
        l.baseline.offset,
        l.overrides.offset + l.overrides.bytes(),
        "足したのは領域の並びの末尾"
    );
    assert_eq!(l.baseline.count, 1);
    assert!(l.used <= l.total, "8 MiB の余白に収まる");
    assert_eq!(rrd.read_all(l.baseline).unwrap().len(), 0);
    let mut e = Enc::new();
    e.u64(1_790_000_000).u64(17_300_000);
    rrd.write(l.baseline, 0, &e.0).unwrap();
    let all = rrd.read_all(l.baseline).unwrap();
    assert_eq!(all.len(), 1);
    let mut d = Dec(&all[0].1);
    assert_eq!(d.u64(), 1_790_000_000);
    assert_eq!(d.u64(), 17_300_000);
    drop(rrd);
    let (rrd, _) = Rrd::open(&path).unwrap();
    assert_eq!(VERSION, 4);
    let all = rrd.read_all(rrd.layout.baseline).unwrap();
    assert_eq!(Dec(&all[0].1).u64(), 1_790_000_000);
    let _ = std::fs::remove_file(&path);
}

/// 版 3 のファイルを 1 本作る (領域の `idx` 番目に `payload` を置く)。
fn write_v3(path: &std::path::Path, recs: &[(usize, usize, Vec<u8>)]) {
    let v3 = Layout::v3();
    let (f, created) = Fixed::open(path, MAGIC_V3, v3.total).unwrap();
    assert!(created);
    for (region, idx, payload) in recs {
        f.write(v3.regions()[*region], *idx, payload).unwrap();
    }
}

/// 版 2 のファイルを 1 本作る (領域の `idx` 番目に `payload` を置く)。
fn write_v2(path: &std::path::Path, recs: &[(usize, usize, Vec<u8>)]) {
    let v2 = Layout::v2();
    let (f, created) = Fixed::open(path, MAGIC_V2, v2.total).unwrap();
    assert!(created);
    for (region, idx, payload) in recs {
        f.write(v2.regions()[*region], *idx, payload).unwrap();
    }
}

/// 版 3 のファイルが起動時に自動で版 4 へ詰め直され、全領域のレコードが欠損なく引き継がれる (T45.72)。
#[test]
fn a_version_three_file_is_converted_in_place_to_version_four_and_keeps_every_record() {
    let path = tmp("convert-v3");
    let sample = |t: u64| {
        let mut e = Enc::new();
        // 版 3 上限の 126 項目ぶん (1,008 B) を埋めて境界でも欠損しないことを確かめる
        e.u64(t);
        for i in 1..126u64 {
            e.u64(t.wrapping_add(i));
        }
        e.0
    };
    let host = {
        let mut e = Enc::new();
        e.str("connect://v3.invalid:443", 128).u64(99);
        e.0
    };
    let client = {
        let mut e = Enc::new();
        e.str("198.51.100.42", 128).u64(12);
        e.0
    };
    let over = {
        let mut e = Enc::new();
        e.u64(1).str("blocked-v3.invalid", 128);
        e.0
    };
    let base = {
        let mut e = Enc::new();
        e.u64(1_790_000_000).u64(18_000_000);
        e.0
    };
    write_v3(
        &path,
        &[
            (0, 10, sample(1_700_000_005)),
            (0, 11, sample(1_700_000_010)),
            (1, 3, sample(1_700_000_060)),
            (2, 0, sample(1_700_003_600)),
            (3, 5, host),
            (4, 2, client),
            (5, 1, over),
            (6, 0, base),
        ],
    );
    assert_eq!(std::fs::metadata(&path).unwrap().len(), V3_FILE_SIZE);

    let (rrd, opened) = Rrd::open(&path).unwrap();
    assert_eq!(opened.converted_from, Some(3));
    assert!(!opened.created, "変換したファイルは「作り直した」ではない");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), FILE_SIZE);

    // 履歴 (版 4 の 2,048 B レコードに伸びており、126 項目すべて一致、127 項目目以降は 0)
    let (mut ring, got) = ring::Ring::load(&rrd, rrd.layout.history_fine).unwrap();
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].len(), SAMPLE_RECORD - 4);
    let mut d = Dec(&got[0]);
    assert_eq!(d.u64(), 1_700_000_005);
    for i in 1..126u64 {
        assert_eq!(d.u64(), 1_700_000_005 + i);
    }
    assert_eq!(d.u64(), 0, "拡張された予備枠はゼロで読める");

    // 続きから書き足せる
    ring.push(&rrd, &sample(1_700_000_015)).unwrap();
    let (_, got) = ring::Ring::load(&rrd, rrd.layout.history_fine).unwrap();
    assert_eq!(got.len(), 3);
    assert_eq!(Dec(&got[2]).u64(), 1_700_000_015);

    // 分・時・ホスト・接続元・上書き・基準も欠損なし
    assert_eq!(
        ring::Ring::load(&rrd, rrd.layout.history_minute)
            .unwrap()
            .1
            .len(),
        1
    );
    assert_eq!(
        ring::Ring::load(&rrd, rrd.layout.history_hour)
            .unwrap()
            .1
            .len(),
        1
    );
    let hosts = rrd.read_all(rrd.layout.hosts).unwrap();
    assert_eq!(hosts.len(), 1);
    assert_eq!(hosts[0].0, 5);
    let mut dh = Dec(&hosts[0].1);
    assert_eq!(dh.str(128), "connect://v3.invalid:443");
    assert_eq!(dh.u64(), 99);
    assert_eq!(rrd.read_all(rrd.layout.clients).unwrap().len(), 1);
    assert_eq!(rrd.read_all(rrd.layout.overrides).unwrap().len(), 1);
    let bl = rrd.read_all(rrd.layout.baseline).unwrap();
    assert_eq!(bl.len(), 1);
    let mut db = Dec(&bl[0].1);
    assert_eq!((db.u64(), db.u64()), (1_790_000_000, 18_000_000));

    // 2 回目の起動は変換しない (もう版 4 なので読むだけ)
    drop(rrd);
    let (rrd, opened) = Rrd::open(&path).unwrap();
    assert_eq!(opened, Opened::default(), "変換は 1 回だけ");
    assert_eq!(rrd.read_all(rrd.layout.hosts).unwrap().len(), 1);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn a_version_two_file_is_converted_in_place_and_keeps_every_record() {
    let path = tmp("convert");
    // 履歴 (環状の領域 0) 3 本、ホスト 1 行、上書き 1 件を版 2 の形で置く
    let sample = |t: u64| {
        let mut e = Enc::new();
        e.u64(t).u64(t * 100);
        e.0
    };
    let host = {
        let mut e = Enc::new();
        e.str("connect://fixture.invalid:443", 128).u64(7);
        e.0
    };
    let over = {
        let mut e = Enc::new();
        e.u64(1).str("blocked.invalid", 128);
        e.0
    };
    write_v2(
        &path,
        &[
            (0, 5, sample(1_700_000_005)),
            (0, 6, sample(1_700_000_010)),
            (0, 7, sample(1_700_000_015)),
            (3, 0, host),
            (5, 2, over),
        ],
    );
    assert_eq!(std::fs::metadata(&path).unwrap().len(), V2_FILE_SIZE);

    let (rrd, opened) = Rrd::open(&path).unwrap();
    assert_eq!(opened.converted_from, Some(2));
    assert!(!opened.created, "変換したファイルは「作り直した」ではない");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), FILE_SIZE);
    // 中身は添字ごとそのまま (末尾がゼロで伸びただけ)
    let hosts = rrd.read_all(rrd.layout.hosts).unwrap();
    assert_eq!(hosts.len(), 1);
    assert_eq!(hosts[0].0, 0);
    assert_eq!(
        hosts[0].1.len(),
        STATS_RECORD - 4,
        "版 4 の長さに伸びている"
    );
    let mut d = Dec(&hosts[0].1);
    assert_eq!(d.str(128), "connect://fixture.invalid:443");
    assert_eq!(d.u64(), 7);
    assert_eq!(d.u64(), 0, "予備はゼロで読める");
    // 環状の領域は時刻の順に戻り、続きから書ける
    let (mut ring, got) = ring::Ring::load(&rrd, rrd.layout.history_fine).unwrap();
    assert_eq!(got.len(), 3);
    assert_eq!(Dec(&got[0]).u64(), 1_700_000_005);
    assert_eq!(Dec(&got[2]).u64(), 1_700_000_015);
    ring.push(&rrd, &sample(1_700_000_020)).unwrap();
    let (_, got) = ring::Ring::load(&rrd, rrd.layout.history_fine).unwrap();
    assert_eq!(got.len(), 4);
    assert_eq!(Dec(&got[3]).u64(), 1_700_000_020);
    assert_eq!(rrd.read_all(rrd.layout.overrides).unwrap().len(), 1);
    assert_eq!(rrd.read_all(rrd.layout.clients).unwrap().len(), 0);
    // 2 回目の起動は変換しない (もう版 4 なので読むだけ)
    drop(rrd);
    let (rrd, opened) = Rrd::open(&path).unwrap();
    assert_eq!(opened, Opened::default(), "変換は 1 回だけ");
    assert_eq!(rrd.read_all(rrd.layout.hosts).unwrap().len(), 1);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn a_half_written_conversion_is_thrown_away_on_the_next_start() {
    let path = tmp("halfway");
    let row = {
        let mut e = Enc::new();
        e.str("a.invalid", 128).u64(1);
        e.0
    };
    write_v2(&path, &[(3, 0, row)]);
    // 変換の途中で落ちた形 = 8 MiB に伸びていて版の印が無い
    {
        let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        f.set_len(FILE_SIZE).unwrap();
        std::os::unix::fs::FileExt::write_all_at(&f, &[0u8; 8], 0).unwrap();
    }
    let (rrd, opened) = Rrd::open(&path).unwrap();
    assert!(opened.created, "印の無いファイルは作り直す");
    assert_eq!(opened.converted_from, None);
    assert_eq!(rrd.read_all(rrd.layout.hosts).unwrap().len(), 0);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn a_version_one_file_is_still_thrown_away() {
    let path = tmp("v1");
    let mut buf = vec![0u8; 1_064_960];
    buf[..8].copy_from_slice(b"SHPRRD01");
    std::fs::write(&path, &buf).unwrap();
    let (rrd, opened) = Rrd::open(&path).unwrap();
    assert!(opened.created);
    assert_eq!(opened.converted_from, None);
    assert_eq!(std::fs::metadata(&path).unwrap().len(), FILE_SIZE);
    assert_eq!(rrd.layout.used, 7_223_328, "領域の合計 (8 MiB 内に収まる)");
    let _ = std::fs::remove_file(&path);
}

#[test]
fn corrupt_record_is_skipped() {
    let path = tmp("corrupt");
    let (rrd, _) = Rrd::open(&path).unwrap();
    let r = rrd.layout.history_fine;
    rrd.write(r, 5, &Enc::new().u64(7).0).unwrap();
    // 1 バイト壊す
    rrd.inner
        .file
        .write_all_at(&[0xFF], r.offset + (5 * r.record_size) as u64 + 3)
        .unwrap();
    assert!(rrd.read_all(r).unwrap().is_empty());
    let _ = std::fs::remove_file(&path);
}

/// スタック上限 (4,096 B) ちょうどと、それを超えるフォールバックの両方で `write` / `clear` が一致する (T45.68)。
#[test]
fn stack_and_fallback_record_sizes_write_and_clear_identically() {
    let path = tmp("stack-fallback");
    let total = 4096 + 4096 * 2 + 8192 * 2;
    let (fixed, created) = Fixed::open(&path, b"SHPTST01", total).unwrap();
    assert!(created);
    let exact = Region {
        offset: 4096,
        record_size: STACK_RECORD_MAX,
        count: 2,
    };
    let large = Region {
        offset: 4096 + exact.bytes(),
        record_size: STACK_RECORD_MAX * 2,
        count: 2,
    };
    for region in [exact, large] {
        let mut e = Enc::new();
        e.u64(0xDEAD_BEEF).str("zero-alloc-test", 64);
        fixed.write(region, 1, &e.0).unwrap();
        let all = fixed.read_all(region).unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].0, 1);
        let mut d = Dec(&all[0].1);
        assert_eq!(d.u64(), 0xDEAD_BEEF);
        assert_eq!(d.str(64), "zero-alloc-test");
        fixed.clear(region, 1).unwrap();
        assert!(fixed.read_all(region).unwrap().is_empty());
    }
    let _ = std::fs::remove_file(&path);
}

#[test]
fn t49_54_corrupt_payload_is_skipped_on_read() {
    use std::io::{Seek, SeekFrom, Write};
    let path = tmp("corrupt-crc");
    let _ = std::fs::remove_file(&path);
    let (fixed, _) = Fixed::open(&path, b"TESTMAG!", 8192).unwrap();
    let region = Region {
        offset: 4096,
        record_size: 128,
        count: 2,
    };
    let mut e = Enc::new();
    e.u64(42);
    fixed.write(region, 0, &e.0).unwrap();
    fixed.write(region, 1, &e.0).unwrap();
    assert_eq!(fixed.read_all(region).unwrap().len(), 2);

    // Flip a byte inside record 0 to corrupt its CRC; record 1 must remain readable.
    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    f.seek(SeekFrom::Start(4096 + 8)).unwrap();
    f.write_all(&[0xFF]).unwrap();
    drop(f);

    let surviving = fixed.read_all(region).unwrap();
    assert_eq!(surviving.len(), 1);
    assert_eq!(surviving[0].0, 1);
    let _ = std::fs::remove_file(&path);
}
