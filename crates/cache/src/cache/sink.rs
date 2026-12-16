//! ストリーミング保存の受け口。本文が届くたびに `write` し、正常終了なら `finish`。

use std::io;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use super::Cache;
use super::disk::DiskWriter;
use super::format::Meta;
use super::key::CacheKey;
use crate::{log_debug, log_warn};

/// 保存結果。
#[derive(Debug, Default, Clone, Copy)]
pub struct StoreOutcome {
    pub memory: bool,
    pub disk: bool,
    pub bytes: u64,
}

/// ストリーミング保存の受け口。本文が届くたびに `write` し、正常終了なら `finish`。
pub struct StoreSink<'a> {
    pub(super) cache: &'a Cache,
    pub(super) key: CacheKey,
    pub(super) url: String,
    pub(super) meta: Meta,
    pub(super) ttl: Duration,
    pub(super) mem_buf: Option<Vec<u8>>,
    /// `mem_buf` のために [`MemTier::reserve_inflight`](super::memory::MemTier::reserve_inflight)
    /// で数えたバイト数 (T42.0)
    pub(super) mem_reserved: u64,
    pub(super) disk: Option<DiskWriter<'a>>,
    pub(super) total: u64,
    pub(super) conn_id: usize,
}

impl StoreSink<'_> {
    pub fn write(&mut self, chunk: &[u8]) {
        self.total = self.total.saturating_add(chunk.len() as u64);
        if self.mem_buf.is_some() {
            if self.total > self.cache.cfg.mem_max_object_size || !self.grow_mem_buf(chunk.len()) {
                self.drop_mem_buf();
            } else if let Some(buf) = self.mem_buf.as_mut() {
                buf.extend_from_slice(chunk);
            }
        }
        if let Some(w) = self.disk.as_mut()
            && let Err(e) = w.write(chunk)
        {
            if e.kind() == io::ErrorKind::FileTooLarge {
                log_debug!(
                    Some(self.conn_id),
                    "cache L2 SKIP: object exceeds the disk cache limit url={}",
                    self.url
                );
            } else {
                log_warn!(
                    Some(self.conn_id),
                    "cache L2 write failed key={}: {}",
                    self.key,
                    e
                );
            }
            if let Some(w) = self.disk.take() {
                w.abort();
            }
        }
    }

    /// `mem_buf` に `extra` バイトを足せるよう、足りなければ先に予算に数えてから確保を広げる
    /// (倍々。T42.0)。予算に収まらなければ `false`。
    fn grow_mem_buf(&mut self, extra: usize) -> bool {
        let Some(buf) = self.mem_buf.as_mut() else {
            return false;
        };
        let need = buf.len().saturating_add(extra);
        if need <= buf.capacity() {
            return true;
        }
        let want = need
            .max(buf.capacity().saturating_mul(2))
            .min((self.cache.cfg.mem_max_object_size as usize).max(need));
        let more = (want - buf.capacity()) as u64;
        match self.cache.mem.reserve_inflight(more) {
            Some(evicted) => {
                self.cache.count_evictions(evicted);
                self.mem_reserved = self.mem_reserved.saturating_add(more);
                buf.reserve_exact(want - buf.len());
                true
            }
            None => false,
        }
    }

    /// メモリに溜めるのをやめ、数えていた分を返す。
    fn drop_mem_buf(&mut self) {
        self.mem_buf = None;
        self.cache
            .mem
            .release_inflight(std::mem::take(&mut self.mem_reserved));
    }

    pub fn finish(mut self) -> StoreOutcome {
        let cache = self.cache;
        let mut out = StoreOutcome {
            bytes: self.total,
            ..StoreOutcome::default()
        };
        if let Some(mut buf) = self.mem_buf.take() {
            // 長さの分からない (chunked の) 本文は 64 KiB から倍々で育てたので、余りが大きいときだけ
            // 縮小してから置く (T35.11・T45.47)。余剰容量が小さい場合は shrink_to_fit をスキップし、
            // 縮小用の二重予約が予算に収まらない場合も受信済みバッファを破棄せずそのまま L1 へ入れる。
            let reserved = std::mem::take(&mut self.mem_reserved);
            let mut extra = 0;
            if should_shrink(&buf) {
                let copy = buf.len() as u64;
                if let Some(evicted) = cache.mem.reserve_inflight(copy) {
                    cache.count_evictions(evicted);
                    buf.shrink_to_fit();
                    extra = copy;
                }
            }
            // 置く前に保存中から外す (置いた本文はエントリとして数える)
            cache.mem.release_inflight(reserved.saturating_add(extra));
            let (evicted, retained) =
                cache
                    .mem
                    .insert(self.key, Arc::new(buf), self.meta, cache.tick());
            cache.count_evictions(evicted);
            out.memory = retained;
        }
        if let Some(w) = self.disk.take() {
            match w.finish(cache.tick()) {
                Ok(r) => {
                    cache.count_evictions(r.evicted);
                    out.disk = r.stored;
                }
                Err(e) => log_warn!(
                    Some(self.conn_id),
                    "cache L2 write failed key={}: {}",
                    self.key,
                    e
                ),
            }
        }
        if out.memory || out.disk {
            cache.counters.stores.fetch_add(1, Ordering::Relaxed);
            log_debug!(
                Some(self.conn_id),
                "cache STORE key={} size={}B ttl={}s validators={} tiers={}{} url={}",
                self.key,
                self.total,
                self.ttl.as_secs(),
                self.meta.validators,
                if out.memory { "L1" } else { "" },
                if out.disk { "L2" } else { "" },
                self.url
            );
        }
        out
    }

    /// 途中で諦める (本文が途切れた等)。
    pub fn abort(mut self) {
        if let Some(w) = self.disk.take() {
            w.abort();
        }
        self.drop_mem_buf();
    }
}

impl Drop for StoreSink<'_> {
    /// `finish` も `abort` も呼ばれずに捨てられても、保存中として数えた分は返す (T42.0)。
    fn drop(&mut self) {
        if self.mem_reserved > 0 {
            self.drop_mem_buf();
        }
    }
}

/// `shrink_to_fit` を行う最小余剰バイト数 (T45.47)。
const SHRINK_MIN_SLACK: usize = 4096;

/// 余剰容量が [`SHRINK_MIN_SLACK`] 超かつ確保容量の 1/16 (6.25%) 超のときだけ縮小する (T45.47)。
fn should_shrink(buf: &Vec<u8>) -> bool {
    let slack = buf.capacity().saturating_sub(buf.len());
    slack > SHRINK_MIN_SLACK && slack.saturating_mul(16) > buf.capacity()
}
