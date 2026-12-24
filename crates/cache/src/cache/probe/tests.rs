use super::budget_calc::{
    BACKOFF_PERCENT, DISK_FLOOR, MEM_FLOOR, disk_budget_for, floor_for, mem_budget_for,
};
use super::*;
use crate::cache::Margins;
use crate::cache::budget::MemSnapshot;
use crate::cache::budget::percent_of;
use crate::cache::margin::Margin;
use crate::sysinfo::FsInfo;

#[test]
fn others_are_walked_every_ten_minutes_unless_near_the_quota_or_after_enospc() {
    // 実経過秒数で判定する: 短い間隔 60 秒、長い間隔 600 秒 (T32.20・T45.46)
    let (fast, slow, q) = (OTHERS_INTERVAL_SECS, OTHERS_SLOW_SECS, 1000);
    // 割当から遠い (50%) うちは 60 秒経っても測らず、600 秒で測る
    assert!(!others_due_at(60, fast, slow, false, 500, q));
    assert!(!others_due_at(599, fast, slow, false, 500, q));
    assert!(others_due_at(600, fast, slow, false, 500, q));
    // 80% 以上なら 60 秒ごと (それより短くはしない)
    assert!(!others_due_at(59, fast, slow, false, 800, q));
    assert!(others_due_at(60, fast, slow, false, 800, q));
    // ENOSPC の後も 60 秒ごと
    assert!(others_due_at(60, fast, slow, true, 0, q));
    assert!(!others_due_at(30, fast, slow, true, 0, q));
}

const GIB: u64 = 1 << 30;

fn margins() -> Margins {
    Margins {
        host: Margin::with_interval(0, 5),
        cgroup: Margin::with_interval(0, 5),
        disk: Margin::with_interval(0, 5),
    }
}

fn mem(total: u64, available: u64) -> MemSnapshot {
    MemSnapshot {
        total,
        available,
        active_file: 0,
        min_free: 0,
        cgroups: Vec::new(),
        pressure: None,
    }
}

const HOT: sysinfo::MemPressure = sysinfo::MemPressure {
    some_avg10: 50.0,
    full_avg10: 10.0,
};
const CALM: sysinfo::MemPressure = sysinfo::MemPressure {
    some_avg10: 0.0,
    full_avg10: 0.0,
};

fn cgroup(limit: u64, usage: u64, pressure: Option<sysinfo::MemPressure>) -> sysinfo::CgroupMem {
    sysinfo::CgroupMem {
        limit,
        usage,
        unreclaimable: usage,
        pressure,
    }
}

/// 床は「全体の 1%」「絶対量」「全体の 1/10」の 3 形 (T34.81)。
#[test]
fn the_floor_takes_one_of_three_shapes() {
    // 大きな資源: 全体の 1% が絶対量より大きい
    assert_eq!(floor_for(1024 * GIB, 256 * MIB), 1024 * GIB / 100);
    // 中くらい: 絶対量
    assert_eq!(floor_for(10 * GIB, 256 * MIB), 256 * MIB);
    // 小さな資源: 絶対量は全体の 1/10 で頭打ち (床が全部を食わない)
    assert_eq!(floor_for(GIB, 256 * MIB), GIB / 10);
}

/// cgroup も PSI も無ければ、ホストの床だけで決まる (T34.81)。
#[test]
fn without_cgroup_or_psi_the_host_floor_decides() {
    let mut mg = margins();
    let m = mem(10 * GIB, 6 * GIB);
    let b = mem_budget_for(&m, GIB, 100, &mut mg, 1_000);
    let floor = floor_for(10 * GIB, MEM_FLOOR);
    assert_eq!(b.keep_free, floor);
    assert_eq!(b.cgroup_keep_free, 0);
    assert_eq!(b.cap, budget::mem_budget(GIB, &m, 100, floor, 0));
    assert_eq!(b.detail, ("system memory", m.used_percent()));
    assert_eq!(mg.host.backoff(), 0);
    assert_eq!(mg.cgroup.backoff(), 0);
}

