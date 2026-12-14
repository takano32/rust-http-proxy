//! カーネルの標本の**窓そのもの** (I/O は無い): 前の生の値との差 ([`diff`])、5 秒の環と
//! 1 分への畳み ([`State`] / [`push`] / [`Sample::downsample_iter`])、直近 5 分の値 ([`Health::of`])。
//! 源を読むのは `read`、JSON にするのは `json`。

use std::collections::VecDeque;

use super::{Health, Latest, RESOLUTIONS, SRC_CGROUP_CPU, SRC_NETSTAT, SRC_STATE_FILE, Sample};

#[derive(Default)]
pub(super) struct State {
    pub(super) rings: [VecDeque<Sample>; 2],
    /// 前回の生の値 (増分を出すため)。まだ 1 回も読んでいなければ `None`
    pub(super) last: Option<Latest>,
    /// **いちばん最初に読んだ生の値** (T15.0)。`/status` の `since_start` は
    /// 「いまの累計 − これ」で出す。起動直後のスナップショットに `nr_throttled` 915 が
    /// 乗っていたのは、累計が**このプロセスより前から**動いている親の階層の値だから
    pub(super) first: Option<Latest>,
}

impl State {
    pub(super) const fn new() -> State {
        State {
            rings: [VecDeque::new(), VecDeque::new()],
            last: None,
            first: None,
        }
    }

    /// 読んだ生の値 1 本から標本を 1 本作り、環へ足す (`sample` の鍵の内側の仕事)。
    pub(super) fn record(&mut self, now: Latest) {
        let sample = match self.last {
            Some(prev) => diff(&prev, &now),
            // 1 本目は増分が出せない (前が無い) ので、値だけ入れて増分は 0
            None => diff(&now, &now),
        };
        // 起動からの増分を出すための最初の 1 本 (T15.0)
        if self.first.is_none() {
            self.first = Some(now);
        }
        self.last = Some(now);
        push(self, sample);
    }
}

impl Sample {
    /// 窓の標本を 1 パスでひとつにまとめる (`Vec` への写しを避ける。T44.7)。
    ///
    /// 増分は足し合わせ、値と PSI は**最大** (平均に畳むと山が消える。見たいのはバーストのときの姿)。
    /// 空なら `None`。
    pub(super) fn downsample_iter<'a>(
        iter: impl IntoIterator<Item = &'a Sample>,
        t: u64,
    ) -> Option<Sample> {
        let mut out = Sample {
            t,
            ..Sample::default()
        };
        let mut dns_weighted = 0u64;
        let mut count = 0usize;
        for s in iter {
            count += 1;
            // 源が読めた標本が 1 つでもあれば、その列は数で出す
            out.avail |= s.avail;
            out.listen_overflows += s.listen_overflows;
            out.listen_drops += s.listen_drops;
            out.tcp_timeouts += s.tcp_timeouts;
            out.syn_retrans += s.syn_retrans;
            out.abort_on_timeout += s.abort_on_timeout;
            out.retrans_segs += s.retrans_segs;
            out.curr_estab = out.curr_estab.max(s.curr_estab);
            out.sockets_inuse = out.sockets_inuse.max(s.sockets_inuse);
            out.time_wait = out.time_wait.max(s.time_wait);
            out.sockets_alloc = out.sockets_alloc.max(s.sockets_alloc);
            out.sockets_mem = out.sockets_mem.max(s.sockets_mem);
            out.cpu_nr_throttled += s.cpu_nr_throttled;
            out.cpu_throttled_usec += s.cpu_throttled_usec;
            out.psi_cpu_some = out.psi_cpu_some.max(s.psi_cpu_some);
            out.psi_cpu_full = out.psi_cpu_full.max(s.psi_cpu_full);
            out.psi_mem_some = out.psi_mem_some.max(s.psi_mem_some);
            out.psi_mem_full = out.psi_mem_full.max(s.psi_mem_full);
            out.psi_io_some = out.psi_io_some.max(s.psi_io_some);
            out.psi_io_full = out.psi_io_full.max(s.psi_io_full);
            out.dns_misses += s.dns_misses;
            dns_weighted += s.dns_miss_ms * s.dns_misses;
            out.state_file_errors += s.state_file_errors;
            // 増分なので足し合わせ (T15.0)
            out.cpu_nr_periods += s.cpu_nr_periods;
            // 同じく増分 (T16.0)
            out.cpu_user_usec += s.cpu_user_usec;
            out.cpu_system_usec += s.cpu_system_usec;
        }
        if count == 0 {
            return None;
        }
        // ミスの回数で重みを付けた平均 (窓ごとの「1 回の値段」を薄めない)。
        // ミスが 1 回も無い窓は `checked_div` が `None` を返すので 0
        out.dns_miss_ms = dns_weighted.checked_div(out.dns_misses).unwrap_or(0);
        Some(out)
    }

    #[cfg(test)]
    pub(super) fn downsample(window: &[Sample], t: u64) -> Sample {
        Self::downsample_iter(window, t).unwrap_or(Sample {
            t,
            ..Sample::default()
        })
    }
}

