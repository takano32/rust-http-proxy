//! 預かり所の内部状態 (`Parked` / `Entry` / `Inner` / `Order` / `InFlightGuard`)。

use std::collections::{BTreeSet, HashMap};
use std::os::fd::RawFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use crate::Conn;
use crate::recent::{CloseReason, ConnSlot, ConnState};
use crate::tunnel;

/// 預かっているもの。
pub(super) enum Parked {
    Http(Box<Conn>),
    Tunnel(Box<tunnel::Idle>),
}

impl Parked {
    /// epoll に入れる記述子。HTTP はクライアントの 1 本、トンネルは 2 本。
    pub(super) fn fds(&self) -> ([RawFd; 2], usize) {
        match self {
            Parked::Http(conn) => ([conn.client_fd(), -1], 1),
            Parked::Tunnel(idle) => (idle.fds(), 2),
        }
    }

    /// すでに epoll に登録済みなら `EPOLL_CTL_MOD` を優先する (T45.71)。
    ///
    /// トンネルは `proxy-tunnel` 側に登録済みフラグを持たないため、常に `MOD` を
    /// 先に試して未登録 (`ENOENT`) の初回だけ `ADD` にフォールバックする。
    pub(super) fn prefer_mod(&self) -> bool {
        match self {
            Parked::Http(conn) => conn.epoll_registered(),
            Parked::Tunnel(_) => true,
        }
    }

    /// epoll に登録済みであることを記録する (HTTP 接続の 2 回目以降の `park` で `MOD` を使う)。
    pub(super) fn mark_epoll_registered(&mut self) {
        if let Parked::Http(conn) = self {
            conn.set_epoll_registered(true);
        }
    }

    /// ログ用の接続番号。
    pub(super) fn id(&self) -> usize {
        match self {
            Parked::Http(conn) => conn.id(),
            Parked::Tunnel(idle) => idle.id(),
        }
    }

    pub(super) fn is_tunnel(&self) -> bool {
        matches!(self, Parked::Tunnel(_))
    }

    /// `/connections` の枠 (T13.4)。状態を書くだけで、預かり所の鍵とは無関係。
    pub(super) fn slot(&self) -> Option<&Arc<ConnSlot>> {
        match self {
            Parked::Http(conn) => conn.slot(),
            Parked::Tunnel(idle) => idle.slot(),
        }
    }

    /// `/connections` の状態を書く (原子 1 回。`--lite` では何もしない)。
    pub(super) fn set_state(&self, state: ConnState) {
        if let Some(s) = self.slot() {
            s.set_state(state);
        }
    }

    /// 受け持つスレッドが居なくなったことを書く (原子 1 回。T15.0)。
    ///
    /// 預けたものは**どのスレッドも持っていない** (起こすのは監視スレッドで、
    /// 続きを走らせるのはそのとき空いていた別のワーカー) ので、`tid` は `0` に戻す。
    /// 戻ってきたときは `run_conn` / `tunnel::resume` が書き直す。
    pub(super) fn clear_tid(&self) {
        if let Some(s) = self.slot() {
            s.set_tid(0);
        }
    }

    /// 預かり所に入った / 出た (預けられた回数と合計秒。`/recent`。T14.4)。
    ///
    /// **書くのは預ける瞬間と引き上げる瞬間だけ**で、要求ごとにも中継のバイトごとにも
    /// 触らない (T14.4 の共通の決まり)。
    pub(super) fn on_park(&self) {
        if let Some(s) = self.slot() {
            s.on_park();
        }
    }

    pub(super) fn on_unpark(&self) {
        if let Some(s) = self.slot() {
            s.on_unpark();
        }
    }

    /// 閉じた理由を書く (先着優先。`/recent`。T14.4)。
    pub(super) fn set_close(&self, reason: CloseReason) {
        if let Some(s) = self.slot() {
            s.set_close(reason);
        }
    }

