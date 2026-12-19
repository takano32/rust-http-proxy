//! この環境で**何が読めるか** (T14.15)。
//!
//! 統計の `null` や `partial` は「無かった」のか「読めなかった」のかで意味が違う
//! (T14.3 のスレッドの標本、T14.5 の `TCP_INFO`、T14.12 の cgroup の統計)。
//! データを読む人がそれを毎回推測しなくて済むように、**読めるかどうかを先に 1 か所で答える**。
//!
//! | 項目 | 何が読めるか | 読めないと何が `null` / `partial` になるか |
//! |---|---|---|
//! | `proc_syscall` | `/proc/self/task/<tid>/syscall` | スレッドが今どのシステムコールに居るか (T14.3) |
//! | `tcp_info` | `getsockopt(SOL_TCP, TCP_INFO)` | カーネルの RTT と再送 (T14.5) |
//! | `cgroup_cpu` | cgroup の `cpu.stat` | CPU の絞り (`nr_throttled`。T14.12) |
//! | `cgroup_pressure` | cgroup の `cpu.pressure` | PSI (隣に CPU を取られている割合。T14.12) |
//! | `ipv6_route` | `/proc/net/ipv6_route` の既定経路 | IPv6 で出られるか (T12.1 / T14.5 の読み方) |
//! | `resolver_ms` | `example.com` を 1 回引く所要 ms | リゾルバが生きているか (失敗は `null`) |
//! | `home_writable` | `$HOME` に書けるか | 状態ファイル・ブロックリストの保存 |
//! | `proc_schedstat` | `/proc/self/task/<tid>/schedstat` | 走れるのに走れなかった時間 (`/profile` の `run_delay_us`。T15.0) と役割ごとの CPU の ns (`cpu_source`。T41.2) |
//!
//! 並びは `flags()` / `to_json()` / `--check` の印字と同じ (新しい項目は**末尾**に足す)。
//!
//! **判定は起動時 1 回 + 1 時間ごと**で、要求の経路では触らない (`/status` と `/config` は
//! 覚えてある結果を読むだけ)。専用のスレッドは立てず、`.env` の監視スレッドの一巡
//! (最長 30 秒) のついでに測り直す。Linux 以外では `/proc` も cgroup も無いので
//! それぞれ `false` になる。

use std::fs;
use std::net::ToSocketAddrs;
use std::path::Path;
use std::sync::RwLock;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::clock::now_epoch;
use crate::sync::RwLockExt;

/// 測り直す間隔 (起動時 1 回 + これごと)。
pub const REFRESH: Duration = Duration::from_secs(3600);

/// 名前解決の締め切り。`getaddrinfo` 自体は止められないので、別スレッドで引いて
/// こちら側だけ待つのをやめる (引けない名前は 1 回 約 2 秒かかる実測がある)。
const RESOLVER_DEADLINE: Duration = Duration::from_secs(2);

/// 測るのに使う名前。**`localhost` ではない名前**を 1 つ引いて、
/// `/etc/resolv.conf` の nameserver まで往復する時間を見る。
const PROBE_NAME: &str = "example.com";

/// この環境で読めるもの。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Capabilities {
    /// `/proc/self/task/<tid>/syscall` が読める (T14.3 のスレッドの標本)
    pub proc_syscall: bool,
    /// 待ち受けソケットに `getsockopt(SOL_TCP, TCP_INFO)` が通る (T14.5 の RTT と再送)
    pub tcp_info: bool,
    /// `/status` の `kernel.cgroup_cpu` が読む `cpu.stat` がある (T14.12 の CPU の絞り)。
    ///
    /// 読む側は cgroup v2 の階層 (`0::/…`) を根まで遡って、絞りの欄のある `cpu.stat` を
    /// 探す ([`super::cgroup::cgroup_cpu_path`])。判定もそれと**同じ道**で決める (T28.11。
    /// それまでは v1 の `cpu` コントローラの `cpu.stat` でも真になり、\[ok\] なのに値は `null` だった)
    pub cgroup_cpu: bool,
    /// 自分の cgroup に `cpu.pressure` がある (T14.12 の PSI)
    pub cgroup_pressure: bool,
    /// `/proc/net/ipv6_route` に既定経路がある (IPv6 で外へ出られる)
    pub ipv6_route: bool,
    /// 名前を 1 つ引くのにかかった ms (失敗・締め切り超過は `None`)
    pub resolver_ms: Option<u64>,
    /// `$HOME` に一時ファイルを書いて消せる (状態ファイル `.rrd` の置き場)
    pub home_writable: bool,
    /// 最後に測った時刻 (epoch 秒)
    pub checked_at: u64,
    /// `/proc/self/task/<tid>/schedstat` が読める (T15.0 の `run_delay_us`)。
    /// **並びの末尾に足す** (`--check` の印字も JSON の鍵も既存の順を動かさない)
    pub proc_schedstat: bool,
}

