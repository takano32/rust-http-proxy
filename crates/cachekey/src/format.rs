//! ディスク上のエントリ形式。
//!
//! ```text
//! SHPC2\n
//! <URL>\n
//! <stored_at> <expires_at> <flags> <payload_len>\n
//! <レスポンスの先頭 (ステータス行 + ヘッダー) + 解読済み本文>
//! ```
//!
//! `flags` は `v` (ETag / Last-Modified を持ち再検証できる) か `-`。`payload_len` はヘッダー行の
//! 後ろに続くバイト数を 20 桁ゼロ埋めで書いたもので、ストリーミング書き込みでは最初に 0 を置き、
//! 確定時に書き戻す (0 = 未確定)。読むときに実際のサイズと照合し、途中で切れたファイルを弾く。
//! 先頭部分には Content-Length / Transfer-Encoding / Connection を含めない (配信時に付け直す)。
//! 旧形式 (`SHPC1`: ワイヤ形式そのまま) は互換性が無いので起動時に捨てる。

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

pub const MAGIC: &str = "SHPC2";

/// ヘッダーを読むときに読み込む最大バイト数 (URL は通常これより十分短い)。
pub const HEADER_MAX: usize = 16 * 1024;
/// `payload_len` の桁数 (u64 の最大値が収まる)。
const LEN_DIGITS: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Meta {
    pub stored_at: u64,
    pub expires_at: u64,
    /// 再検証用のバリデータ (ETag / Last-Modified) を持つか
    pub validators: bool,
}

impl Meta {
    /// `now` に出してよいか (まだ新しいか、期限切れでも再検証できるか)。
    ///
    /// 偽のエントリは誰にも返せない (再検証もできない期限切れ) ので、引いた側がその場で消す。
    /// L1 の HIT と L2 の索引・ファイルのヘッダーの 3 か所が同じ式を持っていた (T34.87)。
    #[inline]
    pub fn is_servable(&self, now: u64) -> bool {
        self.expires_at > now || self.validators
    }

    /// `now` に `age` 秒経った表現を受け取り、`ttl_secs` 秒の鮮度を持たせたときのメタ情報。
    ///
    /// 保存した時刻は `now − age`、期限は `now + (ttl − age)` (どちらも端で止める)。
    /// 保存・延命 (304)・ヘッダーの書き直しの 3 か所が同じ式を持っていた (T34.92)。
    #[inline]
    pub fn fresh_for(now: u64, ttl_secs: u64, age: u64, validators: bool) -> Meta {
        Meta {
            stored_at: now.saturating_sub(age),
            expires_at: now.saturating_add(ttl_secs.saturating_sub(age)),
            validators,
        }
    }

    /// 掃除で消してよいか: 期限切れで再検証できない、または期限から `max_stale` 秒以上経った
    /// (L1・L2 の掃除と起動走査が同じ判定を使う。前は `memory::is_garbage`。T34.92)。
    #[inline]
    pub fn is_garbage(&self, now: u64, max_stale: u64) -> bool {
        self.expires_at <= now
            && (!self.validators || self.expires_at.saturating_add(max_stale) <= now)
    }
}

/// 解析したヘッダー。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub meta: Meta,
    /// ペイロード (ヘッダー行の後ろ) の開始オフセット
    pub offset: usize,
    /// 記録されたペイロード長。0 (未確定) なら `None`
    pub payload_len: Option<u64>,
}

/// エントリのヘッダー行を組み立てる。`payload_len` は後で書き戻せるよう固定桁。
pub fn header(url: &str, meta: &Meta, payload_len: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(url.len() + 64);
    out.extend_from_slice(MAGIC.as_bytes());
    out.push(b'\n');
    out.extend_from_slice(url.replace(['\n', '\r'], "").as_bytes());
    out.push(b'\n');
    out.extend_from_slice(
        format!(
            "{} {} {} {:0width$}\n",
            meta.stored_at,
            meta.expires_at,
            if meta.validators { 'v' } else { '-' },
            payload_len,
            width = LEN_DIGITS
        )
        .as_bytes(),
    );
    out
}

/// ヘッダー内の `payload_len` フィールドの位置 (書き戻し用)。
pub fn len_field_offset(header_len: usize) -> u64 {
    (header_len - LEN_DIGITS - 1) as u64
}

