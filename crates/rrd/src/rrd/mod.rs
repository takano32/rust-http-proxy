//! 固定サイズの状態ファイル (`$HOME/.rust-http-proxy.rrd`)。
//!
//! 起動時に決めた大きさで確保し、以後は伸びない。中は固定長レコードの領域の並びで、
//! 履歴は環状 (古いものを上書き)、統計表は固定スロット。レコードごとに CRC-32 を持ち、
//! 途中で落ちて壊れたレコードは読み飛ばす。ヘッダにカーソルは持たず、各レコードの時刻から
//! 復元する (更新が 1 回の書込で済み、順序の問題が無い)。
//!
//! 領域の並びと大きさは [`Layout`] で決める。**版 3・版 2 のファイルは版 4 の形に詰め直して
//! 読み戻す** ([`Rrd::open`]。T14.14 / T45.72 — 統計を捨てない)。版 1 以前と壊れたファイルは
//! 今までどおり読み捨てて作り直す。
//!
//! T34.1 で割った: 割り付けの数は `layout`、ペイロードの符号は `codec`、環は `ring`、
//! CRC は `crc`。ここに残るのは版の印と、固定長ファイルの読み書き ([`Fixed`] / [`Rrd`])。
//! **外から見える名前は全部ここから引ける** (`crate::rrd::Enc` のような書き方は割る前と同じに通る)。

mod codec;
pub mod crc;
mod layout;
pub mod ring;

use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::FileExt;
use std::path::Path;

pub use codec::{Dec, Enc};
pub use crc::crc32;
pub use layout::{
    BASELINE_RECORD, FILE_SIZE, Layout, OVERRIDE_RECORD, OVERRIDE_SLOTS, REGIONS, Region,
    SAMPLE_RECORD, STATS_RECORD, STATS_SLOTS, V3_SAMPLE_RECORD,
};

/// ファイル先頭の識別子。レイアウトを変えたら末尾の版を上げる。
///
/// - 版 2 (T12.4): ホスト別の区間を 24 段に、履歴の標本を 62 項目に増やした。
/// - 版 3 (T14.14): 標本のレコードを 512 → 1,024 B、統計のスロットを 576 → 640 B、
///   ファイルを 4 → 8 MiB にして予備を持たせた (`baseline` を T24.4 で末尾に足した)。
/// - 版 4 (T45.72): 標本のレコードを 1,024 → 2,048 B へ拡張 (予備 1 項目 → 129 項目)。
///   ファイルは 8 MiB のまま収まる。
///
/// **版 3・版 2 のファイルは読み戻して版 4 の形に詰め直す** ([`Rrd::open`]) ので、
/// 通算の統計と履歴は消えない。版 1 以前・短いファイル・先頭が壊れたファイルは
/// 今までどおり読み捨てて作り直す。
const MAGIC: &[u8; 8] = b"SHPRRD04";
/// 変換元の版の識別子 (T14.14 の版 3)。
const MAGIC_V3: &[u8; 8] = b"SHPRRD03";
/// 変換元の版の識別子 (T12.4 の版 2)。
const MAGIC_V2: &[u8; 8] = b"SHPRRD02";

/// いまの版の番号 (`/status` の `state_file.version`)。印の末尾と食い違わないこと。
pub const VERSION: u32 = 4;
/// 変換元の版の番号 (`state_file.converted_from`、版 3)。
pub const VERSION_V3: u32 = 3;
/// 変換元の版の番号 (`state_file.converted_from`、版 2)。
pub const VERSION_V2: u32 = 2;
const _: () = assert!(MAGIC[6] == b'0' + (VERSION / 10) as u8);
const _: () = assert!(MAGIC[7] == b'0' + (VERSION % 10) as u8);
const _: () = assert!(MAGIC_V3[7] == b'0' + (VERSION_V3 % 10) as u8);
const _: () = assert!(MAGIC_V2[7] == b'0' + (VERSION_V2 % 10) as u8);

