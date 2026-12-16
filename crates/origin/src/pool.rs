//! オリジンへの接続プール (keep-alive の再利用)。
//!
//! 上流 (`scheme://host:port`) ごとにアイドル接続を保持し、再利用前に生存確認をする。
//! 最後に返された接続から使う (LIFO) ので、古い接続は自然に期限切れで捨てられる。

use crate::sync::LockExt;
use std::collections::{HashMap, VecDeque};
use std::io::BufReader;
use std::net::TcpStream;

use crate::origin::OriginStream;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

struct Idle {
    stream: BufReader<OriginStream>,
    since: Instant,
    /// このソケットに今設定してあるタイムアウト (同じなら setsockopt を省く)
    timeout: Duration,
}

/// 捨てるアイドル接続を 1 本ずつ見せる先 (`Pool::on_discard`。T14.5)。
///
/// 引数は上流の鍵 (`scheme://host:port` = ホスト別統計の鍵と同じもの) と、
/// **まだ閉じていない**ソケット。本体クレートがここでカーネルの RTT を読んで
/// ホスト別統計に足す (このクレートは統計を知らないままでいられる)。
pub type OnDiscard = Box<dyn Fn(&str, &TcpStream) + Send + Sync>;

/// 接続プールの再利用・破棄の理由別内訳 (T45.14)。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PoolStats {
    /// 再利用に成功した回数 (`get` ヒット)
    pub hits: u64,
    /// 使えるアイドル接続が無く新規接続が必要だった回数 (`get` ミス)
    pub misses: u64,
    /// アイドル期限切れで破棄した本数 (`get` / `put` / `sweep`)
    pub discard_expired: u64,
    /// オリジン側が先に閉じていた (EOF) ため破棄した本数 (`get`)
    pub discard_peer_closed: u64,
    /// 読み残しバイトがあったため破棄した本数 (`get` / `put`)
    pub discard_stray_bytes: u64,
    /// 生存確認やタイムアウト設定の I/O エラーで破棄した本数 (`get`)
    pub discard_io_error: u64,
    /// 上限超過で押し出した / 格納を見送った本数 (`put`)
    pub discard_evicted: u64,
}

impl PoolStats {
    /// プールヒット率 (`hits / (hits + misses)`)。試行が 0 回なら `0.0`。
    pub fn hit_ratio(&self) -> f64 {
        let total = self.hits.saturating_add(self.misses);
        if total == 0 {
            0.0
        } else {
            self.hits as f64 / total as f64
        }
    }
}

#[derive(Default)]
struct AtomicStats {
    hits: AtomicU64,
    misses: AtomicU64,
    discard_expired: AtomicU64,
    discard_peer_closed: AtomicU64,
    discard_stray_bytes: AtomicU64,
    discard_io_error: AtomicU64,
    discard_evicted: AtomicU64,
}

impl AtomicStats {
    fn snapshot(&self) -> PoolStats {
        PoolStats {
            hits: self.hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
            discard_expired: self.discard_expired.load(Ordering::Relaxed),
            discard_peer_closed: self.discard_peer_closed.load(Ordering::Relaxed),
            discard_stray_bytes: self.discard_stray_bytes.load(Ordering::Relaxed),
            discard_io_error: self.discard_io_error.load(Ordering::Relaxed),
            discard_evicted: self.discard_evicted.load(Ordering::Relaxed),
        }
    }
}

pub struct Pool {
    idle: Mutex<HashMap<String, VecDeque<Idle>>>,
    max_per_host: usize,
    /// 全ホスト合計のアイドル接続の上限 (ホスト数 × max_per_host に歯止めを掛ける)。
    /// 1 本あたり読み取りバッファを抱えるので、多数のホストへ行くと青天井になるため
    max_total: usize,
    /// 今持っているアイドル接続の数 (上限判定を O(1) にするため別に数える)
    total: AtomicUsize,
    idle_timeout: Duration,
    /// 捨てる接続の行き先 (T14.5)。挿すのは起動時の 1 回だけで、`None` なら何もしない
    discard: Option<OnDiscard>,
    /// 再利用・破棄の理由別カウンタ (T45.14)
    stats: AtomicStats,
}

impl Pool {
    pub fn new(max_per_host: usize, idle_timeout: Duration) -> Self {
        Self::with_total(
            max_per_host,
            max_per_host.saturating_mul(32).max(64),
            idle_timeout,
        )
    }

