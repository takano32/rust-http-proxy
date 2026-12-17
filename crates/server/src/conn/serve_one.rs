//! 要求 1 つの読み取りから振り分けまで ([`serve_one`](fn@serve_one))。

use super::*;

use super::access::{access_decision, loop_detected, refuse_blocked};
use super::connect_check::{connect_header_reason, connect_target_ok};
use super::first_line::{Peer, first_line_wait, read_request_line, refuse_request_line};
use super::forward::{ForwardParts, first_target, forward_request, shared_for};
use super::header_read::{HeaderClock, overload, read_headers, refuse_headers};
use super::request_line::check_request_line;

/// 要求行の前に読み飛ばす連続空行の上限 (T44.2)。
///
/// RFC 9112 §2.2 は少なくとも 1 行の空行を読み飛ばすことを許しているが、無制限だと
/// `\r\n` を送り続けるだけで `HeaderClock` が毎回作り直され、ワーカーや `OVERFLOW_SLOTS` を
/// 無期限に握れる。上限を越えたら 400 Bad Request で閉じる。
const MAX_EMPTY_LINES: u8 = 8;

/// 要求行とヘッダーの読み取り結果 (T46.73)。
enum HeadPhase {
    /// 読み取り完了 (後続のルーティング・転送へ進む)
    Ready {
        request_line: String,
        req: request::RequestHeaders,
        read_started: Option<Instant>,
        via_loop: bool,
        agent_line: Option<usize>,
        has_body: bool,
    },
    /// 空行スキップ・預け・切断・エラー応答などでこの 1 歩が完結
    Done(Step),
}

/// 宛先の検証と ACL 判定を通過した接続先情報 (T46.73)。
enum TargetAuth<'a> {
    Allowed {
        target_host: &'a str,
        bare_host: &'a str,
        host_port: Option<u16>,
        resolved: Option<dns::Resolved<'a>>,
    },
    Rejected(Step),
}

