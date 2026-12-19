//! `tasks` モジュールの単体試験 (T49.26)。

use super::*;

fn write_mock_tid(root: &std::path::Path, tid: u32, comm: &str, ticks: u64, sched: &str) {
    let d = root.join(tid.to_string());
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(
        d.join("stat"),
        format!("{tid} ({comm}) S 1 1 0 0 -1 0 0 0 0 0 {ticks} 0 0 0 20 0 8 0 100 0\n"),
    )
    .unwrap();
    std::fs::write(d.join("schedstat"), sched).unwrap();
}

/// 128 スレッドから 33 スレッドへ戻った後、保持 FD が動的上限 (64) 以下で
/// 終了 TID 分が 0 になること、および長期休眠 TID の FD 解放を検証する (T46.10・T46.75)。
#[test]
fn task_stat_files_caps_fds_and_cleans_up_dead_and_idle_tids() {
    assert_eq!(dynamic_task_files_cap(Some(1024)), 64);
    assert_eq!(dynamic_task_files_cap(Some(512)), 32);
    assert_eq!(dynamic_task_files_cap(Some(4096)), 64);
    assert_eq!(dynamic_task_files_cap(None), 64);

    let dir = std::env::temp_dir().join(format!("t4610-tasks-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for tid in 100..228u32 {
        write_mock_tid(&dir, tid, "conn", 1, "1000 50 1\n");
    }
    let mut files = TaskStatFiles::new(dynamic_task_files_cap(Some(1024)));
    let mut buf = Vec::new();
    let mut out = TaskScan::default();
    assert!(scan_tasks_into(
        &dir,
        &mut buf,
        &mut files,
        Some(128),
        &mut out,
        |_, _, _| Known::default(),
    ));
    assert_eq!(out.tasks.len(), 128);
    assert!(files.open_fds() <= 64, "open_fds={}", files.open_fds());

    // 128 -> 33 スレッドへ縮小 (133..228 を終了させる)
    for tid in 133..228u32 {
        std::fs::remove_dir_all(dir.join(tid.to_string())).unwrap();
    }
    assert!(scan_tasks_into(
        &dir,
        &mut buf,
        &mut files,
        Some(33),
        &mut out,
        |_, _, _| Known::default(),
    ));
    assert_eq!(out.tasks.len(), 33);
    assert!(files.open_fds() <= 64, "open_fds={}", files.open_fds());
    assert!(files.map.keys().all(|&tid| tid < 133));
    assert!(files.sched.keys().all(|&tid| tid < 133));

    // 長期休眠ワーカーの FD を個別解放できること
    files.release_tid(100);
    assert!(!files.map.contains_key(&100));
    assert!(!files.sched.contains_key(&100));

    // TID 再利用: 同じ TID 番号で別スレッド名に置き換わっても最新が読めること
    write_mock_tid(&dir, 100, "reused", 9, "5000 10 2\n");
    assert!(scan_tasks_into(
        &dir,
        &mut buf,
        &mut files,
        None,
        &mut out,
        |_, _, _| Known::default(),
    ));
    let t100 = out.tasks.iter().find(|t| t.tid == 100).unwrap();
    assert_eq!(t100.comm, "reused");
    assert_eq!(t100.ticks, 9);

    let _ = std::fs::remove_dir_all(&dir);
}

/// `Known::schedstat` 指定時に `schedstat` を読まずに前回の値を使えること (T46.24)。
#[test]
fn known_schedstat_skips_file_read() {
    let dir = std::env::temp_dir().join(format!("t4624-sched-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    write_mock_tid(&dir, 50, "conn", 2, "1000 20 1\n");
    std::fs::remove_file(dir.join("50").join("schedstat")).unwrap();
    let mut files = TaskStatFiles::new(16);
    let mut buf = Vec::new();
    let mut out = TaskScan::default();
    assert!(scan_tasks_into(
        &dir,
        &mut buf,
        &mut files,
        None,
        &mut out,
        |_, _, _| Known {
            syscall: Some(Some(-1)),
            schedstat: Some((Some(1000), Some(20))),
        },
    ));
    assert_eq!(out.tasks.len(), 1);
    assert_eq!(out.tasks[0].run_ns, Some(1000));
    assert_eq!(out.tasks[0].run_delay_ns, Some(20));
    assert!(out.schedstat_readable);
    assert_eq!(files.sched_len(), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

/// `read_dir` 省略経路では `read_dir` 回数が増えず、保持 FD が `tids` に収まること (T48.2)。
#[test]
fn skip_dir_fast_path_reuses_tids_without_extra_dir_reads() {
    let dir = std::env::temp_dir().join(format!("t482-skip-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for tid in [10u32, 11, 12] {
        write_mock_tid(&dir, tid, "conn", 1, "1000 0 1\n");
    }
    let mut files = TaskStatFiles::new(16);
    let mut buf = Vec::new();
    let mut out = TaskScan::default();
    assert!(scan_tasks_into(
        &dir,
        &mut buf,
        &mut files,
        Some(3),
        &mut out,
        |_, _, _| Known::default(),
    ));
    assert_eq!(files.dir_reads(), 1);
    for _ in 0..5 {
        assert!(scan_tasks_into(
            &dir,
            &mut buf,
            &mut files,
            Some(3),
            &mut out,
            |_, _, _| Known::default(),
        ));
        assert_eq!(out.tasks.len(), 3);
        assert!(files.len() <= 3);
        assert!(files.sched_len() <= 3);
    }
    assert_eq!(files.dir_reads(), 1, "省略経路では read_dir を再実行しない");
    let _ = std::fs::remove_dir_all(&dir);
}
