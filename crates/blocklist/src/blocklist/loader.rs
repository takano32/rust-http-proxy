//! ブロックリストのファイル・URL 読込と原子的保存 (T46.71/T46.31 で `mod.rs` から分離)。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::{RETRY, Sources, cache_path, fetch, parse, state};
use crate::clock::now_epoch;
use crate::{Upstream, log_info, log_warn};

/// `PROXY_BLOCKLIST_FILE` を読んで解析する。読めなければ `"<道>: <理由>"`。
pub(super) fn load_file(path: &Path) -> Result<HashSet<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(parse(&text)),
        Err(e) => Err(format!("{}: {}", path.display(), e)),
    }
}

/// [`load_url`] の結果。
pub(super) struct UrlLoad {
    /// 解析した一覧 (取れず、保存済みも無ければ `None`)
    pub(super) parsed: Option<HashSet<String>>,
    /// いま取りに行って取れた
    pub(super) fetched_now: bool,
    /// 取りに行って失敗した理由 (`"<url>: <理由>"`)
    pub(super) error: Option<String>,
}

/// `PROXY_BLOCKLIST_URL` を (`fetch_url` なら) 取りに行き、取れたら保存する。取れなかったか
/// 取りに行かなかったときは、保存済みの写しを使う。
pub(super) fn load_url(
    url: &str,
    upstream: &Upstream,
    timeout: Duration,
    fetch_url: bool,
) -> UrlLoad {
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
pub(super) fn write_atomic(path: &Path, content: &str) -> std::io::Result<()> {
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
pub(super) fn next_fetch_at(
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
pub(super) fn record(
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
