//! 表を引く本体 (`resolve_host_marked`) と、serve-stale の古い答えで繋げなかったときの引き直し
//! (`relookup_after_stale`)。T34.54 で `dns.rs` から移した (本体は変えていない)。T34.55 で、鍵の内側の
//! 判断を `Entry::look` に、ミスの書き戻しを `store_answer` に、同期の引き直しを `relookup_sync` に出した。
//! T44.6 で、当たりの経路のゼロ確保小文字化 (`Cow<'_, str>`) と、cold / expired ミスに対する
//! ホスト単位の single-flight 統合を入れた。

use super::cost::RESOLVE_COST;
use super::entry::{Entry, Looked, Lookup, MissKind};
use super::{
    CHANGES, FAILURES, HITS, MAX_ENTRIES, MISS_COLD, MISS_EXPIRED, MISSES, RESOLVE_US_SUM, STALE,
    STALE_HITS, STALE_MAX, STALE_RETRIES, TABLE, addrs_changed, evict_oldest, lowercase_host,
    negative_ttl, pool, request_refresh, serve_stale, ttl, wake_refresher, warm_promote,
    warm_window,
};
use crate::sync::LockExt;
use std::collections::HashMap;
use std::io;
use std::net::IpAddr;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

type FlightOutcome = Result<(Vec<IpAddr>, Option<bool>), (io::ErrorKind, String)>;

/// 同じホストへの同時ミスを 1 本の解決に束ねる状態 (T44.6)。
pub(super) struct Flight {
    state: Mutex<FlightState>,
    done: Condvar,
}

struct FlightState {
    finished: bool,
    result: Option<FlightOutcome>,
}

/// ホスト名 (小文字) → 進行中の解決 (T44.6)。
/// `TABLE` や `Flight::state` を握ったままこの鍵は取らない (デッドロック防止)。
static IN_FLIGHT: Mutex<Option<HashMap<String, Arc<Flight>>>> = Mutex::new(None);

#[cfg_attr(test, allow(dead_code))]
pub(super) enum Join {
    Leader(FlightGuard),
    Waiter(Arc<Flight>),
}

/// リーダーがパニックや早期 return で抜けても必ず登録を外し、待機中の全スレッドを起こす RAII 番兵。
pub(super) struct FlightGuard {
    key: String,
    flight: Arc<Flight>,
    completed: bool,
}

impl FlightGuard {
    /// 解決完了を通知する。待機者 (`Arc::strong_count > 1`) がいる場合のみ `make_result` を呼ぶ (T46.39)。
    pub(super) fn finish_with(mut self, make_result: impl FnOnce() -> FlightOutcome) {
        self.complete_with(Some(make_result));
    }

    fn complete_with(&mut self, make_result: Option<impl FnOnce() -> FlightOutcome>) {
        self.completed = true;
        {
            let mut map = IN_FLIGHT.locked();
            if let Some(m) = map.as_mut()
                && m.get(&self.key)
                    .is_some_and(|f| Arc::ptr_eq(f, &self.flight))
            {
                m.remove(&self.key);
            }
        }
        // `IN_FLIGHT` から外した直後に残る参照が自分だけなら待機者 0 件 (複製・ロック・起床を丸ごと省略)
        if Arc::strong_count(&self.flight) <= 1 {
            return;
        }
        let result = make_result.map(|f| f());
        {
            let mut st = self.flight.state.locked();
            st.result = result;
            st.finished = true;
        }
        self.flight.done.notify_all();
    }
}

impl Drop for FlightGuard {
    fn drop(&mut self) {
        if !self.completed {
            self.complete_with(None::<fn() -> FlightOutcome>);
        }
    }
}

/// ホスト `key` の single-flight に参加する (先頭ならリーダー、後続なら待機側)。
pub(super) fn join_flight(key: String) -> Join {
    let mut map = IN_FLIGHT.locked();
    let table = map.get_or_insert_with(HashMap::new);
    if let Some(flight) = table.get(&key) {
        return Join::Waiter(Arc::clone(flight));
    }
    let flight = Arc::new(Flight {
        state: Mutex::new(FlightState {
            finished: false,
            result: None,
        }),
        done: Condvar::new(),
    });
    table.insert(key.clone(), Arc::clone(&flight));
    Join::Leader(FlightGuard {
        key,
        flight,
        completed: false,
    })
}

