//! キャッシュ済みレスポンスの表現: 先頭 (ステータス行 + ヘッダー) と、メモリまたはファイル上の本文。

use std::fs::File;
use std::io::{self, BufRead, BufReader, Cursor, Read, Seek};
use std::ops::Deref;
use std::sync::Arc;

use crate::format::Meta;

/// ヘッダー部の上限 (これを超える場合は壊れているとみなす)。
const HEAD_MAX: usize = 1024 * 1024;

/// `Cursor` で読むための `Arc<Vec<u8>>` ラッパ。
struct ArcBytes(Arc<Vec<u8>>);

impl AsRef<[u8]> for ArcBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

/// キャッシュ済みレスポンスの先頭 (ステータス行 + ヘッダー + 空行)。
///
/// L1 メモリヒット・L2→L1 昇格時は本文と同じ `Arc<Vec<u8>>` を共有して複製を省き (T46.52)、
/// ディスクストリーミングや 304 書き換え時のみ `Owned` を持つ。
#[derive(Debug, Clone)]
pub enum Head {
    Shared { data: Arc<Vec<u8>>, len: usize },
    Owned(Vec<u8>),
}

impl Head {
    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        match self {
            Head::Shared { data, len } => &data[..(*len).min(data.len())],
            Head::Owned(v) => v.as_slice(),
        }
    }

    #[inline]
    pub fn into_vec(self) -> Vec<u8> {
        match self {
            Head::Shared { data, len } => data[..len.min(data.len())].to_vec(),
            Head::Owned(v) => v,
        }
    }
}

impl Deref for Head {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl AsRef<[u8]> for Head {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl From<Vec<u8>> for Head {
    #[inline]
    fn from(v: Vec<u8>) -> Self {
        Head::Owned(v)
    }
}

impl PartialEq for Head {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl Eq for Head {}

impl PartialEq<[u8]> for Head {
    #[inline]
    fn eq(&self, other: &[u8]) -> bool {
        self.as_slice() == other
    }
}

impl PartialEq<&[u8]> for Head {
    #[inline]
    fn eq(&self, other: &&[u8]) -> bool {
        self.as_slice() == *other
    }
}

impl<const N: usize> PartialEq<&[u8; N]> for Head {
    #[inline]
    fn eq(&self, other: &&[u8; N]) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl PartialEq<Vec<u8>> for Head {
    #[inline]
    fn eq(&self, other: &Vec<u8>) -> bool {
        self.as_slice() == other.as_slice()
    }
}

/// ディスク上の本文リーダー。ストリーミングを終えて手放すときにページキャッシュを解放する (T44.3)。
pub struct FileBody {
    reader: BufReader<File>,
}

impl FileBody {
    pub fn new(reader: BufReader<File>) -> Self {
        Self { reader }
    }
}

impl Read for FileBody {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.reader.read(buf)
    }
}

impl Drop for FileBody {
    fn drop(&mut self) {
        proxy_sysinfo::sysinfo::drop_page_cache(self.reader.get_ref());
    }
}

/// キャッシュ済みレスポンスの本文 (ヘッダー部の後ろ)。
pub enum Body {
    Memory { data: Arc<Vec<u8>>, offset: usize },
    File(FileBody),
}

/// キャッシュ済みレスポンス。`head` はステータス行 + ヘッダー + 空行、`body` はその続き。
pub struct CachedResponse {
    pub head: Head,
    pub body: Body,
    /// ワイヤバイト列全体の長さ (head + body)
    pub size: u64,
    pub meta: Meta,
}

impl CachedResponse {
    pub fn is_fresh(&self, now: u64) -> bool {
        self.meta.expires_at > now
    }

    /// `now` (epoch 秒) の時点での経過秒。`now` は呼ぶ側が注入された時計から読む (T35.1)。
    pub fn age_at(&self, now: u64) -> u64 {
        now.saturating_sub(self.meta.stored_at)
    }

    pub fn ttl_left(&self, now: u64) -> u64 {
        self.meta.expires_at.saturating_sub(now)
    }

