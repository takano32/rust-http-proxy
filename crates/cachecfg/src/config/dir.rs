//! 既定のキャッシュディレクトリ選択と書き込み可否判定 (T46.72 で `config.rs` から分離)。

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use super::CacheConfig;

/// 既定のキャッシュディレクトリ。書き込める最初の候補を選ぶ。
///
/// 1. `/var/cache/rust-http-proxy` (root で動かす場合)
/// 2. `$XDG_CACHE_HOME/rust-http-proxy` または `~/.cache/rust-http-proxy`
/// 3. `$TMPDIR/rust-http-proxy-cache` (tmpfs のことが多いので最後の手段)
///
/// Pterodactyl ではコンテナが起動ごとに作り直され `/home/container` だけが残るので、
/// 2 を最優先にする。
///
/// `HOME` と `XDG_CACHE_HOME` は `lookup` (`.env` 込み) から読む (T35.8。0.35 までは
/// プロセスの環境変数だけを見ていたので、`.env` に `HOME` を書くと割当の根 (`quota_root`) と
/// 食い違った)。**選ぶだけで何も作らない** (作るのは実際に使うとき = ディスクの層の初期化)。
///
/// 2 つ目は、選んだ候補を開けなかったときに順に試す残り (選んだ候補より後ろの候補と、
/// 最後の一時ディレクトリ。T36.10)。書けそうに見えても作るのに失敗することはある
/// (途中が切れたシンボリックリンクなど)。
pub fn resolve_default_dir(
    pterodactyl: bool,
    lookup: impl Fn(&str) -> Option<String>,
) -> (PathBuf, Vec<PathBuf>) {
    pick_default_dir(
        pterodactyl,
        |k| lookup(k).map(OsString::from),
        is_writable_dir,
    )
}

/// [`resolve_default_dir`] の候補の順の判断 (環境変数の読みと「書けるか」を引数で受ける。
/// T34.85)。`writable` は最初に真を返した候補で止まる (その先の候補は聞かない)。
/// 2 つ目は選んだ候補より後ろの候補と、最後の一時ディレクトリ (T36.10)。
pub(super) fn pick_default_dir(
    pterodactyl: bool,
    var: impl Fn(&str) -> Option<OsString>,
    writable: impl Fn(&Path) -> bool,
) -> (PathBuf, Vec<PathBuf>) {
    let mut candidates: Vec<PathBuf> = Vec::new();
    let home = var("HOME").filter(|v| !v.is_empty());
    // Pterodactyl では残るのはボリューム ($HOME) だけなので、イメージが XDG_CACHE_HOME を
    // どこかに向けていても無視する
    let xdg = var("XDG_CACHE_HOME").filter(|v| !v.is_empty() && !pterodactyl);
    if let Some(xdg) = xdg {
        candidates.push(PathBuf::from(xdg).join("rust-http-proxy"));
    } else if let Some(home) = home {
        candidates.push(PathBuf::from(home).join(".cache/rust-http-proxy"));
    }
    if cfg!(unix) {
        let var_cache = PathBuf::from("/var/cache/rust-http-proxy");
        if pterodactyl {
            candidates.push(var_cache);
        } else {
            candidates.insert(0, var_cache);
        }
    }
    let last = CacheConfig::default().dir;
    match candidates.iter().position(|c| writable(c.as_path())) {
        Some(i) => {
            let mut rest = candidates.split_off(i);
            let dir = rest.remove(0);
            rest.push(last);
            (dir, rest)
        }
        None => (last, Vec::new()),
    }
}

/// `dir` を使えそうか (在れば書けて入れるか、無ければいちばん近い在る祖先に作れそうか)。
///
/// **作らないし書かない** (T35.8。0.35 までは `create_dir_all` して `.write-test` を書いていたので、
/// 設定を読むだけ (`--check` も) で候補のディレクトリができた)。見るのは `access(2)` だけ。
pub(super) fn is_writable_dir(dir: &Path) -> bool {
    let mut at = dir;
    loop {
        match fs::metadata(at) {
            Ok(m) => return m.is_dir() && can_write_into(at),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => match at.parent() {
                Some(parent) if !parent.as_os_str().is_empty() => at = parent,
                _ => return false,
            },
            Err(_) => return false,
        }
    }
}

/// `access(dir, W_OK | X_OK)`: このプロセスがディレクトリに名前を足せるか (読み取り専用の
/// ファイルシステムなら偽)。
#[cfg(unix)]
fn can_write_into(dir: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    const W_OK: i32 = 2;
    const X_OK: i32 = 1;
    unsafe extern "C" {
        fn access(path: *const std::ffi::c_char, mode: i32) -> i32;
    }
    let Ok(path) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `path` は NUL 終端の文字列で、呼ぶ間は生きている。`access` は読むだけ
    unsafe { access(path.as_ptr(), W_OK | X_OK) == 0 }
}

#[cfg(not(unix))]
fn can_write_into(dir: &Path) -> bool {
    fs::metadata(dir).is_ok_and(|m| !m.permissions().readonly())
}
