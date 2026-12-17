//! 環状の領域: 順序の鍵つきレコードを順に書き、いっぱいになったら最古を上書きする。
//! 読み込み時はレコードの鍵 (先頭 8 バイト) からカーソルを復元する。

use std::io;

use super::{Dec, Enc, Fixed, Region, shrink_scratch};

pub struct Ring {
    region: Region,
    /// 次に書く位置
    next: usize,
}

impl Ring {
    /// 領域を読み、順序の鍵の順に並べたペイロード列と、その続きから書けるカーソルを作る。
    /// **ペイロードの先頭 8 バイトが順序の鍵** (履歴は時刻 (epoch 秒)、個票は通し番号。
    /// どちらも 0 は「空」の印なので 1 から始める)。
    ///
    /// 見るのは鍵とレコードの並びだけなので、**レコード長を変えても読み戻せる**
    /// (版 2・版 3 から変換した短いレコードは残りがゼロ埋めで入っている。T14.14 / T45.72)。
    pub fn load(f: &Fixed, region: Region) -> io::Result<(Ring, Vec<Vec<u8>>)> {
        let mut recs: Vec<(u64, usize, Vec<u8>)> = f
            .read_all(region)?
            .into_iter()
            .map(|(idx, p)| (Dec(&p).u64(), idx, p))
            .filter(|(t, _, _)| *t > 0)
            .collect();
        recs.sort_by_key(|(t, idx, _)| (*t, *idx));
        let next = recs
            .last()
            .map(|(_, idx, _)| (idx + 1) % region.count)
            .unwrap_or(0);
        Ok((
            Ring { region, next },
            recs.into_iter().map(|(_, _, p)| p).collect(),
        ))
    }

    pub fn push(&mut self, f: &Fixed, payload: &[u8]) -> io::Result<()> {
        f.write(self.region, self.next, payload)?;
        self.next = (self.next + 1) % self.region.count;
        Ok(())
    }

    /// 複数レコードをリングの折り返し境界で最大 2 分割して連続書き込みする (T45.10)。
    ///
    /// 1 件だけのときは [`Self::push`] に委譲してヒープ確保を完全に避ける。
    /// `payloads.len() > region.count` の場合は最新 `region.count` 件だけを書く。
    pub fn push_batch(
        &mut self,
        f: &Fixed,
        payloads: &[Vec<u8>],
        scratch: &mut Vec<u8>,
    ) -> io::Result<()> {
        if payloads.is_empty() {
            return Ok(());
        }
        if payloads.len() == 1 {
            return self.push(f, &payloads[0]);
        }
        let count = self.region.count;
        let slice = if payloads.len() > count {
            let skip = payloads.len() - count;
            self.next = (self.next + skip) % count;
            &payloads[skip..]
        } else {
            payloads
        };
        let tail_space = count - self.next;
        let first_n = slice.len().min(tail_space);
        f.write_contiguous(self.region, self.next, &slice[..first_n], scratch)?;
        self.next = (self.next + first_n) % count;
        if first_n < slice.len() {
            let rest = &slice[first_n..];
            f.write_contiguous(self.region, 0, rest, scratch)?;
            self.next = rest.len() % count;
        }
        shrink_scratch(scratch);
        Ok(())
    }

