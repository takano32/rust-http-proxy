//! キャッシュ設定: 上限の指定方法 (固定 / 自動) と環境変数の解釈。

use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

mod dir;
mod env;
#[cfg(test)]
mod tests;

pub use dir::resolve_default_dir;
use env::Env;

pub const MIB: u64 = 1024 * 1024;

/// 自動モードの既定の使用率キャップ (%)。100 = 割合では抑えず、動的マージンだけで決める。
pub const DEFAULT_TARGET_PERCENT: u8 = 100;
/// 自動モードが使えない環境 (Linux 以外など) で使う固定上限。
pub const FALLBACK_MEM: u64 = 200 * MIB;
pub const FALLBACK_DISK: u64 = 2048 * MIB;
/// Pterodactyl でディスク割当が分からないときの上限。Wings は割当超過を検知すると
/// 即座にプロセスを停止するので、割当を教えてもらうまでは小さく抑える。
pub const PTERODACTYL_UNKNOWN_QUOTA_DISK: u64 = 512 * MIB;

/// 先行確保 (バラスト) の仕方。
///
/// **既定は `Staged` = 使われるまで確保しない** (T12.5)。256 MiB のコンテナで測ったところ、
/// 予算の未使用分を最初から全部押さえる `Eager` は「何も買っていない」うえに危なかった:
/// バラスト無しでもメモリ層は `limit_bytes` (197.6 MiB) まで埋まり OOM も起きないのに、
/// 192 MiB を先に押さえていると空きが 45 MiB しか残らず、コンテナの中の別プロセスが
/// 60 MiB 取ろうとしただけで**プローブ (1 秒周期) が返す前にカーネルの OOM killer が
/// プロキシを殺した** (3 回中 1 回)。従来の動きは `PROXY_CACHE_RESERVE=eager` で残してある。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Reserve {
    /// 先行確保しない (上限の管理だけ)。
    Off,
    /// 使われるまで確保しない。1 件でも保存されたら「実使用量の 2 倍」までを先に押さえる (既定)。
    #[default]
    Staged,
    /// 予算の未使用分を最初から全部押さえる (T12.5 より前の動き)。
    Eager,
}

impl Reserve {
    /// `0` / `false` / `off` / `no` → `Off`、`eager` → `Eager`、その他 (未設定含む) → `Staged`。
    pub fn parse(s: &str) -> Reserve {
        match s.trim().to_ascii_lowercase().as_str() {
            "0" | "false" | "off" | "no" => Reserve::Off,
            "eager" | "all" | "full" => Reserve::Eager,
            _ => Reserve::Staged,
        }
    }

    /// 何らかの形で確保するか (層を作るときの判定)。
    pub fn is_on(self) -> bool {
        !matches!(self, Reserve::Off)
    }

    pub fn is_eager(self) -> bool {
        matches!(self, Reserve::Eager)
    }
}

impl fmt::Display for Reserve {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Reserve::Off => "off",
            Reserve::Staged => "staged",
            Reserve::Eager => "eager",
        })
    }
}

/// 各層の上限の指定方法。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Limit {
    /// 動的な安全マージンだけ残して自動で確保する。`percent` はその上に掛ける
    /// 使用率のキャップ (100 = キャップ無し)。
    Auto { percent: u8 },
    /// 固定上限 (バイト)。
    Fixed(u64),
}

impl Limit {
    /// `auto` / `auto:85` / `85%` / `2048` (MiB) を解釈する。
    pub fn parse(s: &str, default_percent: u8) -> Option<Limit> {
        let s = s.trim().to_ascii_lowercase();
        if s == "auto" {
            return Some(Limit::Auto {
                percent: default_percent,
            });
        }
        let pct = s
            .strip_prefix("auto:")
            .or_else(|| s.strip_suffix('%'))
            .map(|p| {
                p.trim()
                    .parse::<u8>()
                    .ok()
                    .filter(|p| (1..=100).contains(p))
            });
        match pct {
            Some(Some(percent)) => Some(Limit::Auto { percent }),
            Some(None) => None,
            None => s
                .parse::<u64>()
                .ok()
                .map(|mb| Limit::Fixed(mb.saturating_mul(MIB))),
        }
    }

    pub fn is_auto(&self) -> bool {
        matches!(self, Limit::Auto { .. })
    }

    pub fn target_percent(&self) -> Option<u8> {
        match self {
            Limit::Auto { percent } => Some(*percent),
            Limit::Fixed(_) => None,
        }
    }
}

impl fmt::Display for Limit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Limit::Auto { percent: 100 } => write!(f, "auto (dynamic margin)"),
            Limit::Auto { percent } => write!(f, "auto (dynamic margin, cap {}%)", percent),
            Limit::Fixed(bytes) => write!(f, "{} MiB", bytes / MIB),
        }
    }
}

