//! 確立が続けて時間切れになった宛先を覚えて、しばらく待たずに断る (T36.8。利用者の判断)。
//!
//! 同じ宛先 (`host:port`、ホスト部は ASCII 小文字正規化。T45.33) への確立が [`STRIKES`] 回
//! 続けて時間切れ (`TimedOut`) になったら、`PROXY_CONNECT_NEGATIVE_SECS` (既定 30 秒、`0` で覚えない)
//! のあいだは繋ぎに行かずに [`Skipped`] で断る (呼び手は 504 を返す)。期限が過ぎたら**最初の 1 本だけ**
//! 通して試し (その 1 本が走っている間も、ほかは断り続ける)、繋がれば忘れ、プローブが連続して時間切れなら
//! 断る期間を段階的に延長する (30s → 60s → 120s → 240s → 最大 300s。T45.15)。
//! 時間切れでない結末 (繋がった・断られた・経路が無い) は「続けて」を切って即座にリセットする。
//!
//! 期限切れのエントリは [`Negative::sweep`] / [`sweep_connect_negative`] を定期 `tick` から呼んで掃除する
//! (掃除後に `entries == 0` になれば再びロックレス高速経路へ戻る。T45.33)。
//!
//! **502 / 504 の扱い (親引き継ぎメモ。T45.33)**:
//! 現状、`connect_with` は実接続タイムアウトで通常の `io::ErrorKind::TimedOut` (現状の呼び手は 502)、
//! 負のキャッシュによる即断で [`Skipped`] を包んだ `io::ErrorKind::TimedOut` (`is_skipped(&e) == true`、
//! 呼び手は 504) を返す。`tests/connect_negative_test.rs` はこの区別を検証しているため本クレートでは
//! [`is_skipped`] の契約を保ち、`crates/server/src/conn/connect.rs`・`crates/http/src/http/upstream.rs`
//! 側で統一・整理する際の判断材料として明示する。
//!
//! **熱い経路の費用**: 表が空のあいだは、確立 1 本につき原子の読み 1 回と分岐だけ (鍵も時計も読まない)。
//! 表に何か載っているあいだは、確立 1 本につき鍵 1 回と表の参照 1 回 (`/metrics` の `entries`)。
//! 繋がった 1 本が表に無ければ、後始末は分岐だけ。プールから出す forward は確立しないので通らない。
//!
//! 時刻は引数で受ける ([`Negative::admit`] / [`Negative::settle`]) ので、試験は時計を進めずに
//! 「30 秒後」の姿を作れる (`ipv6::Ipv6Policy` と同じ形)。

use std::borrow::Cow;
use std::collections::HashMap;
use std::io;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::log_debug;
use crate::sync::LockExt;

/// Web ポート (443/80) で時間切れがこの回数続いたら断り始める (利用者の判断: 2 回)。
pub(super) const STRIKES: u8 = 2;
/// 非 Web ポート (443/80 以外) の初回ストライク閾の既定 (`PROXY_CONNECT_NEGATIVE_NONWEB_STRIKES`。T46.3)。
pub const DEFAULT_CONNECT_NEGATIVE_NONWEB_STRIKES: u32 = 1;
/// 断る長さの既定 (`PROXY_CONNECT_NEGATIVE_SECS`。利用者の判断: 30 秒)。
pub const DEFAULT_CONNECT_NEGATIVE: Duration = Duration::from_secs(30);
/// 覚える宛先の上限 (T45.15 で 256 → 1,024 へ引き上げ、定常時の `evicted` を抑える)。
/// 溢れたら、最後に時間切れになったのが一番古い宛先を 1 つ忘れる (時間切れの経路でだけ総当たりする)。
pub(super) const MAX_ENTRIES: usize = 1024;
/// 連続タイムアウト時の指数バックオフ上限 (600 秒。T47.4: 300s → 600s)。
pub(super) const MAX_BACKOFF_HOLD: Duration = Duration::from_secs(600);

/// 宛先キー (`host:port`) のホスト部を ASCII 小文字に揃える (T45.33)。
/// 既に小文字だけ (本番の大半) なら確保せず `Cow::Borrowed` のまま返す。
#[inline]
fn normalize_key(key: &str) -> Cow<'_, str> {
    if key.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Owned(key.to_ascii_lowercase())
    } else {
        Cow::Borrowed(key)
    }
}