/// 要求を 1 つ処理する。次に何をするかを返す。
pub(super) fn serve_one(conn: &mut Conn) -> io::Result<Step> {
    let (conn_id, local_port) = (conn.conn_id, conn.accepted.local_port);
    let overflow = conn.overflow.is_some();
    let over_client = conn.overflow.as_ref().is_some_and(|g| g.per_client);
    let Conn {
        client,
        buf,
        scratch,
        config,
        metrics,
        cache,
        upstream,
        served,
        empty_lines,
        read_timeout,
        park,
        workers,
        peer_ip,
        proxied,
        slot,
        queue_ms,
        tally,
        ..
    } = conn;
    let peer_ip: &str = peer_ip;
    let tally: &std::cell::Cell<recent::ConnTally> = tally;
    // 初回は `Scratch::take()` がすでに `reset()` 済みのため、二重リセットと `.expect()` を避ける (T46.38, T46.50)
    let scratch = match scratch.as_mut() {
        Some(s) => {
            s.reset();
            s
        }
        None => scratch.insert(Scratch::take()),
    };

    let (grace, wait) = first_line_wait(config, *served, park.is_some(), overflow);
    if *read_timeout != Some(wait) {
        client.set_read_timeout(timeout::for_socket(wait))?;
        *read_timeout = Some(wait);
    }
    let mut reader = buf.reader(client);
    let peer = Peer {
        client,
        metrics,
        ip: peer_ip,
        conn_id,
        served: *served,
        overflow,
        over_client,
        header_timeout: config.header_timeout,
    };

    let (request_line, req, read_started, via_loop, agent_line, has_body) = match read_request_head(
        &mut reader,
        scratch,
        config,
        read_timeout,
        empty_lines,
        tally,
        grace.map(|_| config.keepalive),
        peer,
    )? {
        HeadPhase::Ready {
            request_line,
            req,
            read_started,
            via_loop,
            agent_line,
            has_body,
        } => (
            request_line,
            req,
            read_started,
            via_loop,
            agent_line,
            has_body,
        ),
        HeadPhase::Done(step) => return Ok(step),
    };
    let (method, target) = match check_request_line(&request_line) {
        Ok(l) => (l.method, l.target),
        Err(e) => {
            let step = refuse_request_line(peer, &request_line, e)?;
            scratch.request_line = request_line;
            return Ok(step);
        }
    };
    let raw_headers = scratch.headers();
    let host_header: Option<&str> = req.host.as_deref();
    let stages = metrics::StageMs {
        queue: std::mem::take(queue_ms),
        ..metrics::StageMs::default()
    };

    if via_loop {
        return loop_detected(peer, host_header, target, proxied);
    }
    let parts = ForwardParts {
        config,
        conn_id,
        metrics,
        cache,
        upstream,
        workers,
        slot: slot.as_ref(),
        tally,
    };
    if own_endpoint(peer, &parts, local_port, host_header, method, target)? {
        return Ok(Step::Close(recent::CloseReason::Shutdown));
    }
    *proxied = true;
    if overflow {
        return Ok(overload(
            client,
            metrics,
            conn_id,
            request_line.trim_end(),
            true,
            over_client.then_some(peer_ip),
        ));
    }
    if let Some(i) = agent_line
        && let Some((_, v)) = scratch.lines[i].split_once(':')
    {
        metrics.record_client_agent(peer_ip, v);
    }

    let is_connect = method == "CONNECT";
    let (target_host, bare_host, host_port, resolved) = match authorize_target(
        config,
        peer,
        &req,
        method,
        target,
        host_header,
        has_body,
        is_connect,
    )? {
        TargetAuth::Allowed {
            target_host,
            bare_host,
            host_port,
            resolved,
        } => (target_host, bare_host, host_port, resolved),
        TargetAuth::Rejected(step) => return Ok(step),
    };

    if is_connect {
        return Ok(connect_step(
            &mut reader,
            target,
            resolved,
            stages,
            read_started,
        ));
    }
    if *served == 0
        && let Some(slot) = slot.as_ref()
    {
        first_target(slot, target, target_host, bare_host, host_port);
    }
    let last = *served + 1 >= config.max_requests_per_conn;
    let shared = shared_for(parts, resolved.as_ref(), last, stages, read_started);
    let step = forward_request(
        peer,
        &request_line,
        raw_headers,
        &req,
        &mut reader,
        &shared,
        slot.as_ref(),
    )?;
    scratch.request_line = request_line;
    *served += 1;
    Ok(step)
}