impl Health {
    /// 直近 5 分 (いちばん新しい標本から 300 秒ぶん) の値を 5 秒の環から出す
    /// ([`super::health`] の本体。環と最初の生の値を与えれば試験から直に呼べる)。
    pub(super) fn of(ring: &VecDeque<Sample>, first: Option<&Latest>) -> Health {
        let Some(newest) = ring.back().map(|s| s.t) else {
            return Health::default();
        };
        let since = newest.saturating_sub(300);
        let recent = ring.iter().filter(|s| s.t >= since);
        let mut h = Health {
            // 起動して最初に読んだ標本からの秒 (T15.0)。窓が 5 分ぶん溜まったかの物差し
            sampled_secs: first.map(|f| newest.saturating_sub(f.at)),
            ..Health::default()
        };
        for s in recent {
            if s.has(SRC_NETSTAT) {
                h.listen_overflows_5m =
                    Some(h.listen_overflows_5m.unwrap_or(0) + s.listen_overflows);
            }
            if s.has(SRC_STATE_FILE) {
                h.state_file_errors_5m =
                    Some(h.state_file_errors_5m.unwrap_or(0) + s.state_file_errors);
            }
            // 絞られた期間と過ぎた期間の増分 (T15.0)。割合は読む側が割る
            if s.has(SRC_CGROUP_CPU) {
                let (throttled, periods) = h.cpu_throttled_5m.unwrap_or((0, 0));
                h.cpu_throttled_5m =
                    Some((throttled + s.cpu_nr_throttled, periods + s.cpu_nr_periods));
            }
            // いちばん新しい「ミスのあった窓」の値 (古い順に見るので最後の 1 つが残る)
            if s.dns_misses > 0 {
                h.dns_miss_ms = Some(s.dns_miss_ms);
            }
        }
        h
    }
}

/// 前の生の値との差から 1 標本を作る (累計は増分、値はそのまま)。
///
/// カウンタが減っていたら (カーネルの折り返し・`/proc` の入れ替え) 0 にする。
pub(super) fn diff(prev: &Latest, now: &Latest) -> Sample {
    let d = |a: u64, b: u64| a.saturating_sub(b);
    let misses = d(now.dns_misses, prev.dns_misses);
    Sample {
        t: now.at,
        avail: now.avail,
        listen_overflows: d(now.listen_overflows, prev.listen_overflows),
        listen_drops: d(now.listen_drops, prev.listen_drops),
        tcp_timeouts: d(now.tcp_timeouts, prev.tcp_timeouts),
        syn_retrans: d(now.syn_retrans, prev.syn_retrans),
        abort_on_timeout: d(now.abort_on_timeout, prev.abort_on_timeout),
        retrans_segs: d(now.retrans_segs, prev.retrans_segs),
        curr_estab: now.curr_estab,
        sockets_inuse: now.sockets_inuse,
        time_wait: now.time_wait,
        sockets_alloc: now.sockets_alloc,
        sockets_mem: now.sockets_mem,
        cpu_nr_throttled: d(now.cpu_nr_throttled, prev.cpu_nr_throttled),
        cpu_throttled_usec: d(now.cpu_throttled_usec, prev.cpu_throttled_usec),
        cpu_nr_periods: d(now.cpu_nr_periods, prev.cpu_nr_periods),
        cpu_user_usec: d(now.cpu_user_usec, prev.cpu_user_usec),
        cpu_system_usec: d(now.cpu_system_usec, prev.cpu_system_usec),
        psi_cpu_some: now.psi_cpu_some,
        psi_cpu_full: now.psi_cpu_full,
        psi_mem_some: now.psi_mem_some,
        psi_mem_full: now.psi_mem_full,
        psi_io_some: now.psi_io_some,
        psi_io_full: now.psi_io_full,
        dns_misses: misses,
        // ミスのあった窓だけ「1 回の ms」が出る (0 回の窓は `checked_div` が `None`)
        dns_miss_ms: d(now.dns_us_sum, prev.dns_us_sum)
            .checked_div(misses)
            .map_or(0, |us| (us + 500) / 1000),
        state_file_errors: d(now.state_file_errors, prev.state_file_errors),
    }
}

