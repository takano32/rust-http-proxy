//! 配信の段 (本文リレー): 小さな本文の先読み、バッファコピー、Linux `splice(2)` パススルー (T46.71)。

#[cfg_attr(not(target_os = "linux"), allow(unused_imports))]
// BufRead は splice の枝でだけ使う (T36.31)
use std::io::{self, BufRead, Read, Write};

use super::super::buffers::{COPY_BUF_SIZE, CopyBuf};
use super::super::respond::write_error;
use super::super::upstream::{OriginConn, is_eof_like};
use super::super::{ClientWriter, Exchange, Stage, done};
use crate::body::{self, BodyReader, Framing};
use crate::cache::StoreSink;
use crate::metrics::{ErrCause, Failure};
use crate::{log_debug, log_warn};

/// 小さな本文は、ヘッダーを出す前に読み切る (T19.5)。戻り値は (読んだ置き場, 読めたバイト数)。
///
/// オリジンが名乗った `Content-Length` より短い本文で閉じたとき、**ヘッダーをまだ
/// 出していなければ 502 に差し替えられる**。出したあとでは差し替えられない (接続を
/// 閉じるだけ) ので、手元のバッファ ([`CopyBuf`]、32 KiB) に収まる本文だけ先に読む。
#[inline]
pub(super) fn read_small_body_first(
    x: &mut Exchange<'_>,
    client: &mut ClientWriter<'_>,
    server: &mut OriginConn,
    sink: &mut Option<StoreSink<'_>>,
    framing: Framing,
    client_framing: Framing,
    head_only: bool,
) -> Stage<(Option<CopyBuf>, usize)> {
    let conn_id = x.ctx.conn_id;
    let mut pre_buf: Option<CopyBuf> = None;
    let mut early = 0usize;
    if !head_only
        && client_framing == framing
        && let Framing::Length(total) = framing
        && total as usize <= COPY_BUF_SIZE
    {
        let buf = pre_buf.get_or_insert_with(CopyBuf::take);
        let mut body = BodyReader::new(&mut *server, framing);
        while early < total as usize {
            match body.read(&mut buf[early..total as usize]) {
                Ok(0) => break,
                Ok(n) => early += n,
                Err(ref e) if is_eof_like(e) => {
                    log_debug!(Some(conn_id), "origin body ended early: {}", e);
                    break;
                }
                Err(e) => {
                    if let Some(s) = sink.take() {
                        s.abort();
                    }
                    return Err(e.into());
                }
            }
        }
        if early < total as usize {
            // 名乗った長さに足りないままオリジンが閉じた。**まだ 1 バイトも出していない**ので、
            // 中途半端な `Content-Length` を残さず 502 に差し替える (この接続は再利用しない)
            if let Some(s) = sink.take() {
                s.abort();
            }
            // 原因は既存の 8 つ (EOF で切られた = `reset`)
            x.ctx.detail.cause = Some(ErrCause::Reset);
            if let Some(more) = x.ctx.metrics.origin_warn(Failure::of(ErrCause::Reset)) {
                log_warn!(
                    Some(conn_id),
                    "502 Bad Gateway: origin body ended at {}B of {}B{}",
                    early,
                    total,
                    more
                );
            }
            write_error(client, 502, "Bad Gateway")?;
            x.ctx.log_failure(502);
            return done(false);
        }
        if let Some(s) = sink.as_mut() {
            s.write(&buf[..early]);
        }
    }
    Ok((pre_buf, early))
}

