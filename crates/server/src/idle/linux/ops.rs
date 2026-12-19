//! `IdleWatch` の epoll 武装・回収・追い出し・終了操作 (T49.2)。

use super::*;

impl IdleWatch {
    /// 記述子をまとめて `EPOLLONESHOT` で epoll に武装する (T45.71)。
    ///
    /// `prefer_mod` が真なら `EPOLL_CTL_MOD` を先に試し、`ENOENT` なら `EPOLL_CTL_ADD` に
    /// フォールバックする。偽なら `ADD` を先に試し、`EEXIST` なら `MOD` にフォールバックする。
    /// 途中で失敗したら武装済みの記述子を外して返す。
    pub(super) fn arm_fds(&self, fds: &[RawFd], key: u64, prefer_mod: bool) -> io::Result<()> {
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
    pub(super) fn del_fds(&self, fds: &[RawFd]) {
        for &fd in fds {
            let _ = self.epoll.delete(fd);
        }
    }

    pub(super) fn publish_counts(&self, total: usize, tunnels: usize) {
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
    pub(super) fn drain_events_and_expired(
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
    pub(super) fn next_timeout(&self, now: Instant) -> i32 {
        let next_deadline = self.inner.locked().order.first().map(|(d, _)| d);
        timeout_ms(next_deadline, now)
    }

    /// 監視スレッドが終わるときに、預かっているものを全部閉じて以後の park を断る。
    pub(super) fn shut_down(&self) {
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
    pub(super) fn resume_conn(&self, mut conn: Box<Conn>) {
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
    pub(super) fn resume_tunnel(&self, idle: Box<tunnel::Idle>) {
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
