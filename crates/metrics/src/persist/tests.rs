//! 状態ファイルの試験 (T34.31 で `persist.rs` から移した。名前はそのまま)。

use super::*;

/// 試験用の状態ファイル (プロセスごとに別の名前)。
fn tmp(name: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("shp-baseline-{}-{}.rrd", name, std::process::id()));
    let _ = std::fs::remove_file(&p);
    let _ = std::fs::remove_file(crate::persist_recent::path_next_to(&p));
    p
}

fn cache() -> Cache {
    Cache::new(crate::cache::CacheConfig::disabled())
}

/// `n` 件のホストを持つ統計 (要求数は `i + 1`、`bump` に入った番号だけ 1,000,000 足す)。
fn hosts(n: usize, bump: &[usize]) -> Metrics {
    let m = Metrics::new();
    let rows = (0..n)
        .map(|i| {
            let s = HostStats {
                requests: i as u64 + 1 + if bump.contains(&i) { 1_000_000 } else { 0 },
                last_seen: 1_700_000_000 + i as u64,
                ..HostStats::default()
            };
            (format!("host{i}.example"), s)
        })
        .collect();
    m.restore(rows, Vec::new());
    m
}

/// 60 秒ごとの表の書き直しは**変わった行だけ** (T32.22)。1,200 ホストのうち 10 件が動いた回は
/// 10 回 + 上位 1,000 の出入りのぶんだけ書き、再起動で読み戻す中身は今と同じ。
#[test]
fn the_stats_table_rewrites_only_the_rows_that_changed() {
    let path = tmp("tables");
    let (store, _) = Store::open(path.clone()).unwrap();
    let first = hosts(1200, &[]);
    store.flush_stats(&first);
    assert_eq!(store.table_writes(), 1000, "初回は上位 1,000 行を書く");
    // 何も変わらなければ 1 行も書かない
    store.flush_stats(&first);
    assert_eq!(store.table_writes(), 1000);
    // 上位 1,000 の中の 5 件と、外の 5 件 (199 番以下 = 上位から外れていた) が動いた:
    // 中の 5 件を書き直し、外の 5 件が入ったぶん 5 件が押し出される (5 スロットに上書き)
    let bumped = [1000usize, 1100, 1150, 1199, 1050, 0, 1, 2, 3, 4];
    let second = hosts(1200, &bumped);
    store.flush_stats(&second);
    let writes = store.table_writes() - 1000;
    assert!(writes <= 50, "1 分の pwrite が 50 回を越えた: {writes}");
    assert_eq!(
        writes, 10,
        "動いた 10 件だけ (押し出された 5 件のスロットは上書きで済む)"
    );
    drop(store);
    // 読み戻すと、いまの上位 1,000 がそのまま戻る (並びはスロットの順で、名前で比べる)
    let (store, loaded) = Store::open(path.clone()).unwrap();
    let mut got = loaded.hosts.clone();
    got.sort_by(|a, b| a.0.cmp(&b.0));
    let mut want: Vec<_> = second.hosts_sorted().into_iter().take(1000).collect();
    want.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(got, want);
    // 読み戻した直後の書き直しも、変わっていなければ 1 行も書かない
    store.flush_stats(&second);
    assert_eq!(store.table_writes(), 0);
    // 減ったら余りを消す
    store.flush_stats(&hosts(10, &[]));
    drop(store);
    let (_, loaded) = Store::open(path.clone()).unwrap();
    assert_eq!(loaded.hosts.len(), 10);
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(crate::persist_recent::path_next_to(&path));
}