/// 連続タイムアウト回数 `strikes` に応じた断る期間 (T45.15)。
///
/// 初回オープン (`strikes == STRIKES`, 2) と初回プローブ失敗 (`strikes == STRIKES + 1`, 3) は
/// 基本長 `base` (既定 30 秒) を保ち、2 回目以降のプローブ連続失敗 (`strikes >= 4`) から
/// 2 倍ずつ段階延長する (`30s -> 60s -> 120s -> 240s -> 300s` 上限)。
/// 宛先キー (`host:port`) が Web 標準ポート (`80` / `443`) か (T46.3)。
#[inline]
pub(super) fn is_web_port(key: &str) -> bool {
    matches!(crate::hostport::split_host_port_ref(key).1, Some(80 | 443))
}

/// T47.4: 遮断開始 (`strikes == threshold`) は `base` (30s)、初回プローブ失敗 (`threshold + 1`) から
/// 即座に 2 倍 (`60s → 120s → 240s → 480s → 600s`) へ伸ばして低回復率宛先の無駄な再プローブを抑える。
#[inline]
pub(super) fn hold_for_strikes(base: Duration, strikes: u8, threshold: u8) -> Duration {
    if base.is_zero() {
        return Duration::ZERO;
    }
    let shift = u32::from(strikes.saturating_sub(threshold)).min(5);
    let mult = 1u32 << shift;
    let cap = base.saturating_mul(20).min(MAX_BACKOFF_HOLD).max(base);
    base.saturating_mul(mult).min(cap)
}

/// 断ったときのエラーの中身 ([`is_skipped`] で見分ける。種類は `TimedOut` なので、
/// `/errors` と `/hosts` の原因は今までの時間切れと同じ `timeout` に入る)。
#[derive(Debug)]
pub(super) struct Skipped {
    /// 次に 1 本通して試すまでの秒 (切り上げ)
    left_secs: u64,
    /// 断り始めた連続タイムアウト回数
    strikes: u8,
}

impl std::fmt::Display for Skipped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "connect timed out {} times in a row; not trying again for {} s (PROXY_CONNECT_NEGATIVE_SECS)",
            self.strikes, self.left_secs
        )
    }
}

impl std::error::Error for Skipped {}

/// 覚えていたので繋ぎに行かずに断ったエラーか (呼び手は 502 ではなく 504 を返す)。
pub fn is_skipped(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|inner| inner.is::<Skipped>())
}

/// 1 つの宛先について覚えていること。
#[derive(Clone, Copy, Debug)]
struct Mark {
    /// 続けて時間切れになった回数
    strikes: u8,
    /// 最後に時間切れになった時刻 (表が溢れたときに一番古いものを忘れる)
    last: Instant,
    /// この時刻までは断る ([`STRIKES`] 回に届いてから)。過ぎたら 1 本だけ通して、通した時刻 + 長さに延ばす
    until: Option<Instant>,
}

/// [`Negative::admit`] の答え。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Gate {
    /// 繋ぎに行く。`tracked` は表に載っていた宛先か (繋がったら表から消す要があるか)
    Pass { tracked: bool },
    /// 断る (次に試すまでの残り)
    Skip(Duration),
}

/// 確立の時間切れの表と数え物 (プロセスに 1 つ = [`NEGATIVE`])。
pub(super) struct Negative {
    /// 断る長さ (ms)。0 なら覚えない
    hold_ms: AtomicU64,
    /// 非 Web ポート (443/80 以外) の初回ストライク閾 (既定 1。0 は 2 と同じ扱い。T46.3)
    nonweb_strikes: AtomicU32,
    /// 表の行数 (表が空のときに鍵を取らずに抜けるための写し。書くのは鍵の中だけ)
    len: AtomicUsize,
    table: Mutex<Option<HashMap<String, Mark>>>,
    /// 断った本数 (通算)
    skipped: AtomicU64,
    /// 断る期限を置いた回数 ([`STRIKES`] 回目からの時間切れごとに 1。試しの 1 本がまた時間切れになった回も入る。通算)
    opened: AtomicU64,
    /// 期限が過ぎて 1 本だけ通した回数 (通算)
    probes: AtomicU64,
    /// 試しの 1 本が繋がって (時間切れ以外で終わって) 忘れた回数 (通算)
    recovered: AtomicU64,
    /// 表が溢れて忘れた回数 (通算)
    evicted: AtomicU64,
}

