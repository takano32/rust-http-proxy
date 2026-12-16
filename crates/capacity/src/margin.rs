//! 「これだけは空けておく」安全マージンを動的に決めるコントローラ。
//!
//! 固定の割合や絶対量ではなく、観測から決める:
//!
//! - **変動幅**: 他プロセスの使用量 (全体の使用量 − 自分の保持分) が直近の窓の中で
//!   1 プローブ間にどれだけ動いたかの最大値 × 2。次のプローブまでに他者が伸びても
//!   吸収できる量
//! - **床**: カーネルや FS が健全に動くための最低限 (呼び出し側が渡す)
//! - **活性キャッシュ**: 他者が実際に使っているページキャッシュなど、奪うと性能が落ちる量
//! - **バックオフ**: 圧迫 (PSI / ENOSPC) を観測したら倍々に増やし、平穏が続けば徐々に減らす
//!
//! マージン = これらの最大値 (と手動の最低値)。

use std::collections::VecDeque;

/// 変動幅を見る窓の長さ (秒)。実経過秒数で評価するため、プローブ間隔が変わっても窓の長さは一定 (T45.46)。
const WINDOW_SECS: u64 = 60;
/// 同じ時刻の連続観測でも履歴が無限に伸びないようにする上限件数。
const MAX_HISTORY: usize = 128;
/// 変動幅に掛ける安全係数。
const VOLATILITY_FACTOR: u64 = 2;
/// 平穏がこの秒数続くごとにバックオフを減衰させる。
const DECAY_SECS: u64 = 30;
/// 圧迫の連続観測でバックオフを再び倍にするまでの最短間隔 (秒)。
/// PSI の avg10 は 10 秒平均なので、1 回の圧迫で毎秒倍々にならないようにする。
const ESCALATE_SECS: u64 = 10;
/// バックオフの上限 (全体の 1/2)。ゼロまで縮退させない。
const BACKOFF_CAP_DIVISOR: u64 = 2;

#[derive(Debug, Clone)]
pub struct Margin {
    /// `(観測時刻 epoch 秒, 他者の使用量)` の履歴。最低 2 標本を残し、窓外の古い標本を捨てる (T45.46)。
    history: VecDeque<(u64, u64)>,
    backoff: u64,
    /// 直近の圧迫または減衰の時刻 (epoch 秒)。平穏が [`DECAY_SECS`] 続くごとに減衰する。
    calm_since: Option<u64>,
    /// 最後にバックオフを倍増 (または初回設定) した時刻 (epoch 秒)。
    last_escalation: Option<u64>,
    manual_floor: u64,
}

impl Margin {
    /// 動的マージンを作る。窓・減衰・エスカレーションはすべて実経過秒数で判定する (T45.46)。
    pub fn new(manual_floor: u64) -> Self {
        Self {
            history: VecDeque::with_capacity(16),
            backoff: 0,
            calm_since: None,
            last_escalation: None,
            manual_floor,
        }
    }

    /// 互換コンストラクタ。プローブ間隔は可変になったため、経過秒数ベースで評価する (T45.46)。
    pub fn with_interval(manual_floor: u64, _interval_secs: u64) -> Self {
        Self::new(manual_floor)
    }

    /// 他者の使用量を 1 サンプル記録する (`now` は観測時の epoch 秒)。
    pub fn observe(&mut self, others_used: u64, now: u64) {
        self.history.push_back((now, others_used));
        while self.history.len() > 2
            && self
                .history
                .front()
                .is_some_and(|&(t, _)| now.saturating_sub(t) >= WINDOW_SECS)
        {
            self.history.pop_front();
        }
        while self.history.len() > MAX_HISTORY {
            self.history.pop_front();
        }
    }

    /// 窓の中で隣り合うサンプル間の差の最大値。
    pub(crate) fn volatility(&self) -> u64 {
        self.history
            .iter()
            .zip(self.history.iter().skip(1))
            .map(|((_, a), (_, b))| a.abs_diff(*b))
            .max()
            .unwrap_or(0)
    }

    /// いまの後退の幅 (試験から読む。T34.81 の cache の試験が使うので `pub` のまま)。
    pub fn backoff(&self) -> u64 {
        self.backoff
    }

    /// 圧迫を観測した。`initial` は最初のバックオフ量 (例: 全体の 5%)。
    /// 倍にするのは [`ESCALATE_SECS`] 秒に 1 度まで、上限は全体の半分。
    pub fn on_pressure(&mut self, initial: u64, total: u64, now: u64) {
        self.calm_since = Some(now);
        if self.backoff > 0
            && self
                .last_escalation
                .is_some_and(|t| now.saturating_sub(t) < ESCALATE_SECS)
        {
            return;
        }
        self.last_escalation = Some(now);
        self.backoff = self
            .backoff
            .saturating_mul(2)
            .max(initial)
            .min(total / BACKOFF_CAP_DIVISOR);
    }

