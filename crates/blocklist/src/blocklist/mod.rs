//! ドメインのブロックリスト (hosts 形式 / 1 行 1 ドメイン)。
//!
//! 出所は 2 つ: `PROXY_BLOCKLIST_FILE` (ローカルのファイル) と `PROXY_BLOCKLIST_URL`
//! (StevenBlack の hosts など。`PROXY_BLOCKLIST_REFRESH_SECS` ごとに自分で取りに行き、
//! `$HOME/.rust-http-proxy.blocklist` に保存して再起動後も使う)。両方あれば和集合。
//! 判定は正確な一致に加えて親ドメイン (`ad.example.com` は `example.com` の登録で落ちる)。
//! `PROXY_BLOCKLIST_EXEMPT` (`*.example.com` 可) に合うホストは対象外。
//! すべて `.env` の再読込で即時反映する。
//!
//! - `parse`: 一覧の解析
//! - `fetch`: URL からの取得
//! - `overrides`: 手動の上書き (状態ファイルに残る)

mod fetch;
mod overrides;
mod parse;

use std::borrow::Cow;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

use crate::clock::now_epoch;
use crate::config::Config;
use crate::sync::{LockExt, RwLockExt};
use crate::{Upstream, log_info, log_warn};

pub use fetch::fetch;
pub use overrides::{Override, clear_override, overrides, set_override, set_store};
pub use parse::parse;

/// ファイルの mtime を見る間隔。
const CHECK_INTERVAL: Duration = Duration::from_secs(60);
/// 取得失敗時の再試行間隔。
const RETRY: Duration = Duration::from_secs(600);

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Sources {
    pub file: Option<PathBuf>,
    pub url: Option<String>,
    pub refresh: Duration,
    pub exempt: Vec<String>,
}

impl Sources {
    pub fn from_config(cfg: &Config) -> Self {
        Self {
            file: cfg.blocklist_file.clone(),
            url: cfg.blocklist_url.clone(),
            refresh: cfg.blocklist_refresh,
            exempt: cfg.blocklist_exempt.clone(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.file.is_none() && self.url.is_none()
    }
}

#[derive(Default)]
struct State {
    sources: Sources,
    /// 出所が変わったので作り直してほしい
    dirty: bool,
    entries: usize,
    file_entries: usize,
    url_entries: usize,
    updated_at: u64,
    /// URL を最後に取得した (または保存済みを使った) 時刻
    fetched_at: u64,
    error: Option<String>,
}

static SET: RwLock<Option<Arc<HashSet<String>>>> = RwLock::new(None);
static EXEMPT: RwLock<Vec<String>> = RwLock::new(Vec::new());
static STATE: Mutex<State> = Mutex::new(State {
    sources: Sources {
        file: None,
        url: None,
        refresh: Duration::ZERO,
        exempt: Vec::new(),
    },
    dirty: false,
    entries: 0,
    file_entries: 0,
    url_entries: 0,
    updated_at: 0,
    fetched_at: 0,
    error: None,
});
static WAKE: Condvar = Condvar::new();
static BLOCKED: AtomicU64 = AtomicU64::new(0);

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.locked()
}

/// 出所を設定する (起動時と `.env` の再読込時)。変わっていれば監視スレッドを起こす。
pub fn configure(sources: Sources) {
    let mut st = state();
    if st.sources == sources {
        return;
    }
    *EXEMPT.write_locked() = sources.exempt.clone();
    let empty = sources.is_empty();
    st.sources = sources;
    st.dirty = true;
    drop(st);
    WAKE.notify_all();
    // 起動時は未設定でも、.env の再読込で出所が付いたらここで監視スレッドを起こす
    if !empty {
        start();
    }
}

/// 手動の上書き (一時的な許可 / 拒否)。状態ファイルの固定 256 スロットに置き、
/// いっぱいなら最も古いものを潰す。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// ブロックしない (どこにも無い)
    Clear,
    /// 一覧に載っている (`&str` は一致したエントリ)
    Listed,
    Exempt,
    OverrideBlock,
    OverrideAllow,
}

impl Verdict {
    pub fn blocked(self) -> bool {
        matches!(self, Verdict::Listed | Verdict::OverrideBlock)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Verdict::Clear => "clear",
            Verdict::Listed => "listed",
            Verdict::Exempt => "exempt",
            Verdict::OverrideBlock => "override:block",
            Verdict::OverrideAllow => "override:allow",
        }
    }
}

