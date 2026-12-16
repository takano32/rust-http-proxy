//! 監視スレッド本体 (`watch_loop`) と HTTP 起床時の処理。

use std::io;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use crate::Conn;
use crate::recent::{CloseReason, ConnState};
use crate::sys::{EPOLLERR, EPOLLIN, EpollEvent};
use crate::tunnel;
use crate::workers::Job;
use crate::{log_debug, log_error};

use super::state::Parked;
use super::{EXPIRE_BATCH, IdleWatch, MAX_EVENTS, WAKE_TOKEN, timeout_ms};

pub(super) fn watch_loop(watch: &Arc<IdleWatch>) {
    let mut events = [EpollEvent::default(); MAX_EVENTS];
    let mut ready: Vec<(Parked, u32)> = Vec::with_capacity(64);
    let mut expired: Vec<Parked> = Vec::with_capacity(EXPIRE_BATCH);
    let mut jobs: Vec<Job> = Vec::with_capacity(64);
    let mut timeout = watch.next_timeout(Instant::now());
    log_debug!(None, "idle connection watcher started");
    loop {
        let n = match watch.epoll.wait(&mut events, timeout) {
            Ok(n) => n,
            Err(e) => {
                log_error!(None, "epoll_wait failed: {}", e);
                return;
            }
        };
        let mut woke = false;
        for ev in &events[..n] {
            if ev.token() == WAKE_TOKEN {
                woke = true;
                break;
            }
        }
        if woke {
            // 呼び鈴を下ろしてから `waker_armed` を戻し、その後に `inner` を取ることで
            // 取りこぼしを防ぎつつ重複 `write(eventfd)` を合流させる (T45.6)
            watch.waker.drain();
            watch.waker_armed.store(false, Ordering::SeqCst);
        }

        let now = Instant::now();
        ready.clear();
        expired.clear();
        let (next_deadline, counts) =
            watch.drain_events_and_expired(&events[..n], now, &mut ready, &mut expired);
        if let Some((total, tunnels)) = counts {
            watch.publish_counts(total, tunnels);
        }

        let mut closed = 0usize;
        for (what, ev_mask) in ready.drain(..) {
            // 預かっていた時間を足す (`/recent`。T14.4、ロック外で実行)
            what.on_unpark();
            match what {
                Parked::Http(conn) => {
                    if on_http_event_batched(conn, ev_mask, &mut jobs) {
                        closed += 1;
                    }
                }
                // トンネルは EPOLLIN が無い (HUP / ERR だけの) ときもワーカーへ戻す。
                // 閉じるのに shutdown・アクセスログ・統計が要るため
                Parked::Tunnel(idle) => {
                    if let Some(s) = idle.slot() {
                        s.set_state(ConnState::Queued);
                    }
                    jobs.push(Box::new(move || tunnel::resume(idle)));
                }
            }
        }
        if closed > 0 {
            log_debug!(
                None,
                "closing {} connections the client went away on",
                closed
            );
        }

        if !expired.is_empty() {
            log_debug!(
                None,
                "closing {} parked connections past their deadline",
                expired.len()
            );
            for what in expired.drain(..) {
                // 期限切れは未発火なので epoll から明示的に外してから落とす (ロック外)
                let (fds, fd_n) = what.fds();
                watch.del_fds(&fds[..fd_n]);
                what.on_unpark();
                what.set_close(what.expired_reason());
                match what {
                    Parked::Http(conn) => {
                        conn.finish(CloseReason::KeepaliveTimeout);
                        drop(conn);
                    }
                    Parked::Tunnel(idle) => {
                        jobs.push(Box::new(move || tunnel::expire(idle)));
                    }
                }
            }
        }

        // 溜まった起床・期限切れトンネルの仕事を 1 回の `LOCK_WORKERS` 取得で一括投入 (T45.6)
        if !jobs.is_empty() {
            let failed = watch.workers.run_batch(&mut jobs);
            if !failed.is_empty() {
                log_error!(
                    None,
                    "no thread to resume or close {} parked connections; closing",
                    failed.len()
                );
                drop(failed);
            }
        }

        timeout = timeout_ms(next_deadline, now);
    }
}

/// 起こされた keep-alive 接続を、閉じるかバッチ実行キューへ積む。ここで閉じたら `true`。
fn on_http_event_batched(mut conn: Box<Conn>, events: u32, jobs: &mut Vec<Job>) -> bool {
    if close_dead_or_eof_http(&conn, events) {
        drop(conn);
        return true;
    }
    conn.set_state(ConnState::Queued);
    conn.mark_queued();
    jobs.push(Box::new(move || crate::run_conn(conn)));
    false
}

/// 起こされた keep-alive 接続を、閉じるかワーカーへ戻す (`early_events` 経路用)。
pub(super) fn on_http_event(watch: &IdleWatch, conn: Box<Conn>, events: u32) -> bool {
    if close_dead_or_eof_http(&conn, events) {
        drop(conn);
        return true;
    }
    watch.resume_conn(conn);
    false
}

/// エラーまたは EOF で起こされた keep-alive 接続をその場で閉じるべきか判定し、
/// 閉じる場合は終了理由を記録して `true` を返す。
fn close_dead_or_eof_http(conn: &Conn, events: u32) -> bool {
    // ソケットにエラーが溜まっている (T14.52)。TCP keepalive が
    // 尽きた相手は `EPOLLERR` で起こされ、保留エラーが `ETIMEDOUT`
    // になっている。**`EPOLLIN` も一緒に立つ** (カーネルが受信を
    // 閉じた扱いにする) ので下の枝では拾えず、ワーカーを起こして
    // 読ませても errno が返るだけなので、ここで閉じる。
    // `ETIMEDOUT` は「相手が黙って消えた」= `client_dead`、それ以外
    // (`ECONNRESET` など) は今までどおり原因つきのエラーとして残す。
    // `getsockopt(SO_ERROR)` を引くのは **`EPOLLERR` が立った回だけ**
    // (ふつうの起床には 1 命令も増えない)
    if events & EPOLLERR != 0
        && let Some(err) = conn.take_client_error()
    {
        conn.finish(if err.kind() == io::ErrorKind::TimedOut {
            CloseReason::ClientDead
        } else {
            CloseReason::error_from_io(&err)
        });
        return true;
    }
    if events & EPOLLIN == 0 {
        // 読めるものが無いのに知らせが来た = 相手が黙って切った。
        // わざわざワーカーを起こして 0 バイトを読ませる必要はない
        // (水準通知なので、データがあれば必ず EPOLLIN も立つ)
        conn.finish(CloseReason::ClientEof);
        return true;
    }
    false
}