/// 要求行・空行スキップ・ヘッダー読み取りと基本解析を行うフェーズ (T46.73)。
#[allow(clippy::too_many_arguments)]
fn read_request_head(
    reader: &mut clientio::ClientReader<'_>,
    scratch: &mut Scratch,
    config: &Config,
    read_timeout: &mut Option<std::time::Duration>,
    empty_lines: &mut u8,
    tally: &std::cell::Cell<recent::ConnTally>,
    extend: Option<std::time::Duration>,
    peer: Peer<'_>,
) -> io::Result<HeadPhase> {
    let mut extended = false;
    let mut clock = HeaderClock {
        stream: peer.client,
        current: read_timeout,
        limit: config.header_timeout,
        started: false,
        deadline: None,
    };
    if let Some(step) = read_request_line(
        reader,
        &mut scratch.request_line,
        extend,
        &mut extended,
        &mut clock,
        peer,
    ) {
        return step.map(HeadPhase::Done);
    }
    let read_started = profile::mark();
    if scratch.request_line.trim().is_empty() {
        *empty_lines = empty_lines.saturating_add(1);
        if *empty_lines > MAX_EMPTY_LINES {
            return peer
                .refuse(
                    metrics::BadRequestReason::RequestLine,
                    400,
                    "Bad Request",
                    |more| {
                        log_warn!(
                            Some(peer.conn_id),
                            "400 Bad Request: too many leading empty lines (over {}){}",
                            MAX_EMPTY_LINES,
                            more
                        )
                    },
                )
                .map(HeadPhase::Done);
        }
        return Ok(HeadPhase::Done(Step::Next));
    }
    *empty_lines = 0;
    if !selfbench::is_client(peer.ip) {
        peer.metrics.inc_requests();
    }
    log_trace!(
        Some(peer.conn_id),
        "request line: {}",
        scratch.request_line.trim_end()
    );

    let request_line = std::mem::take(&mut scratch.request_line);
    if let Err(e) = check_request_line(&request_line) {
        let step = refuse_request_line(peer, &request_line, e)?;
        scratch.request_line = request_line;
        return Ok(HeadPhase::Done(step));
    }
    let header_bytes = match read_headers(
        reader,
        scratch,
        extend,
        &mut extended,
        &mut clock,
        peer.served,
        request_line.len(),
    ) {
        Ok(n) => n,
        Err(stop) => return refuse_headers(peer, stop).map(HeadPhase::Done),
    };
    let raw_headers = scratch.headers();
    let want_agent = peer.served == 0 && !config.lite;
    let mut agent_line: Option<usize> = None;
    let mut via_loop = false;
    let req = request::parse_request_headers_visit(raw_headers, peer.conn_id, |i, k, v| {
        if !via_loop && k.eq_ignore_ascii_case("via") {
            via_loop = via::is_self(v);
        } else if want_agent && agent_line.is_none() && k.eq_ignore_ascii_case("user-agent") {
            agent_line = Some(i);
        }
    });
    let has_body = req.content_length.is_some() || req.content_length_invalid || req.te_present;
    if has_body && *read_timeout != Some(config.timeout) {
        peer.client
            .set_read_timeout(timeout::for_socket(config.timeout))?;
        *read_timeout = Some(config.timeout);
    }
    let mut t = tally.get();
    t.up = t.up.saturating_add(header_bytes as u64);
    tally.set(t);
    Ok(HeadPhase::Ready {
        request_line,
        req,
        read_started,
        via_loop,
        agent_line,
        has_body,
    })
}

/// CONNECT 枠組み検査・宛先ホスト抽出・ACL / ブロックリスト / ローカル判定を行うフェーズ (T46.73)。
#[allow(clippy::too_many_arguments)]
fn authorize_target<'a>(
    config: &Config,
    peer: Peer<'_>,
    req: &request::RequestHeaders,
    method: &str,
    target: &'a str,
    host_header: Option<&'a str>,
    has_body: bool,
    is_connect: bool,
) -> io::Result<TargetAuth<'a>> {
    if is_connect && let Some(reason) = connect_header_reason(req, has_body) {
        return peer
            .refuse(reason, 400, "Bad Request", |more| {
                log_warn!(
                    Some(peer.conn_id),
                    "400 Bad Request: {} in CONNECT {}{}",
                    reason.name(),
                    target,
                    more
                )
            })
            .map(TargetAuth::Rejected);
    }
    let target_host: &'a str = if is_connect {
        target
    } else {
        match request::target_host(target, host_header) {
            Ok(h) => h,
            Err(e) => {
                return peer
                    .refuse(
                        metrics::BadRequestReason::of_target(method, target),
                        400,
                        "Bad Request",
                        |more| log_warn!(Some(peer.conn_id), "400 Bad Request: {}{}", e, more),
                    )
                    .map(TargetAuth::Rejected);
            }
        }
    };
    let (bare_host, host_port) = net::split_host_port_ref(target_host);
    if is_connect && !connect_target_ok(bare_host, host_port) {
        return peer
            .refuse(
                metrics::BadRequestReason::BadUri,
                400,
                "Bad Request",
                |more| {
                    log_warn!(
                        Some(peer.conn_id),
                        "400 Bad Request: CONNECT target without a port: {}{}",
                        target,
                        more
                    )
                },
            )
            .map(TargetAuth::Rejected);
    }
    let (denied, resolved) = access_decision(config, target_host, bare_host, host_port, is_connect);
    if let Some(why) = denied {
        return refuse_blocked(peer, why, target_host, bare_host, is_connect)
            .map(TargetAuth::Rejected);
    }
    Ok(TargetAuth::Allowed {
        target_host,
        bare_host,
        host_port,
        resolved,
    })
}

