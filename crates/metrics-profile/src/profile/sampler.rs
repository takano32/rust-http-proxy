//! `/proc/self/task` を読んでスレッドの標本を取る側 ([`Sampler`])。

use super::procstat::{clock_tick, parse_stat_threads_ticks};
use super::rings::Profile;
use super::threads::{
    READ_NR, ROLES, STATE_RUNNING, TOP_THREADS, Threads, TopThread, role_of, state_slot,
};

/// [`ROLES`] の `conn` の添字。
const ROLE_CONN: usize = 1;

/// スレッドの標本がどこまで取れているか (`/profile` の `sampler`)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SamplerState {
    /// `PROXY_PROFILE_SAMPLE_MS=0`、または `/proc/self/task` が読めない
    Off = 0,
    /// スレッドは読めるが `syscall` が読めない (状態は `running` / `sleeping` だけ)
    Partial = 1,
    /// CPU も状態もシステムコールまで読めている
    On = 2,
}

impl SamplerState {
    pub fn name(self) -> &'static str {
        match self {
            SamplerState::Off => "off",
            SamplerState::Partial => "partial",
            SamplerState::On => "on",
        }
    }

    pub(super) fn from_u8(v: u8) -> SamplerState {
        match v {
            2 => SamplerState::On,
            1 => SamplerState::Partial,
            _ => SamplerState::Off,
        }
    }
}

/// [`Sampler`] が覚えておく、スレッド 1 本の前回の標本。
#[derive(Debug, Clone, Copy)]
struct PrevTask {
    /// utime + stime (clock tick)
    ticks: u64,
    /// utime (clock tick。T16.0)
    utime: u64,
    /// `stat` の状態
    state: char,
    /// `syscall` の番号 (読めなければ `None`)
    syscall: Option<i64>,
    /// `schedstat` の走れずに待った ns (読めなければ `None`)
    run_delay_ns: Option<u64>,
    /// `schedstat` の CPU の上で走った ns (読めなければ `None`。T41.2)
    run_ns: Option<u64>,
    /// 役割 ([`role_of`])。全スレッドを読まない秒に前回の状態を積むのに使う (T32.37)
    role: usize,
    /// `state == 'S'` かつ `schedstat` の走った ns / 待ち ns が連続で増分 0 の回数 (T46.24)
    zero_sched_streak: u8,
    /// `state == 'S'` かつ CPU 増分 0 が続いた回数 (長期アイドルワーカー FD 解放用。T46.10)
    idle_ticks: u16,
}