/// 20 桁ゼロ埋めの長さ表記。
pub fn len_field(payload_len: u64) -> String {
    format!("{:0width$}", payload_len, width = LEN_DIGITS)
}

/// ヘッダー + ペイロードを一続きに組み立てる (小さなエントリ・テスト用)。
pub fn encode(url: &str, data: &[u8], meta: &Meta) -> Vec<u8> {
    let mut blob = header(url, meta, data.len() as u64);
    blob.extend_from_slice(data);
    blob
}

/// ヘッダーを解析する。
pub fn parse_header(data: &[u8]) -> Option<Header> {
    let mut offset = 0usize;
    let mut lines = Vec::with_capacity(3);
    for _ in 0..3 {
        let nl = data[offset..].iter().position(|&b| b == b'\n')? + offset;
        lines.push(std::str::from_utf8(&data[offset..nl]).ok()?);
        offset = nl + 1;
    }
    if lines[0] != MAGIC {
        return None;
    }
    let mut fields = lines[2].split_whitespace();
    let stored_at = fields.next()?.parse().ok()?;
    let expires_at = fields.next()?.parse().ok()?;
    let validators = fields.next().is_some_and(|f| f.contains('v'));
    let payload_len = fields
        .next()
        .and_then(|f| f.parse::<u64>().ok())
        .filter(|&n| n > 0);
    Some(Header {
        meta: Meta {
            stored_at,
            expires_at,
            validators,
        },
        offset,
        payload_len,
    })
}

/// ヘッダーだけを読む (ファイル全体は読まない)。
pub fn read_meta(path: &Path) -> Option<Meta> {
    let mut file = File::open(path).ok()?;
    read_header(&mut file).ok().flatten().map(|h| h.meta)
}

/// ヘッダー先読みの初回バッファサイズ (通常の URL を含む 3 行が 1 回の `read` で収まる)。
const HEADER_INITIAL_READ: usize = 512;

/// 開いたファイルからヘッダーを読み、ファイル位置をペイロードの先頭に合わせる。
/// 形式が不正なら `Ok(None)`。
pub fn read_header(file: &mut File) -> io::Result<Option<Header>> {
    read_header_from(file)
}