/// 5 秒の環へ 1 本足し、1 分の窓が閉じていればそれも作る (`crate::history` と同じ形)。
pub(super) fn push(st: &mut State, s: Sample) {
    append(&mut st.rings[0], s, RESOLUTIONS[0].1);
    let step = RESOLUTIONS[1].0;
    let window_start = (s.t / step) * step;
    let Some(prev) = window_start.checked_sub(step) else {
        return;
    };
    if st.rings[1].back().is_some_and(|m| m.t >= prev) {
        return;
    }
    // 後ろから境界を探し、`Vec` へ写さず 1 パスで畳む (T44.7)
    let start = st.rings[0]
        .iter()
        .rposition(|w| w.t < prev)
        .map_or(0, |idx| idx + 1);
    if let Some(agg) = Sample::downsample_iter(
        st.rings[0]
            .iter()
            .skip(start)
            .take_while(|w| w.t < window_start)
            .filter(|w| w.t >= prev),
        prev,
    ) {
        append(&mut st.rings[1], agg, RESOLUTIONS[1].1);
    }
}

fn append(ring: &mut VecDeque<Sample>, s: Sample, cap: usize) {
    if ring.len() >= cap {
        ring.pop_front();
    }
    ring.push_back(s);
}

#[cfg(test)]
mod tests {
    use super::super::{SRC_PSI_CPU, SRC_SNMP, SRC_SOCKSTAT};
    use super::*;

    fn raw(t: u64, overflows: u64, misses: u64) -> Latest {
        Latest {
            at: t,
            avail: SRC_NETSTAT
                | SRC_SNMP
                | SRC_SOCKSTAT
                | SRC_CGROUP_CPU
                | SRC_PSI_CPU
                | SRC_STATE_FILE,
            listen_overflows: overflows,
            cpu_nr_periods: 8_000 + t,
            cpu_nr_throttled: 900 + t / 2,
            dns_misses: misses,
            dns_us_sum: misses * 12_600,
            state_file_errors: 1,
            ..Latest::default()
        }
    }

    /// 生の値を順に受けると、1 本目は基準 (増分 0) になり、2 本目から増分が出る。
    /// `first` は最初の 1 本のまま、`last` は最新。
    #[test]
    fn the_state_takes_the_first_raw_value_as_the_baseline_for_deltas() {
        let mut st = State::new();
        st.record(raw(1_000_000, 100, 10));
        assert_eq!(st.rings[0].len(), 1);
        assert_eq!(st.rings[0][0].listen_overflows, 0, "1 本目は増分が出せない");
        assert_eq!(st.first.map(|f| f.at), Some(1_000_000));
        st.record(raw(1_000_005, 103, 12));
        st.record(raw(1_000_010, 103, 12));
        assert_eq!(st.rings[0].len(), 3);
        assert_eq!(st.rings[0][1].listen_overflows, 3);
        assert_eq!(st.rings[0][1].dns_misses, 2);
        assert_eq!(st.rings[0][1].dns_miss_ms, 13, "12.6 ms は 13 に丸まる");
        assert_eq!(st.rings[0][2].listen_overflows, 0);
        assert_eq!(
            st.first.map(|f| f.at),
            Some(1_000_000),
            "最初の 1 本は動かない"
        );
        assert_eq!(st.last.map(|l| l.at), Some(1_000_010));
    }

