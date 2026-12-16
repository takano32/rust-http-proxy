//! SIGTERM / SIGINT で、統計を状態ファイルに書き、`ballast.reserve` を切り詰めてから終了する。
//!
//! Pterodactyl (Wings) はシグナルで停止する。ハンドラ内で使えるのは async-signal-safe な
//! 関数だけなので、ハンドラは self-pipe に 1 バイト書くだけにし、待っているスレッドが
//! 後始末 ([`install`] に渡した処理) を行う。後始末が [`GRACE`] を超えたら、あるいは 2 回目の
//! シグナルが来たら、バラストだけ `truncate(2)` して即座に `_exit(2)` する。

use std::ffi::{CString, c_int};
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::thread;
use std::time::Duration;

use crate::log_info;

/// 後始末に許す時間。Wings 側の停止猶予より十分短くしておく。
pub const GRACE: Duration = Duration::from_secs(3);

static BALLAST: OnceLock<CString> = OnceLock::new();
static PIPE_WR: AtomicI32 = AtomicI32::new(-1);
static SIGNALED: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
mod imp {
    use std::ffi::{c_char, c_int, c_void};

    unsafe extern "C" {
        pub fn signal(sig: c_int, handler: usize) -> usize;
        pub fn truncate(path: *const c_char, len: i64) -> c_int;
        pub fn _exit(code: c_int) -> !;
        #[cfg(not(target_os = "linux"))]
        pub fn pipe(fds: *mut c_int) -> c_int;
        #[cfg(target_os = "linux")]
        pub fn pipe2(fds: *mut c_int, flags: c_int) -> c_int;
        pub fn close(fd: c_int) -> c_int;
        #[cfg(any(not(target_os = "linux"), test))]
        pub fn fcntl(fd: c_int, cmd: c_int, arg: c_int) -> c_int;
        pub fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
        pub fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;
    }

    pub const SIGINT: c_int = 2;
    pub const SIGPIPE: c_int = 13;
    pub const SIGTERM: c_int = 15;
    /// `signal(2)` の既定の扱い (`SIG_DFL`)
    pub const SIG_DFL: usize = 0;
    #[cfg(target_os = "linux")]
    pub const O_CLOEXEC: c_int = 0o2000000;
    #[cfg(test)]
    pub const F_GETFD: c_int = 1;
    #[cfg(not(target_os = "linux"))]
    pub const F_SETFD: c_int = 2;
    #[cfg(any(not(target_os = "linux"), test))]
    pub const FD_CLOEXEC: c_int = 1;
}

/// `FD_CLOEXEC` 付きで自己パイプを作る (T45.26)。
///
/// Linux は `pipe2(O_CLOEXEC)` で原子に立て、他 Unix (darwin 等) は `pipe` + `fcntl(F_SETFD)`。
#[cfg(unix)]
fn make_cloexec_pipe() -> Option<[c_int; 2]> {
    let mut fds = [-1 as c_int; 2];
    #[cfg(target_os = "linux")]
    {
        // SAFETY: 2 要素の配列を渡す。失敗なら -1。
        if unsafe { imp::pipe2(fds.as_mut_ptr(), imp::O_CLOEXEC) } != 0 {
            return None;
        }
        Some(fds)
    }
    #[cfg(not(target_os = "linux"))]
    {
        // SAFETY: 2 要素の配列を渡す。失敗なら -1。
        if unsafe { imp::pipe(fds.as_mut_ptr()) } != 0 {
            return None;
        }
        for &fd in &fds {
            // SAFETY: 開いたばかりのパイプ記述子に FD_CLOEXEC を立てる。
            if unsafe { imp::fcntl(fd, imp::F_SETFD, imp::FD_CLOEXEC) } < 0 {
                // SAFETY: 失敗時は両端とも閉じて漏らさない。
                unsafe {
                    imp::close(fds[0]);
                    imp::close(fds[1]);
                }
                return None;
            }
        }
        Some(fds)
    }
}

/// 自己パイプを作って `spawn` に読み口を渡し、起動に失敗したら `PIPE_WR` を `-1` に戻して
/// 両端の FD を確実に閉じる (T45.26)。
#[cfg(unix)]
fn setup_self_pipe<F>(spawn: F) -> Option<[c_int; 2]>
where
    F: FnOnce(c_int) -> std::io::Result<()>,
{
    setup_self_pipe_with(spawn, |fd| {
        // SAFETY: スレッド起動に失敗したので両端とも誰も所有していない。確実に閉じる。
        unsafe {
            imp::close(fd);
        }
    })
}

#[cfg(unix)]
fn setup_self_pipe_with<F, C>(spawn: F, mut close_fd: C) -> Option<[c_int; 2]>
where
    F: FnOnce(c_int) -> std::io::Result<()>,
    C: FnMut(c_int),
{
    let fds = make_cloexec_pipe()?;
    let rd = fds[0];
    let wr = fds[1];
    PIPE_WR.store(wr, Ordering::SeqCst);
    if spawn(rd).is_err() {
        PIPE_WR.store(-1, Ordering::SeqCst);
        close_fd(rd);
        close_fd(wr);
    }
    Some(fds)
}

/// 読み手が先に閉じたパイプへ書いたら、ふつうの CLI と同じく**黙って終わる**ようにする
/// (`SIGPIPE` を既定の扱いに戻す。T28.48)。Rust は起動時に `SIGPIPE` を無視にするので、
/// `rust-http-proxy --check | head` は `println!` が `EPIPE` でパニックしていた。
/// **印字して終わる口 (`--check`) だけで呼ぶ** (プロキシとして動くときはソケットの `EPIPE` を
/// エラーとして受け取りたいので、無視のままにする)。
pub fn quiet_on_closed_pipe() {
    #[cfg(unix)]
    // SAFETY: シグナルの扱いを既定に戻すだけで、ハンドラは登録しない
    unsafe {
        imp::signal(imp::SIGPIPE, imp::SIG_DFL);
    }
}

