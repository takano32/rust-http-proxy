//! Linux 以外の中継 (2 スレッドで双方向に `io::copy` する)。
use std::io;
use std::net::{Shutdown, TcpStream};
use std::thread;
use std::time::Duration;

use crate::log_trace;

/// コピースレッドのスタック (T46.49: 裸の `thread::spawn` を避け 256 KiB に明示する)。
const COPY_STACK_SIZE: usize = 256 * 1024;

/// 双方向にデータを中継し、(上り, 下り) のバイト数を返す (Linux 以外)。
///
/// `idle` 秒だけ双方向とも動きが無ければ閉じる (`None` で無期限)。
/// Linux では 1 スレッドで `poll(2)` を回して `splice(2)` でカーネル内をコピーする
/// ([`relay`]。接続あたりのスレッドが 3 本から 1 本に減り、ユーザー空間へのコピーも無くなる)。
#[cfg(not(target_os = "linux"))]
pub fn tunnel(
    client: TcpStream,
    server: TcpStream,
    idle: Option<Duration>,
) -> io::Result<(u64, u64)> {
    copy_both_ways(client, server, idle)
}

/// 2 スレッドで双方向に `io::copy` する従来版 (Linux 以外、および Linux CI の単体試験。T46.49)。
#[cfg(any(not(target_os = "linux"), test))]
pub(crate) fn copy_both_ways(
    mut client: TcpStream,
    mut server: TcpStream,
    idle: Option<Duration>,
) -> io::Result<(u64, u64)> {
    let mut client_clone = client.try_clone()?;
    let mut server_clone = server.try_clone()?;
    // poll が無いので、アイドル打ち切りは読み取りタイムアウトで代用する
    for s in [&client, &server, &client_clone, &server_clone] {
        let _ = s.set_read_timeout(idle);
        let _ = s.set_write_timeout(None);
    }

    let t1 = thread::Builder::new()
        .name("tunnel-copy".into())
        .stack_size(COPY_STACK_SIZE)
        .spawn(move || {
            let n = io::copy(&mut client, &mut server).unwrap_or(0);
            let _ = server.shutdown(Shutdown::Write);
            n
        })?;

    let t2 = match thread::Builder::new()
        .name("tunnel-copy".into())
        .stack_size(COPY_STACK_SIZE)
        .spawn(move || {
            let n = io::copy(&mut server_clone, &mut client_clone).unwrap_or(0);
            let _ = client_clone.shutdown(Shutdown::Write);
            n
        }) {
        Ok(h) => h,
        Err(e) => {
            // 2 本目の起動に失敗したら 1 本目を放置せず閉じる
            let _ = t1.join();
            return Err(e);
        }
    };

    let sent = t1.join().unwrap_or(0);
    let received = t2.join().unwrap_or(0);
    log_trace!(None, "tunnel finished: {}B up / {}B down", sent, received);
    Ok((sent, received))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn tcp_pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let a = TcpStream::connect(addr).unwrap();
        let (b, _) = listener.accept().unwrap();
        (a, b)
    }

    /// T46.49: 双方向転送で上り・下りのバイト数が一致して完走すること。
    #[test]
    fn copy_both_ways_transfers_bidirectionally() {
        let (mut client_peer, client_side) = tcp_pair();
        let (server_side, mut server_peer) = tcp_pair();

        let h = thread::spawn(move || {
            copy_both_ways(client_side, server_side, Some(Duration::from_secs(5)))
        });

        let up_msg = b"hello from client to server";
        let down_msg = b"reply from server to client!";

        let server_t = thread::spawn(move || {
            let mut got = vec![0u8; up_msg.len()];
            server_peer.read_exact(&mut got).unwrap();
            assert_eq!(got, up_msg);
            server_peer.write_all(down_msg).unwrap();
            server_peer.shutdown(Shutdown::Write).unwrap();
            // クライアント側の EOF を待つ
            let mut rest = Vec::new();
            let _ = server_peer.read_to_end(&mut rest);
        });

        client_peer.write_all(up_msg).unwrap();
        client_peer.shutdown(Shutdown::Write).unwrap();
        let mut got_down = Vec::new();
        client_peer.read_to_end(&mut got_down).unwrap();
        assert_eq!(got_down, down_msg);

        server_t.join().unwrap();
        let (sent, received) = h.join().unwrap().unwrap();
        assert_eq!(sent, up_msg.len() as u64);
        assert_eq!(received, down_msg.len() as u64);
    }

    /// T46.49: 片側が先に Write を閉じても (half-EOF)、反対方向のデータが最後まで届くこと。
    #[test]
    fn copy_both_ways_handles_half_eof() {
        let (mut client_peer, client_side) = tcp_pair();
        let (server_side, mut server_peer) = tcp_pair();

        let h = thread::spawn(move || {
            copy_both_ways(client_side, server_side, Some(Duration::from_secs(5)))
        });

        // クライアントは即座に Write を閉じる (上り 0 B、half-EOF)
        client_peer.shutdown(Shutdown::Write).unwrap();

        let server_t = thread::spawn(move || {
            let mut buf = Vec::new();
            server_peer.read_to_end(&mut buf).unwrap();
            assert!(buf.is_empty());
            // 上り EOF を観測した後で下りデータを送る
            server_peer.write_all(b"after-half-eof").unwrap();
            server_peer.shutdown(Shutdown::Write).unwrap();
        });

        let mut down = Vec::new();
        client_peer.read_to_end(&mut down).unwrap();
        assert_eq!(down, b"after-half-eof");

        server_t.join().unwrap();
        let (sent, received) = h.join().unwrap().unwrap();
        assert_eq!(sent, 0);
        assert_eq!(received, b"after-half-eof".len() as u64);
    }
}
