//! `Cache` の読み書き操作: 参照 (L1 → L2、昇格)、ストリーミング保存、延命、無効化。

mod store;
use crate::sync::LockExt;
use std::fs::File;
use std::io::{BufReader, Read};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::disk::DiskHit;
use super::entry::{Body, CachedResponse, FileBody, Head, head_len, read_head};
use super::format::Meta;
use super::key::{CacheKey, KeyMap, cache_key};
use super::memory::MemTier;
use super::quota::is_permanent;
use super::status::BudgetEviction;
use super::{Cache, CacheSource};
use crate::sysinfo;
use crate::{log_debug, log_info, log_warn};

/// L1 昇格や 304 書き換えの一時バッファ確保を `MemTier::inflight` で数え、
/// 途中失敗・パニック時にも確実に返すガード (T44.3)。
struct InflightGuard<'a> {
    mem: &'a MemTier,
    bytes: u64,
}

impl<'a> InflightGuard<'a> {
    fn new(mem: &'a MemTier, bytes: u64) -> Self {
        Self { mem, bytes }
    }
}

impl Drop for InflightGuard<'_> {
    fn drop(&mut self) {
        self.mem.release_inflight(self.bytes);
    }
}

/// `peek` の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeekInfo {
    pub memory: bool,
    pub disk: bool,
    /// 保存した応答 (ステータス行・ヘッダー・本文) の長さ = 配るバイト数。メモリの項目も
    /// ディスクだけの項目も同じ定義 (T35.7。0.35 までのディスクだけの項目は SHPC2 のヘッダー行込みの
    /// ファイルの大きさだった)。ディスクのファイルが読めなければ索引のファイルの大きさ
    pub size: u64,
    pub meta: Meta,
}

impl Cache {
    /// LRU や統計に触らずにエントリの有無と状態を見る。
    pub fn peek(&self, key: CacheKey) -> Option<PeekInfo> {
        let mem = self.mem.peek(key);
        let disk = self.disk.lookup_entry(key);
        match (mem, disk) {
            (Some((size, meta)), d) => Some(PeekInfo {
                memory: true,
                disk: d.is_some(),
                size,
                meta,
            }),
            (None, Some((file_size, meta))) => {
                // 索引はファイルの大きさしか持たないので、ヘッダー行だけ読んで本体の長さを取る
                // (`/lookup` だけが呼ぶ。LRU と統計には触らない。T45.58)
                let size = match self.disk.open(key) {
                    Ok(Some(hit)) => {
                        sysinfo::drop_page_cache(&hit.file);
                        hit.size
                    }
                    Ok(None) => return None,
                    Err(e) if is_permanent(&e) => return None,
                    Err(_) => file_size,
                };
                Some(PeekInfo {
                    memory: false,
                    disk: true,
                    size,
                    meta,
                })
            }
            (None, None) => None,
        }
    }

    /// プローブの追い出し (両層の上限まで)。メモリの層から追い出したら、その回の上限と
    /// 材料を [`BudgetEviction`] に残し、info のログに 1 行出す (T32.7)。追い出した件数の合計を返す。
    pub(super) fn enforce_budget(&self) -> usize {
        let (before, _) = self.mem.usage();
        let limit = self.mem.capacity();
        let mem = self.mem.enforce();
        let stores = self.counters.stores.load(Ordering::Relaxed);
        let disk_cap = self.disk.entry_capacity();
        let prev_stores = self.last_disk_enforce_stores.load(Ordering::Relaxed);
        let prev_cap = self.last_disk_enforce_cap.load(Ordering::Relaxed);
        let disk = if stores != prev_stores || disk_cap < prev_cap {
            self.last_disk_enforce_stores
                .store(stores, Ordering::Relaxed);
            self.last_disk_enforce_cap
                .store(disk_cap, Ordering::Relaxed);
            self.disk.enforce()
        } else {
            self.last_disk_enforce_cap
                .store(disk_cap, Ordering::Relaxed);
            0
        };
        if mem > 0 {
            let snap = self.snapshot();
            let m = snap.mem.as_ref();
            let rec = BudgetEviction {
                at: self.now(),
                entries: mem as u64,
                bytes_before: before,
                bytes_after: self.mem.usage().0,
                limit_bytes: limit,
                keep_free_bytes: snap.mem_keep_free,
                cgroup_keep_free_bytes: snap.cgroup_keep_free,
                mem_available_bytes: m.map(|m| m.available),
                mem_active_file_bytes: m.map(|m| m.active_file),
                cgroup_usage_bytes: m.and_then(|m| m.cgroup_usage()),
                cgroup_limit_bytes: m.and_then(|m| m.cgroup_limit()),
                cgroup_unreclaimable_bytes: m.and_then(|m| m.cgroup_unreclaimable()),
            };
            self.budget_evictions.fetch_add(1, Ordering::Relaxed);
            *self.last_budget_eviction.locked() = Some(rec);
            let mib = |v: u64| v as f64 / (1u64 << 20) as f64;
            let mib_opt =
                |v: Option<u64>| v.map_or_else(|| "?".to_string(), |x| format!("{:.1}", mib(x)));
            log_info!(
                None,
                "memory cache evicted {} entries for the budget: {:.1} -> {:.1} MiB (limit {:.1} MiB; keep free {:.1} / cgroup {:.1} MiB, available {} MiB, active file {} MiB, cgroup usage {} of {} MiB, unreclaimable {} MiB)",
                mem,
                mib(rec.bytes_before),
                mib(rec.bytes_after),
                mib(limit),
                mib(rec.keep_free_bytes),
                mib(rec.cgroup_keep_free_bytes),
                mib_opt(rec.mem_available_bytes),
                mib_opt(rec.mem_active_file_bytes),
                mib_opt(rec.cgroup_usage_bytes),
                mib_opt(rec.cgroup_limit_bytes),
                mib_opt(rec.cgroup_unreclaimable_bytes),
            );
        }
        mem + disk
    }