/// スタック上でレコードを組む上限長 (T45.68)。
/// `.rrd` (最大 2,048 B) と `.recent` (最大 4,096 B) の全レコードがここに収まるため、
/// 通常の書き込み・消去ではヒープ確保が 0 回になる。
const STACK_RECORD_MAX: usize = 4096;

/// [`Fixed::clear`] 用の静的ゼロ配列 (T45.68)。
static ZERO_RECORD: [u8; STACK_RECORD_MAX] = [0u8; STACK_RECORD_MAX];

/// バッチ書き込み用 `scratch` を保持する上限 (64 KiB。T46.59)。
pub const SCRATCH_KEEP_MAX: usize = 64 * 1024;

/// 起動・移行時のストリーミング読み込みチャンク上限 (64 KiB。T46.60)。
pub const READ_CHUNK_BYTES: usize = 64 * 1024;

/// バースト書き込み後に肥大化した `scratch` を 64 KiB 以下へ縮退させる (T46.59)。
pub fn shrink_scratch(scratch: &mut Vec<u8>) {
    scratch.clear();
    if scratch.capacity() > SCRATCH_KEEP_MAX {
        scratch.shrink_to(SCRATCH_KEEP_MAX);
    }
}

/// ゼロ初期化済みの `rec` (`len == record_size`) にペイロードと末尾の CRC-32 を詰める。
#[inline]
fn fill_record(rec: &mut [u8], payload_size: usize, payload: &[u8]) {
    rec[..payload.len()].copy_from_slice(payload);
    let crc = crc32(&rec[..payload_size]);
    rec[payload_size..].copy_from_slice(&crc.to_le_bytes());
}

/// 開いた固定長ファイル 1 本。読み書きはオフセット指定で、共有参照から行える。
///
/// 統計の `.rrd` ([`Rrd`]) も個票の `.recent` (T14.9) もこれを共有する: どちらも
/// 「**先頭 8 バイトの版の印 + 固定長レコードの領域の並び**」で、違うのは識別子と
/// 割り付けだけなので、伸びないことも CRC もここ 1 か所で面倒を見る。
pub struct Fixed {
    file: File,
    /// ファイルの大きさ (固定。以後は伸びない)
    pub total: u64,
}