    /// 圧迫のないプローブが 1 回あった。実経過時間が [`DECAY_SECS`] 続くごとにバックオフを減衰させる。
    pub fn on_calm(&mut self, now: u64) {
        if self.backoff == 0 {
            self.calm_since = None;
            return;
        }
        let start = *self.calm_since.get_or_insert(now);
        let elapsed = now.saturating_sub(start);
        if elapsed >= DECAY_SECS {
            let steps = (elapsed / DECAY_SECS).min(64);
            for _ in 0..steps {
                self.backoff = self.backoff * 3 / 4;
            }
            if self.backoff == 0 {
                self.calm_since = None;
            } else {
                self.calm_since = Some(start.saturating_add(steps.saturating_mul(DECAY_SECS)));
            }
        }
    }

    /// 現在のマージン (バイト)。
    pub fn keep_free(&self, floor: u64, hot: u64) -> u64 {
        self.manual_floor
            .max(floor)
            .max(hot)
            .max(self.volatility().saturating_mul(VOLATILITY_FACTOR))
            .max(self.backoff)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;

    #[test]
    fn volatility_tracks_largest_step_in_window() {
        let mut m = Margin::new(0);
        assert_eq!(m.keep_free(0, 0), 0);
        let mut t = 1_000;
        for v in [100, 120, 90, 300, 310] {
            m.observe(v * MIB, t);
            t += 1;
        }
        assert_eq!(m.volatility(), 210 * MIB);
        assert_eq!(m.keep_free(0, 0), 420 * MIB);
        // 窓から溢れれば忘れる
        for _ in 0..WINDOW_SECS {
            m.observe(310 * MIB, t);
            t += 1;
        }
        assert_eq!(m.volatility(), 0);
    }

    #[test]
    fn floors_and_hot_cache_win_when_larger() {
        let mut m = Margin::new(50 * MIB);
        m.observe(0, 1_000);
        m.observe(10 * MIB, 1_001);
        assert_eq!(m.keep_free(30 * MIB, 0), 50 * MIB, "manual floor");
        assert_eq!(m.keep_free(80 * MIB, 0), 80 * MIB, "kernel floor");
        assert_eq!(m.keep_free(0, 200 * MIB), 200 * MIB, "hot cache");
    }

    #[test]
    fn backoff_escalates_once_per_episode_and_decays_when_calm() {
        let mut m = Margin::new(0);
        let mut t = 1_000;
        m.on_pressure(100 * MIB, 1000 * MIB, t);
        assert_eq!(m.backoff(), 100 * MIB);
        // 圧迫が続いても ESCALATE_SECS 未満では倍にならない
        for _ in 0..5 {
            t += 1;
            m.on_pressure(100 * MIB, 1000 * MIB, t);
        }
        assert_eq!(m.backoff(), 100 * MIB);
        for _ in 0..ESCALATE_SECS {
            t += 1;
            m.on_pressure(100 * MIB, 1000 * MIB, t);
        }
        assert_eq!(m.backoff(), 200 * MIB);
        for _ in 0..(ESCALATE_SECS * 10) {
            t += 1;
            m.on_pressure(100 * MIB, 1000 * MIB, t);
        }
        assert_eq!(m.backoff(), 500 * MIB, "capped at half of total");
        for _ in 0..DECAY_SECS {
            t += 1;
            m.on_calm(t);
        }
        assert_eq!(m.backoff(), 375 * MIB);
        assert_eq!(m.keep_free(0, 0), 375 * MIB);
    }

    /// プローブ間隔が 5 秒から 30 秒へ変わっても、窓・減衰・エスカレーションは実経過秒数で動く (T45.46)。
    #[test]
    fn variable_probe_interval_preserves_wall_clock_timing() {
        let mut m = Margin::with_interval(0, 5);
        // 5 秒間隔で変動を記録し、その後 30 秒間隔に切り替わっても 60 秒で窓から抜ける
        m.observe(0, 1_000);
        m.observe(100 * MIB, 1_005);
        assert_eq!(m.volatility(), 100 * MIB);
        m.observe(100 * MIB, 1_035);
        assert_eq!(m.volatility(), 100 * MIB, "35 秒時点ではまだ窓内");
        m.observe(100 * MIB, 1_065);
        assert_eq!(m.volatility(), 0, "65 秒時点で最初の段差が窓外へ抜ける");

        // エスカレーション: 5 秒後は倍にならず、10 秒後に倍になる
        m.on_pressure(100 * MIB, 1000 * MIB, 2_000);
        assert_eq!(m.backoff(), 100 * MIB);
        m.on_pressure(100 * MIB, 1000 * MIB, 2_005);
        assert_eq!(m.backoff(), 100 * MIB);
        m.on_pressure(100 * MIB, 1000 * MIB, 2_010);
        assert_eq!(m.backoff(), 200 * MIB);

        // 減衰: 30 秒間隔の 1 回で 3/4 に減衰し、さらに 60 秒飛べば 2 段減衰する
        m.on_calm(2_040);
        assert_eq!(m.backoff(), 150 * MIB);
        m.on_calm(2_100);
        assert_eq!(m.backoff(), 150 * MIB * 3 / 4 * 3 / 4);

        // 窓より長い間隔でも最新 2 標本は保持する
        let mut slow = Margin::new(0);
        slow.observe(0, 10_000);
        slow.observe(50 * MIB, 13_600);
        assert_eq!(slow.volatility(), 50 * MIB);
        slow.observe(50 * MIB, 17_200);
        assert_eq!(slow.volatility(), 0);
    }
}