    pub fn with_total(max_per_host: usize, max_total: usize, idle_timeout: Duration) -> Self {
        Self {
            idle: Mutex::new(HashMap::new()),
            max_per_host,
            max_total,
            total: AtomicUsize::new(0),
            idle_timeout,
            discard: None,
            stats: AtomicStats::default(),
        }
    }

    /// 捨てるアイドル接続を見せる先を挿す (**作った直後に 1 回だけ**。T14.5)。
    ///
    /// 呼ばれるのは「期限切れ」「相手が閉じていた」「上限による押し出し」を捨てるときだけで、
    /// 使い回せた接続 (熱い経路) では 1 度も通らない。
    pub fn on_discard(&mut self, f: OnDiscard) {
        self.discard = Some(f);
    }

    /// 捨てる 1 本を行き先へ見せる (行き先が無ければ何もしない)。
    fn note_discard(&self, host: &str, idle: &Idle) {
        if let Some(f) = &self.discard {
            f(host, idle.stream.get_ref().tcp());
        }
    }

    pub fn enabled(&self) -> bool {
        self.max_per_host > 0 && !self.idle_timeout.is_zero()
    }

    /// 使えるアイドル接続があれば取り出す。`want` は使いたいタイムアウトで、
    /// 前回と同じなら `setsockopt` を呼ばない (要求ごとの 2 回を消す)。
    ///
    /// 取り出す前に必ず `recv(MSG_PEEK|MSG_DONTWAIT)` で覗き、相手が閉じた接続と
    /// **読み残しのある接続**を捨てる。`put` が見られるのは `BufReader` の読み残しだけで、
    /// 戻したあとにオリジンが遅れて送ったバイトはカーネルの受信キューにある。T26.0 で
    /// やり直せる要求 (GET / HEAD) だけこの 1 回 (実測 0.28 us) を省いていたが、省くとその
    /// バイトを次の要求の応答として読み、キャッシュにも入れていた (T29.2 で戻した)。
    pub fn get(&self, host: &str, want: Duration) -> Option<BufReader<OriginStream>> {
        if !self.enabled() {
            return None;
        }
        loop {
            let mut expired_batch: Vec<Idle> = Vec::new();
            let candidate = {
                let mut idle = self.idle.locked();
                let rows = idle.len();
                let Some(queue) = idle.get_mut(host) else {
                    drop(idle);
                    self.stats.misses.fetch_add(1, Ordering::Relaxed);
                    return None;
                };
                // LIFO で末尾が最新なので、末尾が期限切れならそのホストのキュー全体が期限切れ (T45.14)
                let now = Instant::now();
                let c = match queue.back() {
                    None => None,
                    Some(back) if now.duration_since(back.since) >= self.idle_timeout => {
                        expired_batch.extend(queue.drain(..));
                        self.total.fetch_sub(expired_batch.len(), Ordering::Relaxed);
                        self.stats
                            .discard_expired
                            .fetch_add(expired_batch.len() as u64, Ordering::Relaxed);
                        None
                    }
                    Some(_) => {
                        let c = queue.pop_back();
                        if c.is_some() {
                            self.total.fetch_sub(1, Ordering::Relaxed);
                        }
                        c
                    }
                };
                // **行が空になってもエントリは残す** (T9.5 のやり残し)。消すと次の `put` が
                // 鍵の `String` を作り直すことになる (実測で要求あたり 0.2 回の確保)。
                // 空になったエントリは `sweep()` が掃除する。
                // ただし `sweep()` は `.env` の監視スレッドが回している (`HOME` が無い環境では
                // そのスレッドが立たない) ので、掃除が来なくても溜まらないように歯止めを置く:
                // **行の数が「持てるアイドル接続の本数」を超えたら余りは必ず空行**なので、
                // そのときだけその場で消す (行数は `max_total + 1` で頭打ちになる)
                let empty = queue.is_empty();
                if empty && rows > self.max_total {
                    idle.remove(host);
                }
                c
            };
            if !expired_batch.is_empty() {
                for item in &expired_batch {
                    self.note_discard(host, item);
                }
                drop(expired_batch);
                self.stats.misses.fetch_add(1, Ordering::Relaxed);
                return None;
            }
            let Some(candidate) = candidate else {
                self.stats.misses.fetch_add(1, Ordering::Relaxed);
                return None;
            };
            if candidate.since.elapsed() >= self.idle_timeout {
                self.stats.discard_expired.fetch_add(1, Ordering::Relaxed);
                self.note_discard(host, &candidate);
                continue;
            }
            match check_alive(candidate.stream.get_ref().tcp()) {
                Liveness::Alive => {
                    if candidate.timeout != want
                        && candidate.stream.get_ref().set_timeouts(want).is_err()
                    {
                        self.stats.discard_io_error.fetch_add(1, Ordering::Relaxed);
                        self.note_discard(host, &candidate);
                        continue;
                    }
                    self.stats.hits.fetch_add(1, Ordering::Relaxed);
                    return Some(candidate.stream);
                }
                Liveness::PeerClosed => {
                    self.stats
                        .discard_peer_closed
                        .fetch_add(1, Ordering::Relaxed);
                }
                Liveness::StrayBytes => {
                    self.stats
                        .discard_stray_bytes
                        .fetch_add(1, Ordering::Relaxed);
                }
                Liveness::Error => {
                    self.stats.discard_io_error.fetch_add(1, Ordering::Relaxed);
                }
            }
            // 捨てる 1 本 (相手が閉じていた・読み残し・I/O エラー)。閉じる前に
            // カーネルの RTT を見せる (使い回せた接続はここを通らない。T14.5)
            self.note_discard(host, &candidate);
        }
    }