impl Fixed {
    /// 開く。無い・小さい・識別子が違うなら作り直す (ゼロ埋めで実サイズを確保)。
    /// 戻り値の `bool` は「作り直した」。
    pub fn open(path: &Path, magic: &[u8; 8], total: u64) -> io::Result<(Fixed, bool)> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        let mut head = [0u8; 8];
        let ok = file.metadata()?.len() >= total
            && file.read_exact_at(&mut head, 0).is_ok()
            && &head == magic;
        if ok {
            return Ok((Fixed { file, total }, false));
        }
        file.set_len(0)?;
        let zeros = vec![0u8; 64 * 1024];
        let mut off = 0u64;
        while off < total {
            let n = (total - off).min(zeros.len() as u64) as usize;
            file.write_all_at(&zeros[..n], off)?;
            off += n as u64;
        }
        file.write_all_at(magic, 0)?;
        file.sync_all()?;
        Ok((Fixed { file, total }, true))
    }

    /// **作り直さずに**開く (古い版を読み戻すため。T14.14 / T45.72)。版の印か大きさが
    /// 合わなければ `None` — 呼び出し側は今までどおり [`Fixed::open`] で作り直す。
    pub fn open_existing(path: &Path, magic: &[u8; 8], total: u64) -> io::Result<Option<Fixed>> {
        let file = match OpenOptions::new().read(true).open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let mut head = [0u8; 8];
        if file.metadata()?.len() < total
            || file.read_exact_at(&mut head, 0).is_err()
            || &head != magic
        {
            return Ok(None);
        }
        Ok(Some(Fixed { file, total }))
    }

    /// 版の印を書き直す (`[0u8; 8]` を渡すと「壊れている」ファイルになる)。
    /// 変換の途中で落ちたファイルを次の起動が捨てられるよう、**印は最後に書く**
    /// ため (T14.14)。書いたら `fsync` する。
    fn set_magic(&self, magic: &[u8; 8]) -> io::Result<()> {
        self.file.write_all_at(magic, 0)?;
        self.file.sync_all()
    }

    /// 書き込んだデータをディスクへ同期する (緊急退避用。T45.73)。
    pub fn sync_data(&self) -> io::Result<()> {
        self.file.sync_data()
    }

    /// 領域の `idx` 番目に書く。`payload` は `payload_size()` 以下 (残りはゼロ埋め)。
    ///
    /// [`STACK_RECORD_MAX`] (4,096 B) 以下はスタック配列で組み、ヒープ確保を避ける (T45.68)。
    pub fn write(&self, region: Region, idx: usize, payload: &[u8]) -> io::Result<()> {
        debug_assert!(idx < region.count);
        debug_assert!(payload.len() <= region.payload_size());
        let off = region.offset + (idx * region.record_size) as u64;
        if region.record_size <= STACK_RECORD_MAX {
            let mut stack = [0u8; STACK_RECORD_MAX];
            let rec = &mut stack[..region.record_size];
            fill_record(rec, region.payload_size(), payload);
            self.file.write_all_at(rec, off)
        } else {
            let mut rec = vec![0u8; region.record_size];
            fill_record(&mut rec, region.payload_size(), payload);
            self.file.write_all_at(&rec, off)
        }
    }

    /// 連続する複数レコードを 1 回の `write_all_at` でまとめて書く (T45.10)。
    ///
    /// `start_idx + payloads.len() <= region.count` を満たすこと (`Ring::push_batch` が
    /// 折り返しで最大 2 分割して呼ぶ)。`scratch` は呼び出し側で使い回す。
    pub fn write_contiguous(
        &self,
        region: Region,
        start_idx: usize,
        payloads: &[Vec<u8>],
        scratch: &mut Vec<u8>,
    ) -> io::Result<()> {
        if payloads.is_empty() {
            return Ok(());
        }
        debug_assert!(start_idx + payloads.len() <= region.count);
        let total_bytes = payloads.len() * region.record_size;
        scratch.clear();
        scratch.resize(total_bytes, 0);
        let payload_size = region.payload_size();
        for (i, payload) in payloads.iter().enumerate() {
            debug_assert!(payload.len() <= payload_size);
            let rec = &mut scratch[i * region.record_size..(i + 1) * region.record_size];
            fill_record(rec, payload_size, payload);
        }
        let off = region.offset + (start_idx * region.record_size) as u64;
        self.file.write_all_at(&scratch[..total_bytes], off)
    }

    /// 連続する複数アイテムを直接 `scratch` へエンコードし、1 回の `write_all_at` で書く (T46.59)。
    ///
    /// レコードごとの一時 `Vec<u8>` 確保を行わない。
    pub fn write_contiguous_with<T>(
        &self,
        region: Region,
        start_idx: usize,
        items: &[T],
        scratch: &mut Vec<u8>,
        mut encode: impl FnMut(&T, &mut Enc),
    ) -> io::Result<()> {
        if items.is_empty() {
            return Ok(());
        }
        debug_assert!(start_idx + items.len() <= region.count);
        let total_bytes = items.len() * region.record_size;
        let payload_size = region.payload_size();
        let mut enc = Enc(std::mem::take(scratch));
        enc.0.clear();
        if enc.0.capacity() < total_bytes {
            enc.0.reserve(total_bytes);
        }
        for item in items {
            let base = enc.0.len();
            encode(item, &mut enc);
            debug_assert!(enc.0.len() - base <= payload_size);
            enc.0.resize(base + payload_size, 0);
            let crc = crc32(&enc.0[base..base + payload_size]);
            enc.0.extend_from_slice(&crc.to_le_bytes());
        }
        let off = region.offset + (start_idx * region.record_size) as u64;
        let res = self.file.write_all_at(&enc.0[..total_bytes], off);
        *scratch = enc.0;
        res
    }

    /// 領域の全レコードを最大 [`READ_CHUNK_BYTES`] (64 KiB) チャンク単位で読み込み、
    /// CRC が合う有効レコードごとに `visit(idx, payload)` を呼ぶ (T46.60)。
    pub fn visit_valid(
        &self,
        region: Region,
        mut visit: impl FnMut(usize, &[u8]),
    ) -> io::Result<()> {
        if region.count == 0 {
            return Ok(());
        }
        let recs_per_chunk = (READ_CHUNK_BYTES / region.record_size).max(1);
        let buf_len = (recs_per_chunk * region.record_size).min(region.bytes() as usize);
        let mut buf = vec![0u8; buf_len];
        let payload_size = region.payload_size();
        let mut idx = 0usize;
        while idx < region.count {
            let n = (region.count - idx).min(recs_per_chunk);
            let len = n * region.record_size;
            let off = region.offset + (idx * region.record_size) as u64;
            self.file.read_exact_at(&mut buf[..len], off)?;
            for (i, rec) in buf[..len].chunks_exact(region.record_size).enumerate() {
                let payload = &rec[..payload_size];
                let stored = u32::from_le_bytes(rec[payload_size..].try_into().unwrap());
                if stored == crc32(payload) && !payload.iter().all(|&b| b == 0) {
                    visit(idx + i, payload);
                }
            }
            idx += n;
        }
        Ok(())
    }

    /// 領域の全レコードを読み、CRC が合うものだけ `(idx, payload)` で返す (T46.60: 64 KiB ストリーミング)。
    pub fn read_all(&self, region: Region) -> io::Result<Vec<(usize, Vec<u8>)>> {
        let mut out = Vec::new();
        self.visit_valid(region, |idx, payload| out.push((idx, payload.to_vec())))?;
        Ok(out)
    }

    /// レコードを消す (ゼロ埋め; CRC も合わなくなる)。
    ///
    /// [`STACK_RECORD_MAX`] (4,096 B) 以下は静的ゼロ配列を使い、ヒープ確保を避ける (T45.68)。
    pub fn clear(&self, region: Region, idx: usize) -> io::Result<()> {
        debug_assert!(idx < region.count);
        let off = region.offset + (idx * region.record_size) as u64;
        if region.record_size <= STACK_RECORD_MAX {
            self.file
                .write_all_at(&ZERO_RECORD[..region.record_size], off)
        } else {
            let rec = vec![0u8; region.record_size];
            self.file.write_all_at(&rec, off)
        }
    }
}