/// スレッドの標本を取る側 (`profile-sample` スレッドが 1 つだけ持つ。T14.3)。
///
/// **CPU はスレッドごとの増分**で積む。新しく生まれたスレッドは前回が無いので
/// 「生まれてからのぶん」がそのまま増分になり (正しい)、消えたスレッドは最後の
/// 1 標本ぶんだけ落ちる (役割別の CPU はその分だけ少なめに出る。`cpu_us` =
/// プロセス全体はこの取りこぼしが無いので、**CPU/要求 は正確**)。
///
/// **スレッドの CPU は `schedstat` の 1 番目 (走った ns) の差で数える** (T41.2)。`stat` の
/// utime + stime は 10 ms の tick なので、1 秒に数 ms ずつ使うスレッドは tick を跨いだ秒にだけ
/// 10 ms がまとめて入り、`conn_split` の振り分けがその秒の接続の状態で決まってしまう。
/// `schedstat` が読めないスレッドは今までどおり tick の差。ユーザー空間 (`user_us`) は
/// `stat` にしか無いので tick のまま。
pub(crate) struct Sampler {
    /// 普通は `/proc/self/task` (テストは差し替える)
    root: std::path::PathBuf,
    /// 主スレッド = accept 役の tid (= pid)
    main_tid: u32,
    /// 前回のスレッド別の標本 (増分を取るのと、休眠のままのスレッドの読みを省くため)
    prev: std::collections::HashMap<u32, PrevTask>,
    /// 次の標本を組み立てるための使い回し用 HashMap (`prev` と swap する。T44.7)
    next_prev: std::collections::HashMap<u32, PrevTask>,
    /// `scan_tasks_into` の出力を使い回す器 (T44.7)
    scan: crate::sysinfo::proc::TaskScan,
    /// 読み取りの使い回し用
    buf: Vec<u8>,
    /// スレッドごとの `stat` を開いたまま持つ (T32.21)
    files: crate::sysinfo::proc::TaskStatFiles,
    /// 標本を取るスレッド自身の tid ([`Sampler::for_self`] のときだけ。T29.21)
    self_tid: Option<u32>,
    /// 1 clock tick の us
    tick_us: u64,
    /// 5 秒の窓へ渡す前の溜め
    pending: Threads,
    /// 同上、スレッド単位 (tid → その窓の CPU と `running` の数)。**窓ごとに空にする**
    pending_top: std::collections::HashMap<u32, TopThread>,
    /// 同上、役割ごとの「走れずに待った時間」(**ns**)。us へ落とすのは
    /// [`Sampler::take`] で 1 度だけ (標本ごとに割ると 1 us 未満の待ちが毎回消える)
    pending_run_delay: [u64; ROLES.len()],
    /// `schedstat` が 1 本でも読めたか (読めなければ `run_delay_us` は `null`)
    schedstat_readable: bool,
    /// 前に全スレッドを読んだときの (スレッド数, プロセスの utime + stime の tick, 要求の累計)。
    /// 次の秒も同じなら全スレッドを読まない (T32.37)
    last_whole: Option<(u64, u64, u64)>,
    /// 全スレッドを読まずに済ませた回数 (試験用)
    skipped: u64,
    /// `conn` 役の CPU を要求・中継・空きに振り分けた溜め (us。[`CONN_SPLIT`] の順。T39.11)
    pending_split: ConnSplit,
    /// 標本ごとに引き直す「スレッドの番号 → そのスレッドが持つ接続の状態」(使い回し。T39.11)
    tid_states: std::collections::HashMap<u32, crate::recent::ConnState>,
    /// 接続の表の鍵の内側で写す `(tid, state)` の置き場 (使い回し。T41.2)
    tid_pairs: Vec<(u32, crate::recent::ConnState)>,
    /// この 5 秒窓の中で `schedstat` 読みを省いたスレッドがあったか (窓末尾の再読み判定用。T47.0)
    skipped_sched_in_window: bool,
    /// `/proc/self/stat` の開いたままの記述子 (`open`/`close` 削減。T45.4)
    #[cfg(target_os = "linux")]
    self_stat: Option<std::fs::File>,
}

/// `conn` 役の CPU の振り分け先の名前 (`/profile` の `conn_split` の順。T39.11)。
pub const CONN_SPLIT: [&str; 3] = ["request", "relay", "idle"];

/// `conn` 役の CPU を [`CONN_SPLIT`] の順に振り分けた us (T39.11)。
pub type ConnSplit = [u32; CONN_SPLIT.len()];

/// 接続の状態から振り分け先の添字を決める (接続を持たないスレッドは空き)。
pub(crate) fn split_slot(state: Option<crate::recent::ConnState>) -> usize {
    use crate::recent::ConnState;
    match state {
        Some(ConnState::Relaying) => 1,
        Some(ConnState::Serving | ConnState::Reading | ConnState::Queued) => 0,
        Some(ConnState::Parked) | None => 2,
    }
}

/// スレッド 1 本のこの標本の CPU (us) を、(ticks, 走った ns) の今と前回から出す (T41.2)。
///
/// 今と前回の両方に走った ns があれば ns の差、どちらかに無ければ tick の差 (今までの数え方)。
/// はじめて見たスレッドは「生まれてからのぶん」(走った ns が読めればその us)。
/// **us への丸めは累計の側で取る** (`now / 1000 - before / 1000`): 差を割ると 1 us 未満の
/// 増分が標本ごとに消えて下向きに外れるが、累計を割った差なら標本をまたいで足し戻る。
pub(crate) fn cpu_delta_us(
    now: (u64, Option<u64>),
    before: Option<(u64, Option<u64>)>,
    tick_us: u64,
) -> u64 {
    let (ticks, run_ns) = now;
    match (run_ns, before) {
        (Some(ns), Some((_, Some(prev_ns)))) => (ns / 1_000).saturating_sub(prev_ns / 1_000),
        (Some(ns), None) => ns / 1_000,
        (_, Some((prev_ticks, _))) => ticks.saturating_sub(prev_ticks) * tick_us,
        (None, None) => ticks * tick_us,
    }
}

