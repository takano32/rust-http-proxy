//! keep-warm の待ち行列 (`WARM_QUEUE`) の出し入れと、裏で引き直す `dns-refresh` スレッド (T13.1・T14.1)。
//! 表 (`TABLE`) とカウンタは親の `dns` にあり、ここからそのまま触る。T21.7 で `dns.rs` から移した
//! (関数の本体は変えていない。親から呼ぶものだけ `pub(super)`)。T34.54 で `dns/warm.rs` に置き直し、
//! 答えの集合の比べ方 (`addrs_changed`) は `entry` へ移した。
//! T44.6 で期限切れの負の行の定期掃除、`unchanged_streak` による引き直しバックオフ、`pool::resolve` 経由化を足した。

use super::{
    CHANGES, Entry, MAX_WARM, OVERLAP_BACKOFF_CAP, REFRESH_FAILURES, REFRESH_LATE,
    REFRESH_LATE_AFTER, REFRESH_US_MAX, REFRESH_US_SUM, REFRESHES, TABLE, WARM_EVICTED, WARM_QUEUE,
    addrs_changed, addrs_overlap, effective_ttl, negative_ttl, pool, serve_stale,
    sweep_expired_negatives_in, sweep_idle_entries_in, ttl, warm_window,
};
use crate::log_warn;
use crate::sync::LockExt;
use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

/// 期限切れの負のキャッシュ専用行を掃除する間隔 (5 分。T44.6)。
const NEGATIVE_SWEEP_INTERVAL: Duration = Duration::from_secs(300);

/// 期限前に裏で引き直し始める齢 (TTL の 3/4)。warm な名前の引き直しの周期でもある。
///
/// `ttl * 3 / 4` と書くと大きな TTL で乗算が溢れるので引き算で出す。
pub(super) fn refresh_after(ttl: Duration) -> Duration {
    ttl - ttl / 4
}

/// 表 (`TABLE`) から期限切れの負のキャッシュ専用行を掃除する (T44.6)。
/// 掃除した行数を返す (`misses_by_kind` カウンタには触らない)。
pub(super) fn sweep_expired_negatives(now: Instant) -> usize {
    let neg = negative_ttl();
    let mut guard = TABLE.locked();
    match guard.as_mut() {
        Some(table) => sweep_expired_negatives_in(table, now, neg),
        None => 0,
    }
}

/// 表 (`TABLE`) から `serve_stale` 窓 + 猶予 (族の記憶ありは 24 時間) を過ぎた
/// 長期未使用エントリを掃除する (T45.11)。掃除した行数を返す。
pub(super) fn sweep_idle_entries(now: Instant) -> usize {
    let stale_window = serve_stale();
    let mut guard = TABLE.locked();
    match guard.as_mut() {
        Some(table) => sweep_idle_entries_in(table, now, stale_window),
        None => 0,
    }
}

/// warm の待ち行列を空にし、表の印も下ろす (`clear` と `PROXY_DNS_WARM_SECS=0`)。
pub(super) fn warm_clear() {
    let mut guard = TABLE.locked();
    let mut q = WARM_QUEUE.locked();
    if let Some(table) = guard.as_mut() {
        for (_, key) in q.iter() {
            if let Some(e) = table.get_mut(key) {
                e.warm = false;
                e.next_refresh = None;
            }
        }
    }
    q.clear();
}