/// 本文を運ぶ (先に読み切った `early` バイトの続きから)。戻り値は (運んだバイト数, 最後まで届いたか)。
///
/// 書き換えも保存もしない大きな本文は `splice(2)` でカーネル内を運び、それ以外は中継バッファで
/// 読んで書く (chunked には再 chunk)。保存する本文は同じバイトを保存の受け口にも流す。
#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn relay_body(
    x: &mut Exchange<'_>,
    client: &mut ClientWriter<'_>,
    server: &mut OriginConn,
    sink: &mut Option<StoreSink<'_>>,
    pre_buf: &mut Option<CopyBuf>,
    early: usize,
    framing: Framing,
    client_framing: Framing,
    head_only: bool,
) -> Stage<(u64, bool)> {
    let conn_id = x.ctx.conn_id;
    let mut body_bytes = 0u64;
    let mut clean = true;
    // ---- 書き換えも保存もしない本文は splice(2) でカーネル内を運ぶ ----
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
    let mut spliced = false;
    #[cfg(target_os = "linux")]
    if early == 0
        && sink.is_none()
        && !head_only
        && client_framing == framing
        && let Framing::Length(total) = framing
        && let crate::origin::OriginStream::Plain(origin_tcp) = server.get_ref()
        && total.saturating_sub(server.buffer().len() as u64)
            >= super::super::passthrough::SPLICE_MIN_BYTES
    {
        use std::os::fd::AsRawFd;
        let (moved, ok) = splice_body(x, client, server, origin_tcp.as_raw_fd(), total)?;
        body_bytes += moved;
        clean = ok;
        spliced = true;
    }
    #[cfg(not(target_os = "linux"))]
    let _ = head_only;

    if !spliced && early == 0 {
        let buf: &mut [u8] = pre_buf.get_or_insert_with(CopyBuf::take);
        let mut body = BodyReader::new(&mut *server, framing);
        loop {
            let n = match body.read(&mut *buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(ref e) if is_eof_like(e) => {
                    log_debug!(Some(conn_id), "origin body ended early: {}", e);
                    clean = false;
                    break;
                }
                // chunk の枠が壊れている・行が長すぎる (T29.1)。先頭はもう出ているので、途中で切れた
                // 本文と同じに扱う (終端の chunk を出さずに閉じる)。本数はオリジンが決めるので 1 分に 1 行
                Err(ref e) if e.kind() == io::ErrorKind::InvalidData => {
                    static FRAMING_WARN: crate::log::Throttle = crate::log::Throttle::new();
                    if let Some(more) = FRAMING_WARN.pass(crate::log::WARN_EVERY_SECS) {
                        log_warn!(
                            Some(conn_id),
                            "origin body from {} cut: {}{}",
                            x.ctx.pool_key,
                            e,
                            more
                        );
                    }
                    clean = false;
                    break;
                }
                Err(e) => {
                    if let Some(s) = sink.take() {
                        s.abort();
                    }
                    return Err(e.into());
                }
            };
            if client_framing == Framing::Chunked {
                body::write_chunk(client, &buf[..n])?;
            } else {
                client.write_all(&buf[..n])?;
            }
            body_bytes += n as u64;
            if let Some(s) = sink.as_mut() {
                s.write(&buf[..n]);
            }
        }
        clean = clean && body.finished_cleanly();
    }
    Ok((body_bytes, clean))
}

/// 書き換えも保存もしない大きな本文を `splice(2)` でカーネル内を運ぶ (Linux だけ)。
/// 戻り値は (運んだバイト数, 最後まで届いたか)。
#[cfg(target_os = "linux")]
#[inline]
fn splice_body(
    x: &Exchange<'_>,
    client: &mut ClientWriter<'_>,
    server: &mut OriginConn,
    origin_fd: std::os::fd::RawFd,
    total: u64,
) -> Stage<(u64, bool)> {
    use std::os::fd::AsRawFd;
    let conn_id = x.ctx.conn_id;
    let client_fd = client.get_ref().get_ref().as_raw_fd();
    // 応答ヘッダーを読むときに一緒に読んでしまった本文の先頭は、一時 Vec へ複製せずそのまま書く
    // (ヘッダーと同じ 1 回の sendto に載る。T45.20)
    let buffered = flush_buffered_prefix(client, server, total)?;
    let moved_prefix = buffered as u64;
    client.flush()?;
    // 最小の速さを見るときだけ、運ぶ間クライアントを待たない形にする (T29.34)
    let nonblocking = client.get_ref().is_on();
    if nonblocking {
        client.get_ref().get_ref().set_nonblocking(true)?;
    }
    let relayed = super::super::passthrough::relay(
        origin_fd,
        client_fd,
        total - buffered as u64,
        client.get_mut().guard(),
        x.shared.timeout,
    );
    if nonblocking {
        client.get_ref().get_ref().set_nonblocking(false)?;
    }
    let (moved, ok) = relayed?;
    crate::log_trace!(Some(conn_id), "spliced {}B of body to the client", moved);
    Ok((moved_prefix + moved, ok))
}

/// 応答ヘッダーと一緒に先読みしてしまった本文の先頭を、一時 `Vec` 複製なしで書き出す (T45.20)。
#[cfg(any(target_os = "linux", test))]
#[inline]
pub(super) fn flush_buffered_prefix<R: Read>(
    client: &mut impl Write,
    server: &mut io::BufReader<R>,
    total: u64,
) -> io::Result<usize> {
    let buffered = server.buffer().len().min(total as usize);
    if buffered > 0 {
        client.write_all(&server.buffer()[..buffered])?;
        server.consume(buffered);
    }
    Ok(buffered)
}
