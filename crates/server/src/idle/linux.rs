mod state;
mod watch;

use state::{Entry, InFlightGuard, Inner, Order, Parked};
use watch::{on_http_event, watch_loop};

use super::*;
use std::collections::HashMap;
use std::os::fd::RawFd;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::thread;

use crate::recent::{CloseReason, ConnState};
use crate::sync::LockExt;
use crate::sys::{EPOLLIN, EPOLLONESHOT, EPOLLRDHUP, Epoll, EpollEvent, EventFd};
use crate::tunnel;
use crate::{log_debug, log_error, log_warn};

/// 1 回の `epoll_wait` で受け取る事象の上限。
const MAX_EVENTS: usize = 256;
/// 預けるときの epoll 関心事象。
///
/// `EPOLLONESHOT` を付けておくことで、発火と同時にカーネル側で自動的に無効化される
/// (T45.71)。通常の起床時に `EPOLL_CTL_DEL` を発行する必要がなくなり、再預け時は
/// `EPOLL_CTL_MOD` だけで再武装できるため、1 keep-alive サイクルあたりの epoll
/// システムコールが半減する (`ADD + DEL` → `MOD` のみ)。
const PARK_EVENTS: u32 = EPOLLIN | EPOLLRDHUP | EPOLLONESHOT;
/// 呼び鈴 (eventfd) の目印。預かりものの鍵は 1 から配るので 0 とは重ならない。
///
/// **預かりが 0 のとき `epoll_wait` は無期限に眠る** (T29.23。以前は 1 秒ごとに起きて
/// いて、暇な `--lite` の CPU のほぼ全部がこれだった)。眠っている間に預けられたもの、
/// および**いまの先頭より早い期限**で預けられたもの (設定を読み直して keepalive が
/// 短くなった直後) は、預ける側が呼び鈴を鳴らして待ち時間を計り直させる。
/// 新しく預かる接続の期限はふつう既存のどれより後なので、預かりがあるときに鳴ることは
/// まず無い。
const WAKE_TOKEN: u64 = 0;
/// 期限切れを 1 周で何本まで片づけるか。
///
/// 監視スレッドが `epoll_wait` に戻るまでの間、読めるようになった接続は待たされる。
/// TCP 接続の `close(2)` はこの機械で 1 本 10.8 us (Cortex-A78) / 64.0 us (A55)
/// かかるので、上限なしに落とすと 4,096 本で 42 ms / 262 ms 止まる。計測済みの
/// forward p99 は 1.33 ms なので、それを越えない 16 本 (A55 でも 1.0 ms) で切る。
/// 残りは次の周回で片づく (期限が過ぎていれば [`timeout_ms`] が 0 を
/// 返すのですぐ戻り、しかもその 1 回で溜まった EPOLLIN も拾えるので、
/// 生きている接続が期限切れの列に割り込める)。
const EXPIRE_BATCH: usize = 16;

// **起床側 (`EPOLLIN` で引き上げるほう) は束ねていない** (T10.5 で検討した)。
// 期限切れと違って監視スレッドの中で `close(2)` をするわけではなく、`Workers` へ
// 渡すだけなので、1 周の本数を絞っても監視スレッドが止まる時間は変わらない。
// 一斉に起こされてスレッドが跳ねる問題は `Workers` の「生きているスレッドの上限」で
// 止めてある (上限に達したぶんは待ち行列で待つ)。ここで絞ると、渡すのを次の周回へ
// 遅らせて起こされた接続の待ち時間を延ばすだけになる。

/// アイドル接続の預かり所。プロセス全体で 1 つ持つ。
pub struct IdleWatch {
    epoll: Epoll,
    /// 眠っている監視スレッドを起こす呼び鈴 ([`WAKE_TOKEN`])
    waker: EventFd,
    /// 呼び鈴がすでに鳴らされ、監視スレッドがまだ読み取っていないか (T45.6)。
    /// 複数ワーカーが同時に早い期限を預けても `eventfd` への `write(2)` を 1 回に合流させる。
    waker_armed: AtomicBool,
    /// 監視スレッドが生きているかの高速判定用 (最終確認は `inner.alive` で行う)。
    alive: AtomicBool,
    /// 次に配る鍵 (ロック外で採番する。0 は [`WAKE_TOKEN`] のため 1 から始める)。
    next_key: AtomicU64,
    /// ロック外で `epoll_ctl` 実行中〜`entries` 挿入完了前のワーカー数 (T45.7)。
    in_flight: AtomicUsize,
    /// バースト時のトンネルアイドル短縮に使う上限と閾値 (%) (T46.15)。
    max_conns: AtomicUsize,
    burst_percent: AtomicUsize,
    inner: Mutex<Inner>,
    workers: Arc<Workers>,
    metrics: Arc<Metrics>,
}

