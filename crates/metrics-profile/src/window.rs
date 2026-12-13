//! 時系列の窓そのもの — 記録の間隔と解像度、1 区間ぶんの応答時間 ([`Window`])。
//!
//! **ここに置いてあるのは層の都合**: 段階の窓 ([`crate::profile`]) と転送の窓
//! (`proxy_metrics_window::transfer`) が同じものを使い、それらを抱える `proxy_metrics_window::history` は
//! 1 つ上の層に居る (T14.55 でクレートを割ったときに切り出した)。
//! 元の場所は `history` なので、そちらから今までの名前で引ける。

use std::fmt::Write as _;
use std::time::Duration;

use crate::rrd::{Dec, Enc};

/// 記録の間隔。
pub const INTERVAL: Duration = Duration::from_secs(5);

/// **メモリ上の** 5 秒のリングが残す本数 (5 秒 × 4,320 = **6 時間**。T14.32)。
///
/// 1 時間 (720 本) だったのを 6 時間にしたのは、バーストが数時間続く (T14.0 の 09-11 は
/// 17〜23 時) のに 5 秒の解像度が 1 時間しか無く、翌朝には 60 秒に畳んだ鈍った山
/// (`active_max` は最大で残るが p95 は足し合わせで丸くなる) しか読めなかったため。
///
/// **伸ばしたのはメモリだけ**: `.rrd` に書くのは今までどおり最新 720 本
/// ([`crate::rrd::Layout`] の `history_fine` は 720 固定) で、読み戻した 720 本は
/// このリングの末尾に入る。`history::Sample` 504 B × 4,320 = **2.08 MiB** (満杯のとき)。
pub const CAPACITY: usize = 4320;

/// 解像度 (秒) と**`.rrd` に書く本数**。
///
/// メモリ上の 5 秒のリングだけは [`CAPACITY`] (6 時間) まで伸びる (T14.32) ので、
/// ここの 720 が効くのは **`.rrd` の領域**・**閉じた接続と転送の窓**
/// (`history::ClosedWindows` / `proxy_metrics_window::transfer::TransferWindows`)・
/// **`?res=` を書かないときの解像度の自動選択の閾** (1 時間までは 5 秒。`history::summary::Params`)
/// の 3 つ。メモリ上の本数が要るところは `history::History::capacity` を使うこと。
pub const RESOLUTIONS: [(u64, usize); 3] = [(5, 720), (60, 1440), (3600, 720)];

/// `/history?res=5` が `n=` を書かないときに返す本数 (T14.32)。
///
/// リングは 6 時間ぶん持つが、**既定の応答の大きさは今までどおり 1 時間ぶん**にする
/// (ダッシュボードも `/snapshot` も `scripts/` も既定で読むため)。遡りたいときだけ
/// `?res=5&n=4320` と書く。
pub const DEFAULT_N: usize = RESOLUTIONS[0].1;

/// 履歴の窓ごとの応答時間ヒストグラムの区間 (ms)。**12 段** (T12.4)。
///
/// ホスト別の [`crate::metrics::LATENCY_BOUNDS_MS`] (24 段) より粗いのは、
/// こちらは 2,880 標本 × 2 系列ぶんファイルに載るため。分位点は区間内を補間し、
/// **その窓で観測した最大値で頭打ちにする** (件数が少ないとき区間の上端が出ないように)。
pub const WINDOW_BOUNDS_MS: [u64; 12] = [1, 2, 5, 10, 25, 50, 100, 250, 500, 1000, 2500, 5000];

/// `u64` を `u32` に飽和させる (T44.4)。
#[inline]
fn sat_u32(v: u64) -> u32 {
    v.min(u32::MAX as u64) as u32
}

/// 「その区間の」応答時間 (件数・合計・最大・区間ごとの件数)。累計ではない。
///
/// 件数・最大 ms・区間ごとの件数は `u32` に縮めて常駐メモリを減らす (T44.4)。
/// 合計 (`ms_sum`) は長い期間を畳んでも溢れないよう `u64` のまま。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Window {
    pub count: u32,
    pub ms_sum: u64,
    pub ms_max: u32,
    pub buckets: [u32; WINDOW_BOUNDS_MS.len() + 1],
}

impl Window {
    pub fn observe(&mut self, ms: u64) {
        self.count = self.count.saturating_add(1);
        self.ms_sum = self.ms_sum.saturating_add(ms);
        self.ms_max = self.ms_max.max(sat_u32(ms));
        let idx = WINDOW_BOUNDS_MS
            .iter()
            .position(|&b| ms <= b)
            .unwrap_or(WINDOW_BOUNDS_MS.len());
        self.buckets[idx] = self.buckets[idx].saturating_add(1);
    }

    /// 粗い解像度へ畳むときは足し合わせる (区間の値なので平均でも最後の値でもない)。
    pub fn merge(&mut self, o: &Window) {
        self.count = self.count.saturating_add(o.count);
        self.ms_sum = self.ms_sum.saturating_add(o.ms_sum);
        self.ms_max = self.ms_max.max(o.ms_max);
        for (a, b) in self.buckets.iter_mut().zip(o.buckets.iter()) {
            *a = a.saturating_add(*b);
        }
    }

    pub fn avg_ms(&self) -> f64 {
        if self.count == 0 {
            0.0
        } else {
            self.ms_sum as f64 / self.count as f64
        }
    }