/// 開いた状態ファイル (`$HOME/.rust-http-proxy.rrd`)。[`Fixed`] に [`Layout`] を添えたもの。
pub struct Rrd {
    inner: Fixed,
    pub layout: Layout,
}

/// 状態ファイルを開いた結果 (T14.14 / T45.72)。`/status` の `state_file` に出す。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Opened {
    /// 作り直した (無い・短い・版 1 以前・壊れている)。**変換したときは `false`**
    pub created: bool,
    /// 読み戻して詰め直した元の版 (変換していなければ `None`)
    pub converted_from: Option<u32>,
    /// その変換にかかった時間 (ms。起動時 1 回だけ)
    pub convert_ms: u64,
}

impl Rrd {
    /// 開く。無い・小さい・識別子が違う (= 版が違う) なら作り直す。
    /// **版 3・版 2 のファイルだけは中身を読み戻し、版 4 の形に詰め直して書き戻す**
    /// (T14.14 / T45.72。通算の統計と履歴を捨てないため)。
    pub fn open(path: &Path) -> io::Result<(Rrd, Opened)> {
        let layout = Layout::current();
        let started = std::time::Instant::now();
        // 版 3・版 2 なら、作り直す前に領域ごとに読んでおく (ファイルはこのあと版 4 に
        // 作り直されるので、退避を残さずその場で書き換えられる)
        let old = read_old(path);
        let (inner, created) = Fixed::open(path, MAGIC, layout.total)?;
        let rrd = Rrd { inner, layout };
        let Some((from_ver, old)) = old else {
            return Ok((
                rrd,
                Opened {
                    created,
                    ..Opened::default()
                },
            ));
        };
        // 印をいったん消してから書く: 途中で落ちたファイルは次の起動で
        // 「壊れている」= 作り直す になる (中途半端に混ざった版は残さない)
        rrd.inner.set_magic(&[0u8; 8])?;
        let mut scratch = Vec::new();
        for (region, recs) in layout.regions().iter().zip(old.iter()) {
            let max_batch = (READ_CHUNK_BYTES / region.record_size).max(1);
            let mut i = 0usize;
            while i < recs.len() {
                let start_idx = recs[i].0;
                let mut end = i + 1;
                while end < recs.len() && end - i < max_batch && recs[end].0 == recs[end - 1].0 + 1
                {
                    end += 1;
                }
                let run = &recs[i..end];
                if run.len() == 1 {
                    rrd.write(*region, start_idx, &run[0].1)?;
                } else {
                    let total_bytes = run.len() * region.record_size;
                    scratch.clear();
                    scratch.resize(total_bytes, 0);
                    let payload_size = region.payload_size();
                    for (j, (_, payload)) in run.iter().enumerate() {
                        let rec =
                            &mut scratch[j * region.record_size..(j + 1) * region.record_size];
                        fill_record(rec, payload_size, payload);
                    }
                    let off = region.offset + (start_idx * region.record_size) as u64;
                    rrd.inner.file.write_all_at(&scratch[..total_bytes], off)?;
                }
                i = end;
            }
        }
        rrd.inner.set_magic(MAGIC)?;
        Ok((
            rrd,
            Opened {
                created: false,
                converted_from: Some(from_ver),
                convert_ms: started.elapsed().as_millis() as u64,
            },
        ))
    }
}

