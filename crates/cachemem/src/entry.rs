//! キャッシュ済みレスポンスの表現: 先頭 (ステータス行 + ヘッダー) と、メモリまたはファイル上の本文。

use std::fs::File;
use std::io::{self, BufRead, BufReader, Cursor, Read};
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
    pub head: Vec<u8>,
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
        self.head = head;
    }

    /// メモリ層のエントリなら、本文の `start` から `len` バイトを (データ, 開始, 終了) で返す。
    /// そのまま書き出せるので、リーダーを作って中間バッファ越しに写す必要がない。
    /// ディスク層なら `None` ([`into_body_range`](Self::into_body_range) を使う)。
    pub fn memory_range(&self, start: u64, len: u64) -> Option<(Arc<Vec<u8>>, usize, usize)> {
        match &self.body {
            Body::Memory { data, offset } => {
                let from = offset.checked_add(start as usize)?;
                let to = from.checked_add(len as usize)?;
                (to <= data.len()).then(|| (Arc::clone(data), from, to))
            }
            Body::File(_) => None,
        }
    }

    /// 本文の `start` から `len` バイトを読むリーダー (Range 応答用)。
    pub fn into_body_range(self, start: u64, len: u64) -> Box<dyn Read + Send> {
        match self.body {
            Body::Memory { data, offset } => {
                let mut cur = Cursor::new(ArcBytes(data));
                cur.set_position(offset as u64 + start);
                Box::new(cur.take(len))
            }
            Body::File(mut body) => {
                if start > 0 {
                    // BufReader の位置を保ったまま O(1) で読み飛ばす (T44.3)
                    let _ = skip_relative(&mut body.reader, start);
                }
                Box::new(body.take(len))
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
        let mut out = self.head.clone();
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
        let head = b"HTTP/1.1 200 OK
Content-Length: 4096

";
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
                head: h,
                body: Body::File(FileBody::new(reader)),
                meta: Meta::fresh_for(0, 60, 0, false),
            }
        };

        let mut got = Vec::new();
        open_resp()
            .into_body_range(10, 64)
            .read_to_end(&mut got)
            .unwrap();
        assert_eq!(got, &body[10..74]);

        // バッファ外 (BufReader 256B を超える位置) の Range
        let mut got_far = Vec::new();
        open_resp()
            .into_body_range(3000, 128)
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
}