/// プロキシ自身のエンドポイント (/dashboard, /status, /metrics, /proxy.pac, /purge, /lookup, PURGE)
/// なら応えて true を返す (T34.165 で [`serve_one`](fn@serve_one) から出した)。
#[inline(always)]
fn own_endpoint(
    peer: Peer<'_>,
    parts: &ForwardParts<'_>,
    port: u16,
    host: Option<&str>,
    method: &str,
    target: &str,
) -> io::Result<bool> {
    let ForwardParts {
        config,
        conn_id,
        metrics,
        cache,
        workers,
        ..
    } = *parts;
    // 単一のロック取得で live / idle / queued をまとめて読む (T46.42)
    let concurrency = || {
        let (live_threads, idle_threads, queued_jobs) = workers.counts();
        crate::metrics::Concurrency {
            max_conns: config.max_conns,
            max_threads: workers.max_threads(),
            live_threads,
            idle_threads,
            queued_jobs,
        }
    };
    let ep = endpoints::Endpoint {
        metrics,
        cache,
        conn_id,
        port,
        host,
        client: Some(peer.ip),
        pac_direct: &config.pac_direct,
        lite: config.lite,
        readonly: config.endpoints_readonly,
        version: VERSION,
        build: BUILD,
        concurrency: &concurrency,
    };
    endpoints::handle(&mut &*peer.client, method, target, &ep)
}

/// CONNECT トンネルへ移る [`Step::Connect`] を組む (T34.165 で [`serve_one`](fn@serve_one) から出した)。
#[inline(always)]
fn connect_step(
    reader: &mut clientio::ClientReader<'_>,
    target: &str,
    resolved: Option<dns::Resolved<'_>>,
    stages: metrics::StageMs,
    read_started: Option<Instant>,
) -> Step {
    let prefix = reader.take_buffered();
    let (addrs, preferred) = match resolved {
        Some(r) => {
            let preferred = r.preferred();
            (Some(r.into_addrs()), preferred)
        }
        None => (None, None),
    };
    Step::Connect {
        target: target.to_string(),
        prefix,
        addrs,
        preferred,
        stages,
        read_started,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::time::Duration;

    fn test_pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = TcpStream::connect(addr).unwrap();
        let (server, _) = listener.accept().unwrap();
        let _ = client.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = server.set_read_timeout(Some(Duration::from_secs(2)));
        (client, server)
    }

    #[test]
    fn too_many_leading_empty_lines_returns_400() {
        let (mut client, server) = test_pair();
        // MAX_EMPTY_LINES + 1 回分の空行を送り込む
        let payload = "\r\n".repeat((MAX_EMPTY_LINES as usize) + 1);
        client.write_all(payload.as_bytes()).unwrap();
        client.flush().unwrap();

        let cfg = Config::new("8080", None, None, Duration::from_secs(5)).unwrap();
        let metrics = Metrics::new();
        let mut buf = clientio::ClientBuf::new();
        let mut reader = buf.reader(&server);
        let mut scratch = Scratch::take();
        let mut read_timeout = None;
        let mut empty_lines = 0u8;
        let tally = std::cell::Cell::new(recent::ConnTally::default());
        let peer = Peer {
            client: &server,
            metrics: &metrics,
            ip: "127.0.0.1",
            conn_id: 1,
            served: 0,
            overflow: false,
            over_client: false,
            header_timeout: cfg.header_timeout,
        };
        for i in 0..=MAX_EMPTY_LINES {
            scratch.reset();
            let phase = read_request_head(
                &mut reader,
                &mut scratch,
                &cfg,
                &mut read_timeout,
                &mut empty_lines,
                &tally,
                None,
                peer,
            )
            .unwrap();
            if i < MAX_EMPTY_LINES {
                assert!(matches!(phase, HeadPhase::Done(Step::Next)));
            } else {
                assert!(matches!(phase, HeadPhase::Done(Step::Close(_))));
            }
        }
        let mut resp = [0u8; 64];
        let n = client.read(&mut resp).unwrap();
        assert!(
            std::str::from_utf8(&resp[..n])
                .unwrap()
                .starts_with("HTTP/1.1 400")
        );
    }
}