/// リーダーの完了を `PROXY_DNS_TIMEOUT_SECS` の範囲内で待つ (T44.6)。
pub(super) fn wait_flight(flight: &Flight) -> io::Result<(Vec<IpAddr>, Option<bool>, bool)> {
    let timeout = pool::timeout();
    let mut st = flight.state.locked();
    if timeout.is_zero() {
        while !st.finished {
            st = flight.done.wait(st).unwrap_or_else(|e| e.into_inner());
        }
    } else {
        let deadline = Instant::now() + timeout;
        while !st.finished {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return Err(pool::record_timeout(timeout.as_secs()));
            }
            let (next, wait_res) = flight
                .done
                .wait_timeout(st, rem)
                .unwrap_or_else(|e| e.into_inner());
            st = next;
            if wait_res.timed_out() && !st.finished {
                return Err(pool::record_timeout(timeout.as_secs()));
            }
        }
    }
    match st.result.clone() {
        Some(Ok((addrs, pref))) => {
            HITS.fetch_add(1, Ordering::Relaxed);
            Ok((addrs, pref, false))
        }
        Some(Err((kind, msg))) => {
            let err = io::Error::new(kind, msg);
            if !pool::is_busy(&err) {
                FAILURES.fetch_add(1, Ordering::Relaxed);
            }
            Err(err)
        }
        None => Err(io::Error::other("dns lookup aborted")),
    }
}

/// [`resolve_host`](super::resolve_host) に「serve-stale で返した期限切れの答えか」の印 (3 つ目) を添えて返す (T21.3)。
/// 印が立つのは serve-stale の回だけで、IP リテラル・TTL 0・負のキャッシュ・引き直しの失敗で
/// 凌いだ古い答え (`stale_served`) では立たない。
pub fn resolve_host_marked(host: &str, port: u16) -> io::Result<(Vec<IpAddr>, Option<bool>, bool)> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok((vec![ip], None, false));
    }
    let ttl = ttl();
    if ttl.is_zero() {
        let result = pool::resolve(host, port);
        // `pool::is_busy` は解決を実行していないのでミスに数えない (T45.31)
        if !matches!(&result, Err(e) if pool::is_busy(e)) {
            MISSES.fetch_add(1, Ordering::Relaxed);
            // 表を触らないので「直前の姿」も無い = いつも `cold` (T15.0)
            MISS_COLD.fetch_add(1, Ordering::Relaxed);
        }
        return result.map(|a| (a, None, false));
    }
    // 既に小文字なら確保せずに表を引く (T44.6)
    let key = lowercase_host(host);
    let now = Instant::now();
    let window = warm_window();
    // 鍵の内側で決めたこと (表に載っていない名前は `Lookup::ABSENT` = `cold` のミス)
    let look = {
        // 取り合いを数える (T14.3)。空いていれば `locked` と同じ費用
        let mut guard = TABLE.locked_counted(&crate::sync::LOCK_CONTENDED[crate::sync::LOCK_DNS]);
        let table = guard.get_or_insert_with(HashMap::new);
        match table.get_mut(key.as_ref()) {
            Some(e) => {
                // 負のキャッシュと serve-stale の窓は、要る枝でだけ読む (当たりの経路の原子の読みを増やさない)
                let look = e.look(now, ttl, window, negative_ttl, serve_stale);
                if look.promote {
                    warm_promote(table, key.as_ref(), now, ttl);
                }
                look
            }
            None => Lookup::ABSENT,
        }
    };
    let Lookup {
        pref,
        found,
        miss_kind,
        ask,
        promote,
    } = look;
    if promote {
        wake_refresher();
    }
    if ask {
        request_refresh(key.as_ref().to_owned());
    }
    match found {
        Some(Looked::Hit(addrs)) => {
            HITS.fetch_add(1, Ordering::Relaxed);
            return Ok((addrs, pref, false));
        }
        Some(Looked::Stale(addrs)) => {
            STALE.fetch_add(1, Ordering::Relaxed);
            return Ok((addrs, pref, false));
        }
        Some(Looked::Served(addrs)) => {
            // ミスではない (`misses` にも `misses_by_kind` にも入れない。T21.3)
            STALE_HITS.fetch_add(1, Ordering::Relaxed);
            return Ok((addrs, pref, true));
        }
        Some(Looked::Negative(e)) => {
            FAILURES.fetch_add(1, Ordering::Relaxed);
            return Err(e);
        }
        None => {}
    }
    // 同じホストへの同時ミスは 1 本の解決に統合する (T44.6)
    let owned_key = key.into_owned();
    let flight_guard = match join_flight(owned_key.clone()) {
        Join::Leader(g) => g,
        Join::Waiter(f) => return wait_flight(&f),
    };
    // ミスのときだけ `Instant` を 2 回読む (当たりの経路は 1 命令も増えない。T12.4)
    let t0 = Instant::now();
    // 締め切りつきで別のスレッドに引かせる (T32.11。`PROXY_DNS_TIMEOUT_SECS=0` なら自分で引く)
    let result = pool::resolve(host, port);
    // T46.39: 解決完了後の時刻を `store_answer` へ渡し、遅延解決時の TTL 目減りを防ぐ
    let resolved_at = Instant::now();
    // `pool::is_busy` で `getaddrinfo` を実行しなかった回はミス統計・解決時間に混ぜない (T45.31)
    if !matches!(&result, Err(e) if pool::is_busy(e)) {
        MISSES.fetch_add(1, Ordering::Relaxed);
        // 種類別も同じ場所で 1 つ (T15.0。**4 つの和は `MISSES` と一致する**)
        miss_kind.counter().fetch_add(1, Ordering::Relaxed);
        let us = resolved_at
            .saturating_duration_since(t0)
            .as_micros()
            .min(u64::MAX as u128) as u64;
        RESOLVE_US_SUM.fetch_add(us, Ordering::Relaxed);
        RESOLVE_COST.set({
            let (s, n) = RESOLVE_COST.get();
            (s + us, n + 1)
        });
    }
    let out = store_answer(owned_key, resolved_at, pref, miss_kind, result);
    flight_guard.finish_with(|| match &out {
        Ok((addrs, pref, _)) => Ok((addrs.clone(), *pref)),
        Err(e) => Err((e.kind(), e.to_string())),
    });
    out
}

