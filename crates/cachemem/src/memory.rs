//! L1 メモリ層: LRU ストアと、予算の未使用分を実際に確保しておくバラスト。
//!
//! バラストは 64 MiB 単位の `Vec<u8>` を 0 以外で埋めて全ページをコミットさせたもの。
//! キャッシュエントリが増えるとその分だけバラストを解放し、常に
//! `エントリ + 保存中 + バラスト <= 予算` を保つ。予算が縮んだときはバラスト → LRU の順に手放す。
//!
//! 保存中の本文 (まだ LRU に入っていない `Vec`) も、確保する前に [`MemTier::reserve_inflight`] で
//! 予算に数える (T42.0)。数えないと、予算いっぱいのエントリの上に同時の保存 (1 件 32 MiB まで) が
//! 載り、上限 256 MiB のコンテナで 5 秒ごとのプローブが縮める前に OOM killer に殺される
//! (手元の再現: エントリ 170 MiB・予算 196 MiB に 30 MiB の chunked を 3 本で `oom_kill` 1)。
//!
//! 期限切れでもバリデータ (ETag / Last-Modified) を持つエントリは再検証用に残す。

use crate::sync::LockExt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::format::Meta;
use crate::key::CacheKey;
use crate::log_debug;
use crate::lru::{LruEntry, Store};

mod ballast;

use ballast::MemBallast;
pub use ballast::{BALLAST_CHUNK, BALLAST_FILL_SLACK};
/// 予算縮退時に 1 回のロックで追い出す最大件数 (ロック保持時間を抑える)。
const EVICT_BATCH: usize = 256;

struct MemEntry {
    data: Arc<Vec<u8>>,
    meta: Meta,
    last_used: u64,
}

impl LruEntry for MemEntry {
    fn size(&self) -> u64 {
        self.data.len() as u64
    }
    /// 本文の確保の大きさ (`/status` の `cache.memory.alloc_bytes`。T35.11)
    fn alloc(&self) -> u64 {
        self.data.capacity() as u64
    }
    fn last_used(&self) -> u64 {
        self.last_used
    }
    fn set_last_used(&mut self, seq: u64) {
        self.last_used = seq;
    }
}

/// `get` の結果。`meta.expires_at <= now` なら stale (再検証が必要)。
pub struct MemHit {
    pub data: Arc<Vec<u8>>,
    pub meta: Meta,
}

pub struct MemTier {
    store: Mutex<Store<MemEntry>>,
    capacity: AtomicU64,
    /// 保存中の本文の確保の合計 (T42.0)
    inflight: AtomicU64,
    ballast: MemBallast,
    reserve: bool,
    /// 次に期限切れ掃除が必要になる最短 epoch 秒 (`u64::MAX` = 掃除対象なし。T46.54)
    next_sweep_at: AtomicU64,
    /// `next_sweep_at` を計算したときの `max_stale` 秒 (より小さい値で呼ばれたら再計算する)
    next_sweep_max_stale: AtomicU64,
}

impl MemTier {
    pub fn new(reserve: bool) -> Self {
        Self {
            store: Mutex::new(Store::default()),
            capacity: AtomicU64::new(0),
            inflight: AtomicU64::new(0),
            ballast: MemBallast::new(),
            reserve,
            next_sweep_at: AtomicU64::new(u64::MAX),
            next_sweep_max_stale: AtomicU64::new(0),
        }
    }

    /// 最短の期限を記録し、不要な `sweep` スキャンを省く (T46.54)。
    #[inline]
    fn note_expiry(&self, expires_at: u64) {
        self.next_sweep_at.fetch_min(expires_at, Ordering::Relaxed);
    }

    pub fn capacity(&self) -> u64 {
        self.capacity.load(Ordering::Relaxed)
    }

    pub fn set_capacity(&self, bytes: u64) {
        self.capacity.store(bytes, Ordering::Relaxed);
    }

    /// (エントリ合計バイト, 件数)
    pub fn usage(&self) -> (u64, usize) {
        let store = self.store.locked();
        (store.bytes(), store.len())
    }

    /// エントリの本文の確保の大きさ (`Vec::capacity`) の合計。`usage` の長さの和とは、
    /// 本文を受けた `Vec` の余りの分だけ違う (保存の最後で縮めるので、ふつうは同じ。T35.11)。
    pub fn alloc_bytes(&self) -> u64 {
        self.store.locked().alloc_bytes()
    }