/// バラストを切り詰めて即座に終了する (async-signal-safe)。
#[cfg(unix)]
fn truncate_and_exit() -> ! {
    if let Some(path) = BALLAST.get() {
        // SAFETY: NUL 終端の静的な文字列を渡すだけ。失敗しても何もしない。
        unsafe {
            imp::truncate(path.as_ptr(), 0);
        }
    }
    // SAFETY: プロセスを即座に終了する (デストラクタは走らない)。
    unsafe { imp::_exit(0) }
}

#[cfg(unix)]
extern "C" fn on_signal(_sig: c_int) {
    // 2 回目、または待ち受けスレッドが無いなら即座に終わる
    if SIGNALED.swap(true, Ordering::SeqCst) {
        truncate_and_exit();
    }
    let fd = PIPE_WR.load(Ordering::SeqCst);
    if fd < 0 {
        truncate_and_exit();
    }
    let byte = 1u8;
    // SAFETY: write(2) は async-signal-safe。1 バイト書くだけで、失敗は無視する。
    let n = unsafe { imp::write(fd, &byte as *const u8 as *const _, 1) };
    if n != 1 {
        truncate_and_exit();
    }
}

/// SIGTERM / SIGINT のハンドラを登録する。`ballast` は終了時に空にするファイル (あれば)。
/// `on_stop` はシグナル後に別スレッドで 1 回だけ呼ばれ、終わるか [`GRACE`] を過ぎたら終了する。
pub fn install(ballast: Option<&Path>, on_stop: Box<dyn FnOnce() + Send>) {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        if let Some(b) = ballast
            && let Ok(c) = CString::new(b.as_os_str().as_bytes())
        {
            let _ = BALLAST.set(c);
        }
        let _ = setup_self_pipe(|rd| {
            thread::Builder::new()
                .name("shutdown".into())
                .spawn(move || {
                    let mut byte = 0u8;
                    loop {
                        // SAFETY: 1 バイトの有効なバッファ。EINTR なら読み直す。
                        let n = unsafe { imp::read(rd, &mut byte as *mut u8 as *mut _, 1) };
                        if n == 1 {
                            break;
                        }
                        if n == 0 {
                            return;
                        }
                    }
                    log_info!(None, "stop signal received; saving state");
                    // 後始末は別スレッドで走らせ、GRACE を過ぎたら待たずに終わる
                    let done = std::sync::Arc::new(AtomicBool::new(false));
                    let d = std::sync::Arc::clone(&done);
                    let _ = thread::Builder::new()
                        .name("on-stop".into())
                        .spawn(move || {
                            on_stop();
                            d.store(true, Ordering::SeqCst);
                        });
                    let deadline = std::time::Instant::now() + GRACE;
                    while !done.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
                        thread::sleep(Duration::from_millis(20));
                    }
                    if !done.load(Ordering::SeqCst) {
                        log_info!(None, "state save did not finish within {:?}", GRACE);
                    }
                    truncate_and_exit();
                })
                .map(|_| ())
        });
        let handler = on_signal as extern "C" fn(c_int) as usize;
        // SAFETY: ハンドラは async-signal-safe な関数しか呼ばない。
        unsafe {
            imp::signal(imp::SIGTERM, handler);
            imp::signal(imp::SIGINT, handler);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (ballast, on_stop);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// T45.26: 生成した自己パイプの両端に `FD_CLOEXEC` が立っていること。
    #[test]
    fn self_pipe_has_cloexec_on_both_ends() {
        let fds = make_cloexec_pipe().expect("pipe2 / pipe + fcntl");
        for &fd in &fds {
            // SAFETY: 開いたばかりの有効なパイプ記述子。
            let flags = unsafe { imp::fcntl(fd, imp::F_GETFD, 0) };
            assert!(flags >= 0, "fcntl(F_GETFD) failed for fd {fd}");
            assert_ne!(
                flags & imp::FD_CLOEXEC,
                0,
                "FD_CLOEXEC must be set on fd {fd} (flags={flags:#x})"
            );
        }
        // SAFETY: テストで作ったパイプを閉じる。
        unsafe {
            imp::close(fds[0]);
            imp::close(fds[1]);
        }
    }

    /// T45.26: `shutdown` スレッド起動失敗時に両端の FD が閉じられ `PIPE_WR` が `-1` に戻ること。
    #[test]
    fn spawn_failure_closes_pipe_fds_and_resets_pipe_wr() {
        let mut closed = Vec::new();
        let mut wr_during_spawn = -1;
        let fds = setup_self_pipe_with(
            |_rd| {
                wr_during_spawn = PIPE_WR.load(Ordering::SeqCst);
                Err(std::io::Error::other("simulated spawn failure"))
            },
            |fd| {
                closed.push(fd);
                // SAFETY: テストで作った自己パイプの端を実際に閉じる。
                unsafe {
                    imp::close(fd);
                }
            },
        )
        .expect("make_cloexec_pipe should succeed");
        assert_eq!(wr_during_spawn, fds[1]);
        assert_eq!(PIPE_WR.load(Ordering::SeqCst), -1);
        assert_eq!(closed, vec![fds[0], fds[1]]);
    }
}