/// プロセスに 1 つの表 (`/status` の `connect_negative` と `/metrics` が読む)。
pub(super) static NEGATIVE: Negative = Negative::new(DEFAULT_CONNECT_NEGATIVE);

impl Negative {
    pub(super) const fn new(hold: Duration) -> Negative {
        Negative {
            hold_ms: AtomicU64::new(hold.as_millis() as u64),
            nonweb_strikes: AtomicU32::new(DEFAULT_CONNECT_NEGATIVE_NONWEB_STRIKES),
            len: AtomicUsize::new(0),
            table: Mutex::new(None),
            skipped: AtomicU64::new(0),
            opened: AtomicU64::new(0),
            probes: AtomicU64::new(0),
            recovered: AtomicU64::new(0),
            evicted: AtomicU64::new(0),
        }
    }

    fn hold(&self) -> Duration {
        Duration::from_millis(self.hold_ms.load(Ordering::Relaxed))
    }

    /// 非 Web ポートの初回ストライク閾を変える (`0` は `STRIKES` と同じ 2 扱い。T46.3)。
    pub(super) fn set_nonweb_strikes(&self, strikes: u32) {
        self.nonweb_strikes.store(strikes, Ordering::Relaxed);
    }

    pub(super) fn nonweb_strikes(&self) -> u32 {
        self.nonweb_strikes.load(Ordering::Relaxed)
    }

    /// 宛先キーに対する連続タイムアウト閾を返す (443/80 は 2、それ以外は `nonweb_strikes`。T46.3)。
    #[inline]
    pub(super) fn strikes_for(&self, key: &str) -> u8 {
        if is_web_port(key) {
            STRIKES
        } else {
            let n = self.nonweb_strikes.load(Ordering::Relaxed);
            if n == 0 {
                STRIKES
            } else {
                n.min(u32::from(u8::MAX)) as u8
            }
        }
    }

    /// 断る長さを変える。0 にしたら表を捨てる (覚えていた宛先もその場で断らなくなる)。
    pub(super) fn set_hold(&self, hold: Duration) {
        self.hold_ms
            .store(hold.as_millis() as u64, Ordering::Relaxed);
        if hold.is_zero() {
            let mut t = self.table.locked();
            *t = None;
            self.len.store(0, Ordering::Relaxed);
        }
    }

    /// 繋ぎに行く前に聞く。`now` は表にこの宛先が載っていたときだけ読む。
    #[inline]
    pub(super) fn admit(&self, key: &str, now: impl FnOnce() -> Instant) -> Gate {
        // 表が空 (普段と、`0` で切ったとき) は鍵も時計も読まない
        if self.len.load(Ordering::Relaxed) == 0 {
            return Gate::Pass { tracked: false };
        }
        self.admit_slow(key, now)
    }

    #[inline(never)]
    fn admit_slow(&self, key: &str, now: impl FnOnce() -> Instant) -> Gate {
        let key = normalize_key(key);
        let mut t = self.table.locked();
        let Some(mark) = t.as_mut().and_then(|m| m.get_mut(key.as_ref())) else {
            return Gate::Pass { tracked: false };
        };
        let Some(until) = mark.until else {
            // 1 回目の時間切れだけ覚えている: 繋ぎに行く
            return Gate::Pass { tracked: true };
        };
        let now = now();
        if now < until {
            drop(t);
            self.skipped.fetch_add(1, Ordering::Relaxed);
            return Gate::Skip(until - now);
        }
        // 期限が過ぎた: この 1 本だけ通して試す。試している間も (現在バックオフ長、最大 60s) ほかは断る。
        // 結末が返らなかった (名前解決で失敗した・スレッドが死んだ) ときは、長さが過ぎれば次の 1 本が試す
        let threshold = self.strikes_for(key.as_ref());
        let lease = hold_for_strikes(self.hold(), mark.strikes, threshold)
            .min(self.hold().saturating_mul(2));
        mark.until = Some(now + lease);
        drop(t);
        self.probes.fetch_add(1, Ordering::Relaxed);
        Gate::Pass { tracked: true }
    }