/// ホストとその親ドメインのどれかが `f` を満たすか。
pub(crate) fn walk(host: &str, mut f: impl FnMut(&str) -> bool) -> bool {
    let mut cur = host;
    loop {
        if f(cur) {
            return true;
        }
        match cur.split_once('.') {
            Some((_, rest)) if rest.contains('.') => cur = rest,
            _ => return false,
        }
    }
}

/// ホスト名の末尾 `.` を落とし、ASCII 大文字があるときだけ小文字化する (T45.41)。
#[inline]
fn normalize_host(host: &str) -> Cow<'_, str> {
    let trimmed = host.trim_end_matches('.');
    if trimmed.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Owned(trimmed.to_ascii_lowercase())
    } else {
        Cow::Borrowed(trimmed)
    }
}

/// ホストの判定 (数えない)。`host` はポートなし。
pub fn check(host: &str) -> Verdict {
    // T45.41: `SET.read_locked()` は 1 回だけ取り、上書き 0 件なら `OVERRIDES` のロックも省く
    let guard = SET.read_locked();
    let set = guard.as_ref().filter(|s| !s.is_empty());
    let has_overrides = !overrides::is_empty();
    if set.is_none() && !has_overrides {
        return Verdict::Clear;
    }
    let host = normalize_host(host);
    if host.is_empty() {
        return Verdict::Clear;
    }
    if has_overrides {
        match overrides::lookup(&host) {
            Some(true) => return Verdict::OverrideBlock,
            Some(false) => return Verdict::OverrideAllow,
            None => {}
        }
    }
    let Some(set) = set else {
        return Verdict::Clear;
    };
    let exempt = EXEMPT.read_locked();
    verdict(set, &exempt, &host)
}

/// 一覧と対象外のパターンからの判定 (`host` はポートなしの小文字。T34.64 で [`check`] から出した)。
/// 対象外に合えば `Exempt`、一覧のどれか (親ドメインを含む) に当たれば `Listed`。
#[inline]
fn verdict(set: &HashSet<String>, exempt: &[String], host: &str) -> Verdict {
    if exempt.iter().any(|p| crate::acl::match_pattern(p, host)) {
        return Verdict::Exempt;
    }
    if walk(host, |h| set.contains(h)) {
        Verdict::Listed
    } else {
        Verdict::Clear
    }
}

/// このホストがブロック対象か。`host` はポートなしの小文字。対象なら数える。
pub fn is_blocked(host: &str) -> bool {
    let blocked = check(host).blocked();
    if blocked {
        BLOCKED.fetch_add(1, Ordering::Relaxed);
    }
    blocked
}

/// 登録件数。
pub fn len() -> usize {
    SET.read_locked().as_ref().map_or(0, |s| s.len())
}

pub fn blocked_total() -> u64 {
    BLOCKED.load(Ordering::Relaxed)
}

/// URL から取った一覧の保存先 (`$HOME/.rust-http-proxy.blocklist`。再起動後も使う)。
fn cache_path() -> Option<PathBuf> {
    crate::envfile::env_path().map(|p| p.with_file_name(".rust-http-proxy.blocklist"))
}

fn mtime(path: &Path) -> Option<u64> {
    std::fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

/// 一覧を組み直す: ファイル ([`load_file`]) → URL ([`load_url`]) → 表に置いて記録 ([`record`])。
/// T34.64 で 3 段に割った (順と文面は前と同じ)。
fn rebuild(upstream: &Upstream, timeout: Duration, fetch_url: bool) {
    let sources = state().sources.clone();
    let mut set = HashSet::new();
    let mut file_entries = 0;
    let mut url_entries = 0;
    let mut error = None;

    if let Some(path) = &sources.file {
        match load_file(path) {
            Ok(parsed) => {
                file_entries = parsed.len();
                set.extend(parsed);
            }
            Err(e) => error = Some(e),
        }
    }

    let mut fetched_now = false;
    if let Some(url) = &sources.url {
        let loaded = load_url(url, upstream, timeout, fetch_url);
        fetched_now = loaded.fetched_now;
        if let Some(e) = loaded.error {
            error = Some(e);
        }
        if let Some(parsed) = loaded.parsed {
            url_entries = parsed.len();
            set.extend(parsed);
        }
    }

    let entries = set.len();
    *SET.write_locked() = Some(Arc::new(set));
    let tried = fetch_url && sources.url.is_some();
    record(
        &sources,
        (entries, file_entries, url_entries),
        error,
        fetched_now,
        tried,
    );
}

/// `PROXY_BLOCKLIST_FILE` を読んで解析する。読めなければ `"<道>: <理由>"`。
fn load_file(path: &Path) -> Result<HashSet<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(parse(&text)),
        Err(e) => Err(format!("{}: {}", path.display(), e)),
    }
}