/// この名前を warm にする (**表の鍵を握ったまま**呼ぶ。T14.1)。
///
/// 満杯 ([`MAX_WARM`]) なら**最後の使用がいちばん古い**名前を 1 つ外す。表から消えた名前が
/// 待ち行列に残っていれば、それを先に外す (`Option` の順で `None` が最小になる)。
pub(super) fn warm_promote(
    table: &mut HashMap<String, Entry>,
    key: &str,
    now: Instant,
    ttl: Duration,
) {
    let streak = table.get(key).map_or(0, |e| e.unchanged_streak);
    let at = now + refresh_after(effective_ttl(ttl, streak));
    let mut q = WARM_QUEUE.locked();
    // 同じ名前が 2 件並ばないように、古い予定があれば先に外す (表から追い出されて
    // 作り直された名前など)
    if let Some(old) = q.iter().find(|(_, k)| k == key).cloned() {
        q.remove(&old);
    }
    if q.len() >= MAX_WARM
        && let Some(victim) = q
            .iter()
            .min_by_key(|(_, k)| table.get(k.as_str()).map(|e| e.last_used))
            .cloned()
    {
        q.remove(&victim);
        if let Some(e) = table.get_mut(&victim.1) {
            // 満杯で押し出した回数 (T16.0。要求の経路の例外。上の `WARM_EVICTED` を参照)。
            // 表から既に消えた名前の予定を外しただけのときは warm を押し出していないので数えない
            WARM_EVICTED.fetch_add(1, Ordering::Relaxed);
            e.warm = false;
            e.next_refresh = None;
        }
    }
    q.insert((at, key.to_string()));
    if let Some(e) = table.get_mut(key) {
        e.warm = true;
        e.next_refresh = Some(at);
    }
}

/// `refresher` スレッドの次の仕事。
enum Next {
    /// この名前を裏で引き直す (`refreshing` は立てたあと)。2 つ目は**予定の時刻からの
    /// 遅れ** (T15.0)。予定は待ち行列の鍵そのものなので、ここでしか測れない
    Refresh(String, Duration),
    /// 次の期限までこれだけ待つ
    Wait(Duration),
    /// warm な名前が無い (次の定期掃除または要求が来るまで眠る)
    Idle,
}

/// 待ち行列の先頭を見て、期限が来ていれば 1 件処理する (T14.1)。
///
/// 使われなくなった名前 (最後の使用から窓を過ぎた) はここで warm を外す = 引き直しが止まる。
/// **鍵は `TABLE` → `WARM_QUEUE` の順**。引き直しそのものは鍵を放してから呼び出し側がやる。
fn warm_next(now: Instant) -> Next {
    let ttl = ttl();
    let window = warm_window();
    let mut guard = TABLE.locked();
    let table = guard.get_or_insert_with(HashMap::new);
    let mut q = WARM_QUEUE.locked();
    loop {
        let Some(first) = q.first().cloned() else {
            return Next::Idle;
        };
        if first.0 > now {
            return Next::Wait(first.0 - now);
        }
        q.remove(&first);
        let (due, key) = first;
        let Some(e) = table.get_mut(&key) else {
            // 表から消えた名前 (`MAX_ENTRIES` で追い出された) は黙って落とす
            continue;
        };
        if !e.warm || ttl.is_zero() || window.is_zero() || now.duration_since(e.last_used) >= window
        {
            // 窓の外に出た = 誰も使っていない。ここで止める (引き直し続けない)
            e.warm = false;
            e.next_refresh = None;
            continue;
        }
        let at = now + refresh_after(effective_ttl(ttl, e.unchanged_streak));
        e.next_refresh = Some(at);
        q.insert((at, key.clone()));
        if e.refreshing {
            // 要求の経路が既に引き直しを頼んでいる。二重には引かない
            continue;
        }
        e.refreshing = true;
        // 予定 (`due`) からどれだけ遅れて取り出せたか。前の引き直しが詰まっていれば
        // ここに出る (T15.0)
        return Next::Refresh(key, now.saturating_duration_since(due));
    }
}

/// `dns-refresh` スレッドへの用件。
enum Msg {
    /// この名前を 1 回だけ引き直す (期限前の先回り。T13.1)
    Refresh(String),
    /// warm な名前が増えた / 期限が早まった。待ち時間を計算し直す (T14.1)
    Wake,
}

/// 裏で引き直す名前の受け口。**最初の引き直しのときに遅延起動する** (引き直しが 1 回も
/// 起きないプロセスではスレッドを作らない)。要求ごとにスレッドを起こさないための 1 本で、
/// プロファイル (`--lite`) に依らず同じ。スレッドが作れなかったら `None` (以後は先回りせず、
/// 今までどおり期限切れの同期のミスで引き直す)。
static REFRESHER: OnceLock<Option<Sender<Msg>>> = OnceLock::new();

