//! 枠組みに従って本文を解読して読む ([`BodyReader`])。読み捨てと chunk の書き出しもここ。

use std::io::{self, BufRead, IoSlice, Read, Write};

use super::Framing;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChunkState {
    Size,
    Data(u64),
    DataCrlf,
    Trailers,
    Done,
}

/// 枠組みに従って本文を解読して返すリーダー。終端で `Ok(0)`。
/// 途中で接続が切れたら `UnexpectedEof` を返し、`finished_cleanly()` が false になる。
pub struct BodyReader<'a, R: BufRead> {
    inner: &'a mut R,
    framing: Framing,
    remaining: u64,
    chunk: ChunkState,
    done: bool,
    truncated: bool,
    /// ここまでに読んだ trailer の合計 (T29.1)
    trailer_bytes: usize,
    /// chunk の枠行を読み回す作業用バッファ (チャンクごとの確保を防ぐ。T45.22)
    line_buf: Vec<u8>,
}

/// chunk の大きさの行 (`<16 進>\r\n`) の最大バイト数 (64 ビット 16 桁 + CRLF。T45.19)。
pub const CHUNK_HEAD_MAX: usize = 18;
/// chunk の大きさの行 (拡張込み) とデータの後ろの CRLF の行の上限 (T29.1)。
/// 16 進の大きさは 16 桁で足りるので、拡張に十分な幅を残して 4 KiB。
pub const MAX_CHUNK_SIZE_LINE: usize = 4 * 1024;
/// trailer の 1 行と合計の上限 (T29.1)。
pub const MAX_TRAILER_LINE: usize = 8 * 1024;
pub const MAX_TRAILER_BYTES: usize = 64 * 1024;

impl<'a, R: BufRead> BodyReader<'a, R> {
    pub fn new(inner: &'a mut R, framing: Framing) -> Self {
        let (remaining, done) = match framing {
            Framing::None => (0, true),
            Framing::Length(n) => (n, n == 0),
            Framing::Chunked | Framing::Close => (0, false),
        };
        Self {
            inner,
            framing,
            remaining,
            chunk: ChunkState::Size,
            done,
            truncated: false,
            trailer_bytes: 0,
            line_buf: Vec::new(),
        }
    }

    pub fn finished_cleanly(&self) -> bool {
        self.done && !self.truncated
    }

    fn truncate(&mut self) -> io::Error {
        self.truncated = true;
        self.done = true;
        io::Error::new(io::ErrorKind::UnexpectedEof, "body ended early")
    }