/// ミスで引いた答え (または失敗) を表に書き戻して、呼び出し側へ返す値を作る (T34.55 で
/// `resolve_host_marked` から出した。本体は変えていない)。`pref` は鍵の内側で読んだ族の記憶、
/// `miss_kind` はこのミスの種類 (行の `misses_by_kind` に足す)。
fn store_answer(
    key: String,
    now: Instant,
    pref: Option<bool>,
    miss_kind: MissKind,
    result: io::Result<Vec<IpAddr>>,
) -> io::Result<(Vec<IpAddr>, Option<bool>, bool)> {
    let mut guard = TABLE.locked();
    let table = guard.get_or_insert_with(HashMap::new);
    match result {
        Ok(addrs) => {
            if table.len() >= MAX_ENTRIES && !table.contains_key(&key) {
                evict_oldest(table);
            }
            // 引き直しでも族の記憶は引き継ぐ。裏の引き直しが走っている最中なら
            // その旗も残す (同じ名前を 2 本引きに行かせない)
            let slot = table.entry(key).or_insert_with(|| Entry::empty(now, pref));
            // 期限切れの引き直しで答えが変わったか (T14.37。裏の引き直しと同じ物差し)。
            // ここは既にミスの経路 (`getaddrinfo` を待ったあと) なので、鍵の内側の
            // 比較 1 回と原子 1 つは測れない
            if addrs_changed(&slot.addrs, &addrs) {
                slot.changes += 1;
                slot.unchanged_streak = 0;
                CHANGES.fetch_add(1, Ordering::Relaxed);
            }
            slot.record_recent_ips(&addrs);
            slot.addrs = addrs.clone();
            slot.resolved_at = now;
            slot.last_used = now;
            slot.misses += 1;
            slot.misses_by_kind[miss_kind.index()] += 1;
            slot.failed_at = None;
            if slot.last_win_v6.is_none() {
                slot.last_win_v6 = pref;
            }
            Ok((addrs, slot.last_win_v6, false))
        }
        // 上限の本数が走っていて引きもしなかった (T32.11)。その名前の失敗としては覚えない
        Err(e) if pool::is_busy(&e) => Err(e),
        Err(e) => {
            // 失敗の経路でも上限を守る (T32.2)。前はここが無条件の `or_insert_with` で、
            // 相異なる引けない名前の数だけ表が伸びた (tokyo の 48 時間で 7,511 行)
            if table.len() >= MAX_ENTRIES && !table.contains_key(&key) {
                evict_oldest(table);
            }
            let entry = table.entry(key).or_insert_with(|| Entry::empty(now, None));
            entry.misses += 1;
            entry.misses_by_kind[miss_kind.index()] += 1;
            entry.failed_at = Some((now, e.kind(), e.to_string()));
            if !entry.addrs.is_empty() && now.duration_since(entry.resolved_at) < STALE_MAX {
                STALE.fetch_add(1, Ordering::Relaxed);
                let pref = entry.last_win_v6;
                return Ok((entry.addrs.clone(), pref, false));
            }
            Err(e)
        }
    }
}