impl Capabilities {
    /// 読めなかったものの名前 (`resolver_ms` は含めない。空なら `--check` は 0 で終わる)。
    /// 名前解決を外すのは、リゾルバが遅い / 外に出られない環境でも
    /// プロキシとしては動く (そして それ自体が測りたい数字) ため。
    pub fn missing(&self) -> Vec<&'static str> {
        [
            ("proc_syscall", self.proc_syscall),
            ("tcp_info", self.tcp_info),
            ("cgroup_cpu", self.cgroup_cpu),
            ("cgroup_pressure", self.cgroup_pressure),
            ("ipv6_route", self.ipv6_route),
            ("home_writable", self.home_writable),
            ("proc_schedstat", self.proc_schedstat),
        ]
        .into_iter()
        .filter(|(_, ok)| !ok)
        .map(|(name, _)| name)
        .collect()
    }

    /// 真偽の 7 項目 (名前と値。`--check` の印字と JSON で同じ順に並べる)。
    pub fn flags(&self) -> [(&'static str, bool); 7] {
        [
            ("proc_syscall", self.proc_syscall),
            ("tcp_info", self.tcp_info),
            ("cgroup_cpu", self.cgroup_cpu),
            ("cgroup_pressure", self.cgroup_pressure),
            ("ipv6_route", self.ipv6_route),
            ("home_writable", self.home_writable),
            ("proc_schedstat", self.proc_schedstat),
        ]
    }

    pub fn to_json(&self) -> String {
        format!(
            "{{\"proc_syscall\":{},\"tcp_info\":{},\"cgroup_cpu\":{},\"cgroup_pressure\":{},\
             \"ipv6_route\":{},\"resolver_ms\":{},\"home_writable\":{},\"checked_at\":{},\
             \"proc_schedstat\":{}}}",
            self.proc_syscall,
            self.tcp_info,
            self.cgroup_cpu,
            self.cgroup_pressure,
            self.ipv6_route,
            self.resolver_ms
                .map(|ms| ms.to_string())
                .unwrap_or_else(|| "null".to_string()),
            self.home_writable,
            self.checked_at,
            self.proc_schedstat,
        )
    }
}

/// 最後に測った結果 (まだなら `None`)。要求の経路はここを読むだけ。
static CURRENT: RwLock<Option<Capabilities>> = RwLock::new(None);

/// 待ち受けソケットの記述子 (`TCP_INFO` を試す相手)。`-1` = まだ (`--check` では立てない)。
#[cfg(target_os = "linux")]
static LISTENER_FD: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

/// `TCP_INFO` を試す相手として自分の待ち受けソケットを覚える (起動時に 1 回)。
/// プロセスが終わるまで開いたままの記述子なので、番号だけ持っておけばよい。
pub fn set_listener(listener: &std::net::TcpListener) {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        LISTENER_FD.store(listener.as_raw_fd(), std::sync::atomic::Ordering::Relaxed);
    }
    #[cfg(not(target_os = "linux"))]
    let _ = listener;
}

/// 最後に測った結果 (まだ 1 回も測っていなければ `None`)。
pub fn current() -> Option<Capabilities> {
    *CURRENT.read_locked()
}

/// `/status` と `/config` 用。まだ測っていなければ `null`。
pub fn status_json() -> String {
    current()
        .map(|c| c.to_json())
        .unwrap_or_else(|| "null".to_string())
}

/// 測って覚える。**`/proc` などの速い判定を先に覚えてから**名前解決を測る
/// (名前解決だけは最大 [`RESOLVER_DEADLINE`] かかるので、その間も `/status` に出るように)。
pub fn refresh() -> Capabilities {
    let mut caps = probe_fast();
    *CURRENT.write_locked() = Some(caps);
    caps.resolver_ms = resolver_ms();
    caps.checked_at = now_epoch();
    *CURRENT.write_locked() = Some(caps);
    caps
}

/// 名前解決まで含めて 1 回測る (`--check` 用。覚えはしない)。
pub fn probe() -> Capabilities {
    let mut caps = probe_fast();
    caps.resolver_ms = resolver_ms();
    caps
}