/// スレッドの `stat` を開いたまま持つ本数の上限 (T32.21)。
///
/// 暇なときは 10 本前後、`--only idle-tunnels --conc 5000` でも 132 本。越えたぶんは
/// 毎回開いて読む (記述子を接続のぶんから食い過ぎないように)。`schedstat` も同じ上限で別に持つので、
/// 記述子は最大でこの 2 倍 (T41.2)。
/// 長期アイドルな `conn` ワーカーの保持 FD を解放するまでの連続アイドル標本数 (T46.10)。
const IDLE_FD_RELEASE_TICKS: u16 = 30;
/// `schedstat` の増分 0 がこの回数以上続いた休眠スレッドは中間ティックの `pread` を省く (T46.24)。
const SCHEDSTAT_SKIP_STREAK: u8 = 2;

impl Sampler {
    pub(crate) fn new(root: std::path::PathBuf, main_tid: u32) -> Sampler {
        let cap = crate::sysinfo::dynamic_task_files_cap(crate::sysinfo::max_fds());
        Sampler {
            root,
            main_tid,
            prev: std::collections::HashMap::new(),
            next_prev: std::collections::HashMap::new(),
            scan: crate::sysinfo::proc::TaskScan::default(),
            buf: Vec::new(),
            files: crate::sysinfo::proc::TaskStatFiles::new(cap),
            self_tid: None,
            tick_us: 1_000_000 / clock_tick(),
            pending: Threads::default(),
            pending_top: std::collections::HashMap::new(),
            pending_run_delay: [0; ROLES.len()],
            schedstat_readable: false,
            last_whole: None,
            skipped: 0,
            pending_split: [0; CONN_SPLIT.len()],
            tid_states: std::collections::HashMap::new(),
            tid_pairs: Vec::new(),
            skipped_sched_in_window: false,
            #[cfg(target_os = "linux")]
            self_stat: None,
        }
    }

    /// 1 回ぶん取る。**プロセスの CPU (tick) とスレッド数と要求の数が前回と同じ秒は
    /// 全スレッドを読まず**、前回の状態をもう 1 標本ぶん積む (T32.37。利用者の決定 (a))。
    ///
    /// どのスレッドも 10 ms (1 tick) 走っていなければ、状態は「前と同じ所で寝ている」と
    /// みなせる (T29.21 の「休眠のまま ticks が同じなら前回の値」をプロセス全体に広げた形)。
    /// 毎秒の仕事は `/proc/self/task` の readdir とスレッドごとの `stat` で、暇な秒に
    /// これを省くと `profile-sample` の CPU がおよそ半分になる。スレッドが生まれた・消えた秒は
    /// スレッド数が変わるので必ず読み直す。`/proc/self/stat` を読むのは [`Sampler::for_self`] のときだけ
    /// (試験が差し替えた `root` はこのプロセスのものではない)。
    ///
    /// `conns` は `conn` 役の CPU を接続の状態で振り分けるための接続の表 (T39.11。`None` なら振り分けない)。
    pub(crate) fn sample_unless_idle_at(
        &mut self,
        profile: &Profile,
        requests: u64,
        conns: Option<&crate::recent::ConnTable>,
        end_of_window: bool,
    ) {
        let whole = self.read_whole(requests);
        self.sample_unless_same_with_at(profile, whole, conns, end_of_window);
    }

    /// プロセス全体の (スレッド数, utime + stime の tick, 要求の累計) を読む (I/O はここだけ。T34.43)。
    ///
    /// [`Sampler::for_self`] でなければ読まずに `None` (= 毎回全スレッドを読む)。
    pub(crate) fn read_whole(&mut self, requests: u64) -> Option<(u64, u64, u64)> {
        self.self_tid?;
        #[cfg(target_os = "linux")]
        if let Some(ref f) = self.self_stat {
            use std::os::unix::fs::FileExt;
            let mut stack = [0u8; 512];
            if let Ok(n) = f.read_at(&mut stack, 0)
                && n > 0
                && n < stack.len()
            {
                return std::str::from_utf8(&stack[..n])
                    .ok()
                    .and_then(parse_stat_threads_ticks)
                    .map(|(threads, ticks)| (threads, ticks, requests));
            }
        }
        crate::sysinfo::proc::read_small_into(
            std::path::Path::new("/proc/self/stat"),
            &mut self.buf,
        )
        .and_then(parse_stat_threads_ticks)
        .map(|(threads, ticks)| (threads, ticks, requests))
    }

