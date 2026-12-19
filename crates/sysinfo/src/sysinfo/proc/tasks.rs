//! スレッド 1 本ごとの標本 (`/proc/<pid>/task/<tid>/` の `stat`・`syscall`・`schedstat`。T14.3) と、
//! その読み取り。T34.61 で `proc.rs` から移した (本体は変えていない)。

use super::kept::pread_all;
use super::read_small_into;

/// スレッド 1 本の標本 (`/proc/<pid>/task/<tid>/`。T14.3)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskSample {
    pub tid: u32,
    /// スレッド名 (`stat` の 2 番目の項目。**15 文字で切られる**)
    pub comm: String,
    /// utime + stime (clock tick)
    pub ticks: u64,
    /// そのうちユーザー空間の utime (clock tick。T16.0。カーネル側は `ticks - utime`)
    pub utime: u64,
    /// `stat` の状態 (`R` 走行可能 / `S` 休眠 / `D` 割り込めない休眠 …)
    pub state: char,
    /// `syscall` の番号。`Some(n >= 0)` = そのシステムコールの中、`Some(-1)` = 走行中、
    /// `None` = 読めなかった (seccomp / `hidepid` / Linux 以外)
    pub syscall: Option<i64>,
    /// **走れるのに走れなかった時間** の通算 (ns。`schedstat` の 2 番目の項目)。
    /// `None` = 読めなかった (`CONFIG_SCHEDSTATS` の無いカーネル / Linux 以外)
    pub run_delay_ns: Option<u64>,
    /// **CPU の上で走った時間** の通算 (ns。`schedstat` の 1 番目の項目 = `sum_exec_runtime`。T41.2)。
    /// `stat` の utime + stime (10 ms の tick) と同じ量を ns で数えたもの。`None` = 読めなかった、
    /// または `"0 0 0"` しか出さないカーネル (`sched_info` が切ってある) で `ticks` が 0 でない
    pub run_ns: Option<u64>,
}

/// [`scan_tasks`] の結果。
#[derive(Debug, Default)]
pub struct TaskScan {
    pub tasks: Vec<TaskSample>,
    /// `syscall` が 1 本でも読めたか (読めなければ `/profile` は `partial`)
    pub syscalls_readable: bool,
    /// `schedstat` が 1 本でも読めたか (読めなければ `/profile` の `run_delay_us` は `null`)
    pub schedstat_readable: bool,
}

/// `root` (普通は `/proc/self/task`) の下のスレッドを全部読む。
///
/// **1 本につき読むのは 3 ファイルだけ** (`stat` と `syscall` と `schedstat`)。スレッド名は
/// `stat` の 2 番目の項目にあるので `comm` は開かない (128 スレッドで 1 秒に 384 回の open)。
/// ディレクトリが読めなければ `None` (呼び出し側は `sampler: "off"`)。
///
/// `buf` は読み取りの使い回し用 (毎回確保しないため)。
pub fn scan_tasks(root: &std::path::Path, buf: &mut Vec<u8>) -> Option<TaskScan> {
    scan_tasks_reusing(root, buf, &mut TaskStatFiles::new(0), |_, _, _| {
        Known::default()
    })
}

/// スレッドごとの `stat` と `schedstat` を開いたまま持つ置き場 (T32.21。`schedstat` は T41.2)。
/// 標本を取る側が 1 つ持つ。
///
/// 毎秒の標本はスレッド 1 本ごとに `stat` を open・read・read・close していた (冷えた状態で
/// 1 本 7 us、`profile-sample` のシステムコールの 9 割)。開いたまま `pread` 1 回で読み、
/// 消えたスレッドの分は標本のたびに閉じる。tid が使い回されても、古い記述子は死んだ
/// スレッドを指して `ESRCH` を返すので開き直す。`cap` を越えるスレッドは今までどおり開いて読む
/// (記述子をスレッドの数だけ使うので、`ulimit -n` の小さい環境で接続のぶんを食わないように)。
/// `schedstat` も同じ上限で別に持つ (T41.2。CPU を ns で数えるのに毎標本読むので。
/// 記述子は最大で上限の 2 倍)。
/// スレッド数が変わらなくても `read_dir` をやり直す周期 (標本回数。T44.7)。
/// 同じ秒に 1 本消えて 1 本生まれた入れ替わりや TID の再利用を拾い直す安全弁。
const TID_REFRESH_EVERY: u64 = 30;