    /// 本文の長さ (ヘッダー部を除く)。
    pub fn body_len(&self) -> u64 {
        self.size.saturating_sub(self.head.len() as u64)
    }

    /// 先頭を差し替える (本文の長さはそのまま、`size` を合わせる)。T28.2・T29.0。
    pub fn replace_head(&mut self, head: Vec<u8>) {
        self.size = self.body_len().saturating_add(head.len() as u64);
        self.head = Head::Owned(head);
    }

    /// メモリ層のエントリなら、本文の `start` から `len` バイトを (データ, 開始, 終了) で返す。
    /// そのまま書き出せるので、リーダーを作って中間バッファ越しに写す必要がない。
    /// ディスク層なら `None` ([`into_body_range`](Self::into_body_range) を使う)。
    pub fn memory_range(&self, start: u64, len: u64) -> Option<(Arc<Vec<u8>>, usize, usize)> {
        match &self.body {
            Body::Memory { data, offset } => {
                let start = usize::try_from(start).ok()?;
                let len = usize::try_from(len).ok()?;
                let from = offset.checked_add(start)?;
                let to = from.checked_add(len)?;
                (to <= data.len()).then(|| (Arc::clone(data), from, to))
            }
            Body::File(_) => None,
        }
    }

    /// 本文の `start` から `len` バイトを読むリーダー (Range 応答用。T46.53)。
    ///
    /// シーク失敗や短縮ファイルによる範囲超過時は黙殺せず `Err` を返す。
    pub fn into_body_range(self, start: u64, len: u64) -> io::Result<Box<dyn Read + Send>> {
        match self.body {
            Body::Memory { data, offset } => {
                let start = usize::try_from(start).map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidInput, "range start overflows usize")
                })?;
                let pos = offset.checked_add(start).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "range offset overflow")
                })?;
                if pos > data.len() {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "range start past end of cached memory body",
                    ));
                }
                let mut cur = Cursor::new(ArcBytes(data));
                cur.set_position(pos as u64);
                Ok(Box::new(cur.take(len)))
            }
            Body::File(mut body) => {
                if start > 0 {
                    // BufReader の位置を保ったまま O(1) で読み飛ばす (T44.3)
                    skip_relative(&mut body.reader, start)?;
                }
                let pos = body.reader.stream_position()?;
                let file_len = body.reader.get_ref().metadata()?.len();
                let end = pos.checked_add(len).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "range end overflow")
                })?;
                if end > file_len {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "cached body file is truncated",
                    ));
                }
                Ok(Box::new(body.take(len)))
            }
        }
    }

    /// 本文を読むリーダー。
    pub fn into_body_reader(self) -> Box<dyn Read + Send> {
        match self.body {
            Body::Memory { data, offset } => {
                let mut cur = Cursor::new(ArcBytes(data));
                cur.set_position(offset as u64);
                Box::new(cur)
            }
            Body::File(body) => Box::new(body),
        }
    }

    /// ワイヤバイト列全体を読む (テスト・小さなエントリ用)。
    pub fn read_all(self) -> io::Result<Vec<u8>> {
        let mut out = self.head.as_slice().to_vec();
        self.into_body_reader().read_to_end(&mut out)?;
        Ok(out)
    }
}

/// ワイヤバイト列の先頭からヘッダー部 (空行まで) を読む。
pub fn read_head<R: BufRead>(reader: &mut R) -> io::Result<Vec<u8>> {
    let mut head = Vec::with_capacity(512);
    loop {
        let start = head.len();
        let n = reader.read_until(b'\n', &mut head)?;
        if n == 0 || head.len() > HEAD_MAX {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "cached response has no header terminator",
            ));
        }
        let line = &head[start..];
        if line == b"\r\n" || line == b"\n" {
            return Ok(head);
        }
    }
}

/// 先頭部分 (空行まで) の長さ。CRLF でも素の LF でも受け付ける。
pub fn head_len(wire: &[u8]) -> usize {
    let mut i = 0;
    while i < wire.len() {
        let nl = match wire[i..].iter().position(|&b| b == b'\n') {
            Some(p) => i + p,
            None => return wire.len(),
        };
        let line = &wire[i..nl];
        if line.is_empty() || line == b"\r" {
            return nl + 1;
        }
        i = nl + 1;
    }
    wire.len()
}