/// 起動から 60 秒の基準が **1 回だけ**書かれ、次の起動では取り直されること (T24.4)。
///
/// 状態ファイルの版は上げていないので、記録は「余白に 1 本」置かれるだけ。
#[test]
fn the_baseline_is_written_once_and_taken_again_after_a_restart() {
    let path = tmp("once");
    let cache = cache();
    if heap_bytes(&cache).is_none() {
        // `mallinfo2` が読めない環境 (musl / glibc 2.32 以下 / Linux 以外) では書かない
        let (store, _) = Store::open(path.clone()).unwrap();
        assert!(!store.write_baseline_if_due(&cache, Duration::from_secs(3600)));
        assert_eq!(store.baseline(), None);
        let _ = std::fs::remove_file(&path);
        return;
    }
    let (store, _) = Store::open(path.clone()).unwrap();
    assert_eq!(store.baseline(), None, "まだ取っていない");
    assert!(
        !store.write_baseline_if_due(&cache, Duration::from_secs(BASELINE_AFTER_SECS - 1)),
        "60 秒の手前では取らない"
    );
    assert_eq!(store.baseline(), None);
    assert!(
        store.write_baseline_if_due(&cache, Duration::from_secs(BASELINE_AFTER_SECS)),
        "60 秒で 1 回だけ取る"
    );
    let (at, bytes) = store.baseline().expect("この起動の基準");
    assert!(bytes > 0, "基準のバイト数が 0");
    assert!(at > 0);
    // 2 回目以降は書かない (値も動かない)
    assert!(!store.write_baseline_if_due(&cache, Duration::from_secs(3_600)));
    assert_eq!(store.baseline(), Some((at, bytes)), "1 回だけ");
    drop(store);

    // 次の起動: 状態ファイルには前の起動の値が残っているが、**この起動の基準は出さない**
    // (別の起動の値なので、増えの基準にはできない)。60 秒たったら取り直す
    let (store, _) = Store::open(path.clone()).unwrap();
    assert_eq!(store.baseline(), None, "まだ取っていない");
    let recs = store.rrd.read_all(store.rrd.layout.baseline).unwrap();
    assert_eq!(
        recs.len(),
        1,
        "記録そのものは状態ファイルに残っている (版は 3 のまま)"
    );
    let mut d = crate::rrd::Dec(&recs[0].1);
    assert_eq!((d.u64(), d.u64()), (at, bytes), "前の起動の値が残っている");
    std::thread::sleep(Duration::from_millis(1_100));
    assert!(store.write_baseline_if_due(&cache, Duration::from_secs(BASELINE_AFTER_SECS)));
    let (again, _) = store.baseline().expect("取り直した基準");
    assert!(again > at, "取り直した時刻は前より後 ({} > {})", again, at);
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(crate::persist_recent::path_next_to(&path));
}

/// 版 3 の `.rrd` ファイルを `Store::open` で開くと自動で版 4 へ変換され、
/// 履歴標本とホスト統計が欠損なく引き継がれること (T45.72)。
#[test]
fn store_open_converts_version_three_rrd_to_version_four_with_history_and_hosts() {
    let path = tmp("v3-to-v4-store");
    // 版 3 の割り付けで履歴 2 標本 + ホスト 1 件を直接書き込む
    const V3_FILE_SIZE: u64 = 8 * 1024 * 1024;
    const V3_SAMPLE_REC: usize = crate::rrd::V3_SAMPLE_RECORD;
    let fine_v3 = Region {
        offset: 4096,
        record_size: V3_SAMPLE_REC,
        count: 720,
    };
    let minute_v3 = Region {
        offset: fine_v3.offset + fine_v3.bytes(),
        record_size: V3_SAMPLE_REC,
        count: 1440,
    };
    let hour_v3 = Region {
        offset: minute_v3.offset + minute_v3.bytes(),
        record_size: V3_SAMPLE_REC,
        count: 720,
    };
    let hosts_v3 = Region {
        offset: hour_v3.offset + hour_v3.bytes(),
        record_size: crate::rrd::STATS_RECORD,
        count: crate::rrd::STATS_SLOTS,
    };
    {
        let (f, created) = crate::rrd::Fixed::open(&path, b"SHPRRD03", V3_FILE_SIZE).unwrap();
        assert!(created);
        let s1 = Sample {
            t: 1_700_000_005,
            requests: 123,
            bytes: 45_678,
            web_dns_slow_misses: 4,
            gauge_n: 1,
            ..Sample::default()
        };
        let s2 = Sample {
            t: 1_700_000_010,
            requests: 200,
            bytes: 90_000,
            known_peer_web_errors: 2,
            gauge_n: 1,
            ..Sample::default()
        };
        f.write(fine_v3, 0, &s1.encode()).unwrap();
        f.write(fine_v3, 1, &s2.encode()).unwrap();
        let h = HostStats {
            requests: 77,
            last_seen: 1_700_000_010,
            ..HostStats::default()
        };
        f.write(hosts_v3, 0, &h.encode("v3-host.example")).unwrap();
    }

    let (store, loaded) = Store::open(path.clone()).unwrap();
    assert_eq!(loaded.opened.converted_from, Some(3));
    assert!(!loaded.opened.created);
    assert_eq!(loaded.history[0].len(), 2);
    assert_eq!(loaded.history[0][0].requests, 123);
    assert_eq!(loaded.history[0][0].web_dns_slow_misses, 4);
    assert_eq!(loaded.history[0][1].known_peer_web_errors, 2);
    assert_eq!(loaded.hosts.len(), 1);
    assert_eq!(loaded.hosts[0].0, "v3-host.example");
    assert_eq!(loaded.hosts[0].1.requests, 77);
    assert!(
        store
            .status_json()
            .contains("\"version\":4,\"converted_from\":3")
    );
    drop(store);

    // 再オープン時は版 4 のまま変換なし
    let (_, loaded2) = Store::open(path.clone()).unwrap();
    assert_eq!(loaded2.opened.converted_from, None);
    assert!(!loaded2.opened.created);
    assert_eq!(loaded2.history[0].len(), 2);
    assert_eq!(loaded2.hosts.len(), 1);
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(crate::persist_recent::path_next_to(&path));
}

