//! `Cache` の書き込み・再検証延命・削除操作 ([`super`] の補助モジュール)。

use std::io::{self, BufReader, Read};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use super::super::Cache;
use super::super::disk::DiskWriter;
use super::super::entry::{head_len, read_head};
use super::super::format::Meta;
use super::super::key::CacheKey;
use super::super::sink::{StoreOutcome, StoreSink};
use super::InflightGuard;
use crate::sysinfo;
use crate::{log_debug, log_warn};

impl Cache {
    /// ストリーミング保存を開始する。`expected` はレスポンスの Content-Length (分かれば)、
    /// `age` は受信時点で既に経過している時間 (上流キャッシュの Age / Date から)。
    #[allow(clippy::too_many_arguments)]
    pub fn begin_store(
        &self,
        key: CacheKey,
        url: &str,
        ttl: Duration,
        age: u64,
        validators: bool,
        expected: Option<u64>,
        conn_id: usize,
    ) -> StoreSink<'_> {
        let now = self.now();
        let meta = Meta::fresh_for(now, ttl.as_secs(), age, validators);
        // 切のキャッシュはバリアントの表に触らない (T36.12。いまの呼び手は先に `enabled` を
        // 見ているが、直に呼ぶと表だけが伸びていた)
        if self.cfg.enabled {
            self.remember_variant(url, key);
        }
        // メモリに溜める本文は、確保する前に保存中として予算に数える (T42.0)。収まらなければ溜めない
        let mut mem_reserved = 0;
        let mem_buf =
            if self.cfg.enabled && expected.is_none_or(|e| e <= self.cfg.mem_max_object_size) {
                let initial = expected
                    .unwrap_or(64 * 1024)
                    .min(self.cfg.mem_max_object_size);
                self.mem.reserve_inflight(initial).map(|evicted| {
                    self.count_evictions(evicted);
                    mem_reserved = initial;
                    Vec::with_capacity(initial as usize)
                })
            } else {
                None
            };
        let disk = if self.cfg.enabled {
            match self.disk.begin(
                key,
                url,
                meta,
                self.tick(),
                expected,
                self.cfg.max_object_size,
            ) {
                Ok(w) => w,
                Err(e) => {
                    log_warn!(Some(conn_id), "cache L2 write failed key={}: {}", key, e);
                    None
                }
            }
        } else {
            None
        };
        StoreSink {
            cache: self,
            key,
            url: url.to_string(),
            meta,
            ttl,
            mem_buf,
            mem_reserved,
            disk,
            total: 0,
            conn_id,
        }
    }
    /// 一括保存 (小さなレスポンス・テスト用)。
    pub fn put(&self, key: CacheKey, url: &str, bytes: Vec<u8>, ttl: Duration, conn_id: usize) {
        self.put_with(key, url, bytes, ttl, false, conn_id);
    }
    pub fn put_with(
        &self,
        key: CacheKey,
        url: &str,
        bytes: Vec<u8>,
        ttl: Duration,
        validators: bool,
        conn_id: usize,
    ) -> StoreOutcome {
        if !self.cfg.enabled {
            return StoreOutcome::default();
        }
        let mut sink = self.begin_store(
            key,
            url,
            ttl,
            0,
            validators,
            Some(bytes.len() as u64),
            conn_id,
        );
        sink.write(&bytes);
        sink.finish()
    }
    /// 再検証 (304) に成功したので有効期限を延ばし、経過時間 (Age) を `age` から数え直す。
    /// 戻り値は新しい期限。
    pub fn refresh(&self, key: CacheKey, ttl: Duration, age: u64, conn_id: usize) -> u64 {
        let Meta {
            stored_at,
            expires_at,
            ..
        } = Meta::fresh_for(self.now(), ttl.as_secs(), age, false);
        let in_mem = self.mem.refresh(key, stored_at, expires_at, self.tick());
        let on_disk = self.disk.refresh(key, stored_at, expires_at, self.tick());
        if in_mem || on_disk {
            self.counters.revalidations.fetch_add(1, Ordering::Relaxed);
        }
        log_debug!(
            Some(conn_id),
            "cache REFRESH key={} ttl={}s (L1={} L2={})",
            key,
            ttl.as_secs(),
            in_mem,
            on_disk
        );
        expires_at
    }
    /// 再検証 (304) で届いたヘッダーで書き直した先頭 `head` に差し替えて置き直し、延命する
    /// (RFC 9111 §3.2・§4.3.4。T28.2)。戻り値は新しい期限 ([`Cache::refresh`] と同じ)。
    ///
    /// [`Cache::refresh`] は期限 (メタ) だけを延ばしていたので、304 が `Cache-Control: max-age=600`
    /// を返しても、配る先頭は古いまま (`max-age=1`) で、下流のキャッシュとクライアントの鮮度の
    /// 計算を誤らせていた。**本文は 1 バイトも変えない** (先頭の後ろをそのまま写す)。
    ///
    /// メモリ (L1) にあれば `head + 本文` を組み直して入れ替え、ディスク (L2) にあれば本文を
    /// 写した新しいファイルに置き換える (書き込みは今までの保存と同じく一時ファイル → rename)。
    /// どちらの層にも、無い層へは足さない。ディスクの書き直しに失敗したら期限だけ延ばす。
    /// **命中・保存の数は動かさない** (数えるのは `revalidations` だけ。[`Cache::refresh`] と同じ)。
    #[allow(clippy::too_many_arguments)]
    pub fn refresh_with_head(
        &self,
        key: CacheKey,
        url: &str,
        head: &[u8],
        ttl: Duration,
        age: u64,
        conn_id: usize,
    ) -> u64 {
        let now = self.now();
        let Meta {
            stored_at,
            expires_at,
            ..
        } = Meta::fresh_for(now, ttl.as_secs(), age, false);
        let mut in_mem = false;
        if let Some(hit) = self.mem.get(key, now, self.tick()) {
            let offset = head_len(&hit.data);
            let new_len = head
                .len()
                .saturating_add(hit.data.len().saturating_sub(offset));
            // 複製バッファを確保する前に inflight を予約する。取れなければ確保せず L1 から外す (T44.3)
            if let Some(evicted) = self.mem.reserve_inflight(new_len as u64) {
                self.count_evictions(evicted);
                let guard = InflightGuard::new(&self.mem, new_len as u64);
                let mut wire = Vec::with_capacity(new_len);
                wire.extend_from_slice(head);
                wire.extend_from_slice(&hit.data[offset..]);
                let meta = Meta {
                    stored_at,
                    expires_at,
                    validators: hit.meta.validators,
                };
                drop(hit);
                drop(guard);
                let (evicted, retained) = self.mem.insert(key, Arc::new(wire), meta, self.tick());
                self.count_evictions(evicted);
                in_mem = retained;
            } else {
                drop(hit);
                self.mem.remove(key);
            }
        }
        let on_disk = self.rewrite_disk_head(key, url, head, stored_at, expires_at, conn_id);
        if in_mem || on_disk {
            self.counters.revalidations.fetch_add(1, Ordering::Relaxed);
        }
        log_debug!(
            Some(conn_id),
            "cache REFRESH key={} ttl={}s with updated headers (L1={} L2={})",
            key,
            ttl.as_secs(),
            in_mem,
            on_disk
        );
        expires_at
    }

    /// L2 のエントリを、先頭だけ `head` に替えたファイルで置き換える ([`Cache::refresh_with_head`])。
    /// 置き換えられなければ期限だけ延ばす。戻り値は L2 にエントリがあったか。
    fn rewrite_disk_head(
        &self,
        key: CacheKey,
        url: &str,
        head: &[u8],
        stored_at: u64,
        expires_at: u64,
        conn_id: usize,
    ) -> bool {
        if !self.disk.is_ready() {
            return false;
        }
        // 置き換えのどこで失敗しても、後始末は「期限だけ延ばす」1 つ (T34.97)
        self.replace_disk_head(key, url, head, stored_at, expires_at, conn_id)
            || self.disk.refresh(key, stored_at, expires_at, self.tick())
    }

    /// 先頭を `head` に替えた新しいファイルを書いて置き換える。置き換えたら真
    /// (無い・読めない・書けない・保存に至らなかったは偽で、呼ぶ側が期限だけ延ばす)。
    fn replace_disk_head(
        &self,
        key: CacheKey,
        url: &str,
        head: &[u8],
        stored_at: u64,
        expires_at: u64,
        conn_id: usize,
    ) -> bool {
        let Ok(Some(hit)) = self.disk.open(key) else {
            return false;
        };
        let meta = Meta {
            stored_at,
            expires_at,
            validators: hit.meta.validators,
        };
        let mut reader = BufReader::with_capacity(64 * 1024, hit.file);
        let Ok(old_head) = read_head(&mut reader) else {
            return false;
        };
        let body_len = hit.size.saturating_sub(old_head.len() as u64);
        let expected = (head.len() as u64).saturating_add(body_len);
        let Ok(Some(mut writer)) = self.disk.begin(
            key,
            url,
            meta,
            self.tick(),
            Some(expected),
            self.cfg.max_object_size,
        ) else {
            return false;
        };
        let copied = writer
            .write(head)
            .and_then(|()| copy_body(&mut reader, &mut writer));
        sysinfo::drop_page_cache(reader.get_ref());
        if let Err(e) = copied {
            log_warn!(
                Some(conn_id),
                "cache L2 header rewrite failed key={}: {}",
                key,
                e
            );
            writer.abort();
            return false;
        }
        match writer.finish(self.tick()) {
            Ok(r) => {
                self.count_evictions(r.evicted);
                r.stored
            }
            Err(e) => {
                log_warn!(
                    Some(conn_id),
                    "cache L2 header rewrite failed key={}: {}",
                    key,
                    e
                );
                false
            }
        }
    }

    pub fn remove(&self, key: CacheKey) {
        self.mem.remove(key);
        self.disk.remove(key);
    }
}

/// 本文を `reader` の終わりまで `writer` へ写す (64 KiB ずつ。T34.97)。
fn copy_body(reader: &mut impl Read, writer: &mut DiskWriter<'_>) -> io::Result<()> {
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        writer.write(&buf[..n])?;
    }
}