/// cgroup が無くホストの PSI が熱ければ、ホスト側だけが退く (T34.81)。
#[test]
fn host_psi_without_cgroup_backs_off_only_the_host() {
    let mut mg = margins();
    let mut m = mem(10 * GIB, 6 * GIB);
    m.pressure = Some(HOT);
    let b = mem_budget_for(&m, GIB, 100, &mut mg, 1_000);
    assert_eq!(mg.host.backoff(), percent_of(10 * GIB, BACKOFF_PERCENT));
    assert_eq!(
        mg.cgroup.backoff(),
        0,
        "cgroup が無ければ cgroup 側は触らない"
    );
    assert_eq!(b.keep_free, percent_of(10 * GIB, BACKOFF_PERCENT));
}

/// cgroup があれば cgroup の床と使用率を出し、PSI が無ければどちらも退かない (T34.81)。
#[test]
fn a_cgroup_without_psi_adds_its_own_floor() {
    let mut mg = margins();
    let mut m = mem(64 * GIB, 60 * GIB);
    m.cgroups.push(cgroup(4 * GIB, GIB, None));
    // 緩い方の cgroup は見ない (最も厳しい 1 つだけ)
    m.cgroups.push(cgroup(8 * GIB, 7 * GIB, None));
    let b = mem_budget_for(&m, 0, 100, &mut mg, 1_000);
    let cg_floor = floor_for(4 * GIB, MEM_FLOOR);
    assert_eq!(b.cgroup_keep_free, cg_floor);
    assert_eq!(b.detail, ("container memory", 25.0));
    assert_eq!(b.cap, budget::mem_budget(0, &m, 100, b.keep_free, cg_floor));
    assert_eq!(mg.host.backoff(), 0);
    assert_eq!(mg.cgroup.backoff(), 0);
}

/// cgroup の使用量は取り返せない分で見る: ページキャッシュがどれだけ溜まっても予算・使用率・
/// 変動幅はそれに引きずられない (T43.0)。
#[test]
fn a_cgroup_is_measured_without_its_reclaimable_page_cache() {
    let limit = 256 * MIB;
    let mut cached = mem(64 * GIB, 40 * GIB);
    let mut cg = cgroup(limit, 217 * MIB, None);
    cg.unreclaimable = 32 * MIB;
    cached.cgroups.push(cg);
    let mut lean = mem(64 * GIB, 40 * GIB);
    lean.cgroups.push(cgroup(limit, 32 * MIB, None));
    let (mut a, mut b) = (margins(), margins());
    let with_cache = mem_budget_for(&cached, 0, 100, &mut a, 1_000);
    let without = mem_budget_for(&lean, 0, 100, &mut b, 1_000);
    assert_eq!(with_cache, without);
    assert_eq!(
        with_cache.cap,
        limit - floor_for(limit, MEM_FLOOR) - 32 * MIB
    );
    assert_eq!(with_cache.detail, ("container memory", 12.5));
}

/// cgroup に PSI が無ければホストの PSI を見るが、あれば cgroup の PSI だけを見る (T34.81)。
#[test]
fn a_cgroup_follows_its_own_psi_and_falls_back_to_the_host() {
    // cgroup に PSI が無い + ホストが熱い → 両方が退く
    let mut mg = margins();
    let mut m = mem(64 * GIB, 60 * GIB);
    m.pressure = Some(HOT);
    m.cgroups.push(cgroup(4 * GIB, GIB, None));
    mem_budget_for(&m, 0, 100, &mut mg, 1_000);
    assert_eq!(mg.host.backoff(), percent_of(64 * GIB, BACKOFF_PERCENT));
    assert_eq!(mg.cgroup.backoff(), percent_of(4 * GIB, BACKOFF_PERCENT));

    // cgroup の PSI は穏やか + ホストが熱い → ホストだけが退く
    let mut mg = margins();
    m.cgroups[0].pressure = Some(CALM);
    mem_budget_for(&m, 0, 100, &mut mg, 1_000);
    assert_eq!(mg.host.backoff(), percent_of(64 * GIB, BACKOFF_PERCENT));
    assert_eq!(mg.cgroup.backoff(), 0);

    // cgroup の PSI が熱い + ホストは穏やか → cgroup だけが退く
    let mut mg = margins();
    m.pressure = Some(CALM);
    m.cgroups[0].pressure = Some(HOT);
    let b = mem_budget_for(&m, 0, 100, &mut mg, 1_000);
    assert_eq!(mg.host.backoff(), 0);
    assert_eq!(mg.cgroup.backoff(), percent_of(4 * GIB, BACKOFF_PERCENT));
    assert_eq!(b.cgroup_keep_free, percent_of(4 * GIB, BACKOFF_PERCENT));
}