    pub fn ballast_bytes(&self) -> u64 {
        self.ballast.bytes()
    }

    /// 保存中の本文の確保の合計 ([`Self::reserve_inflight`] で数えたもの。T42.0)。
    pub fn inflight_bytes(&self) -> u64 {
        self.inflight.load(Ordering::Relaxed)
    }

    /// エントリ + 保存中 (バラストを出し入れするときの「使っている量」)。
    pub fn held(&self) -> u64 {
        self.usage().0.saturating_add(self.inflight_bytes())
    }

    /// エントリ + バラスト (自分がシステムに常駐させている分)。
    ///
    /// 保存中 (`inflight_bytes`) は `Vec::with_capacity` で未フォールトのままの分を含み、
    /// OS / cgroup の使用量にはまだ乗っていない。ここへ足すと予算計算 (`owned + headroom`) に
    /// 架空の余裕が生まれて `cgroup_keep_free` も揺れるため含めない (T44.3)。
    pub fn owned(&self) -> u64 {
        self.usage().0.saturating_add(self.ballast_bytes())
    }

    /// 保存中の本文に `bytes` を足す前に予算に数える (T42.0)。足りなければバラスト → LRU の
    /// 古い方の順に空ける。保存中だけで予算を越えるなら数えずに `None` (呼び手はメモリに溜めるのを
    /// やめる)。戻り値の `Some` は、空けるために追い出したエントリの件数。
    pub fn reserve_inflight(&self, bytes: u64) -> Option<usize> {
        if bytes == 0 {
            return Some(0);
        }
        let capacity = self.capacity();
        if self
            .inflight
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                let next = v.saturating_add(bytes);
                (next <= capacity).then_some(next)
            })
            .is_err()
        {
            return None;
        }
        Some(self.make_room(capacity))
    }

    /// [`Self::reserve_inflight`] で数えた分を返す (保存を終えた・諦めたとき)。
    pub fn release_inflight(&self, bytes: u64) {
        if bytes == 0 {
            return;
        }
        let _ = self
            .inflight
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                Some(v.saturating_sub(bytes))
            });
    }

    /// `エントリ + 保存中 + バラスト <= capacity` になるまで、バラスト → LRU の順に手放す。
    /// 戻り値は追い出したエントリの件数。
    fn make_room(&self, capacity: u64) -> usize {
        self.release_ballast(self.held(), capacity);
        let room = capacity.saturating_sub(self.inflight_bytes());
        let mut total = 0;
        loop {
            let mut dropped = Vec::new();
            {
                let mut store = self.store.locked();
                while store.bytes() > room && dropped.len() < EVICT_BATCH {
                    match store.pop_lru() {
                        Some((_, e)) => dropped.push(e.data),
                        None => break,
                    }
                }
            }
            if dropped.is_empty() {
                break;
            }
            total += dropped.len();
            drop(dropped);
        }
        total
    }

    /// LRU に触らずにエントリの (サイズ, メタ情報) を見る。
    pub fn peek(&self, key: CacheKey) -> Option<(u64, Meta)> {
        let store = self.store.locked();
        store.get(key).map(|e| (e.data.len() as u64, e.meta))
    }

    /// 複数キーの存在確認を 1 回のロックで行う (T45.54)。
    pub fn contains_batch(&self, keys: &[CacheKey]) -> Vec<bool> {
        if keys.is_empty() {
            return Vec::new();
        }
        let store = self.store.locked();
        keys.iter().map(|&k| store.get(k).is_some()).collect()
    }

    /// 全エントリを消し、件数を返す。
    pub fn clear(&self) -> usize {
        let old = {
            let mut store = self.store.locked();
            let old = std::mem::take(&mut *store);
            self.next_sweep_at.store(u64::MAX, Ordering::Relaxed);
            self.next_sweep_max_stale.store(0, Ordering::Relaxed);
            old
        };
        old.len()
    }

    /// エントリがあれば返す (期限切れでもバリデータ付きなら返す)。再検証できない期限切れは削除。
    pub fn get(&self, key: CacheKey, now: u64, seq: u64) -> Option<MemHit> {
        let mut store = self.store.locked();
        let entry = store.get(key)?;
        if entry.meta.is_servable(now) {
            let hit = MemHit {
                data: Arc::clone(&entry.data),
                meta: entry.meta,
            };
            store.touch(key, seq);
            return Some(hit);
        }
        let removed = store.remove(key);
        drop(store);
        drop(removed);
        None
    }

    /// 挿入し、上限超過分を LRU で追い出す。戻り値は `(追い出し件数, 保持できたか)` (T44.3)。
    pub fn insert(&self, key: CacheKey, data: Arc<Vec<u8>>, meta: Meta, seq: u64) -> (usize, bool) {
        let capacity = self.capacity();
        let len = data.len() as u64;
        if len > capacity {
            return (0, false);
        }
        let mut dropped: Vec<Arc<Vec<u8>>> = Vec::new();
        let (bytes, evicted, retained) = {
            let mut store = self.store.locked();
            let room = capacity.saturating_sub(self.inflight_bytes());
            if len > room {
                return (0, false);
            }
            let entry = MemEntry {
                data,
                meta,
                last_used: 0,
            };
            if let Some(old) = store.insert(key, entry, seq) {
                dropped.push(old.data);
            }
            let evicted = evict_over(&mut store, room, &mut dropped);
            let retained = store.get(key).is_some();
            if retained {
                self.note_expiry(meta.expires_at);
            }
            (store.bytes(), evicted, retained)
        };
        self.release_ballast(bytes.saturating_add(self.inflight_bytes()), capacity);
        drop(dropped);
        (evicted, retained)
    }

    /// 再検証に成功したので有効期限を延ばす。エントリが無ければ false。
    pub fn refresh(&self, key: CacheKey, stored_at: u64, expires_at: u64, seq: u64) -> bool {
        let mut store = self.store.locked();
        let Some(entry) = store.get_mut(key) else {
            return false;
        };
        entry.meta.stored_at = stored_at;
        entry.meta.expires_at = expires_at;
        store.touch(key, seq);
        self.note_expiry(expires_at);
        true
    }

    pub fn remove(&self, key: CacheKey) -> bool {
        let removed = {
            let mut store = self.store.locked();
            store.remove(key)
        };
        removed.is_some()
    }

    /// 予算に合わせる (プローブから呼ぶ)。バラスト → LRU の順に手放し、追い出し件数を返す。
    /// 保存中の本文 (T42.0) はエントリより先に予算から差し引く。
    pub fn enforce(&self) -> usize {
        let capacity = self.capacity();
        let total = self.make_room(capacity);
        if total > 0 {
            log_debug!(
                None,
                "cache L1 shrink: evicted {} entries to fit {} B",
                total,
                capacity
            );
        }
        total
    }

    /// `cache_bytes + バラスト > capacity` の間、バラストを解放する。`cache_bytes` は
    /// エントリ + 保存中 ([`Self::held`]) を渡す。
    pub fn release_ballast(&self, cache_bytes: u64, capacity: u64) {
        self.ballast.release(cache_bytes, capacity);
    }

    /// 予算の未使用分をバラストで埋める。戻り値は追加したバイト数。
    ///
    /// `max_owned` は「エントリ + 保存中 + バラストがこれを超えないところまで」の上限で、
    /// 段階化 (`PROXY_CACHE_RESERVE` の既定) が実使用量から決める。`eager` は `u64::MAX`。
    /// 足したあとも予算に [`BALLAST_FILL_SLACK`] を残す (T42.0)。
    pub fn fill_ballast(&self, max_owned: u64) -> u64 {
        if !self.reserve {
            return 0;
        }
        self.ballast
            .fill(|| self.capacity().min(max_owned), || self.held())
    }

    /// 期限切れで再検証できない、または期限から `max_stale` 秒以上経ったエントリを削除する。
    pub fn sweep(&self, now: u64, max_stale: u64) -> usize {
        // 最短の掃除対象時刻より前で、max_stale も短くなっていなければロックを取らずに抜ける (T46.54)
        if now < self.next_sweep_at.load(Ordering::Relaxed)
            && max_stale >= self.next_sweep_max_stale.load(Ordering::Relaxed)
        {
            return 0;
        }
        let mut dropped = Vec::new();
        {
            let mut store = self.store.locked();
            if store.is_empty() {
                self.next_sweep_at.store(u64::MAX, Ordering::Relaxed);
                self.next_sweep_max_stale
                    .store(max_stale, Ordering::Relaxed);
                return 0;
            }
            let mut garbage = Vec::new();
            let mut next_due = u64::MAX;
            for (&key, e) in store.iter() {
                if e.meta.is_garbage(now, max_stale) {
                    garbage.push(key);
                } else {
                    let due = if e.meta.validators {
                        e.meta.expires_at.saturating_add(max_stale)
                    } else {
                        e.meta.expires_at
                    };
                    next_due = next_due.min(due);
                }
            }
            for key in garbage {
                if let Some(e) = store.remove(key) {
                    dropped.push(e.data);
                }
            }
            self.next_sweep_at.store(next_due, Ordering::Relaxed);
            self.next_sweep_max_stale
                .store(max_stale, Ordering::Relaxed);
        }
        let n = dropped.len();
        drop(dropped);
        n
    }
}

