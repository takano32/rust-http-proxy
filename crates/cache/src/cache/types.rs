//! `Cache` の補助型 (`CacheSource`・`Margins`・`BeginRevalidation`) (T49.27)。

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheSource {
    Memory,
    Disk,
}

impl CacheSource {
    pub fn as_str(self) -> &'static str {
        match self {
            CacheSource::Memory => "memory",
            CacheSource::Disk => "disk",
        }
    }
}

/// 動的マージンのコントローラ (層ごと)。
pub(crate) struct Margins {
    pub host: Margin,
    pub cgroup: Margin,
    pub disk: Margin,
}

/// [`Cache::begin_revalidation`] の答え (T38.10)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BeginRevalidation {
    /// 印を付けた。呼び出し元が裏の再検証を走らせ、終わったら [`Cache::end_revalidation`] を呼ぶ
    Started,
    /// 同じキーが裏で再検証中 (印は付けていない)
    InProgress,
    /// 裏の再検証が上限 ([`MAX_BACKGROUND_REVALIDATIONS`]) に達している (印は付けていない)
    Full,
}