/// 領域 1 つぶんの `(添字, ペイロード)` の列 (変換の途中で持つもの)。
type Records = Vec<(usize, Vec<u8>)>;

/// 変換対象の古い版 (版 3 または版 2) なら `(元の版, 領域ごとのレコード)` を返す。
fn read_old(path: &Path) -> Option<(u32, [Records; REGIONS])> {
    read_layout(path, MAGIC_V3, Layout::v3())
        .map(|recs| (VERSION_V3, recs))
        .or_else(|| read_layout(path, MAGIC_V2, Layout::v2()).map(|recs| (VERSION_V2, recs)))
}

/// 指定した版・割り付けのファイルなら領域ごとの `(添字, ペイロード)` を返す (それ以外は `None`)。
///
/// 読めない・壊れている・別の版はすべて `None` = 「今までどおり作り直す」。
/// **中身は 1 バイトも読み替えない**: どの版のレコードも「固定の順 + 予備」で、
/// 新しい版のレコードは古い版より長いだけなので、**末尾がゼロで伸びれば**そのまま
/// 同じ意味になる (足りない欄を 0 にするのは [`Dec`] の仕事)。
fn read_layout(path: &Path, magic: &[u8; 8], layout: Layout) -> Option<[Records; REGIONS]> {
    let f = Fixed::open_existing(path, magic, layout.total)
        .ok()
        .flatten()?;
    let mut out: [Records; REGIONS] = Default::default();
    for (slot, region) in out.iter_mut().zip(layout.regions()) {
        *slot = f.read_all(region).ok()?;
    }
    Some(out)
}

/// `rrd.write(..)` `Ring::load(&rrd, ..)` をそのまま通すため (中身は [`Fixed`])。
impl std::ops::Deref for Rrd {
    type Target = Fixed;
    fn deref(&self) -> &Fixed {
        &self.inner
    }
}

#[cfg(test)]
mod tests;