    /// 低負荷帯の間引きティック用 (T45.4): 既に前回の標本があれば `/proc` を一切読まずに
    /// 前回の状態を 1 標本ぶん積み、初回のみ通常通り読む。
    pub(crate) fn repeat_or_sample(
        &mut self,
        profile: &Profile,
        requests: u64,
        conns: Option<&crate::recent::ConnTable>,
        end_of_window: bool,
    ) {
        if !self.prev.is_empty() {
            self.repeat_last();
        } else {
            self.sample_unless_idle_at(profile, requests, conns, end_of_window);
        }
    }

    /// `whole` が前回と同じなら前回の状態を 1 標本ぶん積み、違えば全スレッドを読む (判断。T34.43)。
    #[cfg(test)]
    pub(crate) fn sample_unless_same(&mut self, profile: &Profile, whole: Option<(u64, u64, u64)>) {
        self.sample_unless_same_with_at(profile, whole, None, true);
    }

    /// `whole` が前回と同じなら前回の状態を 1 標本ぶん積み、違えば全スレッドを読む (接続の表を添える形。T39.11)。
    #[cfg(test)]
    pub(crate) fn sample_unless_same_with(
        &mut self,
        profile: &Profile,
        whole: Option<(u64, u64, u64)>,
        conns: Option<&crate::recent::ConnTable>,
    ) {
        self.sample_unless_same_with_at(profile, whole, conns, true);
    }

    /// `end_of_window` を添えた標本取得 (T46.24: 窓末尾では休眠スレッドの `schedstat` も必ず読む)。
    pub(crate) fn sample_unless_same_with_at(
        &mut self,
        profile: &Profile,
        whole: Option<(u64, u64, u64)>,
        conns: Option<&crate::recent::ConnTable>,
        end_of_window: bool,
    ) {
        if !end_of_window && whole.is_some() && whole == self.last_whole && !self.prev.is_empty() {
            self.repeat_last();
            return;
        }
        if end_of_window && whole.is_some() && whole == self.last_whole && !self.prev.is_empty() {
            // この 5 秒窓で実際に schedstat 読みを省いたスレッドが無ければ全スレッド読みを省く (T47.0)
            if !self.skipped_sched_in_window {
                self.repeat_last();
                return;
            }
        }
        self.last_whole = whole;
        match conns {
            Some(t) => t.tid_states(&mut self.tid_pairs, &mut self.tid_states),
            None => self.tid_states.clear(),
        }
        let expected_threads = whole.map(|(threads, _, _)| threads);
        self.sample_split(profile, conns.is_some(), expected_threads, end_of_window);
    }

    /// 前回の状態をもう 1 標本ぶん積む (CPU と待ちの増えは 0。T32.37)。
    fn repeat_last(&mut self) {
        self.skipped += 1;
        for (tid, p) in &self.prev {
            let w = &mut self.pending[p.role];
            w.samples = w.samples.saturating_add(1);
            let (slot, _) = state_slot(p.syscall, p.state);
            w.states[slot] = w.states[slot].saturating_add(1);
            let e = self.pending_top.entry(*tid).or_default();
            e.tid = *tid;
            e.role = p.role as u8;
            e.running = e.running.saturating_add(u32::from(slot == STATE_RUNNING));
        }
    }

    /// 自プロセス用 (`/proc/self/task`)。
    ///
    /// **標本を取るスレッドの中で呼ぶこと** (自分の tid を `/proc/thread-self` から覚え、
    /// 自分の `syscall` は読まずに `read` とする。T29.21)。
    pub(crate) fn for_self() -> Sampler {
        let mut s = Sampler::new(
            std::path::PathBuf::from("/proc/self/task"),
            std::process::id(),
        );
        s.self_tid = std::fs::read_link("/proc/thread-self")
            .ok()
            .and_then(|p| p.file_name()?.to_str()?.parse().ok());
        #[cfg(target_os = "linux")]
        {
            s.self_stat = std::fs::File::open("/proc/self/stat").ok();
        }
        s
    }