fn fs(total: u64, used: u64) -> FsInfo {
    FsInfo {
        total,
        used,
        available: total - used,
    }
}

/// ENOSPC の後は全体の 5% (床より小さければ床) だけ退く (T34.81)。
#[test]
fn enospc_backs_the_disk_off_by_five_percent_or_the_floor() {
    let f = fs(100 * GIB, 50 * GIB);
    let mut m = Margin::with_interval(0, 5);
    let calm = disk_budget_for(&f, None, GIB, 100, false, DiskQuota::Unknown, &mut m, 1_000);
    assert_eq!(calm.keep_free, floor_for(100 * GIB, DISK_FLOOR));
    assert_eq!(calm.what, "filesystem");
    assert_eq!(m.backoff(), 0);

    let mut m = Margin::with_interval(0, 5);
    let full = disk_budget_for(
        &f,
        None,
        GIB,
        100,
        true,
        DiskQuota::Unlimited,
        &mut m,
        1_000,
    );
    assert_eq!(m.backoff(), 5 * GIB);
    assert_eq!(full.keep_free, 5 * GIB);
    assert_eq!(full.cap, budget::disk_budget(GIB, &f, 100, 5 * GIB));

    // 小さなファイルシステムでは 5% より床 (256 MiB と 1/10 の小さい方) が大きい
    let small = fs(4 * GIB, GIB);
    let mut m = Margin::with_interval(0, 5);
    disk_budget_for(
        &small,
        None,
        0,
        100,
        true,
        DiskQuota::Unknown,
        &mut m,
        1_000,
    );
    assert_eq!(m.backoff(), floor_for(4 * GIB, DISK_FLOOR));
}

/// 割当で計算していても、実際のファイルシステムの空きで切る (T34.81)。
#[test]
fn the_real_filesystem_caps_a_quota_budget() {
    let quota = fs(10 * GIB, 2 * GIB);
    let mut m = Margin::with_interval(0, 5);
    let alone = disk_budget_for(
        &quota,
        None,
        GIB,
        100,
        false,
        DiskQuota::Fixed(10 * GIB),
        &mut m,
        1_000,
    );
    assert_eq!(alone.what, "disk quota");
    // 実際のファイルシステムはほぼ満杯: 自分の持ち分より伸びない
    let real = fs(100 * GIB, 99 * GIB);
    let mut m = Margin::with_interval(0, 5);
    let capped = disk_budget_for(
        &quota,
        Some(&real),
        GIB,
        100,
        false,
        DiskQuota::Fixed(10 * GIB),
        &mut m,
        1_000,
    );
    assert!(capped.cap < alone.cap, "{} < {}", capped.cap, alone.cap);
    assert_eq!(
        capped.cap,
        budget::disk_budget(GIB, &real, 100, floor_for(100 * GIB, DISK_FLOOR))
    );
    // 実際の空きが十分なら、割当の側の値のまま
    let roomy = fs(100 * GIB, 10 * GIB);
    let mut m = Margin::with_interval(0, 5);
    let b = disk_budget_for(
        &quota,
        Some(&roomy),
        GIB,
        100,
        false,
        DiskQuota::Auto,
        &mut m,
        1_000,
    );
    assert_eq!(b.cap, alone.cap);
    assert_eq!(b.keep_free, alone.keep_free);
}