pub struct TaskStatFiles {
    root: std::path::PathBuf,
    cap: usize,
    pub(super) map: std::collections::HashMap<u32, std::fs::File>,
    pub(super) sched: std::collections::HashMap<u32, std::fs::File>,
    /// 直前の `read_dir` で見つけた TID 一覧 (スレッド数が変わらない間の使い回し用。T44.7)
    tids: Vec<u32>,
    /// 消えたスレッドの記述子を落とすときに使い回すソート済み TID 置き場 (T44.7)
    live_scratch: Vec<u32>,
    /// 直前の `read_dir` から数えた省略回数 (T44.7)
    since_dir_read: u64,
    /// `read_dir` を実際に呼んだ回数 (試験用。T44.7)
    dir_reads: u64,
}

impl TaskStatFiles {
    pub fn new(cap: usize) -> Self {
        Self {
            root: std::path::PathBuf::new(),
            cap,
            map: std::collections::HashMap::new(),
            sched: std::collections::HashMap::new(),
            tids: Vec::new(),
            live_scratch: Vec::new(),
            since_dir_read: 0,
            dir_reads: 0,
        }
    }

    /// 開いたままにしている `stat` の数。
    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty() && self.sched.is_empty()
    }

    /// 開いたままにしている `schedstat` の数 (T41.2)。
    pub fn sched_len(&self) -> usize {
        self.sched.len()
    }

    /// `read_dir` を実際に呼んだ回数 (T44.7。試験用)。
    pub fn dir_reads(&self) -> u64 {
        self.dir_reads
    }

    /// 保持している合計 FD 数 (`stat` + `schedstat`。T46.10)。
    pub fn open_fds(&self) -> usize {
        self.map.len() + self.sched.len()
    }

    /// 合計 FD 上限 (T46.10)。
    pub fn cap(&self) -> usize {
        self.cap
    }

    /// 長期休眠ワーカー等の開いたままの FD (`stat`・`schedstat`) を解放する (T46.10)。
    pub fn release_tid(&mut self, tid: u32) {
        self.map.remove(&tid);
        self.sched.remove(&tid);
    }

    /// 生存 TID 一覧に無い終了済み TID の FD を即座に閉じる (T46.10)。
    fn prune_dead(&mut self, live_tasks: &[TaskSample]) {
        if self.is_empty() {
            return;
        }
        self.live_scratch.clear();
        self.live_scratch.extend(live_tasks.iter().map(|t| t.tid));
        self.live_scratch.sort_unstable();
        let live = &self.live_scratch;
        self.map.retain(|tid, _| live.binary_search(tid).is_ok());
        self.sched.retain(|tid, _| live.binary_search(tid).is_ok());
    }

    /// `tid` の `stat` (`root/<tid>/stat`) を読む。記述子がキャッシュにあれば `PathBuf` は作らない。
    fn read<'a>(
        &mut self,
        root: &std::path::Path,
        tid: u32,
        buf: &'a mut Vec<u8>,
    ) -> Option<&'a str> {
        let other_len = self.sched.len();
        read_kept(
            &mut self.map,
            self.cap.saturating_sub(other_len),
            self.cap > 0,
            tid,
            || task_file_path(root, tid, "stat"),
            buf,
        )
    }

    /// `tid` の `schedstat` (`root/<tid>/schedstat`) を読む (T41.2)。
    fn read_sched<'a>(
        &mut self,
        root: &std::path::Path,
        tid: u32,
        buf: &'a mut Vec<u8>,
    ) -> Option<&'a str> {
        let other_len = self.map.len();
        read_kept(
            &mut self.sched,
            self.cap.saturating_sub(other_len),
            self.cap > 0,
            tid,
            || task_file_path(root, tid, "schedstat"),
            buf,
        )
    }
}