    /// 1 回ぶん取る (接続の表で振り分けない形。試験が使う)。
    #[cfg(test)]
    pub(crate) fn sample(&mut self, profile: &Profile) {
        self.tid_states.clear();
        self.sample_split(profile, false, None, true);
    }

    /// 1 回ぶん取る。読めなければ [`SamplerState::Off`] を書いて何もしない。
    /// `split` なら `conn` 役の CPU を `tid_states` で振り分ける (T39.11)。
    fn sample_split(
        &mut self,
        profile: &Profile,
        split: bool,
        expected_threads: Option<u64>,
        end_of_window: bool,
    ) {
        // **休眠のまま ticks が前回と同じスレッドは `syscall` を開かない** (T29.21)。
        // さらに `state == 'S'` で直近複数秒 `schedstat` 増分 0 の休眠スレッドは中間ティックの
        // `schedstat` `pread` も省き、5 秒窓末尾 (`end_of_window`) で必ず読み直す (T46.24)。
        let mut scan = std::mem::take(&mut self.scan);
        let mut did_skip_sched = false;
        let ok = {
            let (prev, self_tid) = (&self.prev, self.self_tid);
            let reuse = |tid: u32, state: char, ticks: u64| match prev.get(&tid) {
                Some(p) if state == 'S' && p.state == 'S' && p.ticks == ticks => {
                    let skip_sched = !end_of_window && p.zero_sched_streak >= SCHEDSTAT_SKIP_STREAK;
                    if skip_sched {
                        did_skip_sched = true;
                    }
                    crate::sysinfo::Known {
                        syscall: Some(p.syscall),
                        schedstat: skip_sched.then_some((p.run_ns, p.run_delay_ns)),
                    }
                }
                _ => crate::sysinfo::Known {
                    syscall: (Some(tid) == self_tid).then_some(Some(READ_NR)),
                    schedstat: None,
                },
            };
            crate::sysinfo::scan_tasks_into(
                &self.root,
                &mut self.buf,
                &mut self.files,
                expected_threads,
                &mut scan,
                reuse,
            )
        };
        if !ok {
            self.scan = scan;
            profile.set_sampler(SamplerState::Off);
            return;
        }
        if end_of_window {
            self.skipped_sched_in_window = false;
        } else {
            self.skipped_sched_in_window |= did_skip_sched;
        }
        // `next_prev` を空にして使い回し、最後に `prev` と入れ替える (毎秒の HashMap 再確保を避ける。T44.7)
        self.next_prev.clear();
        self.schedstat_readable |= scan.schedstat_readable;
        for t in &scan.tasks {
            let p = self.account(profile, t, split);
            self.next_prev.insert(t.tid, p);
        }
        std::mem::swap(&mut self.prev, &mut self.next_prev);
        // 読んだスレッドがどれも走った ns で数えられたか (`/profile` の `cpu_source`。T41.2)
        profile.set_cpu_ns(!scan.tasks.is_empty() && scan.tasks.iter().all(|t| t.run_ns.is_some()));
        profile.set_sampler(if scan.syscalls_readable {
            SamplerState::On
        } else {
            SamplerState::Partial
        });
        self.scan = scan;
    }