    /// 繋ぎに行った結末を書く。`timed_out` は確立の時間切れか。`now` は書くときだけ読む。
    #[inline]
    pub(super) fn settle(
        &self,
        key: &str,
        gate: Gate,
        timed_out: bool,
        now: impl FnOnce() -> Instant,
    ) {
        match (gate, timed_out) {
            (Gate::Pass { tracked: false }, false) | (Gate::Skip(_), _) => {}
            (Gate::Pass { tracked: true }, false) => self.forget(key),
            (Gate::Pass { .. }, true) => self.strike(key, now()),
        }
    }

    /// 時間切れでない結末で、続けての数を切る (表から消す)。
    #[inline(never)]
    fn forget(&self, key: &str) {
        let key = normalize_key(key);
        let mut t = self.table.locked();
        let Some(m) = t.as_mut() else { return };
        if let Some(mark) = m.remove(key.as_ref()) {
            self.len.store(m.len(), Ordering::Relaxed);
            drop(t);
            if mark.until.is_some() {
                self.recovered.fetch_add(1, Ordering::Relaxed);
                log_debug!(None, "{} answered again; connecting normally", key);
            }
        }
    }

    /// 時間切れを 1 回数える。[`STRIKES`] 回に届いたら断り始め、
    /// プローブが連続して時間切れになった場合は [`hold_for_strikes`] で期間を段階延長する (T45.15)。
    #[inline(never)]
    fn strike(&self, key: &str, now: Instant) {
        let base_hold = self.hold();
        if base_hold.is_zero() {
            return;
        }
        let key = normalize_key(key);
        let mut t = self.table.locked();
        let m = t.get_or_insert_with(HashMap::new);
        if !m.contains_key(key.as_ref()) && m.len() >= MAX_ENTRIES {
            // 最後に時間切れになったのが一番古い宛先を 1 つ忘れる
            if let Some(oldest) = m.iter().min_by_key(|(_, v)| v.last).map(|(k, _)| k.clone()) {
                m.remove(&oldest);
                self.evicted.fetch_add(1, Ordering::Relaxed);
            }
        }
        let mark = if let Some(mark) = m.get_mut(key.as_ref()) {
            mark
        } else {
            m.entry(key.as_ref().to_owned()).or_insert(Mark {
                strikes: 0,
                last: now,
                until: None,
            })
        };
        mark.strikes = mark.strikes.saturating_add(1);
        mark.last = now;
        let threshold = self.strikes_for(key.as_ref());
        let opened = mark.strikes >= threshold;
        let applied_hold = if opened {
            // 非 Web ポート (993/2083/2087/143 等) は回復率が低いため (0.47.5 実測 3.0%)、
            // 初回遮断から 2 倍長で開始して 3 秒タイムアウトの反復を抑える (T48.5)。
            let effective_base = if is_web_port(key.as_ref()) {
                base_hold
            } else {
                base_hold
                    .saturating_mul(2)
                    .min(MAX_BACKOFF_HOLD)
                    .max(base_hold)
            };
            let h = hold_for_strikes(effective_base, mark.strikes, threshold);
            mark.until = Some(now + h);
            h
        } else {
            base_hold
        };
        let strikes = mark.strikes;
        self.len.store(m.len(), Ordering::Relaxed);
        drop(t);
        if opened {
            self.opened.fetch_add(1, Ordering::Relaxed);
            log_debug!(
                None,
                "connect to {} timed out {} times in a row; refusing it for {} s",
                key,
                strikes,
                applied_hold.as_secs()
            );
        }
    }