/// `RLIMIT_NOFILE` に応じた `TaskStatFiles` の動的 FD 上限 `min(64, max_fds / 16)` (T46.10)。
pub fn dynamic_task_files_cap(max_fds: Option<u64>) -> usize {
    max_fds.map_or(64, |m| ((m / 16) as usize).min(64))
}

/// `<root>/<tid>/<name>` を組み立てる (記述子キャッシュを外したときだけ呼ぶ。T44.7)。
fn task_file_path(root: &std::path::Path, tid: u32, name: &str) -> std::path::PathBuf {
    let mut p = root.to_path_buf();
    p.push(tid.to_string());
    p.push(name);
    p
}

/// `map` に開いたままの記述子があれば `pread` 1 回で読み、無ければ開いて読み、`cap` に満たなければ持つ。
/// 上限 0 は開いて読むだけ (open・read・close)。記述子が当たれば `make_path` は呼ばない (T44.7)。
fn read_kept<'a>(
    map: &mut std::collections::HashMap<u32, std::fs::File>,
    budget: usize,
    keep_enabled: bool,
    tid: u32,
    make_path: impl FnOnce() -> std::path::PathBuf,
    buf: &'a mut Vec<u8>,
) -> Option<&'a str> {
    if !keep_enabled {
        let path = make_path();
        return read_into(&path, buf);
    }
    if let Some(f) = map.get(&tid) {
        if let Some(n) = pread_all(f, buf) {
            return std::str::from_utf8(&buf[..n]).ok();
        }
        map.remove(&tid);
    }
    let path = make_path();
    let f = std::fs::File::open(&path).ok()?;
    let n = pread_all(&f, buf)?;
    if map.len() < budget {
        map.insert(tid, f);
    }
    std::str::from_utf8(&buf[..n]).ok()
}

/// [`scan_tasks_reusing`] の呼び出し側が「もう分かっている」と返す値 (T29.21)。
/// `Some` なら `syscall` を開かずにその値を使い、`None` なら読む。
///
/// T41.2 で `schedstat` の項目を外した (CPU を ns で数えるのに毎標本読むので、使い回すものが無い)。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Known {
    /// `syscall` の値 ([`TaskSample::syscall`] と同じ意味)
    pub syscall: Option<Option<i64>>,
    /// 休眠スレッドで `schedstat` の `pread` を省くときの `(run_ns, run_delay_ns)` (T46.24)。
    /// `Some` なら `schedstat` を読まずにこの値を使う。
    pub schedstat: Option<(Option<u64>, Option<u64>)>,
}

/// [`scan_tasks`] の、前回の値を使い回せる版 (T29.21)。
///
/// `stat` と `schedstat` を先に読み (どちらも開いたままの記述子に `pread` 1 回)、
/// `reuse(tid, 状態, ticks)` が [`Known`] で値を返したら `syscall` を**開かずに**その値を使う
/// (呼び出し側は「休眠のままで ticks が前回と同じ」スレッドに前回の値を返す。
/// 暇なときはほぼ全部がこれで、`syscall` の open が無くなる)。
pub fn scan_tasks_reusing(
    root: &std::path::Path,
    buf: &mut Vec<u8>,
    files: &mut TaskStatFiles,
    reuse: impl FnMut(u32, char, u64) -> Known,
) -> Option<TaskScan> {
    let mut out = TaskScan::default();
    scan_tasks_into(root, buf, files, None, &mut out, reuse).then_some(out)
}