/// コンテナのディスク割当の与え方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskQuota {
    /// 何も分からない (Pterodactyl では安全側の小さな上限に倒す)
    Unknown,
    /// 明示的に無制限 (`0`): ホストのファイルシステム全体を分母にする
    Unlimited,
    /// 割当 (バイト): 割当ディレクトリ内の合計サイズで管理する
    Fixed(u64),
    /// `df -B1 <割当ディレクトリ>` 相当 (statvfs) が割当そのものを示すとみなす
    /// (XFS プロジェクトクォータや ZFS データセットで領域を切っているホスト向け)
    Auto,
}

impl DiskQuota {
    /// `auto` / `0` / MB 数を解釈する。
    pub fn parse(s: &str) -> Option<DiskQuota> {
        let s = s.trim().to_ascii_lowercase();
        if s == "auto" || s == "df" {
            return Some(DiskQuota::Auto);
        }
        match s.parse::<u64>().ok()? {
            0 => Some(DiskQuota::Unlimited),
            mb => Some(DiskQuota::Fixed(mb.saturating_mul(MIB))),
        }
    }

    pub fn is_known(&self) -> bool {
        !matches!(self, DiskQuota::Unknown)
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            DiskQuota::Unknown => "unknown",
            DiskQuota::Unlimited => "unlimited",
            DiskQuota::Fixed(_) => "fixed",
            DiskQuota::Auto => "auto",
        }
    }
}

impl fmt::Display for DiskQuota {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DiskQuota::Unknown => write!(f, "unknown (not set)"),
            DiskQuota::Unlimited => write!(f, "unlimited"),
            DiskQuota::Fixed(b) => write!(f, "{} MiB", b / MIB),
            DiskQuota::Auto => write!(f, "auto (df of the quota root)"),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CacheConfig {
    pub enabled: bool,
    pub mem_limit: Limit,
    pub disk_limit: Limit,
    /// 予算の未使用分を先行確保する (メモリはページを実際に確保、ディスクは fallocate)。
    pub reserve: Reserve,
    /// システム使用量を測り直して予算を更新する間隔。0 なら起動時の 1 回だけ。
    pub probe_interval: Duration,
    /// ディスクキャッシュ格納ディレクトリ
    pub dir: PathBuf,
    /// `dir` を開けなかったときに順に試す残りの候補 (T36.10)。`PROXY_CACHE_DIR` を指定せず
    /// 既定の候補から選んだときだけ入る ([`resolve_default_dir`] の 2 つ目)。
    pub dir_fallbacks: Vec<PathBuf>,
    /// 手動で指定する最低限の空きマージン (バイト)。0 なら動的マージンのみ
    pub mem_keep_free: u64,
    pub disk_keep_free: u64,
    /// Cache-Control も Last-Modified も無い場合の既定 TTL
    pub default_ttl: Duration,
    /// Last-Modified からの経験則: 経過時間のこの割合 (%) を TTL にする
    pub heuristic_percent: u8,
    /// 経験則 TTL の上限
    pub heuristic_max: Duration,
    /// 期限切れでも再検証できるエントリを保持しておく最長時間 (期限からの経過)
    pub max_stale: Duration,
    /// 期限切れ後この時間以内なら、保存済みの表現をすぐ返して裏で再検証する (stale-while-revalidate)
    pub grace: Duration,
    /// 期限切れの表現があるとき、オリジンの接続と最初の応答を待つ上限 (超えたら stale を返す)
    pub stale_wait: Duration,
    /// ディスク層に置く 1 オブジェクトの最大サイズ (バイト)。本文はストリーミングで書く
    pub max_object_size: u64,
    /// メモリ層に置く 1 オブジェクトの最大サイズ (バイト)
    pub mem_max_object_size: u64,
    /// ディスク層の索引に保持するエントリ数の上限 (1 件 ~100 バイトの RAM)
    pub disk_max_entries: usize,
    /// コンテナのディスク割当 (`PROXY_DISK_QUOTA_MB` / 別名 `SERVER_DISK`)。Pterodactyl のように
    /// 「ディレクトリの合計サイズ」で制限される環境向け。
    pub disk_quota: DiskQuota,
    /// 割当が適用されるディレクトリ (通常はコンテナのボリューム = `$HOME`)。
    pub quota_root: Option<PathBuf>,
    /// コンテナのメモリ割当 (バイト)。Pterodactyl が渡す `SERVER_MEMORY` (MB)。
    pub mem_alloc: Option<u64>,
    /// Pterodactyl (Wings) 配下で動いているか (`P_SERVER_UUID` の有無)。
    pub pterodactyl: bool,
    /// 割当が分からないとき、Wings の挙動から割当を探る (`PROXY_DISK_PROBE`)。
    pub disk_probe: bool,
    /// 入場制御: 層が 90% 埋まっているとき、2 回目に要求された URL だけ保存する (`PROXY_CACHE_ADMISSION`)。
    pub admission: bool,
    /// 4xx など否定応答に明示の鮮度が無いときの TTL 上限 (`PROXY_NEGATIVE_TTL_SECS`)。
    pub negative_ttl: Duration,
}

impl Default for CacheConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            mem_limit: Limit::Auto {
                percent: DEFAULT_TARGET_PERCENT,
            },
            disk_limit: Limit::Auto {
                percent: DEFAULT_TARGET_PERCENT,
            },
            reserve: Reserve::Staged,
            // 1 → 5 秒 (T29.22。暇なときの裏の費用。上限は `put` 側が自分で守る)
            probe_interval: Duration::from_secs(5),
            dir: std::env::temp_dir().join("rust-http-proxy-cache"),
            dir_fallbacks: Vec::new(),
            mem_keep_free: 0,
            disk_keep_free: 0,
            default_ttl: Duration::from_secs(300),
            heuristic_percent: 10,
            heuristic_max: Duration::from_secs(7 * 24 * 3600),
            max_stale: Duration::from_secs(30 * 24 * 3600),
            grace: Duration::from_secs(60),
            stale_wait: Duration::from_secs(5),
            max_object_size: 4096 * MIB,
            mem_max_object_size: 32 * MIB,
            disk_max_entries: 2_000_000,
            disk_quota: DiskQuota::Unknown,
            quota_root: None,
            mem_alloc: None,
            pterodactyl: false,
            disk_probe: true,
            admission: true,
            negative_ttl: Duration::from_secs(60),
        }
    }
}