/// serve-stale で返した古い答えで繋げなかったときに、**1 回だけ**引き直す (T21.3)。
///
/// 返すのは**番地の集合が `old` から変わったときだけ** `Some((新しい答え, 族の記憶))` で、
/// 呼び出し側はそのときだけ繋ぎ直す (同じ番地へ繋ぎ直しても同じ失敗をするだけなので)。
/// 引けなかったときも `None` (呼び出し側は元の接続のエラーを返す)。
///
/// 裏の引き直し (古い答えを返したときに頼んだもの) が既に済んでいれば、表の新しい答えを使い
/// `getaddrinfo` は待たない。まだなら同期で引いて表に書き戻し、その回は**ミス (`expired`) に数える**
/// (利用者が待ったので。`stale_retries` はどちらの場合も 1 つ増える)。
/// 要求の経路で呼ばれるのは「古い答えで `refused` / `unreachable` / `timeout`」のときだけ。
pub fn relookup_after_stale(
    host: &str,
    port: u16,
    old: &[IpAddr],
) -> Option<(Vec<IpAddr>, Option<bool>)> {
    let ttl = ttl();
    if ttl.is_zero() || host.parse::<IpAddr>().is_ok() {
        return None;
    }
    STALE_RETRIES.fetch_add(1, Ordering::Relaxed);
    let key = lowercase_host(host);
    // 古い答えで繋げなかったので無変化バックオフを 0 に戻す (T44.6)。
    // 裏の引き直しが先に済んでいれば、その答えを使う。
    let fresh = {
        let mut guard = TABLE.locked();
        guard
            .as_mut()
            .and_then(|t| t.get_mut(key.as_ref()))
            .and_then(|e| {
                e.reset_backoff();
                (!e.addrs.is_empty()
                    && Instant::now().saturating_duration_since(e.resolved_at) < ttl)
                    .then(|| (e.addrs.clone(), e.last_win_v6))
            })
    };
    let (addrs, pref) = match fresh {
        Some(f) => f,
        None => relookup_sync(host, port, key.as_ref())?,
    };
    addrs_changed(old, &addrs).then_some((addrs, pref))
}

/// [`relookup_after_stale`] で表にまだ新しい答えが無いときに、同期で引いて表に書き戻す
/// (T34.55 で出し、T45.32 で `join_flight` / `wait_flight` 統合と `is_busy`・失敗時更新を揃えた)。
/// 引けなければ `None`。
fn relookup_sync(host: &str, port: u16, key: &str) -> Option<(Vec<IpAddr>, Option<bool>)> {
    // 同じホストへの同時引き直しを 1 本の解決に束ねる (T45.32)
    let flight_guard = match join_flight(key.to_owned()) {
        Join::Leader(g) => g,
        Join::Waiter(f) => return wait_flight(&f).ok().map(|(addrs, pref, _)| (addrs, pref)),
    };
    let t0 = Instant::now();
    let result = pool::resolve(host, port);
    let now = Instant::now();
    let busy = matches!(&result, Err(e) if pool::is_busy(e));
    // `pool::is_busy` で `getaddrinfo` を実行しなかった回はミス統計・解決時間に混ぜない (T45.32)
    if !busy {
        // 同期で引く。数え方は `resolve_host` のミスの経路と同じ (4 種の和 = `misses`)
        MISSES.fetch_add(1, Ordering::Relaxed);
        MISS_EXPIRED.fetch_add(1, Ordering::Relaxed);
        let us = now
            .saturating_duration_since(t0)
            .as_micros()
            .min(u64::MAX as u128) as u64;
        RESOLVE_US_SUM.fetch_add(us, Ordering::Relaxed);
        RESOLVE_COST.set({
            let (s, n) = RESOLVE_COST.get();
            (s + us, n + 1)
        });
    }
    let mut changed = false;
    let mut pref = None;
    if !busy {
        let mut guard = TABLE.locked();
        if let Some(e) = guard.as_mut().and_then(|t| t.get_mut(key)) {
            e.misses += 1;
            e.misses_by_kind[MissKind::Expired.index()] += 1;
            e.reset_backoff();
            pref = e.last_win_v6;
            match &result {
                Ok(addrs) => {
                    changed = addrs_changed(&e.addrs, addrs);
                    e.changes += u64::from(changed);
                    e.addrs = addrs.clone();
                    e.resolved_at = now;
                    e.failed_at = None;
                }
                Err(err) => {
                    // 通常の解決失敗時は通常経路 (`store_answer`) と揃えて負のキャッシュを記録する (T45.32)
                    e.failed_at = Some((now, err.kind(), err.to_string()));
                }
            }
        }
    }
    if changed {
        CHANGES.fetch_add(1, Ordering::Relaxed);
    }
    flight_guard.finish_with(|| match &result {
        Ok(addrs) => Ok((addrs.clone(), pref)),
        Err(e) => Err((e.kind(), e.to_string())),
    });
    Some((result.ok()?, pref))
}