    /// 区間内を線形に補間した分位点 (ms)。最後の区間と、観測した最大値で頭打ち。
    pub fn quantile_ms(&self, q: f64) -> f64 {
        if self.count == 0 {
            return 0.0;
        }
        let rank = (q.clamp(0.0, 1.0) * self.count as f64).max(1.0);
        let mut seen = 0u64;
        for (i, &n) in self.buckets.iter().enumerate() {
            if n == 0 {
                continue;
            }
            let n = n as u64;
            if (seen + n) as f64 >= rank {
                let lo = if i == 0 {
                    0.0
                } else {
                    WINDOW_BOUNDS_MS[i - 1] as f64
                };
                let hi = if i < WINDOW_BOUNDS_MS.len() {
                    WINDOW_BOUNDS_MS[i] as f64
                } else {
                    (self.ms_max as f64).max(lo)
                };
                let frac = (rank - seen as f64) / n as f64;
                return (lo + (hi - lo) * frac).min(self.ms_max as f64);
            }
            seen += n;
        }
        self.ms_max as f64
    }

    /// **呼ぶのは 1 つ上の層の `history::Sample` だけ** (T14.55 でクレートを割るまでは
    /// 同じクレートの中の `fn` だった)。`.rrd` の互換のため 16 項目とも `u64` で書く (T44.4)。
    pub fn encode(&self, e: &mut Enc) {
        e.u64(self.count as u64)
            .u64(self.ms_sum)
            .u64(self.ms_max as u64);
        for b in self.buckets {
            e.u64(b as u64);
        }
    }

    /// **呼ぶのは 1 つ上の層の `history::Sample` だけ** (T14.55)。`.rrd` の 16 項目を `u64` で読み、
    /// `u32` の欄は飽和させて収める (T44.4)。
    pub fn decode(d: &mut Dec<'_>) -> Window {
        let mut w = Window {
            count: sat_u32(d.u64()),
            ms_sum: d.u64(),
            ms_max: sat_u32(d.u64()),
            ..Window::default()
        };
        for b in w.buckets.iter_mut() {
            *b = sat_u32(d.u64());
        }
        w
    }

    /// **呼ぶのは 1 つ上の層の `history::Sample` だけ** (T14.55)。
    pub fn push_json(&self, out: &mut String) {
        let _ = write!(out, ",{},{},{},[", self.count, self.ms_sum, self.ms_max);
        for (i, b) in self.buckets.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let _ = write!(out, "{}", b);
        }
        out.push(']');
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `Window` が 72 B 以下に収まっていること (T44.4)。
    #[test]
    fn window_size_stays_within_seventy_two_bytes() {
        assert_eq!(std::mem::size_of::<Window>(), 72);
        assert!(std::mem::size_of::<Window>() <= 72);
    }

    /// `u32` に縮めた件数・最大 ms・区間が溢れずに飽和すること (T44.4)。
    #[test]
    fn observe_and_merge_saturate_on_overflow() {
        let mut w = Window {
            count: u32::MAX,
            ms_sum: u64::MAX - 5,
            ms_max: u32::MAX - 1,
            buckets: [u32::MAX; WINDOW_BOUNDS_MS.len() + 1],
        };
        w.observe(u64::from(u32::MAX) + 100);
        assert_eq!(w.count, u32::MAX);
        assert_eq!(w.ms_sum, u64::MAX);
        assert_eq!(w.ms_max, u32::MAX);
        assert_eq!(w.buckets[WINDOW_BOUNDS_MS.len()], u32::MAX);

        let mut a = Window {
            count: u32::MAX - 2,
            ms_sum: u64::MAX - 10,
            ms_max: 500,
            buckets: [u32::MAX - 1; WINDOW_BOUNDS_MS.len() + 1],
        };
        let b = Window {
            count: 10,
            ms_sum: 20,
            ms_max: 900,
            buckets: [5; WINDOW_BOUNDS_MS.len() + 1],
        };
        a.merge(&b);
        assert_eq!(a.count, u32::MAX);
        assert_eq!(a.ms_sum, u64::MAX);
        assert_eq!(a.ms_max, 900);
        assert!(a.buckets.iter().all(|&n| n == u32::MAX));
    }

    /// `.rrd` は 16 項目 × 8 B = 128 B のまま往復でき、大きい `u64` は飽和して読めること (T44.4)。
    #[test]
    fn rrd_encode_decode_preserves_u64_wire_format() {
        let mut w = Window::default();
        w.observe(1);
        w.observe(12);
        w.observe(9_999);
        let mut enc = Enc::new();
        w.encode(&mut enc);
        assert_eq!(enc.0.len(), (3 + WINDOW_BOUNDS_MS.len() + 1) * 8);
        let mut dec = Dec(&enc.0);
        assert_eq!(Window::decode(&mut dec), w);

        // 旧 `.rrd` に `u32::MAX` 超の値が入っていても飽和して復号できる
        let big = u64::from(u32::MAX) + 77;
        let mut raw = Enc::new();
        raw.u64(big).u64(big).u64(big);
        for _ in 0..=WINDOW_BOUNDS_MS.len() {
            raw.u64(big);
        }
        let mut d = Dec(&raw.0);
        let got = Window::decode(&mut d);
        assert_eq!(got.count, u32::MAX);
        assert_eq!(got.ms_sum, big);
        assert_eq!(got.ms_max, u32::MAX);
        assert!(got.buckets.iter().all(|&n| n == u32::MAX));
    }
}