    /// 直近 5 分は「いちばん新しい標本から 300 秒」の標本だけを足し、ミスの ms はその中のいちばん新しい
    /// 「ミスのあった窓」の値。読めない源の欄は `None`、環が空なら全部 `None`。
    #[test]
    fn health_of_sums_only_the_last_five_minutes() {
        assert_eq!(Health::of(&VecDeque::new(), None), Health::default());
        let mut ring = VecDeque::new();
        // 0〜400 秒を 5 秒刻み: 300 秒より前の溢れ (1 本 7) は窓に入らない
        for i in 0..=80u64 {
            let t = 1_000_000 + i * 5;
            let mut s = diff(
                &raw(t - 5, 0, 0),
                &raw(t, if t < 1_000_100 { 7 } else { 1 }, 0),
            );
            s.cpu_nr_periods = 1;
            s.cpu_nr_throttled = u64::from(i % 2 == 0);
            if i == 10 || i == 70 {
                s.dns_misses = 1;
                s.dns_miss_ms = i;
            }
            ring.push_back(s);
        }
        let first = raw(1_000_000 - 95, 0, 0);
        let h = Health::of(&ring, Some(&first));
        // 新しい方の 61 本 (t = 1,000,100 〜 1,000,400) が窓に入る
        assert_eq!(h.listen_overflows_5m, Some(61));
        assert_eq!(h.state_file_errors_5m, Some(0));
        assert_eq!(h.cpu_throttled_5m, Some((31, 61)));
        assert_eq!(h.dns_miss_ms, Some(70), "窓の中でいちばん新しいミスの窓");
        assert_eq!(h.sampled_secs, Some(495), "最初の生の値からの秒");
        // 源が読めていない標本は欄を `None` のままにする
        let mut dark = ring.clone();
        for s in dark.iter_mut() {
            s.avail = 0;
        }
        let h = Health::of(&dark, None);
        assert_eq!(
            (
                h.listen_overflows_5m,
                h.state_file_errors_5m,
                h.cpu_throttled_5m,
                h.sampled_secs
            ),
            (None, None, None, None)
        );
    }

    /// T44.7: 1 分の窓への畳みは `Vec` を確保せず 1 パスで行い、増分の和・ゲージ最大・重み付き平均を保つ。
    #[test]
    fn push_rolls_minute_window_in_single_pass() {
        let mut st = State::new();
        // t = 600..655 (1 分窓 [600, 660)) に 2 本、t = 660 で窓を閉じる
        let mut a = Sample {
            t: 605,
            avail: SRC_NETSTAT | SRC_CGROUP_CPU,
            listen_overflows: 2,
            curr_estab: 10,
            psi_cpu_some: 12.5,
            dns_misses: 1,
            dns_miss_ms: 10,
            cpu_nr_throttled: 3,
            cpu_nr_periods: 50,
            ..Sample::default()
        };
        let b = Sample {
            t: 655,
            avail: SRC_PSI_CPU,
            listen_overflows: 5,
            curr_estab: 25,
            psi_cpu_some: 30.0,
            dns_misses: 3,
            dns_miss_ms: 30,
            cpu_nr_throttled: 1,
            cpu_nr_periods: 50,
            ..Sample::default()
        };
        push(&mut st, a);
        push(&mut st, b);
        assert!(st.rings[1].is_empty(), "まだ 660 に届いていない");
        a.t = 660;
        push(&mut st, a);
        assert_eq!(st.rings[1].len(), 1);
        let rolled = st.rings[1][0];
        assert_eq!(rolled.t, 600);
        assert_eq!(rolled.avail, SRC_NETSTAT | SRC_CGROUP_CPU | SRC_PSI_CPU);
        assert_eq!(rolled.listen_overflows, 7);
        assert_eq!(rolled.curr_estab, 25);
        assert_eq!(rolled.psi_cpu_some, 30.0);
        assert_eq!(rolled.dns_misses, 4);
        assert_eq!(rolled.dns_miss_ms, 25, "(10*1 + 30*3) / 4 = 25");
        assert_eq!((rolled.cpu_nr_throttled, rolled.cpu_nr_periods), (4, 100));
    }
}
