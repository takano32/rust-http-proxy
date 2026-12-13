//! Content-Length のある応答本文を `splice(2)` でオリジンからクライアントへ素通しする。
//!
//! 本文を書き換えず、キャッシュにも保存しない応答なら、ユーザー空間に持ち上げる必要がない。
//! CONNECT トンネルで既に使っている仕掛けと同じ (カーネル内でパイプを経由して移す)。

use std::io;
use std::os::fd::RawFd;
use std::sync::Mutex;

use crate::sync::LockExt;
use crate::sys::{self, Pipe};

/// この大きさ以上の本文だけ [`relay`] に回す。これより小さいと、応答ヘッダーを
/// 読んだ時点でだいたい手元のバッファに入っているので、splice の往復のぶんかえって遅い
/// (実測: 64 KiB では約 171 → 179 us/要求)。
pub(super) const SPLICE_MIN_BYTES: u64 = 128 * 1024;

/// パイプの容量 = 1 回の splice で動かす上限。
///
/// 1 MiB にすると `fs.pipe-user-pages-soft` (既定 16384 ページ = 64 MiB) に当たって
/// 64 本しか作れず、それ以降は黙って既定の 64 KiB に落ちる。256 KiB なら 256 本まで
/// 同じ容量が行き渡る。
const PIPE_CAPACITY: usize = 256 * 1024;
/// 使い回すために置いておくパイプの上限 (1 本あたりカーネル側のメモリを持つ)。
const POOL_MAX: usize = 32;

static POOL: Mutex<Vec<Pipe>> = Mutex::new(Vec::new());

/// プールから借りたパイプ。空のときだけ Drop で返す。
///
/// 未読バイトが残ったままプールへ戻すと、次の応答に前のクライアント向けの
/// バイトが混ざる (T44.0)。`dirty` が立っている間は戻さず閉じる。
struct Borrowed {
    pipe: Option<Pipe>,
    dirty: bool,
}

impl Borrowed {
    fn take() -> io::Result<Borrowed> {
        if let Some(p) = POOL.locked().pop() {
            return Ok(Borrowed {
                pipe: Some(p),
                dirty: false,
            });
        }
        let p = Pipe::new_blocking()?;
        p.set_capacity(PIPE_CAPACITY as i32);
        Ok(Borrowed {
            pipe: Some(p),
            dirty: false,
        })
    }
}

impl Drop for Borrowed {
    fn drop(&mut self) {
        if !self.dirty
            && let Some(p) = self.pipe.take()
        {
            let mut pool = POOL.locked();
            if pool.len() < POOL_MAX {
                pool.push(p);
            }
        }
    }
}

/// `remaining` バイトを運ぶ。戻り値は (運んだバイト数, 最後まで届いたか)。
///
/// 途中で失敗したらパイプに残ったバイトは失われるので、呼び出し側はこの接続を
/// プールに戻してはいけない (`Err` を返した場合)。
///
/// `guard` が切る設定のとき、`to` (クライアント) は**呼ぶ側が待たない形にしてある**
/// (T29.34)。待つソケットへの splice は 1 回の呼び出しの中でページごとに締め切りを
/// 待ち直すので、読まない相手には 1 回で 20 秒以上止まり、見張りが判定できない
/// (実測 22 秒で 95 KB)。待たない splice が `EAGAIN` なら `poll` で書けるのを待ち、
/// 待った時間を見張りに積む。`poll` は窓の残りより長く眠らず、無通信の締め切り
/// `timeout` (`0` は無期限) を書けないまま越えたら `WouldBlock` で返す (前と同じ扱い)。
pub fn relay(
    from: RawFd,
    to: RawFd,
    remaining: u64,
    guard: &mut proxy_base::minrate::RateGuard,
    timeout: std::time::Duration,
) -> io::Result<(u64, bool)> {
    let mut borrowed = Borrowed::take()?;
    let (read_fd, write_fd) = {
        let pipe = borrowed.pipe.as_ref().expect("just taken");
        (pipe.read_fd, pipe.write_fd)
    };
    let mut left = remaining;
    let mut moved = 0u64;
    while left > 0 {
        let want = left.min(PIPE_CAPACITY as u64) as usize;
        let n = sys::splice_block(from, write_fd, want)?;
        if n == 0 {
            // オリジンが Content-Length より早く閉じた
            return Ok((moved, false));
        }
        borrowed.dirty = true;
        let mut out = n;
        while out > 0 {
            let w = if guard.is_on() {
                to_client(read_fd, to, out, guard, timeout)?
            } else {
                sys::splice_block(read_fd, to, out)?
            };
            if w == 0 {
                return Ok((moved, false));
            }
            out -= w;
            moved += w as u64;
            left -= w as u64;
        }
        borrowed.dirty = false;
    }
    Ok((moved, true))
}