/// 暇になったトンネルの預け先。
///
/// 依存の向きが 本体 → `proxy-tunnel` なので、トンネル側はこの型を知らない
/// (trait 越しに預けて、起きたら `tunnel::resume` で戻す)。
/// 負荷に応じたトンネルの有効アイドル期限 (T46.15)。
///
/// `active_conns` が `max_conns` の `burst_percent`% (既定 50%) を超えると 120 秒へ、
/// 75% を超えると 60 秒へ短縮し、503 に達する前にアイドルなトンネルを回収する。
pub(crate) fn effective_tunnel_idle(
    base: std::time::Duration,
    active_conns: usize,
    max_conns: usize,
    burst_percent: usize,
) -> std::time::Duration {
    if base.is_zero() || max_conns == 0 {
        return base;
    }
    let pct = active_conns.saturating_mul(100) / max_conns;
    if pct >= 75 {
        base.min(std::time::Duration::from_secs(60))
    } else if burst_percent > 0 && pct >= burst_percent {
        base.min(std::time::Duration::from_secs(120))
    } else {
        base
    }
}

/// 低負荷 (ワーカー稼働率 < 50%) かつ低 RTT (< 30 ms) なら `park_grace` を 25 ms へ延長し、
/// 高負荷時は `base` (既定 3 ms) に戻す (T46.11)。
#[cfg(test)]
pub(crate) fn adaptive_park_grace(
    base: std::time::Duration,
    low_load: bool,
    peer_rtt_us: Option<u32>,
) -> std::time::Duration {
    const LOW_LOAD_GRACE: std::time::Duration = std::time::Duration::from_millis(25);
    const LOW_RTT_MAX_US: u32 = 30_000;
    if base.is_zero() {
        return base;
    }
    if low_load && peer_rtt_us.is_some_and(|us| us < LOW_RTT_MAX_US) {
        base.max(LOW_LOAD_GRACE)
    } else {
        base
    }
}

impl tunnel::Park for IdleWatch {
    fn park(&self, idle: Box<tunnel::Idle>) -> Result<(), Box<tunnel::Idle>> {
        // バースト時はトンネルのアイドル期限を段階的に短縮する (T46.15)
        let deadline = match idle.idle_duration() {
            Some(base) => {
                let effective = effective_tunnel_idle(
                    base,
                    self.metrics.active_connections.load(Ordering::Relaxed),
                    self.max_conns.load(Ordering::Relaxed),
                    self.burst_percent.load(Ordering::Relaxed),
                );
                Instant::now().checked_add(effective)
            }
            None => idle.deadline(),
        };
        let Some(deadline) = deadline else {
            return Err(idle);
        };
        match self.park_any(Parked::Tunnel(idle), deadline) {
            Ok(()) => Ok(()),
            Err(Parked::Tunnel(idle)) => Err(idle),
            Err(Parked::Http(_)) => unreachable!("we passed a tunnel in"),
        }
    }

    fn low_load(&self) -> bool {
        self.workers.utilization_below(50)
    }
}

/// 次の期限から `epoll_wait` に渡す待ち時間 (ミリ秒) を計算する。
///
/// 預かりが 0 なら `-1` (無期限。T29.23)。先頭の期限の 1 ms 未満の端数は**切り上げる**
/// (切り捨てると期限の直前に 0 ms で起きて空回りする)。
fn timeout_ms(next_deadline: Option<Instant>, now: Instant) -> i32 {
    match next_deadline {
        Some(deadline) => {
            let us = deadline.saturating_duration_since(now).as_micros();
            (us.div_ceil(1000).min(i32::MAX as u128)) as i32
        }
        None => -1,
    }
}