    /// 枠の行 (chunk の大きさの行・データの後ろの CRLF・trailer の行) を 1 本、`limit` バイトまで
    /// `self.line_buf` へ読む (T29.1・T45.22)。行が無いまま閉じたら `Ok(false)`、
    /// `limit` までに改行が来なければ `InvalidData`。
    ///
    /// 今までは `read_line` で上限が無く、改行を送らずに `f` を流し続けるだけで 1 本の要求が
    /// 何百 MiB も抱えた (クライアントの chunked の POST で +793 MiB、オリジンの chunk 行で +702 MiB)。
    fn frame_line(&mut self, limit: usize) -> io::Result<bool> {
        self.line_buf.clear();
        let n = (&mut *self.inner)
            .take(limit as u64)
            .read_until(b'\n', &mut self.line_buf)?;
        if n == 0 {
            return Ok(false);
        }
        // 改行の前に閉じた行は、今までの `read_line` と同じくここまでを 1 行として読む
        if n == limit && self.line_buf.last() != Some(&b'\n') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "chunked framing line too long",
            ));
        }
        Ok(true)
    }

    fn read_chunked(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            match self.chunk {
                ChunkState::Size => {
                    if !self.frame_line(MAX_CHUNK_SIZE_LINE)? {
                        return Err(self.truncate());
                    }
                    let size = chunk_size(&self.line_buf)?;
                    self.chunk = if size == 0 {
                        ChunkState::Trailers
                    } else {
                        ChunkState::Data(size)
                    };
                }
                ChunkState::Data(left) => {
                    let want = (left.min(buf.len() as u64)) as usize;
                    let n = self.inner.read(&mut buf[..want])?;
                    if n == 0 {
                        return Err(self.truncate());
                    }
                    let left = left - n as u64;
                    self.chunk = if left == 0 {
                        ChunkState::DataCrlf
                    } else {
                        ChunkState::Data(left)
                    };
                    return Ok(n);
                }
                ChunkState::DataCrlf => {
                    if !self.frame_line(MAX_CHUNK_SIZE_LINE)? {
                        return Err(self.truncate());
                    }
                    // データの後ろは空行 (CRLF。LF だけも受ける) でなければならない (RFC 9112 §7.1。
                    // T32.15)。今までは `2\r\nokXX\r\n` の `XX` を黙って読み捨てていた
                    if !matches!(self.line_buf.as_slice(), b"\r\n" | b"\n") {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "chunk data not followed by CRLF",
                        ));
                    }
                    self.chunk = ChunkState::Size;
                }
                ChunkState::Trailers => {
                    if !self.frame_line(MAX_TRAILER_LINE)? {
                        return Err(self.truncate());
                    }
                    // trailer は読み捨てるが、行の数だけ足していけるので合計にも上限を置く (T29.1)
                    self.trailer_bytes += self.line_buf.len();
                    if self.trailer_bytes > MAX_TRAILER_BYTES {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "chunked trailer section too large",
                        ));
                    }
                    if self.line_buf.trim_ascii().is_empty() {
                        self.chunk = ChunkState::Done;
                        self.done = true;
                        return Ok(0);
                    }
                }
                ChunkState::Done => return Ok(0),
            }
        }
    }
}

/// chunk の大きさの行 (`<16 進>[;拡張]\r\n`) を読む。
///
/// 先頭は即 `1*HEXDIG`、末尾は `;` 拡張または `\r\n` / `\n` のみを受理する
/// (RFC 9112 §7.1。T32.15・T45.22)。先頭・末尾の空白や `+`・ごみ・空は `InvalidData`。
fn chunk_size(line: &[u8]) -> io::Result<u64> {
    let bad = || io::Error::new(io::ErrorKind::InvalidData, "bad chunk size");
    let line = line
        .strip_suffix(b"\r\n")
        .or_else(|| line.strip_suffix(b"\n"))
        .ok_or_else(bad)?;
    let size_bytes = match line.iter().position(|&b| b == b';') {
        Some(i) => &line[..i],
        None => line,
    };
    if size_bytes.is_empty() || !size_bytes.iter().all(|b| b.is_ascii_hexdigit()) {
        return Err(bad());
    }
    // 全部 ASCII の 16 進数字なので UTF-8 として必ず妥当
    let size_str = std::str::from_utf8(size_bytes).map_err(|_| bad())?;
    u64::from_str_radix(size_str, 16).map_err(|_| bad())
}

impl<R: BufRead> Read for BodyReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.done || buf.is_empty() {
            return Ok(0);
        }
        match self.framing {
            Framing::None => Ok(0),
            Framing::Length(_) => {
                let want = (self.remaining.min(buf.len() as u64)) as usize;
                let n = self.inner.read(&mut buf[..want])?;
                if n == 0 {
                    return Err(self.truncate());
                }
                self.remaining -= n as u64;
                if self.remaining == 0 {
                    self.done = true;
                }
                Ok(n)
            }
            Framing::Chunked => self.read_chunked(buf),
            Framing::Close => {
                let n = self.inner.read(buf)?;
                if n == 0 {
                    self.done = true;
                }
                Ok(n)
            }
        }
    }
}

/// 本文を読み捨てる (転送しないリクエスト本文など)。
pub fn drain<R: BufRead>(inner: &mut R, framing: Framing) -> io::Result<u64> {
    // 本文が無いなら読まない (`io::copy` は 8 KiB の置き場を毎回ゼロ埋めする。T28.12)
    if framing == Framing::None {
        return Ok(0);
    }
    let mut reader = BodyReader::new(inner, framing);
    io::copy(&mut reader, &mut io::sink())
}