    /// 応答を読み切った接続を戻す。読み残しがあるものは捨てる。
    /// `timeout` は今このソケットに設定してある値。
    pub fn put(&self, host: &str, stream: BufReader<OriginStream>, timeout: Duration) {
        if !self.enabled() {
            return;
        }
        if !stream.buffer().is_empty() {
            self.stats
                .discard_stray_bytes
                .fetch_add(1, Ordering::Relaxed);
            return;
        }
        let mut evicted = Vec::new();
        let mut expired = Vec::new();
        let mut rejected_stream = None;
        {
            let mut idle = self.idle.locked();
            // `since` がキュー内で常に単調非減少になるよう、ロック取得後に時刻を採る (T45.36)
            let now = Instant::now();
            let mut current = self.total.load(Ordering::Relaxed);
            // 全体上限に達しているとき、`sweep()` 未実行で期限切れが枠を塞いでいれば先頭から回収する (T45.14)
            if current >= self.max_total {
                idle.retain(|h, q| {
                    while let Some(front) = q.front() {
                        if now.duration_since(front.since) >= self.idle_timeout {
                            if let Some(item) = q.pop_front() {
                                expired.push((h.clone(), item));
                            }
                        } else {
                            break;
                        }
                    }
                    !q.is_empty()
                });
                if !expired.is_empty() {
                    current -= expired.len();
                    self.total.store(current, Ordering::Relaxed);
                    self.stats
                        .discard_expired
                        .fetch_add(expired.len() as u64, Ordering::Relaxed);
                }
            }
            if current >= self.max_total {
                self.stats.discard_evicted.fetch_add(1, Ordering::Relaxed);
                rejected_stream = Some(stream);
            } else {
                // ロックを持つ時間を短くする: 既にある行はキーを作り直さず、上限だけ見る
                let queue = match idle.get_mut(host) {
                    Some(q) => q,
                    None => idle.entry(host.to_string()).or_default(),
                };
                let mut host_expired = 0u64;
                let mut host_evicted = 0u64;
                while queue.len() >= self.max_per_host {
                    if let Some(old) = queue.pop_front() {
                        if now.duration_since(old.since) >= self.idle_timeout {
                            host_expired += 1;
                        } else {
                            host_evicted += 1;
                        }
                        evicted.push(old);
                    }
                }
                if host_expired > 0 {
                    self.stats
                        .discard_expired
                        .fetch_add(host_expired, Ordering::Relaxed);
                }
                if host_evicted > 0 {
                    self.stats
                        .discard_evicted
                        .fetch_add(host_evicted, Ordering::Relaxed);
                }
                queue.push_back(Idle {
                    stream,
                    since: now,
                    timeout,
                });
                // ロックの中で total を更新する (`get` / `sweep` と競合してアンダーフローさせない。T44.1)
                self.total
                    .store(current - evicted.len() + 1, Ordering::Relaxed);
            }
        }
        // 押し出した接続・期限切れの RTT 回収と close(2) はロックの外で行う (T44.1)
        for (h, item) in &expired {
            self.note_discard(h, item);
        }
        drop(expired);
        for old in &evicted {
            self.note_discard(host, old);
        }
        drop(evicted);
        drop(rejected_stream);
    }