/// 合計が `capacity` を越えている間、LRU の古い方から追い出す (本文は `dropped` に預け、
/// 鍵を放してから解放する)。戻り値は追い出した件数 (T34.100 で `insert` から出した)。
#[inline]
fn evict_over(
    store: &mut Store<MemEntry>,
    capacity: u64,
    dropped: &mut Vec<Arc<Vec<u8>>>,
) -> usize {
    let mut evicted = 0;
    while store.bytes() > capacity {
        let Some((k, e)) = store.pop_lru() else {
            break;
        };
        log_debug!(
            None,
            "cache L1 EVICT key={} freed={}B (usage {}/{} B)",
            k,
            e.data.len(),
            store.bytes(),
            capacity
        );
        dropped.push(e.data);
        evicted += 1;
    }
    evicted
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(expires_at: u64) -> Meta {
        Meta {
            stored_at: 1_000,
            expires_at,
            validators: false,
        }
    }

    #[test]
    fn contains_batch_matches_individual_lookups() {
        let tier = MemTier::new(false);
        tier.set_capacity(1024 * 1024);
        let k1 = CacheKey(1);
        let k2 = CacheKey(2);
        let k3 = CacheKey(3);
        tier.insert(k1, Arc::new(vec![1; 16]), meta(2_000), 1);
        tier.insert(k3, Arc::new(vec![3; 16]), meta(2_000), 2);
        assert_eq!(tier.contains_batch(&[k1, k2, k3]), vec![true, false, true]);
        assert!(tier.contains_batch(&[]).is_empty());
    }

    #[test]
    fn reserve_inflight_rejects_over_capacity_without_modifying_count() {
        let tier = MemTier::new(false);
        tier.set_capacity(100);
        assert_eq!(tier.reserve_inflight(60), Some(0));
        assert_eq!(tier.inflight_bytes(), 60);
        assert_eq!(tier.reserve_inflight(50), None);
        assert_eq!(tier.inflight_bytes(), 60);
        tier.release_inflight(60);
        assert_eq!(tier.inflight_bytes(), 0);
    }

    /// 期限未到達時はロックを取らずに 0 を返し、`max_stale` 短縮時は再走査する (T46.54)。
    #[test]
    fn sweep_skips_without_locking_before_expiry_and_rescans_when_max_stale_shrinks() {
        let tier = MemTier::new(false);
        tier.set_capacity(1024 * 1024);

        // 空のときはロックを取らずに 0 を返す (ロック保持中に呼んでデッドロックしないことで検証)
        {
            let _guard = tier.store.locked();
            assert_eq!(tier.sweep(1_000, 60), 0);
        }

        let k1 = CacheKey(10);
        let k2 = CacheKey(20);
        tier.insert(k1, Arc::new(vec![1; 16]), meta(2_000), 1);
        tier.insert(
            k2,
            Arc::new(vec![2; 16]),
            Meta {
                stored_at: 1_000,
                expires_at: 2_000,
                validators: true,
            },
            2,
        );

        // 期限前 (now=1_999) はロックせずスキップ
        {
            let _guard = tier.store.locked();
            assert_eq!(tier.sweep(1_999, 100), 0);
        }

        // 期限到達 (now=2_000, max_stale=100): k1 は削除、k2 (validators) は 2_100 まで残る
        assert_eq!(tier.sweep(2_000, 100), 1);
        assert_eq!(tier.usage().1, 1);
        assert_eq!(tier.next_sweep_at.load(Ordering::Relaxed), 2_100);

        // 2_100 より前で max_stale >= 100 ならロックせずスキップ
        {
            let _guard = tier.store.locked();
            assert_eq!(tier.sweep(2_050, 100), 0);
        }

        // max_stale を 30 へ短縮 (2_000 + 30 <= 2_050) → 再走査して k2 を削除
        assert_eq!(tier.sweep(2_050, 30), 1);
        assert_eq!(tier.usage().1, 0);
        assert_eq!(tier.next_sweep_at.load(Ordering::Relaxed), u64::MAX);
    }
}