    /// 猶予窓を過ぎた期限切れエントリを表から掃除し、掃除した件数を返す (T45.33・T46.0)。
    ///
    /// - ブロック中 (`until == Some(u)`) は `until` 満了直後には消さず、猶予窓 (`MAX_BACKOFF_HOLD` = 300 秒)
    ///   のあいだ `strikes` バックオフ履歴を保持し、無再試行のまま猶予を過ぎた行だけ除去する。
    /// - 単発タイムアウト (`until == None`) は `hold * 4` 経過後に除去する。
    /// - 掃除後に `self.len` を更新するため、全件消えれば `admit` が再びロックレス高速経路へ戻る。
    pub fn sweep(&self, now: Instant) -> usize {
        if self.len.load(Ordering::Relaxed) == 0 {
            return 0;
        }
        let hold = self.hold();
        let mut t = self.table.locked();
        let Some(m) = t.as_mut() else {
            self.len.store(0, Ordering::Relaxed);
            return 0;
        };
        let before = m.len();
        if hold.is_zero() {
            m.clear();
        } else {
            let single_grace = hold.saturating_mul(4);
            m.retain(|_, mark| match mark.until {
                Some(u) => now < u || now.saturating_duration_since(u) < MAX_BACKOFF_HOLD,
                None => now.saturating_duration_since(mark.last) < single_grace,
            });
        }
        let after = m.len();
        self.len.store(after, Ordering::Relaxed);
        before - after
    }

    /// いま断っている宛先の数 (期限の過ぎていないもの)。
    fn blocked(&self, now: Instant) -> usize {
        let t = self.table.locked();
        t.as_ref().map_or(0, |m| {
            m.values()
                .filter(|v| v.until.is_some_and(|u| now < u))
                .count()
        })
    }

    /// `/status` の `"connect_negative"` 要素 (組み立ては `/status` のときだけ)。
    pub(super) fn status_json(&self, now: Instant) -> String {
        format!(
            "{{\"secs\":{},\"entries\":{},\"blocked\":{},\"skipped\":{},\"opened\":{},\"probes\":{},\"recovered\":{},\"evicted\":{}}}",
            self.hold().as_secs(),
            self.len.load(Ordering::Relaxed),
            self.blocked(now),
            self.skipped.load(Ordering::Relaxed),
            self.opened.load(Ordering::Relaxed),
            self.probes.load(Ordering::Relaxed),
            self.recovered.load(Ordering::Relaxed),
            self.evicted.load(Ordering::Relaxed),
        )
    }

    /// Prometheus 用 (表の行数, 断った本数)。
    pub(super) fn counters(&self) -> [u64; 2] {
        [
            self.len.load(Ordering::Relaxed) as u64,
            self.skipped.load(Ordering::Relaxed),
        ]
    }
}

/// 確立の時間切れを覚える長さを決める (起動時と再読込。`0` で覚えない)。
pub fn set_connect_negative(hold: Duration) {
    NEGATIVE.set_hold(hold);
}

/// 非 Web ポート (443/80 以外) の初回ストライク閾を決める (`PROXY_CONNECT_NEGATIVE_NONWEB_STRIKES`。T46.3)。
pub fn set_connect_negative_nonweb_strikes(strikes: u32) {
    NEGATIVE.set_nonweb_strikes(strikes);
}

/// 現在の非 Web ポート向け初回ストライク閾を返す (T46.3)。
pub fn connect_negative_nonweb_strikes() -> u32 {
    NEGATIVE.nonweb_strikes()
}

/// `/status` の `"connect_negative"` 要素。
pub fn connect_negative_status_json() -> String {
    NEGATIVE.status_json(Instant::now())
}

/// Prometheus 用 (表の行数, 断った本数)。
pub fn connect_negative_counters() -> [u64; 2] {
    NEGATIVE.counters()
}

/// 期限切れの接続拒否エントリを表から掃除する (定期 `tick` から呼ぶ用。T45.33)。
/// 掃除した件数を返す。
pub fn sweep_connect_negative() -> usize {
    NEGATIVE.sweep(Instant::now())
}

/// 断ったときのエラー (`TimedOut` の種類に [`Skipped`] を包む)。
pub(super) fn skipped_error(left: Duration, strikes: u8) -> io::Error {
    // 0.2 秒残りを「0 秒」と書かないように切り上げる
    let left_secs = left.as_millis().div_ceil(1000) as u64;
    io::Error::new(io::ErrorKind::TimedOut, Skipped { left_secs, strikes })
}

#[cfg(test)]
mod tests;