    /// 期限切れを捨てる (`env-reload` スレッドが 30 秒ごとに呼ぶ)。戻り値は捨てた本数。
    ///
    /// キューは `put` が末尾に積むため先頭 (`front`) から `since` の古い順に並んでいる。
    /// 先頭から `pop_front` で期限切れだけを切り出し、期限内に到達した時点で即座に抜ける (T45.36)。
    ///
    /// **空になった行 (エントリ) もここで消す。** `get` は行を空にしてもエントリを残すので
    /// (鍵の `String` を作り直さないため)、掃除しないとホストが増え続けたときに溜まる。
    pub fn sweep(&self) -> usize {
        let now = Instant::now();
        let mut expired = Vec::new();
        {
            let mut idle = self.idle.locked();
            idle.retain(|host, q| {
                while let Some(front) = q.front() {
                    if now.duration_since(front.since) >= self.idle_timeout {
                        if let Some(item) = q.pop_front() {
                            expired.push((host.clone(), item));
                        }
                    } else {
                        break;
                    }
                }
                !q.is_empty()
            });
            // ロックの中で total を更新する (`put` / `get` と競合してアンダーフローさせない。T44.1)
            if !expired.is_empty() {
                self.total.fetch_sub(expired.len(), Ordering::Relaxed);
                self.stats
                    .discard_expired
                    .fetch_add(expired.len() as u64, Ordering::Relaxed);
            }
        }
        // 期限切れの RTT 回収と close(2) はロックの外で行う (T44.1)
        let removed = expired.len();
        for (host, item) in &expired {
            self.note_discard(host, item);
        }
        drop(expired);
        removed
    }

    pub fn idle_count(&self) -> usize {
        self.total.load(Ordering::Relaxed)
    }

    /// アイドル保持時間の上限を返す。
    pub fn idle_timeout(&self) -> Duration {
        self.idle_timeout
    }

    /// 再利用ヒット・ミス・破棄理由の累計スナップショットを返す (T45.14)。
    pub fn stats(&self) -> PoolStats {
        self.stats.snapshot()
    }

    /// ホスト別の行の数 (空の行を含む)。掃除が効いているかを見るためのテスト用。
    #[cfg(test)]
    fn host_rows(&self) -> usize {
        self.idle.locked().len()
    }

    /// ロック内の実際のアイドル接続本数。`idle_count()` と一致するかを見るテスト用。
    #[cfg(test)]
    fn actual_idle_count(&self) -> usize {
        self.idle.locked().values().map(|q| q.len()).sum()
    }
}

/// 生存確認の結果 (T45.14: 相手 EOF と読み残しを分けて数える)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Liveness {
    Alive,
    PeerClosed,
    StrayBytes,
    Error,
}

/// 相手が閉じていないか、読み残しが無いかを確かめる。
///
/// Linux では `recv(MSG_PEEK | MSG_DONTWAIT)` の 1 回で済ませる
/// (`set_nonblocking` → `peek` → `set_nonblocking` は 3 システムコールだった)。
#[cfg(target_os = "linux")]
fn check_alive(stream: &TcpStream) -> Liveness {
    use std::os::fd::AsRawFd;
    let mut byte = [0u8; 1];
    match crate::sys::peek(stream.as_raw_fd(), &mut byte) {
        Ok(0) => Liveness::PeerClosed,
        Ok(_) => Liveness::StrayBytes,
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Liveness::Alive,
        Err(_) => Liveness::Error,
    }
}

#[cfg(not(target_os = "linux"))]
fn check_alive(stream: &TcpStream) -> Liveness {
    if stream.set_nonblocking(true).is_err() {
        return Liveness::Error;
    }
    let mut byte = [0u8; 1];
    let state = match stream.peek(&mut byte) {
        Ok(0) => Liveness::PeerClosed,
        Ok(_) => Liveness::StrayBytes,
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Liveness::Alive,
        Err(_) => Liveness::Error,
    };
    if stream.set_nonblocking(false).is_err() {
        return Liveness::Error;
    }
    state
}

#[cfg(test)]
mod tests;