impl CacheConfig {
    pub fn from_env() -> Self {
        Self::from_lookup(crate::envfile::var)
    }

    /// 環境変数相当の値を `lookup` から読んで設定を組み立てる (テストしやすいよう分離)。
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        let d = Self::default();
        let env = Env::new(lookup);
        let pterodactyl = env.get("P_SERVER_UUID").is_some();
        let home = env.get("HOME").map(PathBuf::from);
        let (dir, dir_fallbacks) = match env.get("PROXY_CACHE_DIR") {
            Some(dir) => (PathBuf::from(dir), Vec::new()),
            None => resolve_default_dir(pterodactyl, |k| env.get(k)),
        };
        Self {
            enabled: env.flag("PROXY_CACHE_ENABLED", true),
            mem_limit: env.limit("PROXY_MEM_CACHE_MB", "PROXY_MEM_TARGET_PERCENT"),
            disk_limit: env.limit("PROXY_DISK_CACHE_MB", "PROXY_DISK_TARGET_PERCENT"),
            reserve: env
                .get("PROXY_CACHE_RESERVE")
                .map_or(d.reserve, |v| Reserve::parse(&v)),
            probe_interval: env.secs("PROXY_CACHE_PROBE_SECS", d.probe_interval),
            dir,
            dir_fallbacks,
            mem_keep_free: env.mib("PROXY_MEM_KEEP_FREE_MB", d.mem_keep_free),
            disk_keep_free: env.mib("PROXY_DISK_KEEP_FREE_MB", d.disk_keep_free),
            default_ttl: env.secs("PROXY_CACHE_TTL_SECS", d.default_ttl),
            heuristic_percent: env.percent_from(
                "PROXY_CACHE_HEURISTIC_PERCENT",
                0,
                d.heuristic_percent,
            ),
            heuristic_max: env.secs("PROXY_CACHE_HEURISTIC_MAX_SECS", d.heuristic_max),
            max_stale: env.secs("PROXY_CACHE_MAX_STALE_SECS", d.max_stale),
            grace: env.secs("PROXY_CACHE_GRACE_SECS", d.grace),
            stale_wait: env.secs("PROXY_STALE_WAIT_SECS", d.stale_wait),
            max_object_size: env.mib("PROXY_CACHE_MAX_OBJECT_MB", d.max_object_size),
            mem_max_object_size: env.mib("PROXY_MEM_CACHE_MAX_OBJECT_MB", d.mem_max_object_size),
            disk_max_entries: env
                .positive("PROXY_DISK_MAX_ENTRIES")
                .map_or(d.disk_max_entries, |v| v as usize),
            disk_quota: env
                .get("PROXY_DISK_QUOTA_MB")
                .or_else(|| env.get("SERVER_DISK"))
                .and_then(|v| DiskQuota::parse(&v))
                .unwrap_or(DiskQuota::Unknown),
            quota_root: env.get("PROXY_DISK_QUOTA_ROOT").map(PathBuf::from).or(home),
            mem_alloc: env.positive("SERVER_MEMORY").map(|v| v.saturating_mul(MIB)),
            pterodactyl,
            disk_probe: env.flag("PROXY_DISK_PROBE", true),
            admission: env.flag("PROXY_CACHE_ADMISSION", d.admission),
            negative_ttl: env.secs("PROXY_NEGATIVE_TTL_SECS", d.negative_ttl),
        }
    }

    /// テスト用: キャッシュ無効設定。
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            ..Self::default()
        }
    }

    /// テスト用: 固定上限・先行確保なし・バックグラウンド更新なし。
    pub fn fixed(mem_bytes: u64, disk_bytes: u64, dir: PathBuf) -> Self {
        Self {
            enabled: true,
            mem_limit: Limit::Fixed(mem_bytes),
            disk_limit: Limit::Fixed(disk_bytes),
            reserve: Reserve::Off,
            probe_interval: Duration::ZERO,
            dir,
            ..Self::default()
        }
    }
}
