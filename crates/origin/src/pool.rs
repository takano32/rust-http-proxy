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
use std::sync::atomic::{AtomicUsize, Ordering};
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
            let candidate = {
                let mut idle = self.idle.locked();
                let rows = idle.len();
                let queue = idle.get_mut(host)?;
                let c = queue.pop_back();
                if c.is_some() {
                    self.total.fetch_sub(1, Ordering::Relaxed);
                }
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
                c?
            };
            if candidate.since.elapsed() < self.idle_timeout
                && is_alive(candidate.stream.get_ref().tcp())
            {
                if candidate.timeout != want {
                    candidate.stream.get_ref().set_timeouts(want).ok()?;
                }
                return Some(candidate.stream);
            }
            // 捨てる 1 本 (期限切れか、相手が閉じていた)。閉じる前に
            // カーネルの RTT を見せる (使い回せた接続はここを通らない。T14.5)
            self.note_discard(host, &candidate);
        }
    }

    /// 応答を読み切った接続を戻す。読み残しがあるものは捨てる。
    /// `timeout` は今このソケットに設定してある値。
    pub fn put(&self, host: &str, stream: BufReader<OriginStream>, timeout: Duration) {
        if !self.enabled() || !stream.buffer().is_empty() {
            return;
        }
        // 全体の上限に達していたら、この接続はプールに入れずに閉じる (ロック前の速い弾き)
        if self.total.load(Ordering::Relaxed) >= self.max_total {
            return;
        }
        let now = Instant::now();
        let mut evicted = Vec::new();
        {
            let mut idle = self.idle.locked();
            // ロック前に確認した直後に他スレッドが上限まで埋めた場合もここで弾く
            let current = self.total.load(Ordering::Relaxed);
            if current >= self.max_total {
                drop(idle);
                drop(stream);
                return;
            }
            // ロックを持つ時間を短くする: 既にある行はキーを作り直さず、期限切れの掃除は
            // sweep() に任せて上限だけ見る (このロックは全接続スレッドが 1 要求に 2 回取る)
            let queue = match idle.get_mut(host) {
                Some(q) => q,
                None => idle.entry(host.to_string()).or_default(),
            };
            while queue.len() >= self.max_per_host {
                if let Some(old) = queue.pop_front() {
                    evicted.push(old);
                }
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
        // 押し出した接続の RTT 回収と close(2) はロックの外で行う (T44.1)
        for old in &evicted {
            self.note_discard(host, old);
        }
        drop(evicted);
    }

    /// 期限切れを捨てる (`env-reload` スレッドが 30 秒ごとに呼ぶ)。戻り値は捨てた本数。
    ///
    /// **空になった行 (エントリ) もここで消す。** `get` は行を空にしてもエントリを残すので
    /// (鍵の `String` を作り直さないため)、掃除しないとホストが増え続けたときに溜まる。
    pub fn sweep(&self) -> usize {
        let now = Instant::now();
        let mut expired = Vec::new();
        {
            let mut idle = self.idle.locked();
            idle.retain(|host, q| {
                let mut i = 0;
                while i < q.len() {
                    if now.duration_since(q[i].since) >= self.idle_timeout {
                        if let Some(item) = q.remove(i) {
                            expired.push((host.clone(), item));
                        }
                    } else {
                        i += 1;
                    }
                }
                !q.is_empty()
            });
            // ロックの中で total を更新する (`put` / `get` と競合してアンダーフローさせない。T44.1)
            if !expired.is_empty() {
                self.total.fetch_sub(expired.len(), Ordering::Relaxed);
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

/// 相手が閉じていないか、読み残しが無いかを確かめる。
///
/// Linux では `recv(MSG_PEEK | MSG_DONTWAIT)` の 1 回で済ませる
/// (`set_nonblocking` → `peek` → `set_nonblocking` は 3 システムコールだった)。
#[cfg(target_os = "linux")]
fn is_alive(stream: &TcpStream) -> bool {
    use std::os::fd::AsRawFd;
    let mut byte = [0u8; 1];
    match crate::sys::peek(stream.as_raw_fd(), &mut byte) {
        // 読めるものがある = 前の応答の読み残し、0 = 相手が閉じた。どちらも使えない
        Ok(_) => false,
        Err(e) => e.kind() == std::io::ErrorKind::WouldBlock,
    }
}

#[cfg(not(target_os = "linux"))]
fn is_alive(stream: &TcpStream) -> bool {
    if stream.set_nonblocking(true).is_err() {
        return false;
    }
    let mut byte = [0u8; 1];
    let alive = match stream.peek(&mut byte) {
        Ok(_) => false,
        Err(e) => e.kind() == std::io::ErrorKind::WouldBlock,
    };
    alive && stream.set_nonblocking(false).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;
    use std::sync::{Arc, OnceLock, Weak};

    fn pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, _) = listener.accept().unwrap();
        (client, server)
    }

    #[test]
    fn reuses_live_connections_and_drops_dead_ones() {
        let pool = Pool::new(2, Duration::from_secs(5));
        let (c1, s1) = pair();
        pool.put(
            "h",
            BufReader::new(OriginStream::Plain(c1)),
            Duration::from_secs(5),
        );
        assert_eq!(pool.idle_count(), 1);
        assert!(pool.get("h", Duration::from_secs(5)).is_some());
        assert!(pool.get("h", Duration::from_secs(5)).is_none());
        drop(s1);

        let (c2, s2) = pair();
        pool.put(
            "h",
            BufReader::new(OriginStream::Plain(c2)),
            Duration::from_secs(5),
        );
        drop(s2); // 相手が閉じた
        std::thread::sleep(Duration::from_millis(50));
        assert!(
            pool.get("h", Duration::from_secs(5)).is_none(),
            "dead connection is discarded"
        );
    }

    #[test]
    fn stray_bytes_make_a_connection_unusable() {
        let pool = Pool::new(2, Duration::from_secs(5));
        let (c, mut s) = pair();
        pool.put(
            "h",
            BufReader::new(OriginStream::Plain(c)),
            Duration::from_secs(5),
        );
        s.write_all(b"junk").unwrap();
        std::thread::sleep(Duration::from_millis(50));
        assert!(pool.get("h", Duration::from_secs(5)).is_none());
    }

    #[test]
    fn counts_stay_accurate_and_the_global_cap_holds() {
        // 全体上限 3、ホストあたり 2
        let pool = Pool::with_total(2, 3, Duration::from_secs(5));
        let mut keep = Vec::new();
        for host in ["a", "b"] {
            for _ in 0..2 {
                let (c, s) = pair();
                keep.push(s);
                pool.put(
                    host,
                    BufReader::new(OriginStream::Plain(c)),
                    Duration::from_secs(5),
                );
            }
        }
        // a に 2 本、b は 1 本目まで入って上限 3 に達し、2 本目は入らない
        assert_eq!(pool.idle_count(), 3, "全体上限で頭打ちになる");

        // 取り出すと減る
        assert!(pool.get("a", Duration::from_secs(5)).is_some());
        assert_eq!(pool.idle_count(), 2);
        assert!(pool.get("a", Duration::from_secs(5)).is_some());
        assert_eq!(pool.idle_count(), 1);
        assert!(pool.get("a", Duration::from_secs(5)).is_none());
        assert_eq!(pool.idle_count(), 1, "空振りでは減らない");

        // ホストあたりの上限で押し出されたぶんも数え違えない
        let pool = Pool::with_total(1, 10, Duration::from_secs(5));
        let mut keep = Vec::new();
        for _ in 0..3 {
            let (c, s) = pair();
            keep.push(s);
            pool.put(
                "h",
                BufReader::new(OriginStream::Plain(c)),
                Duration::from_secs(5),
            );
        }
        assert_eq!(pool.idle_count(), 1, "ホストあたり 1 本");

        // 期限切れの掃除でも数え違えない
        let pool = Pool::with_total(4, 10, Duration::from_millis(30));
        let mut keep = Vec::new();
        for _ in 0..3 {
            let (c, s) = pair();
            keep.push(s);
            pool.put(
                "h",
                BufReader::new(OriginStream::Plain(c)),
                Duration::from_secs(5),
            );
        }
        assert_eq!(pool.idle_count(), 3);
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(pool.sweep(), 3, "3 本とも期限切れ");
        assert_eq!(pool.idle_count(), 0);
        assert_eq!(pool.sweep(), 0, "空なら何も捨てない");
    }

    /// 行を空にしてもエントリは残り、`sweep()` が掃除すること (T10.7 / T9.5 のやり残し)。
    ///
    /// 残すのは、消すと次の `put` が鍵の `String` を作り直すため
    /// (キープアライブが効いている素通しの経路で要求あたり 0.2 回の確保)。
    #[test]
    fn draining_a_row_keeps_the_entry_and_sweep_removes_it() {
        let pool = Pool::new(2, Duration::from_secs(5));
        let (c1, s1) = pair();
        pool.put(
            "h",
            BufReader::new(OriginStream::Plain(c1)),
            Duration::from_secs(5),
        );
        assert_eq!(pool.host_rows(), 1);
        assert!(pool.get("h", Duration::from_secs(5)).is_some());
        assert_eq!(pool.idle_count(), 0, "接続は出ていった");
        assert_eq!(
            pool.host_rows(),
            1,
            "行が空になってもエントリは残る (次の put が鍵を作り直さない)"
        );
        drop(s1);

        // 空振りの get でもエントリは消えない (`?` で抜けるだけ)
        assert!(pool.get("h", Duration::from_secs(5)).is_none());
        assert_eq!(pool.host_rows(), 1);

        // 掃除が空のエントリを片づける
        assert_eq!(pool.sweep(), 0, "捨てた接続は 0 本 (空の行しか無い)");
        assert_eq!(pool.host_rows(), 0, "空のエントリは sweep で消える");
    }

    /// 掃除が来なくても行は溜まり続けないこと (行数 > 持てる本数 なら空行をその場で消す)。
    #[test]
    fn empty_rows_do_not_pile_up_without_a_sweep() {
        // 全体で 1 本しか持てない = 行が 2 つ以上あれば必ずどれかは空
        let pool = Pool::with_total(1, 1, Duration::from_secs(5));
        let mut keep = Vec::new();
        for host in ["a", "b", "c", "d"] {
            let (c, s) = pair();
            keep.push(s);
            pool.put(
                host,
                BufReader::new(OriginStream::Plain(c)),
                Duration::from_secs(5),
            );
            assert!(pool.get(host, Duration::from_secs(5)).is_some());
            assert!(
                pool.host_rows() <= 2,
                "行は max_total + 1 で頭打ち: {}",
                pool.host_rows()
            );
        }
    }

    #[test]
    fn respects_limits_and_expiry() {
        let pool = Pool::new(1, Duration::from_millis(30));
        let (c1, _s1) = pair();
        let (c2, _s2) = pair();
        pool.put(
            "h",
            BufReader::new(OriginStream::Plain(c1)),
            Duration::from_secs(5),
        );
        pool.put(
            "h",
            BufReader::new(OriginStream::Plain(c2)),
            Duration::from_secs(5),
        );
        assert_eq!(pool.idle_count(), 1, "max per host");
        std::thread::sleep(Duration::from_millis(60));
        pool.sweep();
        assert_eq!(pool.idle_count(), 0);
        let disabled = Pool::new(0, Duration::from_secs(1));
        let (c3, _s3) = pair();
        disabled.put(
            "h",
            BufReader::new(OriginStream::Plain(c3)),
            Duration::from_secs(1),
        );
        assert!(!disabled.enabled() && disabled.get("h", Duration::from_secs(1)).is_none());
    }

    /// `on_discard` が `self.idle` ロックの外で呼ばれることを確かめる (T44.1)。
    ///
    /// ロックを持ったまま呼ぶと、コールバック内からの `pool.get()` で即デッドロックする。
    /// `put` の押し出し・`sweep` の期限切れ・`get` の死んだ接続の 3 経路すべてを検証する。
    #[test]
    fn on_discard_runs_outside_lock_without_deadlock() {
        let pool_ref: Arc<OnceLock<Weak<Pool>>> = Arc::new(OnceLock::new());
        let discarded = Arc::new(Mutex::new(Vec::<String>::new()));

        let mut raw = Pool::with_total(1, 4, Duration::from_millis(30));
        let ref_cb = Arc::clone(&pool_ref);
        let disc_cb = Arc::clone(&discarded);
        raw.on_discard(Box::new(move |host, _tcp| {
            // ロックの外で呼ばれていれば `get()` (`self.idle.locked()`) はデッドロックしない
            if let Some(p) = ref_cb.get().and_then(Weak::upgrade) {
                let _ = p.idle_count();
                let _ = p.get("nonexistent", Duration::from_secs(1));
            }
            disc_cb.locked().push(host.to_string());
        }));
        let pool = Arc::new(raw);
        let _ = pool_ref.set(Arc::downgrade(&pool));

        // 1. put() のホスト上限による押し出し
        let (c1, _s1) = pair();
        let (c2, _s2) = pair();
        pool.put(
            "evict",
            BufReader::new(OriginStream::Plain(c1)),
            Duration::from_secs(5),
        );
        pool.put(
            "evict",
            BufReader::new(OriginStream::Plain(c2)),
            Duration::from_secs(5),
        );
        assert_eq!(pool.idle_count(), 1);
        assert_eq!(pool.actual_idle_count(), 1);
        assert_eq!(discarded.locked().as_slice(), ["evict"]);

        // 2. sweep() の期限切れ
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(pool.sweep(), 1);
        assert_eq!(pool.idle_count(), 0);
        assert_eq!(pool.actual_idle_count(), 0);
        assert_eq!(discarded.locked().as_slice(), ["evict", "evict"]);

        // 3. get() で相手が閉じた接続を拾ったとき
        let (c3, s3) = pair();
        pool.put(
            "dead",
            BufReader::new(OriginStream::Plain(c3)),
            Duration::from_secs(5),
        );
        drop(s3);
        std::thread::sleep(Duration::from_millis(10));
        assert!(pool.get("dead", Duration::from_secs(5)).is_none());
        assert_eq!(pool.idle_count(), 0);
        assert_eq!(pool.actual_idle_count(), 0);
        assert_eq!(discarded.locked().as_slice(), ["evict", "evict", "dead"]);
    }

    /// 複数スレッドから `put` / `get` / `sweep` を同時に叩いても `total` が
    /// アンダーフローせず、実エントリ数と一致し続けることを確かめる (T44.1)。
    #[test]
    fn concurrent_put_get_sweep_never_underflows_total() {
        const MAX_PER_HOST: usize = 2;
        const MAX_TOTAL: usize = 6;
        let pool = Arc::new(Pool::with_total(
            MAX_PER_HOST,
            MAX_TOTAL,
            Duration::from_millis(3),
        ));
        let hosts = ["h0", "h1", "h2", "h3"];
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));

        // 掃除スレッドを 2 本走らせ、put / get と同時に total を減らす競合を作る
        let mut sweepers = Vec::new();
        for _ in 0..2 {
            let p = Arc::clone(&pool);
            let d = Arc::clone(&done);
            sweepers.push(std::thread::spawn(move || {
                while !d.load(Ordering::Relaxed) {
                    let _ = p.sweep();
                    let n = p.idle_count();
                    assert!(
                        n <= MAX_TOTAL,
                        "total underflowed or exceeded cap during sweep: {n}"
                    );
                    std::thread::yield_now();
                }
            }));
        }

        // ワーカー 4 本が put / get を繰り返す
        let mut workers = Vec::new();
        for tid in 0..4 {
            let p = Arc::clone(&pool);
            workers.push(std::thread::spawn(move || {
                let listener = TcpListener::bind("127.0.0.1:0").unwrap();
                let addr = listener.local_addr().unwrap();
                let mut peers = Vec::new();
                for iter in 0..80 {
                    let host = hosts[(tid + iter) % hosts.len()];
                    let stream = match p.get(host, Duration::from_secs(5)) {
                        Some(s) => s,
                        None => {
                            let client = TcpStream::connect(addr).unwrap();
                            let (server, _) = listener.accept().unwrap();
                            // ソケット数を抑えるため古い相手側を適宜捨てる
                            if peers.len() >= 16 {
                                peers.clear();
                            }
                            peers.push(server);
                            BufReader::new(OriginStream::Plain(client))
                        }
                    };
                    p.put(host, stream, Duration::from_secs(5));
                    let n = p.idle_count();
                    assert!(
                        n <= MAX_TOTAL,
                        "total underflowed or exceeded cap during put/get: {n}"
                    );
                }
            }));
        }

        for w in workers {
            w.join().unwrap();
        }
        done.store(true, Ordering::Relaxed);
        for s in sweepers {
            s.join().unwrap();
        }

        assert_eq!(
            pool.idle_count(),
            pool.actual_idle_count(),
            "idle_count must match actual entries after stress"
        );
        std::thread::sleep(Duration::from_millis(10));
        let _ = pool.sweep();
        assert_eq!(pool.idle_count(), 0);
        assert_eq!(pool.actual_idle_count(), 0);
        assert_eq!(pool.host_rows(), 0);
    }
}
