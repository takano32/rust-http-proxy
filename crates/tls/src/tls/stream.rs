//! TLS で包んだ TCP ストリーム (`TlsStream`。読み書きはバイトごとに通る)。
//! T34.77 で `tls.rs` から移した (本体は変えていない)。

use super::api::*;
use std::ffi::{c_int, c_void};
use std::io::{self, Read, Write};
use std::net::TcpStream;

/// TLS で包んだ TCP ストリーム。
pub struct TlsStream {
    pub(super) api: &'static Api,
    pub(super) ssl: *mut c_void,
    pub(super) tcp: TcpStream,
}

// SAFETY: SSL オブジェクトは同時に 1 スレッドからしか使わない (ストリームの所有者だけが触る)。
unsafe impl Send for TlsStream {}

impl TlsStream {
    pub fn tcp(&self) -> &TcpStream {
        &self.tcp
    }

    pub(super) fn describe_error(&self, ret: c_int) -> String {
        // SAFETY: 直前の呼び出しの結果を問い合わせるだけ。
        let code = unsafe { (self.api.ssl_get_error)(self.ssl, ret) };
        describe_error_code(code, || self.api.last_error())
    }

    fn map_error(&self, ret: c_int) -> io::Error {
        // SAFETY: 直前の呼び出しの結果を問い合わせるだけ。
        let code = unsafe { (self.api.ssl_get_error)(self.ssl, ret) };
        map_error_code(code, || self.api.last_error())
    }
}

impl Read for TlsStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let len = buf.len().min(c_int::MAX as usize) as c_int;
        // SAFETY: buf は有効で len 以下しか書かれない。
        let n = unsafe { (self.api.ssl_read)(self.ssl, buf.as_mut_ptr() as *mut c_void, len) };
        if n > 0 {
            return Ok(n as usize);
        }
        // SAFETY: 直前の ssl_read の結果を 1 回だけ問い合わせる (T46.33)。
        let code = unsafe { (self.api.ssl_get_error)(self.ssl, n) };
        map_read_error_code(code, || self.api.last_error())
    }
}

impl Write for TlsStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let len = buf.len().min(c_int::MAX as usize) as c_int;
        // SAFETY: buf は有効で len バイト読まれるだけ。
        let n = unsafe { (self.api.ssl_write)(self.ssl, buf.as_ptr() as *const c_void, len) };
        if n > 0 {
            Ok(n as usize)
        } else {
            Err(self.map_error(n))
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for TlsStream {
    fn drop(&mut self) {
        // SAFETY: ssl はこの構造体が所有している。shutdown の失敗は無視してよい。
        unsafe {
            (self.api.ssl_shutdown)(self.ssl);
            (self.api.ssl_free)(self.ssl);
        }
    }
}

/// `SSL_get_error` のコードを診断文字列へ変換する (T45.39)。
fn describe_error_code(code: c_int, last_ssl_error: impl FnOnce() -> String) -> String {
    match code {
        SSL_ERROR_WANT_READ => "TLS operation would block (want read)".to_string(),
        SSL_ERROR_WANT_WRITE => "TLS operation would block (want write)".to_string(),
        SSL_ERROR_SYSCALL => {
            let e = io::Error::last_os_error();
            if e.raw_os_error() == Some(0) {
                "connection closed during TLS".to_string()
            } else {
                e.to_string()
            }
        }
        SSL_ERROR_SSL => last_ssl_error(),
        other => format!("SSL error {}", other),
    }
}

/// `TlsStream::read` で `ssl_read <= 0` になったときの `SSL_get_error` コードを結果へ変換する (T46.33)。
/// `SSL_ERROR_ZERO_RETURN` (相手が `close_notify` を送ってきた正常終端) は `io::Error` を確保せず即 `Ok(0)`。
fn map_read_error_code(code: c_int, last_ssl_error: impl FnOnce() -> String) -> io::Result<usize> {
    if code == SSL_ERROR_ZERO_RETURN {
        return Ok(0);
    }
    Err(map_error_code(code, last_ssl_error))
}

/// `SSL_get_error` のコードを `io::Error` へ変換する (T45.39)。
fn map_error_code(code: c_int, last_ssl_error: impl FnOnce() -> String) -> io::Error {
    match code {
        SSL_ERROR_ZERO_RETURN => io::Error::new(io::ErrorKind::UnexpectedEof, "TLS closed"),
        SSL_ERROR_WANT_READ => io::Error::new(io::ErrorKind::WouldBlock, "TLS want read"),
        SSL_ERROR_WANT_WRITE => io::Error::new(io::ErrorKind::WouldBlock, "TLS want write"),
        SSL_ERROR_SYSCALL => {
            let e = io::Error::last_os_error();
            if e.raw_os_error() == Some(0) {
                io::Error::new(io::ErrorKind::UnexpectedEof, "connection closed during TLS")
            } else {
                e
            }
        }
        SSL_ERROR_SSL => io::Error::other(last_ssl_error()),
        other => io::Error::other(format!("SSL error {}", other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// T45.39: `SSL_ERROR_WANT_READ` / `SSL_ERROR_WANT_WRITE` が `WouldBlock` に変換されること。
    #[test]
    fn want_read_and_want_write_map_to_would_block() {
        let r = map_error_code(SSL_ERROR_WANT_READ, || unreachable!());
        assert_eq!(r.kind(), io::ErrorKind::WouldBlock);
        let w = map_error_code(SSL_ERROR_WANT_WRITE, || unreachable!());
        assert_eq!(w.kind(), io::ErrorKind::WouldBlock);

        assert!(describe_error_code(SSL_ERROR_WANT_READ, || unreachable!()).contains("want read"));
        assert!(
            describe_error_code(SSL_ERROR_WANT_WRITE, || unreachable!()).contains("want write")
        );

        let z = map_error_code(SSL_ERROR_ZERO_RETURN, || unreachable!());
        assert_eq!(z.kind(), io::ErrorKind::UnexpectedEof);
    }

    /// T46.33: `SSL_ERROR_ZERO_RETURN` は `io::Error` を生成せず即 `Ok(0)` を返す。
    #[test]
    fn zero_return_on_read_returns_ok_zero_without_error() {
        let ok = map_read_error_code(SSL_ERROR_ZERO_RETURN, || {
            unreachable!("正常終端で last_ssl_error は呼ばれない")
        });
        assert_eq!(ok.unwrap(), 0);

        let wb = map_read_error_code(SSL_ERROR_WANT_READ, || unreachable!()).unwrap_err();
        assert_eq!(wb.kind(), io::ErrorKind::WouldBlock);

        let ssl =
            map_read_error_code(SSL_ERROR_SSL, || "handshake failed".to_string()).unwrap_err();
        assert_eq!(ssl.kind(), io::ErrorKind::Other);
        assert!(ssl.to_string().contains("handshake failed"));
    }
}