/// [`scan_tasks_reusing`] の、出力バッファ使い回しと `read_dir` 省略つき版 (T44.7)。
///
/// `expected_threads` (`/proc/self/stat` のスレッド数) がキャッシュ済み TID の本数と一致し、
/// かつ定期更新の周期内 ([`TID_REFRESH_EVERY`]) であれば `read_dir(root)` を省き、キャッシュした
/// TID 一覧をそのまま開いたままの記述子から読む。キャッシュ内の 1 本でも読めなければ
/// (スレッドの入れ替わり) 直ちに `read_dir` へ切り替えて読み直す。
/// ディレクトリが読めなければ `false` を返す。
pub fn scan_tasks_into(
    root: &std::path::Path,
    buf: &mut Vec<u8>,
    files: &mut TaskStatFiles,
    expected_threads: Option<u64>,
    out: &mut TaskScan,
    mut reuse: impl FnMut(u32, char, u64) -> Known,
) -> bool {
    out.tasks.clear();
    out.syscalls_readable = false;
    out.schedstat_readable = false;
    // 見る場所が変わったら持っている記述子と TID 一覧は使えない (試験が差し替える)
    if files.root != root {
        files.map.clear();
        files.sched.clear();
        files.tids.clear();
        files.since_dir_read = 0;
        files.root = root.to_path_buf();
    }
    let can_skip_dir = expected_threads.is_some_and(|n| {
        !files.tids.is_empty()
            && files.tids.len() as u64 == n
            && files.since_dir_read < TID_REFRESH_EVERY
    });
    if can_skip_dir {
        let mut all_ok = true;
        for i in 0..files.tids.len() {
            let tid = files.tids[i];
            if !sample_one_tid(root, tid, buf, files, &mut reuse, out) {
                all_ok = false;
                break;
            }
        }
        if all_ok {
            files.since_dir_read += 1;
            // `read_dir` 後の `prune_dead` により `map`・`sched` の鍵は `files.tids` の
            // 部分集合に保たれており、省略経路では同じ TID 集合しか触らないため再掃除は不要 (T48.2)。
            debug_assert!(files.map.len() <= files.tids.len());
            debug_assert!(files.sched.len() <= files.tids.len());
            return true;
        }
        // キャッシュした TID が 1 本でも消えていた: ディレクトリを読み直す
        out.tasks.clear();
        out.syscalls_readable = false;
        out.schedstat_readable = false;
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return false;
    };
    files.dir_reads += 1;
    files.since_dir_read = 0;
    files.tids.clear();
    for entry in entries {
        let Ok(entry) = entry else { continue };
        let name = entry.file_name();
        let Some(tid) = name.to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        if sample_one_tid(root, tid, buf, files, &mut reuse, out) {
            files.tids.push(tid);
        }
    }
    // 消えたスレッドの記述子を毎スキャン末尾で即座に閉じる (T46.10)
    files.prune_dead(&out.tasks);
    true
}

/// 1 本の TID を読み、`out` へ積む。`stat` が読めない・壊れているときは `false`。
fn sample_one_tid(
    root: &std::path::Path,
    tid: u32,
    buf: &mut Vec<u8>,
    files: &mut TaskStatFiles,
    reuse: &mut impl FnMut(u32, char, u64) -> Known,
    out: &mut TaskScan,
) -> bool {
    let Some(text) = files.read(root, tid, buf) else {
        return false;
    };
    let Some((comm, state, ticks, utime)) = parse_task_stat(text) else {
        return false;
    };
    let known = reuse(tid, state, ticks);
    let (run_ns, run_delay_ns) = match known.schedstat {
        Some(pair) => pair,
        None => {
            let sched = files
                .read_sched(root, tid, buf)
                .and_then(parse_schedstat_pair);
            let run_delay_ns = sched.map(|(_, delay)| delay);
            // `"0 0 0"` しか出さないカーネル (`sched_info` が切ってある) は、走った時間を tick で数える側に残す
            let run_ns = sched
                .map(|(run, _)| run)
                .filter(|run| *run > 0 || ticks == 0);
            (run_ns, run_delay_ns)
        }
    };
    let syscall = known.syscall.unwrap_or_else(|| {
        let path = task_file_path(root, tid, "syscall");
        read_into(&path, buf).and_then(parse_syscall)
    });
    if syscall.is_some() {
        out.syscalls_readable = true;
    }
    if run_delay_ns.is_some() {
        out.schedstat_readable = true;
    }
    out.tasks.push(TaskSample {
        tid,
        comm,
        ticks,
        utime,
        state,
        syscall,
        run_delay_ns,
        run_ns,
    });
    true
}

