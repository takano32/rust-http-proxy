use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use super::*;
use crate::profile::procstat::clock_tick;
use crate::profile::sample::Sample;
use crate::profile::threads::{SYSCALL_NRS, state_names};

/// 差し替えたディレクトリから取ると、役割ごとに CPU と状態が積まれる。
/// 2 回目は**増分だけ**が積まれること (累計をそのまま足さない)。
#[test]
fn the_sampler_accumulates_per_role_deltas() {
    let dir = std::env::temp_dir().join(format!("t143-sampler-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    // `schedstat` は `"run_time_ns wait_time_ns nr_timeslices"` の 1 行 (`None` で置かない)。
    // 走った ns は tick とそろえる (CPU は走った ns の差で数えるので。T41.2)
    let tick_ns = 1_000_000_000 / clock_tick();
    let write = |tid: u32, comm: &str, ticks: u64, syscall: Option<&str>, delay_ns: Option<u64>| {
        let d = dir.join(tid.to_string());
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("stat"),
            format!(
                "{} ({}) S 1 1 0 0 -1 0 0 0 0 0 {} 0 0 0 20 0 8 0 100 0\n",
                tid, comm, ticks
            ),
        )
        .unwrap();
        match syscall {
            Some(v) => std::fs::write(d.join("syscall"), v).unwrap(),
            None => {
                let _ = std::fs::remove_file(d.join("syscall"));
            }
        }
        match delay_ns {
            Some(ns) => std::fs::write(
                d.join("schedstat"),
                format!("{} {} 3\n", ticks * tick_ns, ns),
            )
            .unwrap(),
            None => {
                let _ = std::fs::remove_file(d.join("schedstat"));
            }
        }
    };
    write(1, "proxy", 10, Some("running\n"), Some(1_000));
    write(
        2,
        "conn",
        20,
        Some(format!("{} 0x0\n", SYSCALL_NRS[5]).as_str()),
        Some(5_000),
    );
    let p = Profile::default();
    let mut s = Sampler::new(dir.clone(), 1);
    s.sample(&p);
    assert_eq!(p.sampler(), SamplerState::On);
    let names = state_names();
    let accept = s.pending[0];
    let conn = s.pending[1];
    assert_eq!(accept.samples, 1);
    assert_eq!(
        accept.states[names.iter().position(|n| *n == "running").unwrap()],
        1
    );
    assert_eq!(
        conn.states[names.iter().position(|n| *n == "splice").unwrap()],
        1
    );
    let first = conn.cpu_us;
    assert!(first > 0, "はじめて見たスレッドは累計がそのまま増分");
    // 走れずに待った時間も「はじめて見たスレッド」は累計がそのまま増分。
    // **溜めは ns のまま** (us へ落とすのは `take` で 1 度だけ)
    assert_eq!(s.pending_run_delay[0], 1_000);
    assert_eq!(s.pending_run_delay[1], 5_000);
    // 2 回目: 5 tick だけ進め、待ち時間も 3,000 ns 進める
    write(
        2,
        "conn",
        25,
        Some(format!("{} 0x0\n", SYSCALL_NRS[5]).as_str()),
        Some(8_000),
    );
    s.sample(&p);
    let delta = s.pending[1].cpu_us - first;
    assert_eq!(delta, 5 * (1_000_000 / clock_tick()), "増分だけ積む");
    assert_eq!(
        s.pending_run_delay[1],
        5_000 + 3_000,
        "待ち時間も増分だけ積む"
    );
    // `syscall` が無ければ partial (ticks を進める: 休眠のまま ticks が同じスレッドは
    // 前回の値を使い回して開かないので。T29.21)
    write(2, "conn", 26, None, Some(8_000));
    write(1, "proxy", 11, None, Some(1_000));
    s.sample(&p);
    assert_eq!(p.sampler(), SamplerState::Partial);
    assert!(s.pending[1].states[names.iter().position(|n| *n == "sleeping").unwrap()] >= 1);
    // 取り出したら 0 に戻る
    let (taken, top, run_delay, _) = s.take();
    assert!(taken.iter().any(|r| r.samples > 0));
    assert!(s.pending.iter().all(|r| r.samples == 0));
    // 上位のスレッドは CPU の多い順 (conn の tid 2 が先)
    assert_eq!(top[0].tid, 2);
    assert_eq!(top[0].comm_str(), "conn");
    assert_eq!(ROLES[top[0].role as usize], "conn");
    assert_eq!(top[1].tid, 1);
    assert_eq!(top[2], TopThread::default(), "残りは空の枠");
    assert_eq!(top[0].running, 0, "conn は splice の中に居た");
    assert_eq!(top[1].running, 2, "主スレッドは 1・2 回目が running");
    // 役割ごとの待ち時間 (accept 1 us / conn 8 us) が取り出せ、次の窓は 0 から
    let d = run_delay.expect("schedstat が読めている");
    assert_eq!(d[0], 1);
    assert_eq!(d[1], 8);
    assert!(s.pending_run_delay.iter().all(|v| *v == 0));
    assert!(s.pending_top.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

/// **休眠のまま ticks が同じスレッドは `syscall` を読み直さない** (T29.21)。
/// 走ったスレッド (ticks が進んだ / 状態が `S` でない) は毎回読む。`schedstat` は毎回読み、
/// tick が同じでも 3 ms 走ったスレッドの CPU は走った ns の差で入る (T41.2)。
#[test]
fn the_sampler_skips_unchanged_sleeping_threads() {
    let dir = std::env::temp_dir().join(format!("t2921-skip-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let write = |tid: u32, state: char, ticks: u64, run_ns: u64, nr: i64, delay_ns: u64| {
        let d = dir.join(tid.to_string());
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("stat"),
            format!("{tid} (t{tid}) {state} 1 1 0 0 -1 0 0 0 0 0 {ticks} 0 0 0 20 0 8 0 100 0\n"),
        )
        .unwrap();
        std::fs::write(d.join("syscall"), format!("{nr} 0x0\n")).unwrap();
        std::fs::write(d.join("schedstat"), format!("{run_ns} {delay_ns} 3\n")).unwrap();
    };
    let slot = |nr: i64| state_slot(Some(nr), 'S').0;
    let (a, b) = (SYSCALL_NRS[0], SYSCALL_NRS[1]);
    let o = ROLES.len() - 1; // 名前 t2・t3 は「その他」の役割
    let p = Profile::default();
    let mut s = Sampler::new(dir.clone(), 1);
    // 1 回目は全部読む
    write(2, 'S', 5, 50_000_000, a, 1_000);
    write(3, 'R', 5, 50_000_000, a, 1_000);
    s.sample(&p);
    assert_eq!(
        p.cpu_source(),
        "schedstat",
        "どのスレッドも走った ns で数えた"
    );
    // 2 回目: 中身を書き換えるが、tid 2 は休眠のまま走った ns も同じ → `syscall` は前回の値のまま
    write(2, 'S', 5, 50_000_000, b, 9_000);
    write(3, 'R', 5, 50_000_000, b, 9_000);
    s.sample(&p);
    assert_eq!(
        s.pending[o].states[slot(a)],
        2 + 1,
        "tid 2 は読み直していない"
    );
    assert_eq!(s.pending[o].states[slot(b)], 1, "tid 3 (R) は読み直した");
    assert_eq!(
        s.pending_run_delay[o],
        1_000 + 1_000 + 8_000 + 8_000,
        "`schedstat` は毎回読むので、待ちの増えはどちらも入る (T41.2)"
    );
    // 3 回目: tid 2 は tick が同じまま 3 ms 走った → `syscall` は読み直さないが (tick で決める)、
    // CPU は走った ns の差で 3 ms ぶん入る (T41.2)
    let cpu = s.pending[o].cpu_us;
    write(2, 'S', 5, 53_000_000, b, 9_000);
    s.sample(&p);
    assert_eq!(
        s.pending[o].states[slot(a)],
        2 + 1 + 1,
        "tid 2 は読み直していない"
    );
    assert_eq!(
        s.pending[o].cpu_us - cpu,
        3_000,
        "tick に満たない CPU が 0 と数えられた"
    );
    // 4 回目: tid 2 の ticks が進んだ → 読み直す
    write(2, 'S', 6, 60_000_000, b, 9_000);
    s.sample(&p);
    assert_eq!(s.pending[o].states[slot(b)], 1 + 1 + 1 + 1);
    assert_eq!(p.sampler(), SamplerState::On);
    // 自分 (標本を取るスレッド) の `syscall` は開かずに `read` (読めばそう見える)
    s.self_tid = Some(3);
    std::fs::remove_file(dir.join("3").join("syscall")).unwrap();
    write(2, 'S', 7, 70_000_000, b, 9_000);
    let reading = s.pending[o].states[slot(READ_NR)];
    s.sample(&p);
    assert_eq!(s.pending[o].states[slot(READ_NR)], reading + 1);
    assert_eq!(p.sampler(), SamplerState::On);
    let _ = std::fs::remove_dir_all(&dir);
}

/// **1 us 未満の待ちが標本ごとに消えないこと** (T15.0 単位 3 のレビュー)。
///
/// 溜めを us で持つと 600 ns の増分が毎回 0 に落ち、窓じゅう「待たされていない」と
/// 読めてしまう。ns で積んで [`Sampler::take`] で 1 度だけ割るので 3 回で 1 us になる。
/// **名前も標本ごとに書き直す** (生まれたばかりのスレッドは親の `comm` を名乗る)。
#[test]
fn sub_microsecond_run_delays_add_up_and_the_name_is_refreshed() {
    let dir = std::env::temp_dir().join(format!("t150-subus-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let write = |comm: &str, delay_ns: u64| {
        let d = dir.join("1");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("stat"),
            format!(
                "1 ({}) R 1 1 0 0 -1 0 0 0 0 0 0 0 0 0 20 0 8 0 100 0\n",
                comm
            ),
        )
        .unwrap();
        std::fs::write(d.join("schedstat"), format!("999 {} 3\n", delay_ns)).unwrap();
    };
    let p = Profile::default();
    let mut s = Sampler::new(dir.clone(), 1);
    // 1 本目は「親の名前」、増分は 600 ns
    write("parent-name", 600);
    s.sample(&p);
    // 2・3 本目は本当の名前で、増分はそれぞれ 600 ns (合計 1,800 ns = 1 us)
    write("real-name", 1_200);
    s.sample(&p);
    write("real-name", 1_800);
    s.sample(&p);
    let (_, top, run_delay, _) = s.take();
    let d = run_delay.expect("schedstat が読めている");
    assert_eq!(d[0], 1, "600 ns × 3 が丸ごと消えている: {:?}", d);
    assert_eq!(
        top[0].comm_str(),
        "real-name",
        "名前がはじめて見たときのまま固まっている"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// **役割ごとのユーザー空間**が utime の増分だけで積まれ、合計 (utime + stime) と
/// 別に読めること (T16.0)。行の末尾は `[user_us...],cpu_user_us`。
#[test]
fn the_user_time_is_split_per_role() {
    let dir = std::env::temp_dir().join(format!("t160-user-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let write = |utime: u64, stime: u64| {
        let d = dir.join("2");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("stat"),
            format!(
                "2 (conn) S 1 1 0 0 -1 0 0 0 0 0 {} {} 0 0 20 0 8 0 100 0\n",
                utime, stime
            ),
        )
        .unwrap();
    };
    let tick = 1_000_000 / clock_tick();
    let p = Profile::default();
    let mut s = Sampler::new(dir.clone(), 1);
    write(7, 13);
    s.sample(&p);
    // はじめて見たスレッドは累計がそのまま増分 (CPU と同じ流儀)
    assert_eq!(s.pending[1].cpu_us, 20 * tick);
    assert_eq!(s.pending[1].user_us, 7 * tick);
    // 2 回目: user 3 tick、kernel 7 tick 進める
    write(10, 20);
    s.sample(&p);
    assert_eq!(s.pending[1].cpu_us, 30 * tick);
    assert_eq!(s.pending[1].user_us, 10 * tick, "user は utime の増分だけ");
    let (threads, _, _, _) = s.take();
    assert_eq!(threads[1].user_us, 10 * tick);
    assert!(s.pending.iter().all(|r| r.user_us == 0), "取り出したら 0");
    // 60 秒へ畳むと足し合わせ、行の末尾に役割の順で出る
    let mut a = Sample {
        threads,
        cpu_us: 30 * tick,
        cpu_user_us: 10 * tick,
        ..Sample::default()
    };
    let b = a;
    a.merge_into(&b);
    assert_eq!(a.threads[1].user_us, 20 * tick);
    assert_eq!(a.cpu_user_us, 20 * tick);
    let mut row = String::new();
    a.push_row(&mut row);
    assert!(
        row.ends_with(&format!(
            ",null,[0,{},0,0,0,0,0,0,0],{},[0,0,0]]",
            20 * tick,
            20 * tick
        )),
        "{}",
        row
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// `schedstat` が読めない環境では `run_delay_us` が `null` になること (受け入れ基準)。
#[test]
fn the_run_delay_is_null_without_schedstat() {
    let dir = std::env::temp_dir().join(format!("t150-noschedstat-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("1")).unwrap();
    std::fs::write(
        dir.join("1/stat"),
        "1 (proxy) R 1 1 0 0 -1 0 0 0 0 0 10 0 0 0 20 0 8 0 100 0\n",
    )
    .unwrap();
    let p = Profile::default();
    let mut s = Sampler::new(dir.clone(), 1);
    s.sample(&p);
    let (_, top, run_delay, _) = s.take();
    assert_eq!(run_delay, None, "schedstat が無ければ null");
    assert_eq!(top[0].tid, 1, "上位のスレッドは読めている");
    // JSON も `null` で書かれること (dashboard は位置で開くので数を変えない)
    let mut row = String::new();
    Sample {
        threads_top: top,
        run_delay_us: run_delay,
        ..Sample::default()
    }
    .push_row(&mut row);
    assert!(
        row.ends_with(",null,[0,0,0,0,0,0,0,0,0],0,[0,0,0]]"),
        "{}",
        row
    );
    assert!(row.contains("[[1,\"proxy\",0,"), "{}", row);
    let _ = std::fs::remove_dir_all(&dir);
}

/// **実機で**、回り続けているスレッドが `threads_top` の先頭に出ること (T15.0)。
///
/// `sample` は 2 回呼ぶ (CPU は前回との差で積むので、1 回目は「生まれてからのぶん」)。
/// 空回りの犯人を名前で指せるのがこの欄の目的なので `comm` も見る。
///
/// **2 回の `sample` の間は、壁時計ではなく回る側の CPU で決める** (T36.22)。前は 500 ms
/// 寝ていたが、混んだ機械では回る側にその間ほとんど CPU が回ってこず、tick (10 ms) の
/// 丸めで他のスレッドと並んで先頭を外れうる。回る側が自分の CPU (`/proc/thread-self/stat`
/// の utime + stime) を書き出し、それが 1 回目の `sample` から 30 tick 進むまで待つ
/// (上限 10 秒。届かなければそのまま比べる)。
#[cfg(target_os = "linux")]
#[test]
fn the_busiest_thread_comes_first_in_threads_top() {
    use std::sync::Arc;
    use std::sync::atomic::AtomicU64;

    /// このスレッドの utime + stime (tick)。読めなければ 0。
    fn own_ticks() -> u64 {
        let stat = std::fs::read_to_string("/proc/thread-self/stat").unwrap_or_default();
        let after = stat.rsplit_once(") ").map_or("", |(_, rest)| rest);
        // `)` の後ろは 3 番目の欄 (state) から始まるので、utime (14) は 11 番目、stime (15) は 12 番目
        after
            .split_whitespace()
            .skip(11)
            .take(2)
            .filter_map(|v| v.parse::<u64>().ok())
            .sum()
    }

    let stop = Arc::new(AtomicBool::new(false));
    let ticks = Arc::new(AtomicU64::new(0));
    let (s2, t2) = (Arc::clone(&stop), Arc::clone(&ticks));
    let spinner = thread::Builder::new()
        .name("t150-spin".into())
        .spawn(move || {
            // 止められるまで回し続ける (上限 15 秒)。自分の CPU を 100 周ごとに書き出す
            let until = Instant::now() + Duration::from_secs(15);
            let mut x = 0u64;
            let mut round = 0u32;
            while Instant::now() < until && !s2.load(Ordering::Relaxed) {
                for _ in 0..10_000 {
                    x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                }
                round += 1;
                if round.is_multiple_of(100) {
                    t2.store(own_ticks(), Ordering::Relaxed);
                }
            }
            std::hint::black_box(x);
        })
        .expect("spawn t150-spin");

    let p = Profile::default();
    let mut s = Sampler::for_self();
    s.sample(&p);
    let from = ticks.load(Ordering::Relaxed);
    let give_up = Instant::now() + Duration::from_secs(10);
    while ticks.load(Ordering::Relaxed) < from + 30 && Instant::now() < give_up {
        thread::sleep(Duration::from_millis(20));
    }
    s.sample(&p);
    stop.store(true, Ordering::Relaxed);
    let (_, top, run_delay, _) = s.take();
    assert_eq!(
        top[0].comm_str(),
        "t150-spin",
        "回り続けているスレッドが先頭に出ない: {:?}",
        top.iter()
            .map(|t| (t.tid, t.comm_str(), t.cpu_us))
            .collect::<Vec<_>>()
    );
    assert!(top[0].tid != 0 && top[0].tid != std::process::id());
    assert!(top[0].cpu_us > 0);
    assert!(top[0].running > 0, "走っている標本が 1 つも無い");
    // `schedstat` は `CONFIG_SCHEDSTATS` の無いカーネルでは**ファイルごと無い**
    // (この開発機がそれ。受け入れ基準の「読めない環境で `null`」はここで通る)
    let has_schedstat = std::path::Path::new("/proc/thread-self/schedstat").exists();
    assert_eq!(
        run_delay.is_some(),
        has_schedstat,
        "schedstat の読める / 読めないと `run_delay_us` が食い違う"
    );
    let _ = spinner.join();
}

/// 暇な秒は全スレッドを読まず、スレッドが生まれた・消えた秒と要求が来た秒は必ず読み直す (T32.37)。
///
/// 本物の `/proc/self` と `sleep` に頼らず、差し替えたディレクトリ (`<dir>/<tid>/stat`) と
/// プロセス全体の読み (`whole` = (スレッド数, tick, 要求の累計)) を注入して確かめる (T34.43)。
#[test]
fn the_sampler_skips_idle_seconds_but_rereads_when_threads_come_and_go() {
    // 本番の読み口 (`/proc/self/stat`) は Linux なら読める
    #[cfg(target_os = "linux")]
    assert!(Sampler::for_self().read_whole(0).is_some());

    let dir = std::env::temp_dir().join(format!("t3443-idle-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let write = |tid: u32| {
        let d = dir.join(tid.to_string());
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("stat"),
            format!("{tid} (t{tid}) S 1 1 0 0 -1 0 0 0 0 0 5 0 0 0 20 0 8 0 100 0\n"),
        )
        .unwrap();
    };
    write(1);
    write(2);
    let p = Profile::default();
    let mut s = Sampler::new(dir.clone(), 1);
    // 1. 初回は読む
    s.sample_unless_same(&p, Some((2, 100, 0)));
    assert_eq!(s.skipped, 0, "初回は必ず読む");
    assert_eq!(s.prev.len(), 2);
    // 2. 暇な秒 (前回と同じ) は読み飛ばす。読んでいれば見えるはずのスレッドを足しても見えない
    write(9);
    s.sample_unless_same(&p, Some((2, 100, 0)));
    assert_eq!(s.skipped, 1, "暇な秒が読み飛ばされない");
    assert!(
        !s.prev.contains_key(&9),
        "読み飛ばした秒にディレクトリを読んだ"
    );
    std::fs::remove_dir_all(dir.join("9")).unwrap();
    // 3. 読み飛ばした秒も 1 標本ぶん積む (状態の分布の分母が減らない)
    let samples: u64 = s.pending.iter().map(|w| w.samples).sum();
    assert_eq!(samples, 2 * s.prev.len() as u64);
    assert!(samples > s.prev.len() as u64);
    // 4. 要求が来た秒は読み直す
    let before = s.skipped;
    s.sample_unless_same(&p, Some((2, 100, 1)));
    assert_eq!(s.skipped, before, "要求が来た秒を読み飛ばした");
    // 5. スレッドが生まれた秒は読み直す (新しいスレッドが前回の標本に入る)
    write(3);
    s.sample_unless_same(&p, Some((3, 100, 1)));
    assert_eq!(s.skipped, before, "スレッドが生まれた秒を読み飛ばした");
    assert!(s.prev.contains_key(&3), "生まれたスレッドを読んでいない");
    // 6. 消えた秒も読み直す (消えたスレッドが前回の標本から落ちる)
    std::fs::remove_dir_all(dir.join("3")).unwrap();
    s.sample_unless_same(&p, Some((2, 100, 1)));
    assert_eq!(s.skipped, before, "スレッドが消えた秒を読み飛ばした");
    assert!(!s.prev.contains_key(&3), "消えたスレッドが残っている");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `/proc` が読めない環境では `off` に落ちる (受け入れ基準)。
#[test]
fn an_unreadable_proc_turns_the_sampler_off() {
    let p = Profile::default();
    p.set_sampler(SamplerState::On);
    let mut s = Sampler::new(std::path::PathBuf::from("/nonexistent/task"), 1);
    s.sample(&p);
    assert_eq!(p.sampler(), SamplerState::Off);
    assert_eq!(p.sampler().name(), "off");
}

/// `conn` 役の CPU は、そのスレッドがいま持つ接続の状態で要求・中継・空きに振り分ける (T39.11)。
/// `conn` 以外の役は振り分けない。表を渡さなければ振り分けない。
#[test]
fn the_conn_cpu_is_split_by_the_state_of_the_connection_the_thread_holds() {
    use crate::recent::{ConnState, ConnTable};
    let dir = std::env::temp_dir().join(format!("t39-11-split-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let write = |tid: u32, comm: &str, ticks: u64| {
        let d = dir.join(tid.to_string());
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("stat"),
            format!(
                "{} ({}) R 1 1 0 0 -1 0 0 0 0 0 {} 0 0 0 20 0 8 0 100 0\n",
                tid, comm, ticks
            ),
        )
        .unwrap();
    };
    // 主 (accept)・要求を処理中・中継中・接続を持たないワーカーの 4 本。最初の読みは累計が増分になる
    write(1, "proxy", 7);
    write(2, "conn", 10);
    write(3, "conn", 20);
    write(4, "conn", 30);
    let table = ConnTable::new();
    let now = Instant::now();
    let serving = table.register(1, "192.0.2.1", now).unwrap();
    serving.set_tid(2);
    let relaying = table.register(2, "192.0.2.1", now).unwrap();
    relaying.begin_tunnel("example.com:443");
    relaying.set_tid(3);
    assert_eq!(relaying.state(), ConnState::Relaying);
    let parked = table.register(3, "192.0.2.1", now).unwrap();
    parked.set_state(ConnState::Parked);
    let p = Profile::default();
    let mut s = Sampler::new(dir.clone(), 1);
    s.sample_unless_same_with(&p, None, Some(&table));
    let tick = 1_000_000 / clock_tick();
    let (threads, _, _, split) = s.take();
    assert_eq!(split, [10 * tick, 20 * tick, 30 * tick]);
    assert_eq!(
        split.iter().sum::<u64>(),
        threads[1].cpu_us,
        "conn 役の CPU を割っただけ"
    );
    // 表を渡さなければ振り分けない
    write(2, "conn", 15);
    s.sample_unless_same_with(&p, None, None);
    let (_, _, _, split) = s.take();
    assert_eq!(split, [0, 0, 0]);
    assert_eq!(super::split_slot(Some(ConnState::Queued)), 0);
    assert_eq!(super::split_slot(Some(ConnState::Parked)), 2);
    // `schedstat` が無いので tick で数えた
    assert_eq!(p.cpu_source(), "stat");
    let _ = std::fs::remove_dir_all(&dir);
}

/// スレッドの CPU は走った ns の差で数え、us への丸めは累計の側で取る (T41.2)。
/// 走った ns が今か前回のどちらかに無ければ tick の差 (今までの数え方)。
#[test]
fn the_cpu_is_counted_from_the_run_time_in_ns() {
    let tick = 1_000_000 / clock_tick();
    // ns の差 (tick は見ない)
    assert_eq!(
        cpu_delta_us((5, Some(53_000_000)), Some((5, Some(50_000_000))), tick),
        3_000
    );
    // 600 ns ずつ 3 回で 1 us 以上: 累計を割った差なので消えない
    let mut sum = 0;
    let mut before = 1_000_000;
    for _ in 0..3 {
        let now = before + 600;
        sum += cpu_delta_us((0, Some(now)), Some((0, Some(before))), tick);
        before = now;
    }
    assert_eq!(sum, 1, "1 us 未満の増分が標本ごとに消えた");
    // はじめて見たスレッドは生まれてからのぶん
    assert_eq!(cpu_delta_us((9, Some(2_500_000)), None, tick), 2_500);
    assert_eq!(cpu_delta_us((9, None), None, tick), 9 * tick);
    // 片方に走った ns が無ければ tick の差 (`schedstat` が読めた / 読めなくなった秒に 1 生分を積まない)
    assert_eq!(cpu_delta_us((7, Some(1)), Some((5, None)), tick), 2 * tick);
    assert_eq!(cpu_delta_us((7, None), Some((5, Some(1))), tick), 2 * tick);
}

/// tick に満たない CPU を少しずつ使う `conn` 役のスレッドも、`conn_split` に 0 でなく入る (T41.2)。
///
/// 前は 1 秒に 3 ms ずつ使う中継のスレッドが、tick (10 ms) を跨いだ秒にだけ 10 ms と数えられ、
/// 跨がない秒は 0 だった。
#[test]
fn a_thread_using_less_than_a_tick_is_not_counted_as_zero() {
    use crate::recent::ConnTable;
    let dir = std::env::temp_dir().join(format!("t41-2-subtick-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let write = |ticks: u64, run_ns: u64| {
        let d = dir.join("2");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("stat"),
            format!("2 (conn) S 1 1 0 0 -1 0 0 0 0 0 {ticks} 0 0 0 20 0 8 0 100 0\n"),
        )
        .unwrap();
        std::fs::write(d.join("schedstat"), format!("{run_ns} 0 3\n")).unwrap();
    };
    let table = ConnTable::new();
    let relaying = table
        .register(1, "192.0.2.1", Instant::now())
        .expect("登録できる");
    relaying.begin_tunnel("example.com:443");
    relaying.set_tid(2);
    let p = Profile::default();
    let mut s = Sampler::new(dir.clone(), 1);
    write(1, 10_000_000);
    s.sample_unless_same_with(&p, None, Some(&table));
    let _ = s.take();
    // 5 秒の窓: 1 秒に 3 ms ずつ、tick は 1 のまま (10 ms に届かない)
    for i in 1..=3 {
        write(1, 10_000_000 + i * 3_000_000);
        s.sample_unless_same_with(&p, None, Some(&table));
    }
    let (threads, top, _, split) = s.take();
    assert_eq!(threads[ROLE_CONN].cpu_us, 9_000);
    assert_eq!(split, [0, 9_000, 0], "中継の CPU が 0 と数えられた");
    assert_eq!(top[0].cpu_us, 9_000);
    assert_eq!(p.cpu_source(), "schedstat");
    let _ = std::fs::remove_dir_all(&dir);
}

/// スレッド数が同じまま CPU や要求が進んだ秒は `read_dir` を省き、HashMap と scan バッファを使い回す (T44.7)。
#[test]
fn sampler_reuses_maps_and_skips_read_dir_when_thread_count_matches() {
    let dir = std::env::temp_dir().join(format!("t447-sampler-reuse-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let write = |tid: u32, ticks: u64| {
        let d = dir.join(tid.to_string());
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("stat"),
            format!("{tid} (conn) S 1 1 0 0 -1 0 0 0 0 0 {ticks} 0 0 0 20 0 8 0 100 0\n"),
        )
        .unwrap();
    };
    write(1, 10);
    write(2, 20);
    let p = Profile::default();
    let mut s = Sampler::new(dir.clone(), 1);
    s.sample_unless_same(&p, Some((2, 30, 1)));
    assert_eq!(s.files.dir_reads(), 1);
    assert!(s.scan.tasks.capacity() >= 2);

    // スレッド数は 2 のまま、CPU ticks と要求数だけ増える → `read_dir` せずに更新を取る
    write(2, 25);
    s.sample_unless_same(&p, Some((2, 35, 2)));
    assert_eq!(
        s.files.dir_reads(),
        1,
        "スレッド数が同じなら read_dir しない"
    );
    assert_eq!(s.prev.get(&2).unwrap().ticks, 25);
    assert!(
        s.next_prev.capacity() >= 2,
        "入れ替えた HashMap の容量を保つ"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