impl IdleWatch {
    /// 監視スレッドを起こす。epoll が作れなければ `Err` (呼び出し側は旧経路へ)。
    pub fn start(workers: Arc<Workers>, metrics: Arc<Metrics>) -> io::Result<Arc<IdleWatch>> {
        let watch = Self::new_unstarted(workers, metrics)?;
        let w = Arc::clone(&watch);
        thread::Builder::new()
            .name("idle-watch".into())
            .spawn(move || {
                // 監視スレッドが死んだら預かっている接続を全部閉じ、以後は
                // park を断る (呼び出し側はスレッドで待つ元の経路に戻る)
                if catch_unwind(AssertUnwindSafe(|| watch_loop(&w))).is_err() {
                    log_error!(None, "idle connection watcher panicked");
                }
                log_error!(
                    None,
                    "idle connection watcher stopped; falling back to one thread per connection"
                );
                w.shut_down();
            })?;
        watch
            .metrics
            .park_watcher_alive
            .store(true, Ordering::Relaxed);
        Ok(watch)
    }

    fn new_unstarted(workers: Arc<Workers>, metrics: Arc<Metrics>) -> io::Result<Arc<IdleWatch>> {
        let epoll = Epoll::new()?;
        let waker = EventFd::new()?;
        epoll.add(waker.fd(), EPOLLIN, WAKE_TOKEN)?;
        Ok(Arc::new(IdleWatch {
            epoll,
            waker,
            waker_armed: AtomicBool::new(false),
            alive: AtomicBool::new(true),
            next_key: AtomicU64::new(1),
            in_flight: AtomicUsize::new(0),
            max_conns: AtomicUsize::new(0),
            burst_percent: AtomicUsize::new(50),
            inner: Mutex::new(Inner {
                alive: true,
                entries: HashMap::new(),
                order: Order::default(),
                early_events: HashMap::new(),
            }),
            workers,
            metrics,
        }))
    }

    /// keep-alive の接続を預ける。預かれたら `Ok(())`、断ったら `Err(conn)`
    /// (呼び出し側が続ける)。
    pub fn park(&self, conn: Box<Conn>, deadline: Instant) -> Result<(), Box<Conn>> {
        match self.park_any(Parked::Http(conn), deadline) {
            Ok(()) => Ok(()),
            Err(Parked::Http(conn)) => Err(conn),
            Err(Parked::Tunnel(_)) => unreachable!("we passed a connection in"),
        }
    }

    /// 預かっている数 (`/status` 用)。
    ///
    /// T45.7: `/status` のポーリングが `LOCK_PARK` を奪わないよう原子読み取りにする。
    pub fn parked(&self) -> usize {
        self.metrics.parked_connections.load(Ordering::Relaxed)
    }

    /// バースト時のトンネルアイドル短縮に使う同時接続上限とバースト閾値 (%) を更新する (T46.15)。
    pub fn update_burst_limits(&self, max_conns: usize, burst_percent: usize) {
        if self.max_conns.load(Ordering::Relaxed) != max_conns {
            self.max_conns.store(max_conns, Ordering::Relaxed);
        }
        if self.burst_percent.load(Ordering::Relaxed) != burst_percent {
            self.burst_percent.store(burst_percent, Ordering::Relaxed);
        }
    }