/// `path` を `buf` に読み込んで借用で返す (毎回 `String` を作らない)。
fn read_into<'a>(path: &std::path::Path, buf: &'a mut Vec<u8>) -> Option<&'a str> {
    read_small_into(path, buf)
}

/// `/proc/<pid>/task/<tid>/stat` から (名前, 状態, utime + stime, utime) を取る。
///
/// **comm は括弧で囲まれていて空白も括弧も含みうる**ので、最初の `(` と最後の `)` で切る。
/// utime を別に返すのは、ユーザー空間とカーネル側を分けて読むため (T16.0。
/// `codegen-units` の類が効くのはユーザー空間だけで、合計では差が埋もれる)。
pub(crate) fn parse_task_stat(text: &str) -> Option<(String, char, u64, u64)> {
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    let comm = text.get(open + 1..close)?.to_string();
    let mut it = text.get(close + 1..)?.split_whitespace();
    let state = it.next()?.chars().next()?;
    // state のあとは ppid pgrp session tty_nr tpgid flags minflt cminflt majflt cmajflt
    // (10 個) が並び、その次が utime (項目 14) と stime (項目 15)
    let utime: u64 = it.nth(10)?.parse().ok()?;
    let stime: u64 = it.next()?.parse().ok()?;
    Some((comm, state, utime + stime, utime))
}

/// `/proc/<pid>/task/<tid>/schedstat` の 1 行目から **走れるのに走れなかった時間** (ns) を取る。
///
/// 1 行は `"run_time_ns wait_time_ns nr_timeslices"` で、**2 番目**が
/// 「走行可能なのに CPU に乗れずに待たされた ns の通算」(`sched_info.run_delay`)。
/// CPU の絞り (cgroup の quota) と隣のプロセスとの取り合いは、どちらもここに出る。
/// 標本は [`parse_schedstat_pair`] で 1 番目と一緒に読む (T41.2。これは試験だけが使う)。
#[cfg(test)]
pub(crate) fn parse_schedstat(text: &str) -> Option<u64> {
    parse_schedstat_pair(text).map(|(_, delay)| delay)
}

/// `schedstat` の 1 行目から (**CPU の上で走った ns**, 走れずに待った ns) を取る (T41.2)。
///
/// 1 番目は `sum_exec_runtime` で、`stat` の utime + stime (tick) はこれを tick に丸めたもの。
pub(crate) fn parse_schedstat_pair(text: &str) -> Option<(u64, u64)> {
    let mut it = text.split_whitespace();
    let run = it.next()?.parse().ok()?;
    let delay = it.next()?.parse().ok()?;
    Some((run, delay))
}

/// `/proc/<pid>/task/<tid>/syscall` の 1 行目からシステムコール番号を取る。
/// `running` と `-1` はどちらも「システムコールの中に居ない」= `Some(-1)`。
pub(crate) fn parse_syscall(text: &str) -> Option<i64> {
    let first = text.split_whitespace().next()?;
    if first == "running" {
        return Some(-1);
    }
    first.parse::<i64>().ok()
}

#[cfg(test)]
mod tests {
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
}
