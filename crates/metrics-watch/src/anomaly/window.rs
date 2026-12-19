//! 異常検知の窓集計 (`CpuWindow`・DNS ミス内訳窓) と純粋閾値関数 (T49.4)。

use std::collections::VecDeque;

use crate::history::History;
use crate::history::summary::{self, Params, Summary};

use super::*;

/// [`Detector`](super::detector::Detector) が覚えておく CPU の 1 点 (5 分の増分を出すため。T15.0)。
#[derive(Clone, Copy, Debug, Default)]
struct CpuPoint {
    t: u64,
    throttled: u64,
    periods: u64,
    used_us: u64,
}

/// 5 分間の DNS ミス内訳 (`cold` / `expired`) の 1 点 (T46.13)。
#[derive(Clone, Copy, Debug, Default)]
struct DnsKindPoint {
    t: u64,
    cold: u64,
    expired: u64,
}

/// 5 分の窓ぶんの CPU の増分 (いちばん古い点と今の点の差)。
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct CpuWindow {
    /// 窓の秒 (点が 1 つしか無ければ 0)
    pub(super) secs: u64,
    /// **5 分ぶん溜まったか** ([`cpu_window_is_full`]。窓の両端の差ではなく、
    /// いちばん最初に読めた標本からの経過で見る)
    pub(super) full: bool,
    pub(super) throttled: u64,
    pub(super) periods: u64,
    pub(super) used_us: u64,
    /// `cpu.max` の quota ÷ period (0 = 無制限か読めない)
    pub(super) quota_cores: f64,
    pub(super) top_tid: u32,
    pub(super) top_role: u8,
}

impl CpuWindow {
    /// 絞られた期間の割合 (0.0〜1.0)。期間が 1 つも過ぎていなければ `None`。
    pub(super) fn ratio(&self) -> Option<f64> {
        (self.periods > 0).then(|| self.throttled as f64 / self.periods as f64)
    }

    /// この窓で使った CPU のコア数 (1.0 = 1 コアを丸ごと)。
    pub(super) fn cores(&self) -> f64 {
        if self.secs == 0 {
            0.0
        } else {
            self.used_us as f64 / (self.secs as f64 * 1e6)
        }
    }

    /// 上位スレッドの「tid と役割」(標本が無ければ空文字列)。
    pub(super) fn top(&self) -> String {
        if self.top_tid == 0 {
            return String::new();
        }
        let role = crate::profile::ROLES
            .get(self.top_role as usize)
            .copied()
            .unwrap_or("other");
        format!(", tid {} {}", self.top_tid, role)
    }
}

/// 直近 [`WINDOW_SECS`] 秒ぶんの CPU 増分を追う窓 (T15.0 / T49.4)。
#[derive(Debug, Default)]
pub(super) struct CpuTracker {
    /// 直近 5 分ぶんの CPU の累計 (T15.0)。61 点しか持たない
    hist: VecDeque<CpuPoint>,
    /// **いちばん最初に読めた** cgroup の標本の時刻 (T15.0)。
    /// 「窓が 5 分ぶん溜まったか」([`cpu_window_is_full`]) の起点
    since: Option<u64>,
}

impl CpuTracker {
    /// 直近 [`WINDOW_SECS`] 秒ぶんの CPU の増分 (T15.0)。
    ///
    /// 累計そのものは**このプロセスより前から**動いている (自分の階層に cpu
    /// コントローラが無ければ親の値を読む) ので、生の値では何も言えない。
    /// 覚えておくのは 5 分ぶん = 61 点だけ。
    pub(super) fn push(&mut self, c: Counters) -> CpuWindow {
        // 読めない標本 (cgroup v1 / Linux 以外 / 上限なし) は窓に入れない。0 を混ぜると
        // 「読めるようになった瞬間」に**累計そのもの** (親の階層の値) が増分に化ける
        if c.cpu_nr_periods == 0 {
            return CpuWindow::default();
        }
        let since = *self.since.get_or_insert(c.t);
        self.hist.push_back(CpuPoint {
            t: c.t,
            throttled: c.cpu_nr_throttled,
            periods: c.cpu_nr_periods,
            used_us: c.cpu_used_us,
        });
        while self.hist.len() > 2
            && self
                .hist
                .front()
                .is_some_and(|p| c.t.saturating_sub(p.t) > WINDOW_SECS)
        {
            self.hist.pop_front();
        }
        let (Some(first), Some(last)) = (self.hist.front(), self.hist.back()) else {
            return CpuWindow::default();
        };
        CpuWindow {
            secs: last.t.saturating_sub(first.t),
            full: cpu_window_is_full(c.t.saturating_sub(since)),
            throttled: last.throttled.saturating_sub(first.throttled),
            periods: last.periods.saturating_sub(first.periods),
            used_us: last.used_us.saturating_sub(first.used_us),
            quota_cores: c.cpu_quota_cores,
            top_tid: c.cpu_top_tid,
            top_role: c.cpu_top_role,
        }
    }
}