    /// 預かっているものが期限切れで閉じるときの理由。
    pub(super) fn expired_reason(&self) -> CloseReason {
        match self {
            // トンネルは無通信の打ち切り、keep-alive は次の要求を待ちきれなかった
            Parked::Tunnel(_) => CloseReason::IdleTimeout,
            Parked::Http(_) => CloseReason::KeepaliveTimeout,
        }
    }
}

/// 預かっている 1 件。
pub(super) struct Entry {
    pub(super) what: Parked,
    /// `order` から引くために覚えておく (両者は必ず同じ集合に保つ)
    pub(super) deadline: Instant,
}

pub(super) struct Inner {
    /// 監視スレッドが生きているか。**この旗はロックの中だけで見ること。**
    /// 外の `AtomicBool` にすると「生きている」と読んだ直後に監視スレッドが
    /// 終わり、預けた接続が誰にも見られないまま残る隙間ができる。
    pub(super) alive: bool,
    /// 預かっているもの。鍵は通し番号: **トンネルは記述子が 2 本ある**ので
    /// 記述子そのものは鍵にできない (2 本から同じ 1 件を引けること)
    pub(super) entries: HashMap<u64, Entry>,
    /// 期限の早い順 (全部と、トンネルだけ)。`entries` と鍵の集合は常に一致する
    pub(super) order: Order,
    /// `epoll_ctl` をロック外で実行中に、監視スレッドが `entries` 挿入より先に
    /// 受け取った発火事象を一時退避する表 (T45.7)。
    ///
    /// `in_flight > 0` の間だけ記録し、`in_flight == 0` になった瞬間に空にする。
    pub(super) early_events: HashMap<u64, u32>,
}

/// 預かりの期限の順 (T36.9)。
///
/// `all` は全部の (期限, 鍵) で、期限切れと `epoll_wait` の待ち時間が先頭を見る。`tunnels` は
/// そのうちトンネルだけの写しで、[`super::IdleWatch::evict_oldest_tunnel`] が先頭を見る。前は `all` を
/// 先頭から総当たりしてトンネルを探していたので、預かりが HTTP ばかりだと鍵を握ったまま O(n) だった
/// (上限に当たった accept のたびに走る。T34.0 のレビュー)。トンネルの数 (`/status` の
/// `parked_tunnels`) も `tunnels` の長さで読む。
#[derive(Default)]
pub(super) struct Order {
    all: BTreeSet<(Instant, u64)>,
    /// 預けた順 (`key` 昇順) のトンネル一覧。T46.15 で負荷に応じた期限短縮が入っても、
    /// `evict_oldest_tunnel` が常に最古に預けたトンネルを選べるようにする。
    tunnels: BTreeSet<(u64, Instant)>,
}

impl Order {
    /// 1 件足す。
    pub(super) fn insert(&mut self, deadline: Instant, key: u64, tunnel: bool) {
        self.all.insert((deadline, key));
        if tunnel {
            self.tunnels.insert((key, deadline));
        }
    }

    /// 1 件消す (`tunnel` は足したときと同じ値を渡す)。
    pub(super) fn remove(&mut self, deadline: Instant, key: u64, tunnel: bool) {
        self.all.remove(&(deadline, key));
        if tunnel {
            self.tunnels.remove(&(key, deadline));
        }
    }

    /// 期限の一番早い 1 件。
    pub(super) fn first(&self) -> Option<(Instant, u64)> {
        self.all.first().copied()
    }

    /// もっとも古く預けたトンネル (本数に依らず O(log n))。
    pub(super) fn oldest_tunnel(&self) -> Option<(Instant, u64)> {
        self.tunnels.first().map(|&(key, deadline)| (deadline, key))
    }

    /// 預かっているトンネルの数。
    pub(super) fn tunnels(&self) -> usize {
        self.tunnels.len()
    }

    pub(super) fn clear(&mut self) {
        self.all.clear();
        self.tunnels.clear();
    }
}

/// `park_any` がロック外で `epoll_ctl` を実行している最中であることを示す番人。
/// 途中で `Err` 返却やパニックが起きても確実に `in_flight` を戻す。
pub(super) struct InFlightGuard<'a>(pub(super) &'a AtomicUsize, pub(super) bool);

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        if self.1 {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
}
