//! アイドルな接続を 1 本の監視スレッド (`epoll`) に預ける。
//!
//! これまでは「1 接続 = 1 スレッドが専任」だったので、次の要求を待っているだけの
//! 接続も OS スレッドを 1 本握っていた。実測では暇な接続 1000 本でスレッド 1003 本・
//! RSS 44 MB (28.3 kB/接続)。要求を処理していない接続はスレッドを手放し、
//! 読めるようになったら空いているワーカーへ戻す。
//!
//! 預かるのは 2 種類ある (どちらも同じ集合・同じ監視スレッドで見る):
//!
//! - **keep-alive の HTTP 接続** (`Parked::Http`): 記述子はクライアントの 1 本。
//! - **CONNECT トンネル** (`Parked::Tunnel`): 記述子は**クライアントとサーバーの 2 本**で、
//!   どちらが動いても引き上げる。両方向とも暇なトンネルだけを預かる (T8.1)。
//!
//! 預かっている間も `Conn` / `tunnel::Idle` は生きたまま (ソケットも持ち分も保持する) なので、
//! 記述子番号が別の接続に再利用されることはない。
//!
//! Linux 以外では [`IdleWatch::start`] が失敗し、呼び出し側は元の
//! 「スレッドがブロッキング read で待つ」経路に落ちる。

use std::io;
use std::sync::Arc;
use std::time::Instant;

use crate::Conn;
use crate::metrics::Metrics;
use crate::workers::Workers;

#[cfg(target_os = "linux")]
pub use linux::IdleWatch;

#[cfg(target_os = "linux")]
mod linux;

#[cfg(not(target_os = "linux"))]
pub struct IdleWatch;

#[cfg(not(target_os = "linux"))]
impl IdleWatch {
    pub fn start(_workers: Arc<Workers>, _metrics: Arc<Metrics>) -> io::Result<Arc<IdleWatch>> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "parking idle connections needs epoll (Linux)",
        ))
    }

    pub fn park(&self, conn: Box<Conn>, _deadline: Instant) -> Result<(), Box<Conn>> {
        Err(conn)
    }

    pub fn parked(&self) -> usize {
        0
    }

    /// 預かり所が無いので閉じるものも無い (Linux 以外は上限に当たったら今までどおり 503)。
    pub fn evict_oldest_tunnel(&self) -> bool {
        false
    }

    pub fn update_burst_limits(&self, _max_conns: usize, _burst_percent: usize) {}
}
