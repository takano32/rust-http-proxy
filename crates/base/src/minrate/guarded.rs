//! クライアントへの書きを包んで、大きな書きの待ちを [`RateGuard`] に積む ([`GuardedWrite`])。
//! T46.71 で `minrate.rs` から分離した。

use std::io;

use super::{MinRate, RateGuard, Side};

/// この大きさに満たない書きは測らない ([`GuardedWrite`])。
///
/// 1 KiB の応答は 1 回の `write` で出て、待つことは無い (ソケットの送信バッファに入る)。
/// 枠を握り続けるには送信バッファを越える大きな応答が要り、それは `BufWriter` の容量
/// (64 KiB) ごとの書きになるので、大きな書きだけ測れば足りる。いまの窓で 1 度でも
/// 待った相手は ([`RateGuard::stalling`]) 小さな書きも測る。
pub(crate) const TIMED_MIN_BYTES: usize = 16 * 1024;

/// クライアントへの書きを包んで、大きな書きの待ちを [`RateGuard`] に積む (`BufWriter` の中に置く)。
///
/// **見張りは最初に測る書きが来たときに作る** (1 KiB の応答のように 1 回の小さな書きで終わる
/// 要求は、作るのも送信キューの記述子を覚えるのも省く。熱い経路の命令数を増やさないため)。
pub struct GuardedWrite<'a> {
    inner: &'a std::net::TcpStream,
    rate: &'a MinRate,
    conn_id: usize,
    guard: Option<RateGuard>,
}

impl<'a> GuardedWrite<'a> {
    pub fn new(
        inner: &'a std::net::TcpStream,
        rate: &'a MinRate,
        conn_id: usize,
    ) -> GuardedWrite<'a> {
        GuardedWrite {
            inner,
            rate,
            conn_id,
            guard: None,
        }
    }

    pub fn get_ref(&self) -> &'a std::net::TcpStream {
        self.inner
    }

    /// 切る設定か (切らないなら時計も読まない)。
    #[inline]
    pub fn is_on(&self) -> bool {
        self.rate.is_on()
    }

    /// 見張り (無ければ作る。送信キューを見る記述子もここで覚える)。
    pub fn guard(&mut self) -> &mut RateGuard {
        let (rate, conn_id, inner) = (*self.rate, self.conn_id, self.inner);
        self.guard.get_or_insert_with(|| {
            let mut g = rate.guard(Side::Response, conn_id);
            #[cfg(unix)]
            {
                use std::os::fd::AsRawFd;
                g.watch_queue(inner.as_raw_fd());
            }
            #[cfg(not(unix))]
            let _ = inner;
            g
        })
    }

    /// 測る書き (大きな書きか、もう待ち始めた相手)。
    #[inline(never)]
    fn write_timed(&mut self, buf: &[u8]) -> io::Result<usize> {
        use io::Write as _;
        let mut inner = self.inner;
        self.guard().time(|| inner.write(buf))
    }
}

impl io::Write for GuardedWrite<'_> {
    // 1 KiB の応答の書きはここを 1 回通るだけなので、呼び出しの往復も残さない
    #[inline(always)]
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.len() < TIMED_MIN_BYTES && self.guard.as_ref().is_none_or(|g| !g.stalling()) {
            return self.inner.write(buf);
        }
        if !self.rate.is_on() {
            return self.inner.write(buf);
        }
        self.write_timed(buf)
    }

    #[inline(always)]
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}