    /// 預かる。断ったら渡されたものをそのまま返す。
    ///
    /// T45.7: `epoll_ctl` や `ConnSlot` の更新 (`Instant::elapsed()` を含む)、
    /// メトリクス公開をすべて `self.inner` ロックの外へ出し、クリティカルセクションを
    /// `HashMap` / `BTreeSet` の挿入だけに縮める。
    /// `epoll_ctl` 直後に監視スレッドが先に発火を拾った場合は `in_flight` +
    /// `inner.early_events` で取りこぼしなく引き継ぐ。
    fn park_any(&self, mut what: Parked, deadline: Instant) -> Result<(), Parked> {
        if !self.alive.load(Ordering::Acquire) {
            return Err(what);
        }
        // `epoll_ctl` より前に `in_flight` を立てることで、監視スレッドが `entries` 挿入前に
        // 発火を受け取っても必ず `early_events` へ退避される。
        self.in_flight.fetch_add(1, Ordering::SeqCst);
        let mut in_flight_guard = InFlightGuard(&self.in_flight, true);
        let key = self.next_key.fetch_add(1, Ordering::Relaxed);
        let (fds, n) = what.fds();
        let prefer_mod = what.prefer_mod();
        if let Err(e) = self.arm_fds(&fds[..n], key, prefer_mod) {
            log_warn!(Some(what.id()), "cannot park this connection: {}", e);
            return Err(what);
        }
        what.mark_epoll_registered();
        // ロック外で `/connections` と `/recent` の状態を更新する (T45.7)
        what.set_state(ConnState::Parked);
        what.clear_tid();
        what.on_park();

        // 取り合いを数える (T14.3)。空いていれば `locked` と同じ費用
        let mut inner = self
            .inner
            .locked_counted(&crate::sync::LOCK_CONTENDED[crate::sync::LOCK_PARK]);
        if !inner.alive {
            in_flight_guard.1 = false;
            if self.in_flight.fetch_sub(1, Ordering::SeqCst) == 1 {
                inner.early_events.clear();
            }
            drop(inner);
            self.del_fds(&fds[..n]);
            what.on_unpark();
            return Err(what);
        }
        if let Some(ev_mask) = inner.early_events.remove(&key) {
            // `epoll_ctl` 直後にすでに発火していた: `entries` には入れず即座に処理する
            in_flight_guard.1 = false;
            if self.in_flight.fetch_sub(1, Ordering::SeqCst) == 1 {
                inner.early_events.clear();
            }
            drop(inner);
            what.on_unpark();
            match what {
                Parked::Http(conn) => {
                    on_http_event(self, conn, ev_mask);
                }
                Parked::Tunnel(idle) => self.resume_tunnel(idle),
            }
            return Ok(());
        }
        // いまの先頭より早い (預かりが 0 も含む) なら、眠っている監視スレッドを起こす
        let earliest = inner.order.first().is_none_or(|(d, _)| deadline < d);
        inner.order.insert(deadline, key, what.is_tunnel());
        inner.entries.insert(key, Entry { what, deadline });
        let parked_total = inner.entries.len();
        let parked_tunnels = inner.order.tunnels();
        in_flight_guard.1 = false;
        if self.in_flight.fetch_sub(1, Ordering::SeqCst) == 1 {
            inner.early_events.clear();
        }
        drop(inner);

        self.publish_counts(parked_total, parked_tunnels);
        // **鍵の外で鳴らす** (T45.6: すでに鳴っていれば合流する)
        if earliest {
            self.wake_if_needed();
        }
        Ok(())
    }

    /// 呼び鈴を鳴らす。すでに未読の起床通知があれば重複した `write(eventfd)` を省く (T45.6)。
    fn wake_if_needed(&self) {
        if !self.waker_armed.swap(true, Ordering::SeqCst) {
            self.waker.wake();
        }
    }