/// メモリ層が低使用率 (予算の 10% 以下) で圧迫も無いときは 30 秒へ緩め、超過や圧迫で 5 秒へ戻す (T44.7・T45.0)。
#[test]
fn adaptive_probe_interval_backs_off_when_idle_and_snaps_back() {
    let base = Duration::from_secs(5);
    let cap = 100 * MIB;
    // 空・バラスト 0・圧迫なし・探索なし → 30 秒へ緩める
    assert_eq!(
        next_probe_interval(base, 0, cap, 0, false, false),
        IDLE_PROBE_INTERVAL
    );
    // 予算の 10% 以下 (例: 540 KiB / 100 MiB やちょうど 10%) は 30 秒のまま
    assert_eq!(
        next_probe_interval(base, 540 * 1024, cap, 0, false, false),
        IDLE_PROBE_INTERVAL
    );
    assert_eq!(
        next_probe_interval(base, 10 * MIB, cap, 0, false, false),
        IDLE_PROBE_INTERVAL
    );
    // 10% を 1 バイトでも超えたら即座に 5 秒へ戻す
    assert_eq!(
        next_probe_interval(base, 10 * MIB + 1, cap, 0, false, false),
        base
    );
    // 予算 0 で使用中なら 5 秒へ戻す
    assert_eq!(next_probe_interval(base, 1024, 0, 0, false, false), base);
    // バラストを抱えている間も 5 秒のまま
    assert_eq!(next_probe_interval(base, 0, cap, MIB, false, false), base);
    // 圧迫があれば空でも 5 秒へ戻す
    assert_eq!(next_probe_interval(base, 0, cap, 0, true, false), base);
    // 割当の探索中も 5 秒のまま
    assert_eq!(next_probe_interval(base, 0, cap, 0, false, true), base);
    // 設定値が 30 秒より長ければ縮めない
    let slow = Duration::from_secs(60);
    assert_eq!(next_probe_interval(slow, 0, cap, 0, false, false), slow);
}

/// クォータ内の他者変動や ENOSPC バックオフが大きくても、実 FS 側の予算を二重縮小しない (T45.55)。
#[test]
fn quota_volatility_and_backoff_do_not_double_shrink_real_filesystem_budget() {
    let mut m = Margin::new(0);
    // クォータ内で他者使用量が 1 GiB -> 4 GiB と大きく変動 (volatility = 3 GiB, keep_free = 6 GiB)
    let q1 = fs(10 * GIB, 2 * GIB);
    let q2 = fs(10 * GIB, 5 * GIB);
    // 実 FS には 5 GiB の空き (total 100 GiB, used 95 GiB -> 安全床 1 GiB を引いて残り 4 GiB + owned 1 GiB = 5 GiB)
    let real = fs(100 * GIB, 95 * GIB);
    let _ = disk_budget_for(
        &q1,
        Some(&real),
        GIB,
        100,
        false,
        DiskQuota::Fixed(10 * GIB),
        &mut m,
        1_000,
    );
    // ENOSPC も加えて margin をさらに大きくする
    let b = disk_budget_for(
        &q2,
        Some(&real),
        GIB,
        100,
        true,
        DiskQuota::Fixed(10 * GIB),
        &mut m,
        1_005,
    );
    // クォータ側 budget と、実 FS 側 (安全床のみ: floor_for(100 GiB) = 1 GiB) の小さい方になる。
    // もし実 FS 側にもクォータの volatility (6 GiB) が乗ると実 FS 側が 0 になって二重縮小されていた。
    let expected_quota = budget::disk_budget(GIB, &q2, 100, b.keep_free);
    let expected_real = budget::disk_budget(GIB, &real, 100, floor_for(real.total, DISK_FLOOR));
    assert_eq!(b.cap, expected_quota.min(expected_real));
    assert!(expected_real > 0, "実 FS 側は安全床のみで計算される");

    // 実 FS が実際に逼迫しているときは安全床が効いてしっかり絞る
    let tight_real = fs(100 * GIB, 99 * GIB);
    let tight = disk_budget_for(
        &q1,
        Some(&tight_real),
        GIB,
        100,
        false,
        DiskQuota::Fixed(10 * GIB),
        &mut m,
        1_010,
    );
    assert_eq!(
        tight.cap,
        budget::disk_budget(
            GIB,
            &tight_real,
            100,
            floor_for(tight_real.total, DISK_FLOOR)
        )
    );
}