    /// スレッド 1 本の読みを溜めに積み、次の回に覚えておく値を返す (増分は前回との差)。
    fn account(
        &mut self,
        profile: &Profile,
        t: &crate::sysinfo::proc::TaskSample,
        split: bool,
    ) -> PrevTask {
        let role = role_of(t.tid, self.main_tid, &t.comm);
        let prev = self.prev.get(&t.tid);
        let (prev_utime, prev_delay) =
            prev.map_or((0, 0), |p| (p.utime, p.run_delay_ns.unwrap_or(0)));
        let delay_ns = t.run_delay_ns.unwrap_or(0);
        let cpu_us = cpu_delta_us(
            (t.ticks, t.run_ns),
            prev.map(|p| (p.ticks, p.run_ns)),
            self.tick_us,
        );
        let cpu_u32 = super::sample::sat_u32(cpu_us);
        if split && role == ROLE_CONN {
            // そのスレッドがいま持つ接続の状態で、要求・中継・空きに振り分ける (T39.11)
            let slot_idx = split_slot(self.tid_states.get(&t.tid).copied());
            self.pending_split[slot_idx] = self.pending_split[slot_idx].saturating_add(cpu_u32);
        }
        let w = &mut self.pending[role];
        w.cpu_us = w.cpu_us.saturating_add(cpu_u32);
        // ユーザー空間も同じ流儀の増分 (T16.0)。`stat` にしか無いので **tick のまま** (T41.2)。
        let user_delta = super::sample::sat_u32(t.utime.saturating_sub(prev_utime) * self.tick_us);
        w.user_us = w.user_us.saturating_add(user_delta);
        w.samples = w.samples.saturating_add(1);
        let (slot, unknown) = state_slot(t.syscall, t.state);
        w.states[slot] = w.states[slot].saturating_add(1);
        if let Some(nr) = unknown {
            profile.note_unknown_syscall(nr);
        }
        self.pending_run_delay[role] += delay_ns.saturating_sub(prev_delay);
        let e = self.pending_top.entry(t.tid).or_default();
        e.tid = t.tid;
        e.role = role as u8;
        e.comm = TopThread::comm_bytes(&t.comm);
        e.cpu_us = e.cpu_us.saturating_add(cpu_u32);
        e.running = e.running.saturating_add(u32::from(slot == STATE_RUNNING));
        let sched_unchanged = prev.is_some_and(|p| {
            t.state == 'S'
                && p.state == 'S'
                && t.ticks == p.ticks
                && t.run_ns == p.run_ns
                && t.run_delay_ns == p.run_delay_ns
        });
        let zero_sched_streak = if sched_unchanged {
            prev.map_or(0, |p| p.zero_sched_streak.saturating_add(1))
        } else {
            0
        };
        let idle_ticks = if sched_unchanged {
            prev.map_or(0, |p| p.idle_ticks.saturating_add(1))
        } else {
            0
        };
        // FD 保持数が上限に達しているときだけ長期アイドル conn の FD を解放する (T47.0: 余裕があるときの毎秒 openat/close を防ぐ)
        if role == ROLE_CONN
            && idle_ticks >= IDLE_FD_RELEASE_TICKS
            && self.files.open_fds() >= self.files.cap()
        {
            self.files.release_tid(t.tid);
        }
        PrevTask {
            ticks: t.ticks,
            utime: t.utime,
            state: t.state,
            syscall: t.syscall,
            run_delay_ns: t.run_delay_ns,
            run_ns: t.run_ns,
            role,
            zero_sched_streak,
            idle_ticks,
        }
    }

    /// 溜めた標本を取り出して 0 に戻す (5 秒の窓へ)。
    ///
    /// 返すのは (役割ごと, CPU の多い順の上位 [`TOP_THREADS`] 本, 役割ごとの
    /// 走れずに待った時間 (`schedstat` が読めなければ `None`), `conn` 役の CPU の振り分け (T39.11))。
    pub(super) fn take(
        &mut self,
    ) -> (
        Threads,
        [TopThread; TOP_THREADS],
        Option<[u32; ROLES.len()]>,
        ConnSplit,
    ) {
        // **何もしなかったスレッドは残さない** (暇なとき 140 本のうち 8 本を
        // 「CPU 0 の役立たず」で埋めても読む人の助けにならない)
        let mut all: Vec<TopThread> = self
            .pending_top
            .drain()
            .map(|(_, t)| t)
            .filter(|t| t.cpu_us > 0 || t.running > 0)
            .collect();
        all.sort_unstable_by(|x, y| y.cpu_us.cmp(&x.cpu_us).then(x.tid.cmp(&y.tid)));
        let mut top = [TopThread::default(); TOP_THREADS];
        for (o, t) in top.iter_mut().zip(all.iter()) {
            *o = *t;
        }
        // ns で積んであるので、**ここで 1 度だけ** us に落とす
        let raw_delay = std::mem::take(&mut self.pending_run_delay);
        let mut run_delay = [0u32; ROLES.len()];
        for (o, v) in run_delay.iter_mut().zip(raw_delay.iter()) {
            *o = super::sample::sat_u32(*v / 1_000);
        }
        let run_delay = self.schedstat_readable.then_some(run_delay);
        self.skipped_sched_in_window = false;
        (
            std::mem::take(&mut self.pending),
            top,
            run_delay,
            std::mem::take(&mut self.pending_split),
        )
    }
}

#[cfg(test)]
#[path = "sampler_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "sampler_opt_tests.rs"]
mod opt_tests;