    /// プローブが予算で追い出した回数 (メモリの層。T32.7)。
    pub fn budget_evictions(&self) -> u64 {
        self.budget_evictions.load(Ordering::Relaxed)
    }

    /// 最後に予算で追い出した 1 回 (T32.7)。
    pub fn last_budget_eviction(&self) -> Option<BudgetEviction> {
        *self.last_budget_eviction.locked()
    }

    /// 全エントリを消し、消した件数 (両層の合計) を返す。
    pub fn clear_all(&self) -> usize {
        let n = self.mem.clear() + self.disk.clear();
        self.variants.locked().clear();
        log_debug!(None, "cache CLEAR removed {} entries", n);
        n
    }

    /// キャッシュを引く。メモリ → ディスクの順に探索し、小さなディスクヒットはメモリへ昇格させる。
    /// 期限切れでもバリデータ付きなら返す (呼び出し側が `is_fresh` で判断して再検証する)。
    pub fn get(&self, key: CacheKey, conn_id: usize) -> Option<(CachedResponse, CacheSource)> {
        if !self.cfg.enabled {
            return None;
        }
        let now = self.now();

        if let Some(hit) = self.mem.get(key, now, self.tick()) {
            let offset = head_len(&hit.data);
            let resp = CachedResponse {
                head: Head::Shared {
                    data: Arc::clone(&hit.data),
                    len: offset,
                },
                size: hit.data.len() as u64,
                body: Body::Memory {
                    data: hit.data,
                    offset,
                },
                meta: hit.meta,
            };
            self.counters.hits_mem.fetch_add(1, Ordering::Relaxed);
            self.counters
                .bytes_served
                .fetch_add(resp.size, Ordering::Relaxed);
            log_debug!(
                Some(conn_id),
                "cache L1 {} key={} size={}B age={}s",
                if resp.is_fresh(now) { "HIT" } else { "STALE" },
                key,
                resp.size,
                resp.age_at(now)
            );
            return Some((resp, CacheSource::Memory));
        }

        if let Some(resp) = self.get_from_disk(key, now, conn_id) {
            return Some((resp, CacheSource::Disk));
        }

        self.counters.misses.fetch_add(1, Ordering::Relaxed);
        log_debug!(Some(conn_id), "cache MISS key={}", key);
        None
    }
    /// L2 を引き、小さければ L1 へ昇格させる。壊れた・再検証できない期限切れのエントリはここで消す。
    ///
    /// 開く ([`Self::open_disk_hit`]) → 小さければ昇格 ([`Self::promote_to_memory`])、
    /// 大きければ流す ([`Self::stream_from_disk`]) → 統計とログ (T34.87)。
    fn get_from_disk(&self, key: CacheKey, now: u64, conn_id: usize) -> Option<CachedResponse> {
        let hit = self.open_disk_hit(key, now, conn_id)?;
        let meta = hit.meta;
        let size = hit.size;
        let reader = BufReader::with_capacity(256 * 1024, hit.file);
        // 予算より大きい・または inflight 予約が取れないときは RAM に溜めずディスクから流す (T44.3)
        let guard = if size <= self.cfg.mem_max_object_size
            && self.mem.capacity() > 0
            && size <= self.mem.capacity()
        {
            self.mem.reserve_inflight(size).map(|evicted| {
                self.count_evictions(evicted);
                InflightGuard::new(&self.mem, size)
            })
        } else {
            None
        };
        let (resp, promoted) = if let Some(guard) = guard {
            self.promote_to_memory(key, reader, meta, size, guard, conn_id)?
        } else {
            (
                self.stream_from_disk(key, reader, meta, size, conn_id)?,
                false,
            )
        };
        self.counters.hits_disk.fetch_add(1, Ordering::Relaxed);
        self.counters
            .bytes_served
            .fetch_add(size, Ordering::Relaxed);
        log_debug!(
            Some(conn_id),
            "cache L2 {} key={} size={}B age={}s{}",
            if resp.is_fresh(now) { "HIT" } else { "STALE" },
            key,
            size,
            now.saturating_sub(meta.stored_at),
            if promoted {
                " (promoted to L1)"
            } else {
                " (streaming from disk)"
            }
        );
        Some(resp)
    }