/// OOM 直前・異常終了模擬: `memory_danger_from` 判定と `emergency_flush` で
/// ログ末尾・メモリ内訳が `.recent` へ退避され、再起動 (再オープン) 後に読み戻せること (T45.73)。
#[test]
fn emergency_flush_persists_memory_breakdown_and_log_tail_across_abrupt_restart() {
    // 閾値判定
    assert_eq!(
        memory_danger_from(Some(100 << 20), Some(256 << 20), 0.0, 0.0),
        None,
        "平常時は発火しない"
    );
    assert_eq!(
        memory_danger_from(Some(219 << 20), Some(256 << 20), 0.0, 0.0),
        None,
        "T54.0: キャッシュ自動予算 (90%) 内側の 85.5% では発火しない"
    );
    assert!(
        memory_danger_from(Some(236 << 20), Some(256 << 20), 0.0, 0.0)
            .is_some_and(|r| r.contains("cgroup")),
        "92% 以上で発火"
    );
    assert!(
        memory_danger_from(None, None, 12.5, 0.0).is_some_and(|r| r.contains("psi some")),
        "PSI some >= 10% で発火"
    );
    assert!(
        memory_danger_from(None, None, 0.0, 3.0).is_some_and(|r| r.contains("psi full")),
        "PSI full >= 2% で発火"
    );

    // 緊急退避 → 即時 drop (異常終了模擬) → 再オープンでログ末尾とメモリ内訳が読み戻せる
    let path = tmp("emergency-flush");
    let cache = cache();
    let metrics = Metrics::new();
    let (store, _) = Store::open(path.clone()).unwrap();
    crate::log_warn!(None, "pre-crash sentinel log line T4573");
    let written = store.emergency_flush(&metrics, &cache, "cgroup 92%");
    assert!(written > 0, "ログと出来事が退避される");
    // 正常終了の flush を通さずにそのまま drop (SIGKILL / OOM kill 模擬)
    drop(store);

    let (_, loaded) = Store::open(path.clone()).unwrap();
    let recent = loaded.recent.expect(".recent が読み戻せる");
    assert!(
        recent
            .log
            .iter()
            .any(|l| l.msg.contains("pre-crash sentinel log line T4573")),
        "直前のログ末尾が読み戻せる"
    );
    assert!(
        recent
            .log
            .iter()
            .any(|l| l.msg.contains("emergency flush (cgroup 92%)") && l.msg.contains("rss=")),
        "詳細メモリ内訳がログに読み戻せる"
    );
    assert!(
        recent
            .events
            .iter()
            .any(|e| e.text.contains("emergency flush (cgroup 92%)")),
        "出来事リングにも残る"
    );
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(crate::persist_recent::path_next_to(&path));
}

/// T54.0: 緊急退避のクールダウンは指数バックオフで伸び、上限 1,800 秒で頭打ちになる。
#[test]
fn t54_0_emergency_cooldown_backs_off_exponentially_to_cap() {
    assert_eq!(emergency_cooldown_secs(0), 30);
    assert_eq!(emergency_cooldown_secs(1), 60);
    assert_eq!(emergency_cooldown_secs(2), 120);
    assert_eq!(emergency_cooldown_secs(3), 240);
    assert_eq!(emergency_cooldown_secs(4), 480);
    assert_eq!(emergency_cooldown_secs(5), 960);
    assert_eq!(emergency_cooldown_secs(6), 1_800);
    assert_eq!(emergency_cooldown_secs(20), EMERGENCY_MAX_COOLDOWN_SECS);
    const {
        assert!(
            EMERGENCY_MEM_PCT > 90,
            "キャッシュ自動予算上限 (90%) を厳密に上回ること"
        );
    }
}