/// 低利用 (<60% かつ stores 増分 0) で走査間隔を 1,800 秒へ延長し、>=80% や ENOSPC で即 60 秒復帰 (T46.14)。
#[test]
fn others_walk_extends_to_1800s_when_idle_and_reverts_at_high_usage_or_enospc() {
    let q = 1_000;
    // 59% かつ stores 増分 0 → 1,800 秒
    let slow_idle = others_slow_secs(590, q, 0);
    assert_eq!(slow_idle, OTHERS_IDLE_SECS);
    assert!(!others_due_at(
        600,
        OTHERS_INTERVAL_SECS,
        slow_idle,
        false,
        590,
        q
    ));
    assert!(!others_due_at(
        1_799,
        OTHERS_INTERVAL_SECS,
        slow_idle,
        false,
        590,
        q
    ));
    assert!(others_due_at(
        1_800,
        OTHERS_INTERVAL_SECS,
        slow_idle,
        false,
        590,
        q
    ));

    // stores 増分 > 0 なら 600 秒
    assert_eq!(others_slow_secs(590, q, 1), OTHERS_SLOW_SECS);
    // 60% 以上なら stores 増分 0 でも 600 秒
    assert_eq!(others_slow_secs(600, q, 0), OTHERS_SLOW_SECS);
    // 80% 以上または ENOSPC (hurry=true) なら即 60 秒へ復帰
    assert!(others_due_at(
        60,
        OTHERS_INTERVAL_SECS,
        slow_idle,
        false,
        800,
        q
    ));
    assert!(others_due_at(
        60,
        OTHERS_INTERVAL_SECS,
        slow_idle,
        true,
        100,
        q
    ));
}

/// 実データ 1 MiB 未満かつ `hits_disk == 0` の間は staged ディスクバラスト上限を実データ量へ抑える (T46.14)。
#[test]
fn staged_disk_ballast_ceiling_is_capped_when_cold() {
    let half_mib = 512 * 1024;
    // 冷えている (< 1 MiB, hits_disk == 0) → used そのまま (余分なバラスト 0)
    assert_eq!(
        disk_reserve_ceiling(Reserve::Staged, half_mib, 5, 0, false),
        half_mib
    );
    // L2 ヒットがあれば通常の 2 倍
    assert_eq!(
        disk_reserve_ceiling(Reserve::Staged, half_mib, 5, 1, false),
        half_mib * 2
    );
    // 実データ >= 1 MiB になれば通常の 2 倍
    assert_eq!(
        disk_reserve_ceiling(Reserve::Staged, MIB, 5, 0, false),
        MIB * 2
    );
    // 割当探索中や eager は u64::MAX、off や stores==0 は 0
    assert_eq!(
        disk_reserve_ceiling(Reserve::Staged, half_mib, 5, 0, true),
        u64::MAX
    );
    assert_eq!(
        disk_reserve_ceiling(Reserve::Staged, half_mib, 0, 0, false),
        0
    );
    assert_eq!(
        disk_reserve_ceiling(Reserve::Eager, half_mib, 0, 0, false),
        u64::MAX
    );
    assert_eq!(disk_reserve_ceiling(Reserve::Off, MIB, 5, 1, false), 0);
}

/// T54.1: 256 MiB cgroup では `cgroup_keep_free` が 10% (25.6 MiB) の安全床を保ち、
/// 自動予算の天井 (90%) が緊急退避閾値 (92%) を下回る。
#[test]
fn t54_1_cgroup_256mib_keeps_ten_percent_headroom_below_emergency_threshold() {
    let limit = 256 * MIB;
    let mut mg = margins();
    let mut m = mem(64 * GIB, 16 * GIB);
    m.cgroups.push(cgroup(limit, 32 * MIB, None));
    let b = mem_budget_for(&m, 0, 100, &mut mg, 1_000);
    let expected_keep = limit / 10;
    assert_eq!(b.cgroup_keep_free, expected_keep);
    assert!(
        b.cap <= limit - expected_keep,
        "cap {} must leave >= 10% headroom in 256 MiB cgroup",
        b.cap
    );
    let ceiling_pct = (limit - expected_keep) * 100 / limit;
    assert_eq!(ceiling_pct, 90);
}