/// `BufReader<File>` の論理位置を保ったまま `remaining` バイト先へ O(1) で進める (T44.3)。
fn skip_relative(reader: &mut BufReader<File>, mut remaining: u64) -> io::Result<()> {
    while remaining > 0 {
        let step = remaining.min(i64::MAX as u64) as i64;
        reader.seek_relative(step)?;
        remaining -= step as u64;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn into_body_range_seeks_relative_inside_and_beyond_buffer() {
        let path = std::env::temp_dir().join("shp-test-body-range-seek.bin");
        let head = b"HTTP/1.1 200 OK\r\nContent-Length: 4096\r\n\r\n";
        let body: Vec<u8> = (0..4096u32).map(|i| (i % 251) as u8).collect();
        {
            let mut f = File::create(&path).unwrap();
            f.write_all(head).unwrap();
            f.write_all(&body).unwrap();
        }

        // バッファ内 (BufReader 256B 内に収まる位置) の Range
        let open_resp = || {
            let f = File::open(&path).unwrap();
            let mut reader = BufReader::with_capacity(256, f);
            let h = read_head(&mut reader).unwrap();
            CachedResponse {
                size: (h.len() + body.len()) as u64,
                head: Head::Owned(h),
                body: Body::File(FileBody::new(reader)),
                meta: Meta::fresh_for(0, 60, 0, false),
            }
        };

        let mut got = Vec::new();
        open_resp()
            .into_body_range(10, 64)
            .unwrap()
            .read_to_end(&mut got)
            .unwrap();
        assert_eq!(got, &body[10..74]);

        // バッファ外 (BufReader 256B を超える位置) の Range
        let mut got_far = Vec::new();
        open_resp()
            .into_body_range(3000, 128)
            .unwrap()
            .read_to_end(&mut got_far)
            .unwrap();
        assert_eq!(got_far, &body[3000..3128]);

        // 先頭からの全読み
        let mut got_all = Vec::new();
        open_resp()
            .into_body_reader()
            .read_to_end(&mut got_all)
            .unwrap();
        assert_eq!(got_all, body);

        let _ = std::fs::remove_file(&path);
    }

    /// 短縮ファイルに対する Range シーク失敗を黙殺せず `Err` で検知する (T46.53)。
    #[test]
    fn into_body_range_errors_on_truncated_file() {
        let path = std::env::temp_dir().join("shp-test-body-range-truncated.bin");
        let head = b"HTTP/1.1 200 OK\r\nContent-Length: 4096\r\n\r\n";
        {
            let mut f = File::create(&path).unwrap();
            f.write_all(head).unwrap();
            // 本文は 100 バイトしか書かれていない (短縮ファイル)
            f.write_all(&[b'a'; 100]).unwrap();
        }
        let f = File::open(&path).unwrap();
        let mut reader = BufReader::with_capacity(256, f);
        let h = read_head(&mut reader).unwrap();
        let resp = CachedResponse {
            size: (h.len() + 4096) as u64,
            head: Head::Owned(h),
            body: Body::File(FileBody::new(reader)),
            meta: Meta::fresh_for(0, 60, 0, false),
        };
        let err = match resp.into_body_range(3000, 128) {
            Ok(_) => panic!("truncated file range must fail"),
            Err(e) => e,
        };
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn head_shared_shares_backing_arc_without_copy() {
        let raw = Arc::new(b"HTTP/1.1 200 OK\r\n\r\nhello".to_vec());
        let len = head_len(&raw);
        let head = Head::Shared {
            data: Arc::clone(&raw),
            len,
        };
        assert_eq!(&*head, b"HTTP/1.1 200 OK\r\n\r\n");
        assert_eq!(head.as_slice().as_ptr(), raw.as_ptr());
        assert_eq!(Arc::strong_count(&raw), 2);
    }
}
