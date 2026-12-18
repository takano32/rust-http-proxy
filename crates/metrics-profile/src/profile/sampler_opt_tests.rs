//! サンプラの省力化 (暇な秒の読み飛ばし・`read_dir` 省略・低負荷間引き・`repeat_or_sample`) と
//! `conn` 状態別 CPU 分割・ns 単位 CPU 計測の単体テスト (T45.75 で `sampler_tests.rs` から分けた)。

use std::time::{Duration, Instant};

use super::*;
use crate::profile::procstat::clock_tick;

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
    let samples: u64 = s.pending.iter().map(|w| w.samples as u64).sum();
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
    let tick = (1_000_000 / clock_tick()) as u32;
    let (threads, _, _, split) = s.take();
    assert_eq!(split, [10 * tick, 20 * tick, 30 * tick]);
    assert_eq!(
        split.iter().sum::<u32>(),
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

/// 要求増分 0 かつ Serving/Reading 接続が無い完全アイドル秒だけ間引き、
/// 1 要求でも通った秒や要求処理中・窓末尾は必ず読む (T46.1)。
#[test]
fn low_load_decimation_only_skips_fully_idle_intermediate_ticks() {
    use crate::profile::should_decimate;
    let step = Duration::from_secs(1);
    let mut streak = 0u32;
    // 初回完全アイドルティックは基準を作るため読む
    assert!(!should_decimate(step, 0, false, false, &mut streak));
    // 2 秒目以降の完全アイドル中間ティックは間引く
    assert!(should_decimate(step, 0, false, false, &mut streak));
    // 1 要求でも通ったら間引きを即解除して 1 秒標本を維持する
    assert!(!should_decimate(step, 1, false, false, &mut streak));
    assert_eq!(streak, 0);
    // Serving/Reading 接続が残っていれば req_delta == 0 でも間引かない
    assert!(!should_decimate(step, 0, true, false, &mut streak));
    assert_eq!(streak, 0);
    // 再び完全アイドル 2 ティック目で間引き、5 秒窓末尾は必ず読む
    assert!(!should_decimate(step, 0, false, false, &mut streak));
    assert!(should_decimate(step, 0, false, false, &mut streak));
    assert!(!should_decimate(step, 0, false, true, &mut streak));
}

/// T46.1: 1 req/s と中継トンネルが混在する 5 秒窓で、間引きせず 1 秒標本を保つことで
/// `conn_split.request` / `conn_split.relay` が真値 ±10% 以内に収まること。
#[test]
fn conn_split_request_and_relay_stay_within_ten_percent_at_one_req_per_sec() {
    use crate::recent::ConnTable;
    let dir = std::env::temp_dir().join(format!("t46-1-split-acc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let write = |tid: u32, run_ns: u64| {
        let d = dir.join(tid.to_string());
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("stat"),
            format!(
                "{tid} (conn) S 1 1 0 0 -1 0 0 0 0 0 1 0 0 0 20 0 8 0 100 0
"
            ),
        )
        .unwrap();
        std::fs::write(
            d.join("schedstat"),
            format!(
                "{run_ns} 0 1
"
            ),
        )
        .unwrap();
    };
    let table = ConnTable::new();
    let now = Instant::now();
    // tid 2 は中継用、tid 3 は 1 秒目だけ要求処理 (Serving)、2〜5 秒目は中継 (Relaying)
    let c_relay = table.register(1, "192.0.2.1", now).unwrap();
    c_relay.begin_tunnel("relay.example:443");
    c_relay.set_tid(2);
    let c_mix = table.register(2, "192.0.2.1", now).unwrap();
    c_mix.set_tid(3); // 初期状態は Serving

    let p = Profile::default();
    let mut s = Sampler::new(dir.clone(), 1);
    write(2, 10_000_000);
    write(3, 10_000_000);
    s.sample_unless_same_with_at(&p, None, Some(&table), false);
    let _ = s.take();

    let mut streak = 0u32;
    let mut run2 = 10_000_000u64;
    let mut run3 = 10_000_000u64;
    // 5 秒窓: 各秒 1 req/s (`req_delta = 1`)。
    // 1 秒目: tid 3 が Serving で 2,000 us、tid 2 が Relaying で 1,000 us
    // 2〜5 秒目: tid 3 も Relaying へ遷移し、各秒 tid 2 が 1,000 us、tid 3 が 2,000 us
    // 真値: request = 2,000 us, relay = 5*1,000 + 4*2,000 = 13,000 us
    for sec in 1..=5u64 {
        if sec == 2 {
            c_mix.begin_tunnel("mix.example:443");
        }
        run2 += 1_000_000;
        run3 += 2_000_000;
        write(2, run2);
        write(3, run3);
        let end_of_window = sec == 5;
        let dec = crate::profile::should_decimate(
            Duration::from_secs(1),
            1,
            table.has_active_request(),
            end_of_window,
            &mut streak,
        );
        assert!(!dec, "1 req/s では間引かない");
        s.sample_unless_same_with_at(&p, None, Some(&table), end_of_window);
    }
    let (_, _, _, split) = s.take();
    let [req_us, relay_us, _idle_us] = split;
    assert!((req_us as i64 - 2_000).abs() <= 200, "req_us={req_us}");
    assert!(
        (relay_us as i64 - 13_000).abs() <= 1_300,
        "relay_us={relay_us}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// T46.24: `state == 'S'` で直近複数秒 `schedstat` 増分 0 の休眠スレッドは中間ティックで
/// `schedstat` 読みを省き、5 秒窓末尾 (`end_of_window`) で必ず読み直して誤差 0 で回収すること。
#[test]
fn sleeping_thread_skips_intermediate_schedstat_and_catches_up_at_window_end() {
    let dir = std::env::temp_dir().join(format!("t46-24-sched-skip-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let write = |ticks: u64, run_ns: u64, delay_ns: u64| {
        let d = dir.join("2");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("stat"),
            format!(
                "2 (conn) S 1 1 0 0 -1 0 0 0 0 0 {ticks} 0 0 0 20 0 8 0 100 0
"
            ),
        )
        .unwrap();
        std::fs::write(
            d.join("schedstat"),
            format!(
                "{run_ns} {delay_ns} 1
"
            ),
        )
        .unwrap();
    };
    let p = Profile::default();
    let mut s = Sampler::new(dir.clone(), 1);
    write(1, 5_000_000, 1_000_000);
    // 1〜3 秒目: 増分 0 が続いて `zero_sched_streak` が閾値に達する
    for _ in 0..3 {
        s.sample_unless_same_with_at(&p, None, None, false);
    }
    let _ = s.take();
    // 4 秒目 (中間ティック): schedstat が 500 us + delay 200 us 動いても、stat ticks 不変の休眠中はスキップされる
    write(1, 5_500_000, 1_200_000);
    s.sample_unless_same_with_at(&p, None, None, false);
    assert_eq!(
        s.pending[ROLE_CONN].cpu_us, 0,
        "中間ティックは schedstat 読みを省く"
    );
    // 5 秒目 (窓末尾): `end_of_window == true` で必ず読み直し、累計差 500 us / 200 us を漏れなく回収する
    s.sample_unless_same_with_at(&p, None, None, true);
    let (threads, _, run_delay, _) = s.take();
    assert_eq!(threads[ROLE_CONN].cpu_us, 500);
    assert_eq!(run_delay.unwrap()[ROLE_CONN], 200);
    let _ = std::fs::remove_dir_all(&dir);
}

/// `repeat_or_sample` は初回のみ `/proc` を読み、2 回目以降は `/proc` に触れずに前回の標本を積む (T45.4)。
#[test]
fn repeat_or_sample_avoids_proc_reads_after_first_sample() {
    let dir = std::env::temp_dir().join(format!("t454-repeat-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let d1 = dir.join("1");
    std::fs::create_dir_all(&d1).unwrap();
    std::fs::write(
        d1.join("stat"),
        "1 (proxy) S 1 1 0 0 -1 0 0 0 0 0 10 0 0 0 20 0 8 0 100 0
",
    )
    .unwrap();
    std::fs::write(
        d1.join("schedstat"),
        "100000000 0 1
",
    )
    .unwrap();
    let p = Profile::default();
    let mut s = Sampler::new(dir.clone(), 1);
    // 初回は読む
    s.repeat_or_sample(&p, 1, None, false);
    assert_eq!(s.skipped, 0);
    assert_eq!(s.prev.len(), 1);
    assert_eq!(p.cpu_source(), "schedstat");
    // 2 回目以降はディレクトリを消してもエラーにならず前回の状態を積む (= `/proc` を読んでいない)
    let _ = std::fs::remove_dir_all(&dir);
    s.repeat_or_sample(&p, 2, None, false);
    assert_eq!(s.skipped, 1);
    assert_eq!(s.pending[0].samples, 2);
    assert_eq!(p.cpu_source(), "schedstat");
}

/// T47.0: FD 保持数に余裕があるときは長期アイドル `conn` の FD を解放し直さず、
/// また 5 秒窓で `schedstat` 読みを省いていない暇な窓末尾は全スレッド走査を省くこと。
#[test]
fn t47_0_avoids_fd_thrashing_below_cap_and_idle_end_of_window_rescan() {
    let dir = std::env::temp_dir().join(format!("t47-0-opt-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let d = dir.join("2");
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(
        d.join("stat"),
        "2 (conn) S 1 1 0 0 -1 0 0 0 0 0 1 0 0 0 20 0 8 0 100 0
",
    )
    .unwrap();
    std::fs::write(
        d.join("schedstat"),
        "5000000 0 1
",
    )
    .unwrap();

    let p = Profile::default();
    let mut s = Sampler::new(dir.clone(), 1);
    // 1. 35 回連続でアイドル標本を取っても open_fds < cap なので FD を手放さない
    for _ in 0..35 {
        s.sample_unless_same_with_at(&p, None, None, true);
    }
    assert!(
        s.files.open_fds() >= 2,
        "余裕があるのに FD を解放した: open_fds={}",
        s.files.open_fds()
    );
    let _ = s.take();

    // 2. 窓全体が暇 (whole 同一・中間ティックで schedstat 読み省略なし) なら窓末尾も repeat_last で省く
    s.sample_unless_same_with_at(&p, Some((1, 10, 0)), None, false);
    let _ = s.take();
    let skipped_before = s.skipped;
    s.sample_unless_same_with_at(&p, Some((1, 10, 0)), None, false);
    s.sample_unless_same_with_at(&p, Some((1, 10, 0)), None, true);
    assert_eq!(
        s.skipped,
        skipped_before + 2,
        "schedstat 省略が無かった暇な窓末尾で全スレッド走査してしまった"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