    /// 索引を見てファイルを開く (T45.53: 参照・期限切れ判定・LRU 更新を 1 回のロックで行う)。
    /// 出せない (再検証できない期限切れ・壊れている) なら消して `None`。
    fn open_disk_hit(&self, key: CacheKey, now: u64, conn_id: usize) -> Option<DiskHit> {
        if !self.disk.is_ready() {
            return None;
        }
        match self.disk.open_servable(key, now, self.tick()) {
            Ok(hit) => hit,
            Err(e) => {
                // 壊れている・無い場合だけ消す。一時的な I/O エラー (fd 枯渇など) では残す
                if is_permanent(&e) {
                    log_warn!(Some(conn_id), "cache L2 read failed key={}: {}", key, e);
                    self.disk.remove(key);
                } else {
                    log_warn!(
                        Some(conn_id),
                        "cache L2 temporarily unreadable key={}: {}",
                        key,
                        e
                    );
                }
                None
            }
        }
    }

    /// 小さなディスクヒットを読み切って L1 へ入れ、メモリの本文として返す。
    fn promote_to_memory(
        &self,
        key: CacheKey,
        mut reader: BufReader<File>,
        meta: Meta,
        size: u64,
        guard: InflightGuard<'_>,
        conn_id: usize,
    ) -> Option<(CachedResponse, bool)> {
        let mut data = Vec::with_capacity(size as usize);
        if let Err(e) = reader.read_to_end(&mut data) {
            log_warn!(Some(conn_id), "cache L2 read failed key={}: {}", key, e);
            if is_permanent(&e) {
                self.disk.remove(key);
            }
            return None;
        }
        sysinfo::drop_page_cache(reader.get_ref());
        let data = Arc::new(data);
        // 挿入前に保存中から外し、エントリとして数え替える (T44.3)
        drop(guard);
        let (evicted, retained) = self.mem.insert(key, Arc::clone(&data), meta, self.tick());
        self.count_evictions(evicted);
        let offset = head_len(&data);
        Some((
            CachedResponse {
                head: Head::Shared {
                    data: Arc::clone(&data),
                    len: offset,
                },
                size,
                body: Body::Memory { data, offset },
                meta,
            },
            retained,
        ))
    }

    /// 大きなディスクヒットは頭だけ読み、本文はファイルから流す。
    fn stream_from_disk(
        &self,
        key: CacheKey,
        mut reader: BufReader<File>,
        meta: Meta,
        size: u64,
        conn_id: usize,
    ) -> Option<CachedResponse> {
        let head = match read_head(&mut reader) {
            Ok(h) => h,
            Err(e) => {
                log_warn!(Some(conn_id), "cache L2 read failed key={}: {}", key, e);
                self.disk.remove(key);
                return None;
            }
        };
        Some(CachedResponse {
            head: Head::Owned(head),
            size,
            body: Body::File(FileBody::new(reader)),
            meta,
        })
    }