/// 直近 [`WINDOW_SECS`] 秒の DNS `cold` / `expired` ミス増分を追う窓 (T46.13 / T49.4)。
#[derive(Debug, Default)]
pub(super) struct DnsKindTracker {
    hist: VecDeque<DnsKindPoint>,
}

impl DnsKindTracker {
    pub(super) fn push(&mut self, c: Counters) -> (u64, u64) {
        self.hist.push_back(DnsKindPoint {
            t: c.t,
            cold: c.dns_cold_misses,
            expired: c.dns_expired_misses,
        });
        while self.hist.len() > 2
            && self
                .hist
                .front()
                .is_some_and(|p| c.t.saturating_sub(p.t) > WINDOW_SECS)
        {
            self.hist.pop_front();
        }
        let (Some(first), Some(last)) = (self.hist.front(), self.hist.back()) else {
            return (0, 0);
        };
        (
            last.cold.saturating_sub(first.cold),
            last.expired.saturating_sub(first.expired),
        )
    }
}

/// 直近 `secs` 秒を畳む (T14.24 の関数をそのまま使う。5 秒の標本のリングは
/// 6 時間ぶん = 4,320 本 (T14.32) だが、足し込むのは `secs` に入る標本だけ)。
pub(super) fn fold(h: &History, now: u64, secs: u64) -> Summary {
    summary::of(
        h,
        &Params {
            since: now.saturating_sub(secs),
            until: now,
            res: Some(5),
            // バーストを外すのは「平常時どうしを比べる」ための切り方 (T14.0)。
            // ここは**バーストそのものを見つける**のが仕事なので外さない
            normal_hours_only: false,
        },
    )
}

/// `dns_slow` の閾 (ms): [`DNS_MISS_MS`] と canary の基準線の [`DNS_CANARY_RATIO`] 倍の
/// 大きい方 (T17.1)。基準線が無ければ [`DNS_MISS_MS`]。
pub(super) fn dns_miss_limit(canary_p50_ms: Option<u64>) -> f64 {
    match canary_p50_ms {
        Some(b) => DNS_MISS_MS.max(DNS_CANARY_RATIO * b as f64),
        None => DNS_MISS_MS,
    }
}

/// `connect_p95` の遅さの判定 (T39.3): 基準値が底 ([`CONNECT_FLOOR_MS`] 以下) なら
/// [`CONNECT_FLOOR_DELTA_MS`] 以上上回ったとき、底でなければ [`CONNECT_RATIO`] 倍以上のとき。
///
/// 50 ms 以上と 20 本以上は呼ぶ側が見る。説明の文面 ([`super::text`]) も同じ分かれ目で倍率か差かを書く。
pub(super) fn connect_is_slow(p95: f64, p95_ref: f64) -> bool {
    if connect_base_is_floor(p95_ref) {
        p95 - p95_ref >= CONNECT_FLOOR_DELTA_MS
    } else {
        p95 >= CONNECT_RATIO * p95_ref
    }
}

/// 基準値の p95 が底 (分位点の細かさの下限) に張りついているか (T39.3)。
pub(super) fn connect_base_is_floor(p95_ref: f64) -> bool {
    p95_ref <= CONNECT_FLOOR_MS
}
