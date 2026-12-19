//! 接続ループ・キープアライブ預け入れ・実行エントリポイント (T49.16)。

use super::*;

/// 1 つのクライアント接続を、keep-alive なら複数の要求にわたって最後まで処理する。
fn pump(mut conn: Box<Conn>) -> io::Result<()> {
    loop {
        let step = match serve_one(&mut conn) {
            Ok(step) => step,
            Err(e) => {
                // 入出力で落ちた接続も個票に残す (原因つき。T14.4)
                conn.finish(recent::CloseReason::error_from_io(&e));
                return Err(e);
            }
        };
        match step {
            // 猶予 0 の設定では読みにも行かず、その場で預ける
            Step::Next if conn.park.is_some() && conn.config.park_grace.is_zero() => {
                match park_now(conn) {
                    Ok(()) => return Ok(()),
                    Err(back) => conn = back,
                }
            }
            Step::Next => continue,
            // 猶予のあいだ次の要求が来なかった
            Step::Park => match park_now(conn) {
                // 預けられた: このスレッドは解放される (続きは監視スレッドが起こす)
                Ok(()) => return Ok(()),
                Err(back) => conn = back,
            },
            Step::Close(why) => {
                conn.finish(why);
                return Ok(());
            }
            Step::Connect {
                target,
                prefix,
                addrs,
                preferred,
                stages,
                read_started,
            } => {
                // 要るものだけ取り出してトンネルへ渡す (`Conn` に `Drop` は無いので
                // 分解できる)。**持ち分 (`_open` / `_active`) も一緒に渡すこと**:
                // トンネルは暇なときに監視スレッドへ預けられるので、ここで落とすと
                // 預けた瞬間に同時接続数が減って `PROXY_MAX_CONNS` の意味が壊れる
                let Conn {
                    client,
                    config,
                    metrics,
                    conn_id,
                    park,
                    peer_ip,
                    slot,
                    _open,
                    _active,
                    ..
                } = *conn;
                // CONNECT のオリジン接続だけは専用の締め切りを使う (`PROXY_CONNECT_TIMEOUT_SECS`。
                // 未設定なら 10 秒と `config.timeout` の小さい方が入っている。T15.6)
                let timeout = config.connect_timeout;
                let idle = (!config.tunnel_idle.is_zero()).then_some(config.tunnel_idle);
                let hold: Box<dyn Send> = Box::new((_open, _active));
                // 判定で引いた答えをそのまま接続に使う (T12.7)。鍵はこの CONNECT の
                // ホスト名 (`target` の借用で足りるので複製しない)
                let resolved = addrs.map(|addrs| {
                    dns::Resolved::new(net::split_host_port_ref(&target).0, addrs, preferred)
                });
                let req = tunnel::TunnelRequest {
                    client,
                    target: &target,
                    prefix: &prefix,
                    timeout,
                    idle,
                    // 書き側の最小の速さ (T29.34)
                    min_transfer: config.min_transfer,
                    conn_id,
                    metrics,
                    // 接続元 IP は接続ごとに 1 回作ってある。ここで渡さないと
                    // トンネル側が `peer_addr()` を引き直す (`getpeername` が 1 本ごとに 1 回)
                    client_ip: peer_ip,
                    resolved: resolved.as_ref(),
                    // `/connections` の枠をそのままトンネルへ運ぶ (T13.4)。
                    // 抹消するのは `hold` の中の `ActiveGuard` なので、寿命は一致する
                    slot,
                    stages,
                    read_started,
                };
                return start_tunnel(req, park, config.park_grace, hold);
            }
        }
    }
}

/// 接続を監視スレッドへ預けてこのスレッドを解放する。
/// 預けられたら `Ok(())`、このまま同じスレッドで待つなら `Err(conn)`。
///
/// 「暇かどうか」の判定は済んでいる前提 ([`Step::Park`] で来るか、猶予 0 の設定)。
fn park_now(mut conn: Box<Conn>) -> Result<(), Box<Conn>> {
    // 先読み済みのバイトがあるなら待つ必要が無い (パイプライン化された次の要求)
    if conn.has_buffered() {
        return Err(conn);
    }
    // keep-alive を切っている設定なら、預けても期限切れで閉じるだけ
    if conn.config.keepalive.is_zero() {
        conn.set_state(recent::ConnState::Reading);
        return Err(conn);
    }
    let Some(watch) = conn.park.clone() else {
        return Err(conn);
    };
    // 預けに行く (断られたら下で `reading` に戻す)
    conn.set_state(recent::ConnState::Parked);
    let deadline = Instant::now() + conn.config.keepalive;
    conn.release_idle_buffers();
    match watch.park(conn, deadline) {
        Ok(()) => Ok(()),
        Err(mut conn) => {
            // 預かってもらえなかった (監視スレッドが死んだ、この記述子が epoll に
            // 入らない)。この接続は以後スレッドで待つ側に固定する。そうしないと
            // 要求のたびに猶予で空振りして預け直そうとして空回りする
            conn.park = None;
            conn.set_state(recent::ConnState::Reading);
            Err(conn)
        }
    }
}

/// 1 つの接続を最後まで面倒みる。ワーカースレッドに渡す仕事の中身。
/// 監視スレッドから戻ってきた接続もここに入る。
pub fn run_conn(mut conn: Box<Conn>) {
    let conn_id = conn.conn_id;
    // 預かり所から戻ってきた接続が待ち行列に居た時間 (T14.3)。
    // accept の分は `Conn::new` が入れてあるので、ここで読むのは起床した接続だけ
    if let Some(t) = conn.queued_at.take() {
        conn.queue_ms = profile::ms_u32(t.elapsed());
    }
    // ワーカーが取った (預かり所から戻ってきた接続もここを通る。T13.4)
    conn.set_state(recent::ConnState::Serving);
    // いま受け持っているスレッドの番号 (T15.0)。**accept 直後の 1 本目も、
    // 預かり所から起こされた 1 本も、ワーカーのスレッドで通るのはここ**なので、
    // 書き先は 1 か所で足りる (`Conn::new` の登録はこのすぐ手前・同じスレッド、
    // `IdleWatch::resume_conn` は監視スレッドなのでそこで書くと監視の番号になる)。
    // CONNECT のトンネルが預かり所から戻る道だけは別のスレッドなので、
    // そちらは `tunnel::resume` が書く
    conn.set_tid();
    if let Err(e) = pump(conn) {
        if tunnel::is_reported(&e) {
            // 繋がらなかった CONNECT: tunnel が 502 を書き、WARN 1 行と `/errors` の個票まで
            // 出してある。同じ失敗を ERROR で出し直さない (T28.4)
            log_debug!(Some(conn_id), "connection ended: {}", e);
        } else if e.kind() != io::ErrorKind::UnexpectedEof
            && e.kind() != io::ErrorKind::ConnectionReset
            && e.kind() != io::ErrorKind::BrokenPipe
        {
            log_error!(Some(conn_id), "{}", e);
        } else {
            log_debug!(Some(conn_id), "connection ended: {}", e);
        }
    }
}