/// 待たないクライアントへ 1 回ぶん運ぶ (書けなければ `poll` で待つ。[`relay`] を見よ)。
fn to_client(
    pipe: RawFd,
    to: RawFd,
    len: usize,
    guard: &mut proxy_base::minrate::RateGuard,
    timeout: std::time::Duration,
) -> io::Result<usize> {
    let mut stuck = std::time::Duration::ZERO;
    loop {
        match sys::splice_block(pipe, to, len) {
            Ok(w) => {
                guard.note(std::time::Duration::ZERO, w as u64)?;
                return Ok(w);
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(e),
        }
        if !timeout.is_zero() && stuck >= timeout {
            return Err(io::Error::from(io::ErrorKind::WouldBlock));
        }
        let mut wait = guard.left().unwrap_or(timeout);
        if !timeout.is_zero() {
            wait = wait.min(timeout - stuck);
        }
        let ms = wait.as_millis().clamp(1, i32::MAX as u128) as i32;
        let mut fds = [sys::PollFd::new(to, sys::POLLOUT)];
        let t0 = std::time::Instant::now();
        let ready = sys::poll_fds(&mut fds, ms)?;
        let waited = t0.elapsed();
        guard.note(waited, 0)?;
        if ready == 0 {
            stuck += waited;
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::os::fd::AsRawFd;
    use std::time::Duration;

    fn tcp_pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local_addr");
        let client = TcpStream::connect(addr).expect("connect loopback");
        let (server, _) = listener.accept().expect("accept loopback");
        (server, client)
    }

    #[test]
    fn dirty_pipe_is_not_reused_after_mid_relay_disconnect() {
        const SIZE: usize = 32 * 1024;

        // 1 回目: オリジンからパイプへ 'A' を積んだ直後にクライアント側が切れて
        // 未読バイトが残る状況を作る。
        let (mut origin1_tx, origin1_rx) = tcp_pair();
        let (mut client1_tx, client1_rx) = tcp_pair();

        // 未読 1 バイトを届けた状態で client1_rx を閉じ、Linux に RST を送らせる。
        client1_tx.write_all(b"x").expect("prime rst");
        let mut rx_poll = [sys::PollFd::new(client1_rx.as_raw_fd(), sys::POLLIN)];
        assert!(
            sys::poll_fds(&mut rx_poll, 1_000).expect("poll client1_rx") > 0,
            "client1_rx に未読バイトが届かなかった"
        );
        drop(client1_rx);
        let mut tx_poll = [sys::PollFd::new(client1_tx.as_raw_fd(), sys::POLLIN)];
        assert!(
            sys::poll_fds(&mut tx_poll, 1_000).expect("poll client1_tx") > 0,
            "client1_tx に RST が届かなかった"
        );

        let t1 = std::thread::spawn(move || {
            let _ = origin1_tx.write_all(&vec![b'A'; SIZE]);
        });
        let mut guard1 =
            proxy_base::minrate::MinRate::OFF.guard(proxy_base::minrate::Side::Response, 1);
        let res1 = relay(
            origin1_rx.as_raw_fd(),
            client1_tx.as_raw_fd(),
            SIZE as u64,
            &mut guard1,
            Duration::from_secs(5),
        );
        t1.join().expect("origin1 thread");
        assert!(
            res1.is_err(),
            "切断済みクライアントへの relay は失敗するはず: {res1:?}"
        );

        // 2 回目: 別のオリジンから 'B' だけを送る。1 回目の未読 'A' が 1 バイトも
        // 混ざらず、'B' だけを全量受け取れること。
        let (mut origin2_tx, origin2_rx) = tcp_pair();
        let (client2_tx, mut client2_rx) = tcp_pair();
        let t2 = std::thread::spawn(move || {
            origin2_tx
                .write_all(&vec![b'B'; SIZE])
                .expect("write origin2");
        });
        let reader = std::thread::spawn(move || {
            let mut got = Vec::with_capacity(SIZE);
            client2_rx.read_to_end(&mut got).expect("read client2");
            got
        });

        let mut guard2 =
            proxy_base::minrate::MinRate::OFF.guard(proxy_base::minrate::Side::Response, 2);
        let (moved, complete) = relay(
            origin2_rx.as_raw_fd(),
            client2_tx.as_raw_fd(),
            SIZE as u64,
            &mut guard2,
            Duration::from_secs(5),
        )
        .expect("second relay should succeed");
        drop(client2_tx);
        t2.join().expect("origin2 thread");
        let got = reader.join().expect("client2 reader thread");

        assert_eq!(moved, SIZE as u64);
        assert!(complete);
        assert_eq!(got.len(), SIZE);
        assert!(
            got.iter().all(|&b| b == b'B'),
            "2 回目の応答に 1 回目の未読バイトが混ざった (先頭 16 B: {:?})",
            &got[..got.len().min(16)]
        );
    }
}