    /// URL とバリアントの対応を覚えておく (無効化用)。
    ///
    /// **表に上限がある** (T32.6)。0.30.4 までは保存を始めるたび (保存に至らなかった回も) に 1 行
    /// 足し、消すのは無効化と全消しだけだったので、名前の違う GET を撃たれると伸び続けた。
    /// - バリアントの無いキー (= URL そのもののキー) は覚えない ([`invalidate`](Self::invalidate)
    ///   はそれを必ず消すので、覚えても使わない)
    /// - 行の数が [`variants_limit`](Self::variants_limit) に届いたら、もう両層に無いキーを
    ///   捨てる (追い出し・期限切れ・保存に至らなかったもの)。残るのは両層に居るバリアントだけ
    ///   なので、表は両層の件数を越えない
    pub fn remember_variant(&self, url: &str, key: CacheKey) {
        let base = cache_key("GET", url);
        if key == base || key == cache_key("HEAD", url) {
            return;
        }
        let full = {
            let mut v = self.variants.locked();
            let list = v.entry(base).or_default();
            if !list.contains(&key) {
                list.push(key);
            }
            v.len() >= self.variants_limit()
        };
        if full {
            self.prune_variants();
        }
    }

    /// バリアントの表の行の数 (T32.6。試験と `/status` 向け)。
    pub fn variants_len(&self) -> usize {
        self.variants.locked().len()
    }

    /// 掃除を始める行の数: 両層の件数の 2 倍 (下限 4,096)。掃除のあとは両層の件数以下に
    /// なるので、次の掃除までに少なくとも同じだけ足される (1 回あたりの手間は均すと定数)。
    fn variants_limit(&self) -> usize {
        let live = self.mem.usage().1 + self.disk.usage().1;
        live.saturating_mul(2).max(4096)
    }

    /// もう両層に無いバリアントを表から捨てる (T32.6・T45.54)。層を引く間は表の鍵を持たず、
    /// L1・L2 の存在確認はそれぞれ 1 回のロックでバッチ処理する。
    fn prune_variants(&self) {
        let taken = std::mem::take(&mut *self.variants.locked());
        let before = taken.len();
        let entries: Vec<(CacheKey, Vec<CacheKey>)> = taken.into_iter().collect();
        let all_keys: Vec<CacheKey> = entries
            .iter()
            .flat_map(|(_, list)| list.iter().copied())
            .collect();
        let mut live = self.mem.contains_batch(&all_keys);
        let missing_indices: Vec<usize> = live
            .iter()
            .enumerate()
            .filter_map(|(i, &in_mem)| (!in_mem).then_some(i))
            .collect();
        if !missing_indices.is_empty() {
            let missing_keys: Vec<CacheKey> =
                missing_indices.iter().map(|&i| all_keys[i]).collect();
            let in_disk = self.disk.contains_batch(&missing_keys);
            for (idx, present) in missing_indices.into_iter().zip(in_disk) {
                if present {
                    live[idx] = true;
                }
            }
        }
        let mut kept: KeyMap<Vec<CacheKey>> = KeyMap::default();
        let mut pos = 0usize;
        for (base, list) in entries {
            let mut surviving = Vec::new();
            for k in list {
                if live[pos] {
                    surviving.push(k);
                }
                pos += 1;
            }
            if !surviving.is_empty() {
                kept.insert(base, surviving);
            }
        }
        let mut v = self.variants.locked();
        for (base, list) in v.drain() {
            let into = kept.entry(base).or_default();
            for k in list {
                if !into.contains(&k) {
                    into.push(k);
                }
            }
        }
        *v = kept;
        log_debug!(
            None,
            "cache variants pruned: {} -> {} urls",
            before,
            v.len()
        );
    }
    /// URL のすべてのバリアントを消す (unsafe メソッドへの成功応答時, RFC 9111 §4.4)。
    /// 再起動前に保存されたバリアントは把握できないので、ベストエフォート。
    pub fn invalidate(&self, url: &str, conn_id: usize) -> usize {
        let base = cache_key("GET", url);
        let head = cache_key("HEAD", url);
        let mut keys = {
            let mut v = self.variants.locked();
            let mut list = v.remove(&base).unwrap_or_default();
            if let Some(head_vars) = v.remove(&head) {
                for k in head_vars {
                    if !list.contains(&k) {
                        list.push(k);
                    }
                }
            }
            list
        };
        if !keys.contains(&base) {
            keys.push(base);
        }
        if !keys.contains(&head) {
            keys.push(head);
        }
        let mut removed = 0;
        for k in keys {
            let had = self.mem.remove(k) | self.disk.lookup(k).is_some();
            self.disk.remove(k);
            if had {
                removed += 1;
            }
        }
        if removed > 0 {
            log_debug!(
                Some(conn_id),
                "cache INVALIDATE url={} ({} variants)",
                url,
                removed
            );
        }
        removed
    }
}