/// `len` の 16 進表記 + `\r\n` を `buf` の末尾側へ詰め、書いたスライスを返す (T45.19)。
fn format_chunk_head(buf: &mut [u8; CHUNK_HEAD_MAX], len: usize) -> &[u8] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut pos = CHUNK_HEAD_MAX - 2;
    buf[pos] = b'\r';
    buf[pos + 1] = b'\n';
    let mut v = len;
    loop {
        pos -= 1;
        buf[pos] = HEX[v & 0xf];
        v >>= 4;
        if v == 0 {
            break;
        }
    }
    &buf[pos..]
}

/// `buf[data_start..data_start + data_len]` に置かれた本文の前後にチャンクヘッダーと `\r\n` を
/// 書き込み、1 回の `write_all` で送れる連続スライスを返す (T45.19)。
///
/// 呼び出し側は `data_start >= CHUNK_HEAD_MAX` かつ `data_start + data_len + 2 <= buf.len()` を
/// 満たすこと。
pub fn frame_chunk_in_place(buf: &mut [u8], data_start: usize, data_len: usize) -> &[u8] {
    debug_assert!(data_start >= CHUNK_HEAD_MAX);
    debug_assert!(data_start + data_len + 2 <= buf.len());
    let mut hdr_buf = [0u8; CHUNK_HEAD_MAX];
    let hdr = format_chunk_head(&mut hdr_buf, data_len);
    let start = data_start - hdr.len();
    buf[start..data_start].copy_from_slice(hdr);
    let end = data_start + data_len;
    buf[end..end + 2].copy_from_slice(b"\r\n");
    &buf[start..end + 2]
}

