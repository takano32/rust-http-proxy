//! `Sampler` の状態型・前回スレッド情報・`conn_split` 計算ヘルパ (T49.24)。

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

    pub(crate) fn from_u8(v: u8) -> SamplerState {
        match v {
            2 => SamplerState::On,
            1 => SamplerState::Partial,
            _ => SamplerState::Off,
        }
    }
}

/// [`super::Sampler`] が覚えておく、スレッド 1 本の前回の標本。
#[derive(Debug, Clone, Copy)]
pub(super) struct PrevTask {
    /// utime + stime (clock tick)
    pub(super) ticks: u64,
    /// utime (clock tick。T16.0)
    pub(super) utime: u64,
    /// `stat` の状態
    pub(super) state: char,
    /// `syscall` の番号 (読めなければ `None`)
    pub(super) syscall: Option<i64>,
    /// `schedstat` の走れずに待った ns (読めなければ `None`)
    pub(super) run_delay_ns: Option<u64>,
    /// `schedstat` の CPU の上で走った ns (読めなければ `None`。T41.2)
    pub(super) run_ns: Option<u64>,
    /// 役割 ([`super::role_of`])。全スレッドを読まない秒に前回の状態を積むのに使う (T32.37)
    pub(super) role: usize,
    /// `state == 'S'` かつ `schedstat` の走った ns / 待ち ns が連続で増分 0 の回数 (T46.24)
    pub(super) zero_sched_streak: u8,
    /// `state == 'S'` かつ CPU 増分 0 が続いた回数 (長期アイドルワーカー FD 解放用。T46.10)
    pub(super) idle_ticks: u16,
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