/// [`load_url`] の結果。
struct UrlLoad {
    /// 解析した一覧 (取れず、保存済みも無ければ `None`)
    parsed: Option<HashSet<String>>,
    /// いま取りに行って取れた
    fetched_now: bool,
    /// 取りに行って失敗した理由 (`"<url>: <理由>"`)
    error: Option<String>,
}

/// `PROXY_BLOCKLIST_URL` を (`fetch_url` なら) 取りに行き、取れたら保存する。取れなかったか
/// 取りに行かなかったときは、保存済みの写しを使う。
fn load_url(url: &str, upstream: &Upstream, timeout: Duration, fetch_url: bool) -> UrlLoad {
    let cache = cache_path();
    let mut text = None;
    let mut fetched_now = false;
    let mut error = None;
    if fetch_url {
        let started = Instant::now();
        match fetch(url, upstream, timeout) {
            Ok(body) => {
                let body = String::from_utf8_lossy(&body).into_owned();
                if let Some(p) = &cache
                    && let Err(e) = write_atomic(p, &body)
                {
                    log_warn!(None, "blocklist: could not save {}: {}", p.display(), e);
                }
                log_info!(
                    None,
                    "blocklist: fetched {} ({} bytes in {:.1}s)",
                    url,
                    body.len(),
                    started.elapsed().as_secs_f64()
                );
                fetched_now = true;
                text = Some(body);
            }
            Err(e) => {
                log_warn!(None, "blocklist: fetch {} failed: {}", url, e);
                error = Some(format!("{}: {}", url, e));
            }
        }
    }
    if text.is_none()
        && let Some(p) = &cache
        && let Ok(saved) = std::fs::read_to_string(p)
    {
        text = Some(saved);
    }
    UrlLoad {
        parsed: text.map(|t| parse(&t)),
        fetched_now,
        error,
    }
}

/// 一時ファイルへ書いてから `rename` で差し替える原子的保存 (T45.42)。
fn write_atomic(path: &Path, content: &str) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(format!(".tmp.{}", std::process::id()));
    let tmp_path = PathBuf::from(tmp);
    if let Err(e) = std::fs::write(&tmp_path, content) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }
    Ok(())
}

/// 次に URL を取りに行く基準の時刻 (`State::fetched_at`)。監視スレッドは
/// `fetched_at + refresh` を過ぎたら取りに行く。
///
/// - いま取れた: 組み直した時刻 (`updated_at`)
/// - 取りに行って失敗した: [`RETRY`] 後にもう一度 (`now - refresh + RETRY`)
/// - 取りに行かなかった: 前のまま (`prev`)
fn next_fetch_at(
    fetched_now: bool,
    tried: bool,
    updated_at: u64,
    now: u64,
    refresh: Duration,
    prev: u64,
) -> u64 {
    if fetched_now {
        updated_at
    } else if tried {
        now.saturating_sub(refresh.as_secs()) + RETRY.as_secs()
    } else {
        prev
    }
}

/// 組み直した結果を `/status` の状態に残し、ログと出来事の時系列 (T14.11) に 1 件ずつ出す。
/// `counts` は (全体, ファイル, URL) の件数。
fn record(
    sources: &Sources,
    counts: (usize, usize, usize),
    error: Option<String>,
    fetched_now: bool,
    tried: bool,
) {
    let (entries, file_entries, url_entries) = counts;
    let mut st = state();
    st.entries = entries;
    st.file_entries = file_entries;
    st.url_entries = url_entries;
    st.updated_at = now_epoch();
    st.error = error;
    // 失敗のときは RETRY 後にもう一度 (時刻は前と同じく、組み直した時刻とは別に読む)
    let now = if fetched_now || !tried {
        st.updated_at
    } else {
        now_epoch()
    };
    st.fetched_at = next_fetch_at(
        fetched_now,
        tried,
        st.updated_at,
        now,
        sources.refresh,
        st.fetched_at,
    );
    log_info!(
        None,
        "blocklist: {} domains (file {}, url {}){}",
        entries,
        file_entries,
        url_entries,
        st.error
            .as_ref()
            .map(|e| format!("; last error: {}", e))
            .unwrap_or_default()
    );
    // 出来事の時系列に 1 件 (取得の成否と件数。組み直したときだけ通る。T14.11)
    crate::events::push(
        crate::events::EventKind::Blocklist,
        &format!(
            "{} domains (file {}, url {}){}",
            entries,
            file_entries,
            url_entries,
            st.error
                .as_ref()
                .map(|e| format!("; error: {}", e))
                .unwrap_or_default()
        ),
    );
}

