//! ワーカースレッドの生成・実行ループ・終了ガード (T49.33)。

use super::*;

/// 接続スレッド (`conn`、スタック [`STACK_SIZE`]) を 1 本起こし、`body` を回させる。
///
/// 起こせたら最初の仕事を `first` (`body` が受け取る受け口の送り口) へ渡す。起こせなければ
/// 仕事を呼び出し元へ返す (送るのは起こしたあと = 起こせなかった仕事は手元に残る)。
pub(super) fn spawn_conn_thread(
    job: Job,
    first: Sender<Job>,
    body: impl FnOnce() + Send + 'static,
) -> Result<(), Job> {
    let spawned = thread::Builder::new()
        .name("conn".into())
        .stack_size(STACK_SIZE)
        .spawn(body);
    match spawned {
        Ok(_) => first.send(job).map_err(|e| e.0),
        Err(_) => Err(job),
    }
}

/// 待ち行列から取り出した仕事の「待った時間」を数えて中身を返す (T14.3)。
pub(super) fn take_queued((at, job): (Instant, Job)) -> Job {
    crate::sync::note_queue_wait(at.elapsed().as_millis().min(u64::MAX as u128) as u64);
    job
}

/// 生きているスレッド 1 本ぶんの席の番人。落ちると席が戻る (パニックしても通る)。
pub(super) struct Live(pub(super) Arc<Workers>);

impl Drop for Live {
    fn drop(&mut self) {
        self.0.release();
    }
}

/// 仕事を 1 つこなすたびに空き置き場へ戻り、`IDLE_TIMEOUT` 何も来なければ終わる。
pub(super) fn worker_loop(workers: &Arc<Workers>, slot: Arc<WorkerSlot>) {
    worker_loop_with(workers, slot, IDLE_TIMEOUT);
}

/// タイムアウトを差し替えられる本体 (試験で 300 秒待たずに期限切れを確かめる。T44.7)。
pub(super) fn worker_loop_with(
    workers: &Arc<Workers>,
    slot: Arc<WorkerSlot>,
    idle_timeout: Duration,
) {
    let my_id = workers.next_id.fetch_add(1, Ordering::Relaxed);
    let mut job = match slot.recv_timeout(Duration::from_secs(5)) {
        Some(j) => j,
        None => return,
    };
    loop {
        job();
        {
            let mut inner = workers
                .inner
                .locked_counted(&crate::sync::LOCK_CONTENDED[crate::sync::LOCK_WORKERS]);
            // 上限で待たせている仕事があれば、空き置き場へ戻らずそのまま次を取る
            if let Some(next) = inner.queue.pop_front() {
                drop(inner);
                job = take_queued(next);
                continue;
            }
            // 上限が下がっていたら (T11.6) 空き置き場へ戻らずに終わる。走っている仕事は
            // 殺さないので、こうして**仕事を終えたスレッドから 1 本ずつ**自然に減らす
            let cap = workers.max_threads();
            if cap != 0 && inner.live > cap {
                let live = inner.live;
                drop(inner);
                log_debug!(
                    None,
                    "worker thread exiting ({} live over the limit of {})",
                    live,
                    cap
                );
                return;
            }
            if inner.idle.len() >= MAX_IDLE {
                let idle_len = inner.idle.len();
                drop(inner);
                log_debug!(None, "worker thread exiting ({} already idle)", idle_len);
                return;
            }
            inner.idle.push((my_id, Arc::clone(&slot)));
            workers.sync_busy(&inner);
        }
        match slot.recv_timeout(idle_timeout) {
            Some(j) => job = j,
            None => {
                // T45.30 / T48.0: 時間切れで抜ける前に自 slot を `inner.idle` から外し、
                // 死んだ受け口が滞留するのを防ぐ。既に submit が自 slot を pop 済みだった
                // 場合は、直後に書かれた仕事をロック下で取りこぼさずに受け取る。
                let removed = {
                    let mut inner = workers
                        .inner
                        .locked_counted(&crate::sync::LOCK_CONTENDED[crate::sync::LOCK_WORKERS]);
                    if let Some(pos) = inner.idle.iter().rposition(|(id, _)| *id == my_id) {
                        inner.idle.remove(pos);
                        workers.sync_busy(&inner);
                        true
                    } else {
                        false
                    }
                };
                if !removed {
                    if let Some(j) = slot.try_take() {
                        job = j;
                        continue;
                    }
                    if let Some(j) = slot.recv_timeout(Duration::from_secs(1)) {
                        job = j;
                        continue;
                    }
                }
                return;
            }
        }
    }
}