/// 名前解決以外 (どれも数十 us)。
fn probe_fast() -> Capabilities {
    Capabilities {
        proc_syscall: proc_syscall_readable(),
        proc_schedstat: proc_task_file_readable("schedstat"),
        tcp_info: tcp_info_works(),
        // 読む側 (`cgroup::cgroup_cpu_and_pressure` の CPU の側) と同じ道で判定する (T28.11)
        cgroup_cpu: cgroup_cpu_here(),
        // 読む側 (`cgroup::cgroup_cpu_and_pressure` の PSI の側) と同じく `/proc/pressure/cpu` への落とし込みも見る (T28.32)
        cgroup_pressure: cgroup_pressure_here(),
        ipv6_route: has_ipv6_default_route(),
        resolver_ms: None,
        home_writable: home_writable(),
        checked_at: now_epoch(),
    }
}

/// `/proc/self/task/<自分の tid>/syscall` が読めるか (T14.3 が読む先そのもの)。
fn proc_syscall_readable() -> bool {
    proc_task_file_readable("syscall")
}

/// `/proc/self/task/<自分の tid>/<name>` が読めるか。
///
/// `/proc/thread-self` は `/proc/self/task/<tid>` への symlink。コンテナの seccomp や
/// `hidepid`、カーネルの設定 (`schedstat` を作るかどうかは `CONFIG_SCHEDSTATS`。これが
/// 内部の `CONFIG_SCHED_INFO` を select する) で読めないことがあるので、
/// **読めるかどうか**をここで答える。
fn proc_task_file_readable(name: &str) -> bool {
    if readable(&format!("/proc/thread-self/{}", name)) {
        return true;
    }
    // `/proc/thread-self` の無い古いカーネル向け: 自分のスレッドを 1 本選んで試す
    let Ok(dir) = fs::read_dir("/proc/self/task") else {
        return false;
    };
    dir.flatten()
        .next()
        .is_some_and(|e| readable(&e.path().join(name).to_string_lossy()))
}

fn readable(path: &str) -> bool {
    fs::read_to_string(path).is_ok_and(|s| !s.trim().is_empty())
}

/// 待ち受けソケット (無ければその場で 1 つ作ったソケット) に `TCP_INFO` が通るか。
#[cfg(target_os = "linux")]
fn tcp_info_works() -> bool {
    use std::os::fd::AsRawFd;
    let fd = LISTENER_FD.load(std::sync::atomic::Ordering::Relaxed);
    if fd >= 0 {
        return tcp_info_ok(fd);
    }
    // `--check` は待ち受けを立てないので、同じ種類のソケットを 1 つ作って試す
    std::net::TcpListener::bind(("127.0.0.1", 0)).is_ok_and(|l| tcp_info_ok(l.as_raw_fd()))
}

#[cfg(not(target_os = "linux"))]
fn tcp_info_works() -> bool {
    false
}

/// `getsockopt(SOL_TCP, TCP_INFO)` で RTT が読めるか。**読む口 ([`crate::sys::tcp_info`]) そのもの**を呼ぶ
/// (T35.6)。0.35 までは自前で呼んで 8 バイト以上書ければ真にしていたが、読む側は RTT の欄の次
/// (76 バイト) まで要るので、古いカーネルでは `[ok]` なのに値が `null` になりえた。
#[cfg(target_os = "linux")]
fn tcp_info_ok(fd: i32) -> bool {
    crate::sys::tcp_info(fd).is_some()
}

/// `/status` の `kernel.cgroup_cpu` が読める `cpu.stat` があるか (読む側と同じ道。T28.11)。
fn cgroup_cpu_here() -> bool {
    match fs::read_to_string("/proc/self/cgroup") {
        Ok(text) => cgroup_cpu_in(&text, Path::new("/sys/fs/cgroup")),
        Err(_) => false,
    }
}

/// `/proc/self/cgroup` の中身と cgroup の根を与えて、読む側 ([`super::cgroup::cgroup_cpu_and_pressure`] の CPU の側)
/// が値を得られるかを返す (テストのために分けてある)。v2 の行 (`0::/…`) が無ければ偽
/// (v1 の `cpu` コントローラの `cpu.stat` は読む側が見ないので数えない)。
pub(crate) fn cgroup_cpu_in(proc_cgroup: &str, sysfs: &Path) -> bool {
    super::cgroup::v2_dir_from(proc_cgroup, sysfs)
        .and_then(|dir| super::cgroup::cgroup_cpu_path_in(&dir, sysfs))
        .is_some()
}

/// `/status` の `kernel.cgroup_pressure.cpu` が値を持つか (読む側と同じ道。T28.32)。
fn cgroup_pressure_here() -> bool {
    let text = fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    cgroup_pressure_in(
        &text,
        Path::new("/sys/fs/cgroup"),
        Path::new("/proc/pressure/cpu"),
    )
}

