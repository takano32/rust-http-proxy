//! 容量上限・件数上限・期限切れによるディスクキャッシュ退避 (`disk/mod.rs` から T48.26 で分離)。

use super::*;

impl DiskTier {
    /// `extra` バイトを (書き込み中の分に加えて) 追加しても上限に収まるよう、
    /// バラスト → LRU の順に空ける。追い出し件数を返す。
    pub(crate) fn make_room(&self, extra: u64) -> usize {
        if !self.is_ready() {
            return 0;
        }
        let capacity = self.capacity();
        if self.ballast_bytes() > 0 {
            let over = self.owned().saturating_add(extra).saturating_sub(capacity);
            if over > 0 {
                self.shrink_ballast(over);
            }
        }
        let entry_capacity = self.entry_capacity();
        let mut evicted = 0;
        loop {
            let mut index = self.index.locked();
            let used = index.bytes().saturating_add(self.in_flight_bytes());
            if used.saturating_add(extra) <= entry_capacity {
                break;
            }
            let Some((key, e)) = index.pop_lru() else {
                break;
            };
            // ファイル削除も索引ロックの下で (確定中の rename と競合させない)
            let _ = fs::remove_file(self.path_for(key, e.meta.validators));
            drop(index);
            evicted += 1;
            log_debug!(None, "cache L2 EVICT key={} freed={}B", key, e.size);
        }
        evicted
    }

    /// 索引の件数上限を超えた分を LRU で追い出す (索引ロックを持って呼ぶ)。
    pub(crate) fn enforce_entry_cap(&self, index: &mut Store<DiskEntry>) -> usize {
        let mut evicted = 0;
        while index.len() > self.max_entries {
            let Some((key, e)) = index.pop_lru() else {
                break;
            };
            let _ = fs::remove_file(self.path_for(key, e.meta.validators));
            evicted += 1;
        }
        evicted
    }

    pub(crate) fn max_entries(&self) -> usize {
        self.max_entries
    }

    pub fn enforce(&self) -> usize {
        self.make_room(0)
    }

    /// 期限切れで再検証できない、または期限から `max_stale` 秒以上経ったエントリを削除する。
    pub fn sweep(&self, now: u64, max_stale: u64) -> usize {
        // 最短の掃除対象時刻より前で、max_stale も短くなっていなければロックを取らずに抜ける (T45.13)
        if now < self.next_sweep_at.load(Ordering::Relaxed)
            && max_stale >= self.next_sweep_max_stale.load(Ordering::Relaxed)
        {
            return 0;
        }
        let mut index = self.index.locked();
        let mut garbage = Vec::new();
        let mut next_due = u64::MAX;
        for (&key, e) in index.iter() {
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
        let mut removed = 0;
        for key in garbage {
            if let Some(e) = index.remove(key) {
                let _ = fs::remove_file(self.path_for(key, e.meta.validators));
                removed += 1;
            }
        }
        self.next_sweep_at.store(next_due, Ordering::Relaxed);
        self.next_sweep_max_stale
            .store(max_stale, Ordering::Relaxed);
        removed
    }
}