/// chunked 形式で 1 チャンク書く。`IoSlice` 3 要素の `write_vectored` で 1 回にまとめる (T45.19)。
pub fn write_chunk(w: &mut impl Write, data: &[u8]) -> io::Result<()> {
    if data.is_empty() {
        return Ok(());
    }
    let mut hdr_buf = [0u8; CHUNK_HEAD_MAX];
    let hdr = format_chunk_head(&mut hdr_buf, data.len());
    let mut parts: [&[u8]; 3] = [hdr, data, b"\r\n"];
    let mut i = 0;
    while i < parts.len() {
        if parts[i].is_empty() {
            i += 1;
            continue;
        }
        let slices = [
            IoSlice::new(parts[0]),
            IoSlice::new(parts[1]),
            IoSlice::new(parts[2]),
        ];
        match w.write_vectored(&slices[i..]) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "failed to write whole chunk",
                ));
            }
            Ok(mut n) => {
                while i < parts.len() && n >= parts[i].len() {
                    n -= parts[i].len();
                    i += 1;
                }
                if i < parts.len() && n > 0 {
                    parts[i] = &parts[i][n..];
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// chunked 形式の終端。
pub fn write_last_chunk(w: &mut impl Write) -> io::Result<()> {
    w.write_all(b"0\r\n\r\n")
}

#[cfg(test)]
mod chunk_size_tests {
    use super::*;
    use std::io::BufReader;

    /// chunk の大きさの行の読み方: 先頭即 16 進の数字だけ、拡張は `;` 以降、先頭・末尾空白・`+`・ごみ・空は `InvalidData` (T45.22)。
    #[test]
    fn hex_size_with_optional_extension() {
        assert_eq!(chunk_size(b"4\r\n").unwrap(), 4);
        assert_eq!(chunk_size(b"FF;ext=1\r\n").unwrap(), 255);
        assert_eq!(chunk_size(b"0a\n").unwrap(), 10);
        assert_eq!(chunk_size(b"0\r\n").unwrap(), 0);
        for bad in [
            &b" 5\r\n"[..],
            b"\t5\r\n",
            b"5 \r\n",
            b" 0a \n",
            b"5 ;ext=1\r\n",
            b";ext=1\r\n",
            b"5",
            b"+2\r\n",
            b"-2\r\n",
            b"zz\r\n",
            b"\r\n",
            b"1 2\r\n",
            b"\xff\r\n",
            b"10000000000000000\r\n",
        ] {
            assert_eq!(
                chunk_size(bad).unwrap_err().kind(),
                io::ErrorKind::InvalidData,
                "{:?}",
                String::from_utf8_lossy(bad)
            );
        }
    }

    /// T45.22: `frame_line` は `BodyReader` 内の作業用 `Vec` を使い回し、2 チャンク目以降は再確保しない。
    #[test]
    fn frame_line_reuses_buffer_across_chunks() {
        let raw = b"4\r\nabcd\r\n4\r\nefgh\r\n4\r\nijkl\r\n0\r\n\r\n";
        let mut r = BufReader::new(&raw[..]);
        let mut body = BodyReader::new(&mut r, Framing::Chunked);
        let mut buf = [0u8; 4];

        assert_eq!(body.read(&mut buf).unwrap(), 4);
        assert_eq!(&buf, b"abcd");
        let ptr_after_first = body.line_buf.as_ptr();
        let cap_after_first = body.line_buf.capacity();
        assert!(cap_after_first > 0);

        assert_eq!(body.read(&mut buf).unwrap(), 4);
        assert_eq!(&buf, b"efgh");
        assert_eq!(body.line_buf.as_ptr(), ptr_after_first);
        assert_eq!(body.line_buf.capacity(), cap_after_first);

        assert_eq!(body.read(&mut buf).unwrap(), 4);
        assert_eq!(&buf, b"ijkl");
        assert_eq!(body.line_buf.as_ptr(), ptr_after_first);
        assert_eq!(body.line_buf.capacity(), cap_after_first);

        assert_eq!(body.read(&mut buf).unwrap(), 0);
        assert!(body.finished_cleanly());
        assert_eq!(body.line_buf.as_ptr(), ptr_after_first);
    }

    /// T45.19: `write_chunk` は `write_vectored` 1 回でチャンクを出し、部分書きでも欠落しない。
    #[test]
    fn write_chunk_uses_single_vectored_write_and_handles_partial() {
        struct CountingWriter {
            buf: Vec<u8>,
            calls: usize,
            max_per_call: usize,
        }
        impl Write for CountingWriter {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.calls += 1;
                let n = buf.len().min(self.max_per_call);
                self.buf.extend_from_slice(&buf[..n]);
                Ok(n)
            }
            fn write_vectored(&mut self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
                self.calls += 1;
                let mut left = self.max_per_call;
                let mut written = 0;
                for s in bufs {
                    if left == 0 {
                        break;
                    }
                    let n = s.len().min(left);
                    self.buf.extend_from_slice(&s[..n]);
                    left -= n;
                    written += n;
                }
                Ok(written)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        // 1 回の write_vectored で収まるケース
        let mut w = CountingWriter {
            buf: Vec::new(),
            calls: 0,
            max_per_call: usize::MAX,
        };
        write_chunk(&mut w, b"hello").unwrap();
        assert_eq!(w.calls, 1);
        assert_eq!(w.buf, b"5\r\nhello\r\n");

        // 部分書き (1 回 2 バイトずつ) でも正しく全バイト書ける
        let mut partial = CountingWriter {
            buf: Vec::new(),
            calls: 0,
            max_per_call: 2,
        };
        write_chunk(&mut partial, b"Wikipedia").unwrap();
        assert_eq!(partial.buf, b"9\r\nWikipedia\r\n");

        // インプレース組み立て
        let mut scratch = [0u8; 64];
        scratch[CHUNK_HEAD_MAX..CHUNK_HEAD_MAX + 4].copy_from_slice(b"Wiki");
        let frame = frame_chunk_in_place(&mut scratch, CHUNK_HEAD_MAX, 4);
        assert_eq!(frame, b"4\r\nWiki\r\n");
    }
}