/// 監視スレッドの起動に必要なもの (出所が後から設定されたときに使う)。
static STARTER: std::sync::OnceLock<(Arc<Upstream>, Duration)> = std::sync::OnceLock::new();
static RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 監視スレッドを起動する。出所が未設定なら起動しない (`.env` の再読込で設定されたら
/// [`configure`] から起動される)。
pub fn spawn(upstream: Arc<Upstream>, timeout: Duration) -> Option<thread::JoinHandle<()>> {
    let _ = STARTER.set((upstream, timeout));
    if state().sources.is_empty() {
        return None;
    }
    start()
}

/// 出所が設定されていて、まだ動いていなければ監視スレッドを起こす。
fn start() -> Option<thread::JoinHandle<()>> {
    use std::sync::atomic::Ordering;
    let (upstream, timeout) = STARTER.get()?;
    if RUNNING.swap(true, Ordering::SeqCst) {
        return None;
    }
    let (upstream, timeout) = (Arc::clone(upstream), *timeout);
    thread::Builder::new()
        .name("blocklist".into())
        .spawn(move || {
            let mut seen_mtime: Option<u64> = None;
            loop {
                let (sources, dirty) = {
                    let mut st = state();
                    let dirty = st.dirty;
                    st.dirty = false;
                    (st.sources.clone(), dirty)
                };
                if sources.is_empty() {
                    if dirty {
                        *SET.write_locked() = None;
                        let mut st = state();
                        st.entries = 0;
                        st.file_entries = 0;
                        st.url_entries = 0;
                        st.error = None;
                    }
                } else {
                    let file_mtime = sources.file.as_deref().and_then(mtime);
                    let file_changed = file_mtime != seen_mtime;
                    seen_mtime = file_mtime;
                    let (fetched_at, refresh) = (state().fetched_at, sources.refresh.as_secs());
                    let saved_mtime = cache_path().as_deref().and_then(mtime).unwrap_or(0);
                    let now = now_epoch();
                    // 起動直後は保存済みが新しければそれを使い、期限が来たら取りに行く
                    let base = fetched_at.max(saved_mtime);
                    let url_due = sources.url.is_some() && now.saturating_sub(base) >= refresh;
                    if dirty || file_changed || url_due {
                        rebuild(&upstream, timeout, url_due);
                        if !url_due && sources.url.is_some() && state().fetched_at == 0 {
                            state().fetched_at = saved_mtime;
                        }
                    }
                }
                let guard = state();
                let _ = WAKE.wait_timeout(guard, CHECK_INTERVAL);
            }
        })
        .ok()
}

/// `/status` の `"blocklist"` 要素。
pub fn status_json() -> String {
    let st = state();
    let q = crate::json::quote;
    format!(
        "{{\"entries\":{},\"file\":{},\"file_entries\":{},\"url\":{},\"url_entries\":{},\"refresh_secs\":{},\"updated_at\":{},\"fetched_at\":{},\"exempt\":[{}],\"blocked\":{},\"error\":{},\"overrides\":[{}]}}",
        st.entries,
        st.sources
            .file
            .as_ref()
            .map(|p| q(&p.display().to_string()))
            .unwrap_or_else(|| "null".into()),
        st.file_entries,
        st.sources
            .url
            .as_ref()
            .map(|u| q(u))
            .unwrap_or_else(|| "null".into()),
        st.url_entries,
        st.sources.refresh.as_secs(),
        st.updated_at,
        st.fetched_at,
        st.sources
            .exempt
            .iter()
            .map(|e| q(e))
            .collect::<Vec<_>>()
            .join(","),
        BLOCKED.load(Ordering::Relaxed),
        st.error
            .as_ref()
            .map(|e| q(e))
            .unwrap_or_else(|| "null".into()),
        overrides()
            .iter()
            .map(Override::json)
            .collect::<Vec<_>>()
            .join(","),
    )
}

#[cfg(test)]
mod tests;
