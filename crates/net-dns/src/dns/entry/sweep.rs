//! DNS キャッシュ表の追い出し・長期未使用掃除・期限切れ負キャッシュ掃除 (T46.8/T46.71 で `entry.rs` から分離)。

use super::{Entry, effective_negative_ttl};
use crate::dns::{IDLE_GRACE, IDLE_MAX, STALE_MAX, serve_stale};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// 1 行捨てる。**答えの無い行 (失敗の行・族の記憶だけの行) を先に**、その中で古い順 (T32.2)。
///
/// 答えのある行は serve-stale (21,600 秒) と古い答えで凌ぐ窓のために持っているが、答えの無い
/// 行が持っているのは負のキャッシュ (既定 60 秒 / 永続失敗 300 秒) だけで、捨てても次の 1 回が OS に行くだけ。
/// 全部を舐める (4,096 行で 1 回 数十 us) が、呼ぶのは OS に問い合わせたミス (ms の単位) と
/// 族の記憶の新しい行のときだけなので、古い順の印は持たない。
pub(crate) fn evict_oldest(table: &mut HashMap<String, Entry>) {
    evict_oldest_in(table, Instant::now(), serve_stale());
}

/// 1 行捨てる本体 (時刻と `serve_stale` 窓を引数で受けて単体試験可能にする。T45.11)。
///
/// 優先順位:
/// 0. 答えの無い行 (負のキャッシュ・族の記憶のみ)
/// 1. `serve_stale` 窓を過ぎた非 warm・非 refreshing 行 (もう serve-stale で使えない古い答え)
/// 2. それ以外の有効・serve-stale 内の行
///
/// 同じ優先度の中では最終使用時刻 (`last_used`) が最も古いものを捨てる。
pub(crate) fn evict_oldest_in(
    table: &mut HashMap<String, Entry>,
    now: Instant,
    stale_window: Duration,
) {
    if let Some(k) = table
        .iter()
        .min_by_key(|(_, e)| {
            let tier: u8 = if e.addrs.is_empty() {
                0
            } else if !e.warm
                && !e.refreshing
                && now.saturating_duration_since(e.resolved_at) >= stale_window
            {
                1
            } else {
                2
            };
            (tier, e.last_used, e.resolved_at)
        })
        .map(|(k, _)| k.clone())
    {
        table.remove(&k);
    }
}

/// `serve_stale` 窓 + 猶予 ([`IDLE_GRACE`]) を過ぎた長期未使用エントリを表から掃除する (T45.11)。
///
/// - `warm` または `refreshing` の行は残す。
/// - 答えがあり `age < stale_window` の行 (serve-stale で使える) は残す。
/// - 負のキャッシュ専用行 (`addrs.is_empty() && failed_at.is_some()`) は
///   [`sweep_expired_negatives_in`] の責務なのでここでは触らない。
/// - `last_win_v6` 記憶を持つ行 (族の記憶のみの行を含む) は延長上限
///   `base_idle.max(IDLE_MAX)` (既定 24 時間) まで保持し、それを超えた未使用行を掃除する。
/// - `last_win_v6` が無い行は `base_idle = stale_window.max(STALE_MAX) + IDLE_GRACE`
///   (既定 8 時間) を超えた未使用行を掃除する。
pub(crate) fn sweep_idle_entries_in(
    table: &mut HashMap<String, Entry>,
    now: Instant,
    stale_window: Duration,
) -> usize {
    let base_idle = stale_window.max(STALE_MAX).saturating_add(IDLE_GRACE);
    let extended_idle = base_idle.max(IDLE_MAX);
    let before = table.len();
    table.retain(|_, e| {
        if e.warm || e.refreshing {
            return true;
        }
        if e.addrs.is_empty() {
            // 負のキャッシュ専用行は `sweep_expired_negatives_in` が掃除する
            if e.failed_at.is_some() {
                return true;
            }
            // 族の記憶だけの行は延長上限 (24 時間) を超えたら掃除する
            return now.saturating_duration_since(e.last_used) < extended_idle;
        }
        // serve-stale 窓内の答えは絶対に掃除しない (`stale_hits` を悪化させない)
        if now.saturating_duration_since(e.resolved_at) < stale_window {
            return true;
        }
        let idle_limit = if e.last_win_v6.is_some() {
            extended_idle
        } else {
            base_idle
        };
        now.saturating_duration_since(e.last_used) < idle_limit
    });
    before - table.len()
}

/// 期限切れの負のキャッシュ専用行 (`addrs.is_empty()` かつ `failed_age >= effective_negative_ttl`) を
/// 表から掃除する (T44.6)。
///
/// 答えのある行・warm な行・失敗を持たない行 (`remember_family` のみ) には触らない。
/// `misses_by_kind` の静的カウンタにも触らない。掃除した行数を返す。
pub(crate) fn sweep_expired_negatives_in(
    table: &mut HashMap<String, Entry>,
    now: Instant,
    neg: Duration,
) -> usize {
    let before = table.len();
    table.retain(|_, e| {
        if !e.addrs.is_empty() || e.warm {
            return true;
        }
        match &e.failed_at {
            Some((at, _, msg)) => {
                let ttl = effective_negative_ttl(neg, msg);
                !ttl.is_zero() && now.saturating_duration_since(*at) < ttl
            }
            None => true,
        }
    });
    before - table.len()
}