    /// 記述子をまとめて `EPOLLONESHOT` で epoll に武装する (T45.71)。
    ///
    /// `prefer_mod` が真なら `EPOLL_CTL_MOD` を先に試し、`ENOENT` なら `EPOLL_CTL_ADD` に
    /// フォールバックする。偽なら `ADD` を先に試し、`EEXIST` なら `MOD` にフォールバックする。
    /// 途中で失敗したら武装済みの記述子を外して返す。
    fn arm_fds(&self, fds: &[RawFd], key: u64, prefer_mod: bool) -> io::Result<()> {
        for (i, &fd) in fds.iter().enumerate() {
            let res = if prefer_mod {
                match self.epoll.modify(fd, PARK_EVENTS, key) {
                    Ok(()) => Ok(()),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        self.epoll.add(fd, PARK_EVENTS, key)
                    }
                    Err(e) => Err(e),
                }
            } else {
                match self.epoll.add(fd, PARK_EVENTS, key) {
                    Ok(()) => Ok(()),
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                        self.epoll.modify(fd, PARK_EVENTS, key)
                    }
                    Err(e) => Err(e),
                }
            };
            if let Err(e) = res {
                for &armed in &fds[..i] {
                    let _ = self.epoll.delete(armed);
                }
                return Err(e);
            }
        }
        Ok(())
    }

    /// 記述子をまとめて epoll から外す (期限切れ・追い出し・終了時のみ。通常起床では不要)。
    fn del_fds(&self, fds: &[RawFd]) {
        for &fd in fds {
            let _ = self.epoll.delete(fd);
        }
    }

    fn publish_counts(&self, total: usize, tunnels: usize) {
        self.metrics
            .parked_connections
            .store(total, Ordering::Relaxed);
        self.metrics
            .parked_tunnels
            .store(tunnels, Ordering::Relaxed);
    }

    /// 1 回のロック取得で、発火した事象の引き取り・期限切れの抽出・次の期限の取得を
    /// まとめて行う (T45.6 / T45.7)。
    ///
    /// `EPOLLONESHOT` により発火済みの記述子はカーネル側で自動的に無効化されているため、
    /// ここで `EPOLL_CTL_DEL` は発行しない (T45.71)。
    fn drain_events_and_expired(
        &self,
        events: &[EpollEvent],
        now: Instant,
        ready: &mut Vec<(Parked, u32)>,
        expired: &mut Vec<Parked>,
    ) -> (Option<Instant>, Option<(usize, usize)>) {
        let mut inner = self
            .inner
            .locked_counted(&crate::sync::LOCK_CONTENDED[crate::sync::LOCK_PARK]);
        let mut mutated = false;
        for ev in events {
            let key = ev.token();
            if key == WAKE_TOKEN {
                continue;
            }
            if let Some(entry) = inner.entries.remove(&key) {
                // 期限も必ず一緒に消す。残すと期限の集合だけが際限なく育つ
                inner
                    .order
                    .remove(entry.deadline, key, entry.what.is_tunnel());
                ready.push((entry.what, ev.events()));
                mutated = true;
            } else if self.in_flight.load(Ordering::SeqCst) > 0 {
                // `park_any` が `epoll_ctl` 済みでまだ `entries` に入れる前の発火を退避
                inner
                    .early_events
                    .entry(key)
                    .and_modify(|m| *m |= ev.events())
                    .or_insert(ev.events());
                if inner.early_events.len() > 256 {
                    let floor = self.next_key.load(Ordering::Relaxed).saturating_sub(4096);
                    inner.early_events.retain(|&k, _| k >= floor);
                }
            }
        }
        if self.in_flight.load(Ordering::SeqCst) == 0 && !inner.early_events.is_empty() {
            inner.early_events.clear();
        }

        while expired.len() < EXPIRE_BATCH {
            let Some((deadline, key)) = inner.order.first() else {
                break;
            };
            if deadline > now {
                break;
            }
            let Some(entry) = inner.entries.remove(&key) else {
                // 集合は常に一致するので来ないが、来たら期限だけ消して先へ進む (止まらないように)
                inner.order.remove(deadline, key, true);
                continue;
            };
            inner
                .order
                .remove(entry.deadline, key, entry.what.is_tunnel());
            expired.push(entry.what);
            mutated = true;
        }

        let next_deadline = inner.order.first().map(|(d, _)| d);
        let counts = mutated.then(|| (inner.entries.len(), inner.order.tunnels()));
        (next_deadline, counts)
    }

    /// 同時接続の上限に当たったとき、**暇なトンネル**の最古の 1 本を閉じて席を 1 つ空ける (T13.2)。
    /// 閉じたら `true`、閉じるものが無ければ `false` (呼び出し側は今までどおり 503)。
    ///
    /// **呼んだスレッド (accept したスレッド) がその場で落とす。** `Idle` が落ちると
    /// 両側のソケットが閉じ、同時接続数と `active_connections` の持ち分 (トンネルが
    /// 運んでいる `hold`) が**同期で**返る。監視スレッドに頼むと返るのが遅れて、
    /// 上限に当たった accept がそのまま 503 を返してしまう。
    ///
    /// **暇な keep-alive 接続 ([`Parked::Http`]) は閉じない**: 次の要求を待っているだけなので、
    /// 閉じると入れ違いで届いた要求を取りこぼす (クライアントからは 1 回失敗して見える)。
    ///
    /// 最古 = `deadline` が最小のトンネル。トンネルの期限は「預けた時刻 + アイドル期限」で、
    /// アイドル期限は全部のトンネルで同じ設定値なので、これが預けた順になる
    /// (`.env` で `PROXY_TUNNEL_IDLE_SECS` を変えた直後だけ前後しうるが、
    /// どれを選んでも「暇なトンネルを 1 本」であることは変わらない)。
    pub fn evict_oldest_tunnel(&self) -> bool {
        let (evicted, total, tunnels) = {
            let mut guard = self
                .inner
                .locked_counted(&crate::sync::LOCK_CONTENDED[crate::sync::LOCK_PARK]);
            let inner = &mut *guard;
            // トンネルだけの期限の順の先頭を取る (預かりの本数に依らない。T36.9)
            let Some((deadline, key)) = inner.order.oldest_tunnel() else {
                return false;
            };
            inner.order.remove(deadline, key, true);
            let Some(entry) = inner.entries.remove(&key) else {
                return false;
            };
            (entry.what, inner.entries.len(), inner.order.tunnels())
        };
        self.publish_counts(total, tunnels);
        // **鍵の外で epoll 解除・統計更新・close(2) を行う** (T45.7)
        let (fds, n) = evicted.fds();
        self.del_fds(&fds[..n]);
        evicted.on_unpark();
        evicted.set_close(CloseReason::Evicted);
        log_debug!(
            Some(evicted.id()),
            "closing the oldest idle tunnel to make room (connection limit reached)"
        );
        self.metrics.evicted_idle.fetch_add(1, Ordering::Relaxed);
        drop(evicted);
        true
    }

    /// 次の `epoll_wait` に渡す待ち時間 (ミリ秒)。初回ループ用。
    fn next_timeout(&self, now: Instant) -> i32 {
        let next_deadline = self.inner.locked().order.first().map(|(d, _)| d);
        timeout_ms(next_deadline, now)
    }

    /// 監視スレッドが終わるときに、預かっているものを全部閉じて以後の park を断る。
    fn shut_down(&self) {
        self.alive.store(false, Ordering::Release);
        let left: Vec<Parked> = {
            let mut inner = self.inner.locked();
            inner.alive = false;
            let left = inner.entries.drain().map(|(_, e)| e.what).collect();
            inner.order.clear();
            inner.early_events.clear();
            left
        };
        self.publish_counts(0, 0);
        self.metrics
            .park_watcher_alive
            .store(false, Ordering::Relaxed);
        // 監視スレッドが死んだので預かっていたものは全部閉じる (`/recent`。T14.4)
        for what in &left {
            let (fds, n) = what.fds();
            self.del_fds(&fds[..n]);
            what.on_unpark();
            what.set_close(CloseReason::Shutdown);
            if let Parked::Http(conn) = what {
                conn.finish(CloseReason::Shutdown);
            }
        }
        if !left.is_empty() {
            log_error!(None, "closing {} parked connections", left.len());
        }
        drop(left);
    }

    /// 読めるようになった keep-alive 接続を空いているワーカーへ戻す (early_events 経路用)。
    fn resume_conn(&self, mut conn: Box<Conn>) {
        let id = conn.id();
        conn.set_state(ConnState::Queued);
        conn.mark_queued();
        if self
            .workers
            .run(Box::new(move || crate::run_conn(conn)))
            .is_err()
        {
            log_error!(Some(id), "no thread to resume a parked connection; closing");
        }
    }

    /// 動きのあったトンネルを空いているワーカーへ戻す (early_events 経路用)。
    fn resume_tunnel(&self, idle: Box<tunnel::Idle>) {
        let id = idle.id();
        if let Some(s) = idle.slot() {
            s.set_state(ConnState::Queued);
        }
        if self
            .workers
            .run(Box::new(move || tunnel::resume(idle)))
            .is_err()
        {
            log_error!(Some(id), "no thread to resume a parked tunnel; closing");
        }
    }
}

#[cfg(test)]
mod tests;