/// `dns-refresh` スレッドへの送り口 (無ければ遅延起動する)。
fn refresher() -> Option<&'static Sender<Msg>> {
    REFRESHER
        .get_or_init(|| {
            let (tx, rx) = mpsc::channel::<Msg>();
            match thread::Builder::new()
                .name("dns-refresh".into())
                .spawn(move || refresher_loop(rx))
            {
                Ok(_) => Some(tx),
                Err(e) => {
                    log_warn!(None, "could not start the dns-refresh thread: {}", e);
                    None
                }
            }
        })
        .as_ref()
}

/// 裏の引き直しをする 1 本のスレッド。**warm な名前の待ち行列の期限または定期掃除の時刻まで眠り**、
/// その間に来た用件 (先回りの依頼・起こし) を捌く。送り口は `OnceLock` の中で
/// 生き続けるので、この繰り返しは終わらない。
fn refresher_loop(rx: mpsc::Receiver<Msg>) {
    let mut next_sweep = Instant::now() + NEGATIVE_SWEEP_INTERVAL;
    loop {
        let now = Instant::now();
        if now >= next_sweep {
            sweep_expired_negatives(now);
            sweep_idle_entries(now);
            next_sweep = now + NEGATIVE_SWEEP_INTERVAL;
        }
        let next = warm_next(now);
        let got = match next {
            Next::Refresh(key, late) => {
                // 予定より大きく遅れて始まった = 前の引き直し (1 回 約 2 秒のことがある)
                // が詰まっていた。**引き直しの前に数える** (T15.0)
                if late >= REFRESH_LATE_AFTER {
                    REFRESH_LATE.fetch_add(1, Ordering::Relaxed);
                }
                refresh_one(&key, false);
                // 期限の来た名前が他にもあるかもしれないので、すぐ次を見る
                continue;
            }
            Next::Wait(d) => {
                let until_sweep = next_sweep.saturating_duration_since(now);
                match rx.recv_timeout(d.min(until_sweep)) {
                    Ok(m) => Some(m),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
            Next::Idle => {
                let until_sweep = next_sweep.saturating_duration_since(now);
                match rx.recv_timeout(until_sweep) {
                    Ok(m) => Some(m),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
        };
        if let Some(Msg::Refresh(host)) = got {
            refresh_one(&host, true);
        }
    }
}

/// 裏の引き直しを頼む。**表の鍵を放してから呼ぶこと** (送り先が詰まっても表を止めない)。
pub(super) fn request_refresh(key: String) {
    match refresher() {
        // 送れなかった (スレッドが無い) ときは旗を戻す。戻さないとこの名前は
        // 二度と先回りされない
        Some(tx) => {
            if let Err(back) = tx.send(Msg::Refresh(key))
                && let Msg::Refresh(k) = back.0
            {
                clear_refreshing(&k);
            }
        }
        None => clear_refreshing(&key),
    }
}

/// warm な名前が増えたことを `dns-refresh` スレッドに伝える (待ち時間の計算し直し)。
/// **表の鍵を放してから呼ぶこと**。
pub(super) fn wake_refresher() {
    if let Some(tx) = refresher() {
        let _ = tx.send(Msg::Wake);
    }
}

/// 裏で 1 回引き直して表に書き戻す (`dns-refresh` スレッドの中だけ)。
///
/// **ミスとしては数えない**: 利用者はこの時間を待っていないので、`misses` と
/// `miss_avg_ms` (`sorahost_dns_seconds_*`) に混ぜると「ミス 1 回の値段」が読めなくなる。
///
/// `requested` は要求の経路が頼んだ 1 回 ([`request_refresh`]。頼む前に表の `refreshing` を立てる)。
/// そのときは**旗が立っていない項目には触らない**: 頼んだあとで `clear()` された名前に同じ名前の
/// 新しい項目ができていても、前の頼みで引き直して数えない (T28.39。旗は新しい項目が自分で頼む
/// ときにしか立たない)。keep-warm の待ち行列から来る分 (`false`) は旗を使わないので今までどおり。
pub(super) fn refresh_one(key: &str, requested: bool) {
    // 引き直しにかかった時間 (T15.0)。下の `now` と引き算するので時計は 1 回増えるだけ
    let t0 = Instant::now();
    // 要求経路より短い専用タイムアウト (`pool::resolve_refresh`) を通すことで、
    // 詰まった 1 件が `dns-refresh` 待ち行列や `dns-resolve` 枠を長期占有しないようにする (T44.6・T45.12)。
    // `getaddrinfo` にポート (サービス) は渡らないため 0 でよい。
    let result = pool::resolve_refresh(key, 0);
    let now = Instant::now();
    // `result` は下の `if let Ok(addrs)` で move されるので、先に控える (T15.0)
    let failed = result.is_err();
    let us = now
        .saturating_duration_since(t0)
        .as_micros()
        .min(u64::MAX as u128) as u64;
    // 答えが変わったか。**数える (原子操作) のは鍵を放してから** (T12.4)
    let mut changed = false;
    {
        let mut guard = TABLE.locked();
        let Some(entry) = guard.as_mut().and_then(|t| t.get_mut(key)) else {
            // 途中で `clear()` された。引き直した答えを蘇らせない
            return;
        };
        if requested && !entry.refreshing {
            // 頼んだあとで `clear()` され、同じ名前の新しい項目ができた (T28.39)
            return;
        }
        entry.refreshing = false;
        entry.refreshes += 1;
        if let Ok(addrs) = result {
            // 答えが変わっていれば差し替える。族の記憶 (T12.1) は引き継ぐ。
            // **変わったことも数える** (T14.37): ここは元の答えを手元に持っている
            // 唯一の場所で、比較の費用は既に取っている鍵の内側の数本の比較だけ
            let had_addrs = !entry.addrs.is_empty();
            changed = addrs_changed(&entry.addrs, &addrs);
            entry.changes += u64::from(changed);
            if changed {
                if had_addrs && addrs_overlap(&entry.addrs, &addrs) {
                    // 回転 CDN プール (旧答えの一部が残る): 完全切替ではないので上限 4 倍 (240 秒) まで緩める (T45.2)
                    entry.unchanged_streak = entry
                        .unchanged_streak
                        .saturating_add(1)
                        .min(OVERLAP_BACKOFF_CAP);
                } else {
                    entry.unchanged_streak = 0;
                }
            } else if had_addrs {
                entry.unchanged_streak = entry.unchanged_streak.saturating_add(1);
            }
            entry.addrs = addrs;
            entry.resolved_at = now;
            entry.failed_at = None;
        }
        // 失敗したら古い答えをそのまま残す (`resolved_at` も動かさないので、期限が来たら
        // 今までどおり同期で引き直す)。**失敗も覚えない** — 裏の失敗で利用者の経路に
        // エラーを配らないため
    }
    REFRESHES.fetch_add(1, Ordering::Relaxed);
    REFRESH_US_SUM.fetch_add(us, Ordering::Relaxed);
    REFRESH_US_MAX.fetch_max(us, Ordering::Relaxed);
    if failed {
        // 失敗しても `resolved_at` は動かさない (上のコメント) ので、この名前は次の
        // 期限でミスになる。**warm なら `misses_by_kind.warm_stale`** に出る
        REFRESH_FAILURES.fetch_add(1, Ordering::Relaxed);
    }
    if changed {
        CHANGES.fetch_add(1, Ordering::Relaxed);
    }
}

/// 引き直しの旗を下ろす (頼めなかったとき)。
fn clear_refreshing(key: &str) {
    if let Some(e) = TABLE.locked().as_mut().and_then(|t| t.get_mut(key)) {
        e.refreshing = false;
    }
}