fn read_header_from<R: Read + Seek>(reader: &mut R) -> io::Result<Option<Header>> {
    let mut stack_buf = [0u8; HEADER_INITIAL_READ];
    let mut filled = 0;
    let mut newlines = 0usize;
    loop {
        match reader.read(&mut stack_buf[filled..]) {
            Ok(0) => break,
            Ok(n) => {
                newlines += stack_buf[filled..filled + n]
                    .iter()
                    .filter(|&&b| b == b'\n')
                    .count();
                filled += n;
                if newlines >= 3 || filled == stack_buf.len() {
                    break;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    let header = if newlines >= 3 || filled < stack_buf.len() {
        parse_header(&stack_buf[..filled])
    } else {
        let mut buf = Vec::with_capacity(HEADER_INITIAL_READ * 2);
        buf.extend_from_slice(&stack_buf[..filled]);
        let mut chunk = [0u8; 4096];
        while buf.len() < HEADER_MAX && newlines < 3 {
            let want = (HEADER_MAX - buf.len()).min(chunk.len());
            match reader.read(&mut chunk[..want]) {
                Ok(0) => break,
                Ok(n) => {
                    newlines += chunk[..n].iter().filter(|&&b| b == b'\n').count();
                    buf.extend_from_slice(&chunk[..n]);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        parse_header(&buf)
    };
    let Some(h) = header else {
        return Ok(None);
    };
    reader.seek(SeekFrom::Start(h.offset as u64))?;
    Ok(Some(h))
}

/// ファイル全体を読み、ヘッダーを取り除いたペイロードを返す。形式が不正・長さ不一致なら `Ok(None)`。
pub fn read_entry(path: &Path) -> io::Result<Option<(Meta, Vec<u8>)>> {
    let mut data = std::fs::read(path)?;
    let Some(h) = parse_header(&data) else {
        return Ok(None);
    };
    data.drain(..h.offset);
    if h.payload_len.is_some_and(|n| n != data.len() as u64) {
        return Ok(None);
    }
    Ok(Some((h.meta, data)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(stored_at: u64, expires_at: u64, validators: bool) -> Meta {
        Meta {
            stored_at,
            expires_at,
            validators,
        }
    }

    /// 出してよいのは期限の前か、バリデータを持つ (再検証できる) とき (T34.87)。
    #[test]
    fn a_meta_is_servable_before_expiry_or_with_validators() {
        assert!(meta(0, 101, false).is_servable(100));
        assert!(
            !meta(0, 100, false).is_servable(100),
            "期限ちょうどは切れている"
        );
        assert!(meta(0, 100, true).is_servable(100));
        assert!(meta(0, 0, true).is_servable(u64::MAX));
    }

    /// 保存の時刻と期限は `now − age` と `now + (ttl − age)` で、端で止まる (T34.92)。
    #[test]
    fn fresh_for_counts_the_age_against_the_ttl() {
        assert_eq!(
            Meta::fresh_for(1_000, 300, 0, true),
            meta(1_000, 1_300, true)
        );
        assert_eq!(
            Meta::fresh_for(1_000, 300, 60, false),
            meta(940, 1_240, false)
        );
        // TTL より古い表現は、もう期限切れ (期限 = いま)
        assert_eq!(
            Meta::fresh_for(1_000, 300, 400, false),
            meta(600, 1_000, false)
        );
        // 時刻より大きな age は、保存の時刻が 0 で止まる (期限は TTL の残りぶん先)
        assert_eq!(Meta::fresh_for(10, 300, 50, false), meta(0, 260, false));
        assert_eq!(
            Meta::fresh_for(u64::MAX, 300, 0, false).expires_at,
            u64::MAX
        );
    }

    /// 掃除で消すのは、期限切れで再検証できないか、期限から `max_stale` 秒経ったもの (T34.92)。
    #[test]
    fn garbage_is_expired_and_unrevalidatable_or_too_stale() {
        let stale = 3_600;
        // 期限の前は何でも残す
        assert!(!meta(0, 101, false).is_garbage(100, stale));
        // 期限切れで再検証できない
        assert!(meta(0, 100, false).is_garbage(100, stale));
        // 再検証できるなら max_stale まで残す
        assert!(!meta(0, 100, true).is_garbage(100 + stale - 1, stale));
        assert!(meta(0, 100, true).is_garbage(100 + stale, stale));
        // 期限 + max_stale が桁あふれしても上で止まる (パニックしない)
        assert!(!meta(0, u64::MAX - 1, true).is_garbage(u64::MAX - 1, stale));
    }

    #[test]
    fn encode_parse_round_trip() {
        let blob = encode("http://example.com/a?b=1", b"body", &meta(100, 200, true));
        let h = parse_header(&blob).unwrap();
        assert_eq!(h.meta, meta(100, 200, true));
        assert_eq!(h.payload_len, Some(4));
        assert_eq!(&blob[h.offset..], b"body");
        // 長さフィールドの位置と書き戻し
        let hdr = header("u", &meta(1, 2, false), 0);
        let off = len_field_offset(hdr.len()) as usize;
        assert_eq!(&hdr[off..off + 20], b"00000000000000000000");
        assert_eq!(parse_header(&hdr).unwrap().payload_len, None, "0 = 未確定");
        assert_eq!(len_field(42).len(), 20);
        // flags 無し / 長さ無しも読める
        let h = parse_header(b"SHPC2\nurl\n1 2\nx").unwrap();
        assert_eq!(h.meta, meta(1, 2, false));
        assert!(parse_header(b"NOPE\nx\n1 2\n").is_none());
        assert!(parse_header(b"SHPC2\nurl\n").is_none());
        // 旧形式 (ワイヤ形式そのまま) は互換性が無いので読まない
        assert!(parse_header(b"SHPC1\nurl\n1 2\nx").is_none());
    }

    #[test]
    fn url_newlines_are_stripped() {
        let blob = encode("http://x/\r\ninjected", b"", &meta(1, 2, false));
        let h = parse_header(&blob).unwrap();
        assert_eq!(
            &blob[..h.offset],
            b"SHPC2\nhttp://x/injected\n1 2 - 00000000000000000000\n"
        );
    }

    #[test]
    fn read_meta_header_and_entry_from_file() {
        let path = std::env::temp_dir().join("shp-test-format.cache");
        let body = vec![b'z'; 100_000];
        std::fs::write(
            &path,
            encode("http://example.com/big", &body, &meta(5, 6, true)),
        )
        .unwrap();
        assert_eq!(read_meta(&path), Some(meta(5, 6, true)));

        let mut f = File::open(&path).unwrap();
        let h = read_header(&mut f).unwrap().unwrap();
        assert_eq!(h.meta.expires_at, 6);
        assert_eq!(h.payload_len, Some(100_000));
        let mut rest = Vec::new();
        f.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, body);

        let (m, got) = read_entry(&path).unwrap().unwrap();
        assert_eq!(m.expires_at, 6);
        assert_eq!(got, body);

        // 途中で切れたファイルは長さ不一致で弾く
        let mut truncated = encode("http://example.com/big", &body, &meta(5, 6, true));
        truncated.truncate(truncated.len() - 10);
        std::fs::write(&path, &truncated).unwrap();
        assert!(read_entry(&path).unwrap().is_none());

        std::fs::write(&path, b"garbage").unwrap();
        assert!(read_meta(&path).is_none());
        assert!(read_entry(&path).unwrap().is_none());
        let _ = std::fs::remove_file(&path);
    }

    struct CountingCursor {
        inner: io::Cursor<Vec<u8>>,
        reads: usize,
        bytes_read: usize,
        max_per_read: usize,
    }

    impl CountingCursor {
        fn new(data: Vec<u8>, max_per_read: usize) -> Self {
            Self {
                inner: io::Cursor::new(data),
                reads: 0,
                bytes_read: 0,
                max_per_read,
            }
        }
    }

    impl Read for CountingCursor {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.reads += 1;
            let limit = buf.len().min(self.max_per_read);
            let n = self.inner.read(&mut buf[..limit])?;
            self.bytes_read += n;
            Ok(n)
        }
    }

    impl Seek for CountingCursor {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.inner.seek(pos)
        }
    }

    /// T45.52: 512 バイト未満のヘッダーは 1 回の read で完了し、長い URL のみ追加読み込みする。
    #[test]
    fn read_header_reads_once_for_short_headers_and_extends_for_long_urls() {
        let body = vec![b'x'; 20_000];
        let short_blob = encode("http://example.com/short", &body, &meta(10, 20, true));
        let mut r = CountingCursor::new(short_blob, usize::MAX);
        let h = read_header_from(&mut r).unwrap().unwrap();
        assert_eq!(
            r.reads, 1,
            "512 バイト未満のヘッダーは 1 回の read で終わる"
        );
        assert_eq!(r.bytes_read, HEADER_INITIAL_READ);
        assert_eq!(h.meta, meta(10, 20, true));
        assert_eq!(h.payload_len, Some(20_000));
        let mut rest = Vec::new();
        r.inner.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, body);

        // 512 バイトを超える長い URL は追加読み込みしてペイロード先頭へ位置づける
        let long_url = format!("http://example.com/{}", "a".repeat(2_000));
        let long_blob = encode(&long_url, b"payload!", &meta(30, 40, false));
        let mut r = CountingCursor::new(long_blob, usize::MAX);
        let h = read_header_from(&mut r).unwrap().unwrap();
        assert_eq!(r.reads, 2);
        assert_eq!(h.meta, meta(30, 40, false));
        assert_eq!(h.payload_len, Some(8));
        let mut rest = Vec::new();
        r.inner.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, b"payload!");

        // HEADER_MAX を超えるヘッダーは None
        let too_long_url = format!("http://example.com/{}", "b".repeat(HEADER_MAX));
        let too_long_blob = encode(&too_long_url, b"z", &meta(1, 2, false));
        let mut r = CountingCursor::new(too_long_blob, usize::MAX);
        assert!(read_header_from(&mut r).unwrap().is_none());

        // 短い読み込み (1 回 16 バイト) でも正しく 3 行分読んで位置づける
        let small_blob = encode("http://example.com/tiny", b"ok", &meta(7, 8, true));
        let mut r = CountingCursor::new(small_blob, 16);
        let h = read_header_from(&mut r).unwrap().unwrap();
        assert_eq!(h.meta, meta(7, 8, true));
        let mut rest = Vec::new();
        r.inner.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, b"ok");
    }
}