/// `/proc/self/cgroup` の中身・cgroup の根・機械全体の PSI のファイルを与えて、読む側
/// ([`super::cgroup::cgroup_cpu_and_pressure`] の PSI の `cpu`) が値を得られるかを返す (テストのために分けてある)。
/// v2 の階層を根まで遡って読める `cpu.pressure` があるか、無ければ `fallback` が読めるか
/// (v1 の階層の `cpu.pressure` は読む側が見ないので数えない)。
pub(crate) fn cgroup_pressure_in(proc_cgroup: &str, sysfs: &Path, fallback: &Path) -> bool {
    super::cgroup::v2_dir_from(proc_cgroup, sysfs)
        .and_then(|dir| super::cgroup::cgroup_pressure_in(&dir, sysfs).cpu)
        .is_some()
        || fs::read_to_string(fallback)
            .ok()
            .as_deref()
            .and_then(super::mem::parse_pressure)
            .is_some()
}

/// `/proc/self/cgroup` の中身と cgroup の根を与えて、`name` が見つかるかを返す
/// (テストのために分けてある。探し方は [`crate::sysinfo::mem::cgroup_limits_from`] と同じで、
/// 自分の階層から根まで辿る)。呼ぶのは試験だけ (T34.68 で `#[cfg(test)]` にした)。
#[cfg(test)]
pub fn cgroup_file_in(proc_cgroup: &str, sysfs: &Path, name: &str) -> bool {
    for line in proc_cgroup.lines() {
        let mut parts = line.splitn(3, ':');
        let (Some(_id), Some(controllers), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let root = if controllers.is_empty() {
            sysfs.to_path_buf()
        } else if controllers.split(',').any(|c| c == "cpu") {
            sysfs.join("cpu")
        } else {
            continue;
        };
        if walk_for(&root, path, name) {
            return true;
        }
    }
    false
}

/// `root/cg_path` から `root` まで遡って `name` を探す。
#[cfg(test)]
fn walk_for(root: &Path, cg_path: &str, name: &str) -> bool {
    let dir = root.join(cg_path.trim_start_matches('/'));
    super::cgroup::walk_up(&dir, root, |dir| {
        if dir.join(name).exists() {
            std::ops::ControlFlow::Break(())
        } else {
            std::ops::ControlFlow::Continue(())
        }
    })
    .is_some()
}

/// `/proc/net/ipv6_route` に既定経路 (`::/0`) があるか。
fn has_ipv6_default_route() -> bool {
    fs::read_to_string("/proc/net/ipv6_route").is_ok_and(|t| parse_ipv6_default_route(&t))
}

/// 1 行目の宛先が 32 桁の `0` で、次の欄 (prefix 長) が `00` なら既定経路。
pub(crate) fn parse_ipv6_default_route(text: &str) -> bool {
    text.lines().any(|line| {
        let mut f = line.split_whitespace();
        match (f.next(), f.next()) {
            (Some(dest), Some(plen)) => {
                dest.len() == 32 && dest.bytes().all(|b| b == b'0') && plen == "00"
            }
            _ => false,
        }
    })
}

/// `$HOME` に一時ファイルを書いて消せるか (状態ファイルとブロックリストの置き場)。
fn home_writable() -> bool {
    let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) else {
        return false;
    };
    let path = Path::new(&home).join(format!(".rust-http-proxy.wtest.{}", std::process::id()));
    let ok = fs::write(&path, b"ok").is_ok() && fs::read(&path).is_ok_and(|b| b == b"ok");
    let _ = fs::remove_file(&path);
    ok
}

/// 名前を 1 つ引いてかかった ms (締め切り [`RESOLVER_DEADLINE`]、失敗は `None`)。
///
/// `getaddrinfo` には締め切りが無いので、**引くのは別のスレッド**にして待つ側だけ諦める。
/// 諦めたスレッドは答えが来たときに自分で終わる (送り先が閉じているので何もしない)。
/// 名前解決の表 (`crate::dns`) は通さない — 測りたいのは OS のリゾルバそのもの。
fn resolver_ms() -> Option<u64> {
    let (tx, rx) = mpsc::channel();
    thread::Builder::new()
        .name("dns-probe".into())
        .spawn(move || {
            let start = Instant::now();
            let ok = (PROBE_NAME, 80)
                .to_socket_addrs()
                .is_ok_and(|mut a| a.next().is_some());
            let _ = tx.send(ok.then(|| start.elapsed().as_millis() as u64));
        })
        .ok()?;
    rx.recv_timeout(RESOLVER_DEADLINE).ok().flatten()
}

#[cfg(test)]
#[path = "capabilities_tests.rs"]
mod tests;
