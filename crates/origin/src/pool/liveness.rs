//! プールから取り出したオリジン接続の生存確認 (`MSG_PEEK | MSG_DONTWAIT`)。

use std::net::TcpStream;

/// 生存確認の結果 (T45.14: 相手 EOF と読み残しを分けて数える)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Liveness {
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
pub(super) fn check_alive(stream: &TcpStream) -> Liveness {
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
pub(super) fn check_alive(stream: &TcpStream) -> Liveness {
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