    /// 複数アイテムを `scratch` へ直接エンコードして折り返し最大 2 分割で書き込む (T46.59)。
    ///
    /// レコードごとの一時 `Vec<u8>` を確保せず、書き込み後に `scratch` が 64 KiB 超なら縮退させる。
    pub fn push_batch_with<T>(
        &mut self,
        f: &Fixed,
        items: &[T],
        scratch: &mut Vec<u8>,
        mut encode: impl FnMut(&T, &mut Enc),
    ) -> io::Result<()> {
        if items.is_empty() {
            return Ok(());
        }
        let count = self.region.count;
        let slice = if items.len() > count {
            let skip = items.len() - count;
            self.next = (self.next + skip) % count;
            &items[skip..]
        } else {
            items
        };
        let tail_space = count - self.next;
        let first_n = slice.len().min(tail_space);
        f.write_contiguous_with(
            self.region,
            self.next,
            &slice[..first_n],
            scratch,
            &mut encode,
        )?;
        self.next = (self.next + first_n) % count;
        if first_n < slice.len() {
            let rest = &slice[first_n..];
            f.write_contiguous_with(self.region, 0, rest, scratch, &mut encode)?;
            self.next = rest.len() % count;
        }
        shrink_scratch(scratch);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rrd::{Enc, Rrd};

    #[test]
    fn wraps_and_restores_in_time_order() {
        let path = std::env::temp_dir().join(format!("shp-ring-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let (rrd, _) = Rrd::open(&path).unwrap();
        let region = rrd.layout.history_hour; // 720 本
        let (mut ring, got) = Ring::load(&rrd, region).unwrap();
        assert!(got.is_empty());
        for t in 1..=800u64 {
            ring.push(&rrd, &Enc::new().u64(t).u64(t * 10).0).unwrap();
        }
        let (mut ring, got) = Ring::load(&rrd, region).unwrap();
        assert_eq!(got.len(), 720);
        assert_eq!(Dec(&got[0]).u64(), 81, "oldest surviving");
        assert_eq!(Dec(&got[719]).u64(), 800);
        ring.push(&rrd, &Enc::new().u64(801).0).unwrap();
        let (_, got) = Ring::load(&rrd, region).unwrap();
        assert_eq!(Dec(&got[719]).u64(), 801);
        assert_eq!(Dec(&got[0]).u64(), 82);
        let _ = std::fs::remove_file(&path);
    }

    /// `push_batch` がリング折り返しを跨いでも順序とカーソルを壊さない (T45.10)。
    #[test]
    fn push_batch_handles_wrap_around_and_single_record() {
        let path = std::env::temp_dir().join(format!("shp-ring-batch-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let (rrd, _) = Rrd::open(&path).unwrap();
        let region = rrd.layout.history_hour; // 720 本
        let (mut ring, _) = Ring::load(&rrd, region).unwrap();
        let mut scratch = Vec::new();
        // 710 件まとめて書く (末尾まで残り 10 枠)
        let batch1: Vec<Vec<u8>> = (1..=710u64)
            .map(|t| {
                let mut e = Enc::new();
                e.u64(t).u64(t * 2);
                e.0
            })
            .collect();
        ring.push_batch(&rrd, &batch1, &mut scratch).unwrap();
        // 折り返しを跨いで 30 件まとめて書く (10 件末尾 + 20 件先頭)
        let batch2: Vec<Vec<u8>> = (711..=740u64)
            .map(|t| {
                let mut e = Enc::new();
                e.u64(t).u64(t * 2);
                e.0
            })
            .collect();
        ring.push_batch(&rrd, &batch2, &mut scratch).unwrap();
        // 1 件だけのバッチ (スタック経路)
        let batch3 = vec![{
            let mut e = Enc::new();
            e.u64(741).u64(1482);
            e.0
        }];
        ring.push_batch(&rrd, &batch3, &mut scratch).unwrap();

        let (_, got) = Ring::load(&rrd, region).unwrap();
        assert_eq!(got.len(), 720);
        assert_eq!(Dec(&got[0]).u64(), 22);
        assert_eq!(Dec(&got[719]).u64(), 741);
        let _ = std::fs::remove_file(&path);
    }

    /// レコード長が変わっても読み戻せる (版 2・版 3 から変換した標本は短いまま
    /// 2,048 B の領域に入っていて、残りはゼロ埋め。T14.14 / T45.72)。
    #[test]
    fn restores_records_shorter_than_the_record_size() {
        let path = std::env::temp_dir().join(format!("shp-ring-short-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let (rrd, _) = Rrd::open(&path).unwrap();
        let region = rrd.layout.history_minute;
        assert_eq!(region.record_size, crate::rrd::SAMPLE_RECORD);
        // 鍵と 1 項目だけの「短い」レコードを直に置く (変換が書いたものと同じ形)
        for (idx, t) in [(0usize, 30u64), (1, 10), (2, 20)] {
            let mut e = Enc::new();
            e.u64(t).u64(t * 3);
            assert!(e.0.len() < region.payload_size());
            rrd.write(region, idx, &e.0).unwrap();
        }
        let (mut ring, got) = Ring::load(&rrd, region).unwrap();
        assert_eq!(got.len(), 3);
        assert_eq!(got[0].len(), region.payload_size(), "読むのは新しい長さ");
        assert_eq!(
            got.iter().map(|p| Dec(p).u64()).collect::<Vec<_>>(),
            vec![10, 20, 30],
            "鍵の順に並ぶ"
        );
        // 続きは一番新しいレコード (鍵 30 = 添字 0) の次から = 最古の 10 を上書きする
        ring.push(&rrd, &Enc::new().u64(40).0).unwrap();
        let (_, got) = Ring::load(&rrd, region).unwrap();
        assert_eq!(
            got.iter().map(|p| Dec(p).u64()).collect::<Vec<_>>(),
            vec![20, 30, 40]
        );
        let _ = std::fs::remove_file(&path);
    }

    /// `push_batch_with` が直接エンコードで折り返しを正しく書き、
    /// バースト後に `scratch` を 64 KiB 以下へ縮退させること (T46.59・T46.60)。
    #[test]
    fn push_batch_with_shrinks_scratch_and_streams_via_visit_valid() {
        let path = std::env::temp_dir().join(format!("shp-ring-with-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let (rrd, _) = Rrd::open(&path).unwrap();
        let region = rrd.layout.history_hour; // 720 * 2048 B = 1.44 MiB
        let (mut ring, _) = Ring::load(&rrd, region).unwrap();
        let mut scratch = Vec::new();
        let items: Vec<u64> = (1..=200u64).collect(); // 200 * 2048 B = 400 KiB > 64 KiB
        ring.push_batch_with(&rrd, &items, &mut scratch, |&t, enc| {
            enc.u64(t).u64(t * 7);
        })
        .unwrap();
        assert!(
            scratch.capacity() <= crate::rrd::SCRATCH_KEEP_MAX,
            "scratch capacity should shrink to <= 64 KiB, got {}",
            scratch.capacity()
        );
        let mut seen = 0usize;
        rrd.visit_valid(region, |idx, payload| {
            let mut d = Dec(payload);
            let t = d.u64();
            let v = d.u64();
            assert_eq!(t, (idx + 1) as u64);
            assert_eq!(v, t * 7);
            seen += 1;
        })
        .unwrap();
        assert_eq!(seen, 200);
        let _ = std::fs::remove_file(&path);
    }
}
