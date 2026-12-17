//! 裏側での再検証 (stale-while-revalidate)。
//!
//! 期限切れ直後 (grace 内) の要求には保存済みの表現をすぐ返し、このモジュールが別スレッドで
//! オリジンへ条件付き要求を送る。304 なら延命、新しい表現なら保存し直し、保存できない応答なら
//! 古い表現を捨てる。同じキーの再検証は同時に 1 本だけ、全体でも上限を設ける。
//!
//! # 走らせる場所は接続スレッドの置き場 (T11.3)
//!
//! 再検証は**自分でスレッドを起こさない**。T10.5 が `Workers` に入れた「生きているスレッドの
//! 上限」(`PROXY_MAX_THREADS`) の外にいると、stale-while-revalidate が集中したときに
//! T10.5 が防いだのと同じスレッドの山が起きるため。
//!
//! **上限に達しているときは待ち行列に積まず捨てる** (`Workers::try_run`)。理由は 3 つ:
//!
//! - 再検証は「後でやればいい仕事」で、**捨てても正しさは崩れない**
//!   (その項目は次の要求で普通のミス = 同期の再検証として取り直されるだけ)。
//! - 待ち行列は新しい接続と共用なので、積むと**その接続の処理が再検証の後ろに並ぶ**。
//! - 積むと、順番が来るまでキャッシュ側の「再検証中」の印を握り続ける
//!   (同じキーの再検証も、全体の 32 本の枠も、そのぶん詰まる)。
//!
//! 捨てた回数は `/status` の `revalidations_dropped` と `/metrics` の
//! `cache_revalidations_dropped_total` に出る。
//!
//! この形は**自分で釣り合う**: 接続がスレッドを使い切っているときは再検証が全部捨てられ
//! (要求の処理が優先される)、空きがあるときだけ裏で走る。

use std::io::{self, Read, Write};
use std::sync::Arc;
use std::time::Duration;

use super::Shared;
use super::upstream::{OriginConn, acquire_origin, request_head};
use crate::Upstream;
use crate::body::{BodyReader, Framing};
use crate::cache::{BeginRevalidation, Cache, CacheKey};
use crate::freshness;
use crate::headers;
use crate::log_debug;
use crate::metrics::Metrics;
use crate::request::Origin;

/// 「このキーは裏で再検証中」の印の番人。落ちると印が消える。
///
/// 仕事がワーカーに渡らずに落ちても、走っている途中でパニックしても、`Drop` が必ず
/// 1 回だけ消す (以前は仕事の最後に `end_revalidation` を呼ぶだけだったので、
/// パニックすると印が残り、そのキーは二度と裏で再検証されなかった)。
/// T9.6 の `OpenGuard` と同じ形で、`Workers` が失敗した仕事を呼び出し元へ返す性質に乗っている。
struct Revalidating {
    cache: Arc<Cache>,
    key: CacheKey,
}

impl Drop for Revalidating {
    fn drop(&mut self) {
        self.cache.end_revalidation(self.key);
    }
}

/// [`spawn`] の答え (T38.10)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refresh {
    /// 裏の再検証を走らせた
    Started,
    /// 同じキーが既に裏で再検証中 (新しくは走らせない)。呼び出し元は古い表現をそのまま返してよい
    InProgress,
    /// 上限に達している、または接続スレッドに空きが無い。呼び出し元は普通の (同期の) 再検証に回る
    NotStarted,
}

/// 裏で再検証を始める。同じキーが既に裏で再検証中なら [`Refresh::InProgress`] (T38.10。
/// 前は同期の再検証に回り、オリジンへもう 1 本出していた)、上限に達している、または
/// 接続スレッドに空きが無ければ [`Refresh::NotStarted`]。
///
/// **`Started` と `InProgress` のときは、呼び出し元が古い表現を `REFRESHING` で返すので、ここで数える**
/// (`Started` は `stale_served`、`InProgress` は `stale_during_revalidation`。T39.6)。どちらの道も
/// 原子操作は 1 回で、呼び出し元で答えを見分ける分岐を足さないため。
pub fn spawn(
    shared: &Shared<'_>,
    origin: &Origin,
    key: CacheKey,
    url: &str,
    cached_head: Vec<u8>,
    accept_encoding: Option<String>,
) -> Refresh {
    match shared.cache.begin_revalidation(key) {
        BeginRevalidation::Started => {}
        BeginRevalidation::InProgress => {
            shared.cache.note_stale_during_revalidation();
            return Refresh::InProgress;
        }
        BeginRevalidation::Full => return Refresh::NotStarted,
    }
    // 印はここから番人が持つ (以後どの道を通っても 1 回だけ消える)
    let ticket = Revalidating {
        cache: Arc::clone(&shared.cache),
        key,
    };
    let upstream = Arc::clone(&shared.upstream);
    let metrics = Arc::clone(&shared.metrics);
    let timeout = shared.timeout;
    let connect_timeout = shared.connect_timeout;
    let origin = origin.clone();
    let url = url.to_string();
    let conn_id = shared.conn_id;
    let job = Box::new(move || {
        let cache: &Cache = &ticket.cache;
        let outcome = revalidate(
            cache,
            &upstream,
            &metrics,
            timeout,
            connect_timeout,
            &origin,
            key,
            &url,
            &cached_head,
            accept_encoding.as_deref(),
            conn_id,
        );
        match outcome {
            Ok(what) => log_debug!(
                Some(conn_id),
                "background revalidation of {} -> {}",
                url,
                what
            ),
            Err(e) => log_debug!(
                Some(conn_id),
                "background revalidation of {} failed: {} (stale entry kept)",
                url,
                e
            ),
        }
        // ここで ticket が落ち、「再検証中」の印が消える
    });
    match shared.workers.try_run(job) {
        Ok(()) => {
            shared.cache.note_stale_served();
            Refresh::Started
        }
        Err(_returned) => {
            // 生きているスレッドが上限。**待ち行列には積まない** (モジュール冒頭の理由)。
            // 戻ってきた仕事はここで落ち、番人が印を消す
            shared.cache.note_revalidation_dropped();
            log_debug!(
                Some(conn_id),
                "background revalidation skipped (no worker thread available)"
            );
            Refresh::NotStarted
        }
    }
}

/// 背景再検証の応答先頭を通常経路と同じ [`Framing::scan_response_head`] で検査する (T45.18)。
///
/// 不正・重複不一致の `Content-Length` や頼んでいない 101 応答は `InvalidData` で破棄し、
/// 正常なら `(枠組み, 接続を再利用できるか)` を返す。
fn validate_response_head(status: u16, rhead: &[u8]) -> io::Result<(Framing, bool)> {
    let scan = Framing::scan_response_head(status, false, rhead);
    let framing = scan.framing.map_err(|bad| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("bad Content-Length {:?}", bad.0),
        )
    })?;
    if status == 101 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsolicited 101 Switching Protocols",
        ));
    }
    let reusable = rhead.starts_with(b"HTTP/1.1") && framing != Framing::Close && !scan.close;
    Ok((framing, reusable))
}

#[allow(clippy::too_many_arguments)]
fn revalidate(
    cache: &Cache,
    upstream: &Upstream,
    metrics: &Metrics,
    timeout: Duration,
    connect_timeout: Duration,
    origin: &Origin,
    key: CacheKey,
    url: &str,
    cached_head: &[u8],
    accept_encoding: Option<&str>,
    conn_id: usize,
) -> io::Result<&'static str> {
    let cached = freshness::parse_cached_head(cached_head);
    let pool_key = origin.pool_key();
    // 裏側の再検証は別スレッドで走る (要求の判定とは別の解決になる)。ここで引き直す
    let (mut server, reused) = acquire_origin(
        upstream,
        timeout,
        connect_timeout,
        conn_id,
        origin,
        &pool_key,
        None,
    )?;
    metrics.inc_origin_conn(reused);

    let mut ae_buf = [0u8; 160];
    let mut ae_owned = String::new();
    let via_line = crate::via::line();
    let mut extra: [&str; 2] = [via_line, ""];
    let mut n_extra = 1usize;
    if let Some(ae) = accept_encoding {
        let prefix = "Accept-Encoding: ";
        let need = prefix.len() + ae.len() + 2;
        if need <= ae_buf.len() {
            ae_buf[..prefix.len()].copy_from_slice(prefix.as_bytes());
            ae_buf[prefix.len()..prefix.len() + ae.len()].copy_from_slice(ae.as_bytes());
            ae_buf[prefix.len() + ae.len()..need].copy_from_slice(b"\r\n");
            if let Ok(line) = std::str::from_utf8(&ae_buf[..need]) {
                extra[n_extra] = line;
                n_extra += 1;
            }
        } else {
            ae_owned.reserve(need);
            ae_owned.push_str(prefix);
            ae_owned.push_str(ae);
            ae_owned.push_str("\r\n");
            extra[n_extra] = &ae_owned;
            n_extra += 1;
        }
    }
    let head = request_head(
        "GET",
        origin,
        &extra[..n_extra],
        &freshness::conditional_headers(&cached),
    );
    server.get_mut().write_all(&head)?;
    server.get_mut().flush()?;

    // 生バイト列だけを読み、通常経路と同じ `Framing::scan_response_head` で検査する (T45.18)
    let (rhead, status) = crate::response::read_head(&mut server)?;
    let (framing, reusable) = validate_response_head(status, &rhead)?;
    let now = cache.now();
    let cfg = cache.config();

    if status == 304 {
        let outcome =
            apply_not_modified(cache, key, url, conn_id, now, &cached, cached_head, &rhead);
        if reusable {
            upstream.pool.put(&pool_key, server, timeout);
        }
        return Ok(outcome);
    }
    if !(200..500).contains(&status) {
        // オリジン側の問題 (5xx): 古い表現は残す。4xx (404・410 など) はオリジンの答えなので、
        // 同期の再検証と同じく保存できれば置き換え、できなければ消す (RFC 9111 §4.3.3 で古い表現を
        // 残してよいのは 5xx。T32.13)。今までは 4xx でも残し、grace の間は古い 200 を `REFRESHING` で
        // 配って、配るたびに再検証を 1 本出していた
        return Ok("origin error, stale kept");
    }
    // 最後が chunked でない TE (T28.1): 区切りがオリジンと食い違いうるので保存し直さない
    if framing == Framing::Close && Framing::response_has_transfer_encoding(&rhead) {
        return Ok("unframed Transfer-Encoding, stale kept");
    }
    let Some(p) =
        freshness::response_policy_lines(status, headers::response_lines(&rhead), false, cfg, now)
    else {
        cache.remove(key);
        return Ok("not cacheable any more, removed");
    };
    if !store_fresh_copy(cache, key, url, conn_id, &mut server, framing, &rhead, &p)? {
        return Ok("truncated, stale kept");
    }
    if reusable {
        upstream.pool.put(&pool_key, server, timeout);
    }
    Ok("replaced with a fresh copy")
}

/// カンマ区切りの Cache-Control / Pragma から指定ディレクティブを大小無視・ゼロ確保で探す (T46.40)。
fn has_directive_ascii_ci(value: &str, name: &str) -> bool {
    let bytes = value.as_bytes();
    let mut start = 0usize;
    let mut in_quotes = false;
    let mut escaped = false;
    let mut i = 0usize;
    while i <= bytes.len() {
        let at_end = i == bytes.len();
        let b = if at_end { b',' } else { bytes[i] };
        if !at_end && escaped {
            escaped = false;
        } else if !at_end && in_quotes {
            if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_quotes = false;
            }
        } else if !at_end && b == b'"' {
            in_quotes = true;
        } else if b == b',' {
            let part = value[start..i].trim_ascii();
            if part.eq_ignore_ascii_case(name) {
                return true;
            }
            if part.len() > name.len()
                && part.is_char_boundary(name.len())
                && part[..name.len()].eq_ignore_ascii_case(name)
                && part[name.len()..].trim_ascii_start().starts_with('=')
            {
                return true;
            }
            start = i + 1;
        }
        i += 1;
    }
    false
}

/// 304 の生先頭が保存を禁じているか (`response_pairs` / `to_ascii_lowercase` なしで判定。T45.18, T46.40)。
fn not_modified_forbids_storing_head(rhead: &[u8]) -> bool {
    headers::response_lines(rhead).any(|(k, v)| {
        if k.eq_ignore_ascii_case("vary") {
            !freshness::vary_is_supported(v)
        } else if k.eq_ignore_ascii_case("cache-control") || k.eq_ignore_ascii_case("pragma") {
            has_directive_ascii_ci(v, "no-store") || has_directive_ascii_ci(v, "private")
        } else {
            false
        }
    })
}

/// 304 の生先頭から再検証後の鮮度方針を決める (`response_pairs` による複製なし。T45.18)。
fn revalidated_policy_head(
    rhead: &[u8],
    cached: &freshness::CachedHead,
    cfg: &crate::cache::CacheConfig,
    now: u64,
) -> freshness::Policy {
    let mut has_cc = false;
    let mut has_expires = false;
    let mut has_date = false;
    let mut has_lm = false;
    let mut has_etag = false;
    for (k, _) in headers::response_lines(rhead) {
        if k.eq_ignore_ascii_case("cache-control") {
            has_cc = true;
        } else if k.eq_ignore_ascii_case("expires") {
            has_expires = true;
        } else if k.eq_ignore_ascii_case("date") {
            has_date = true;
        } else if k.eq_ignore_ascii_case("last-modified") {
            has_lm = true;
        } else if k.eq_ignore_ascii_case("etag") {
            has_etag = true;
        }
    }
    let mut fallback: [Option<(&str, &str)>; 5] = [None; 5];
    let mut n = 0usize;
    if !has_cc && !has_expires {
        if let Some(v) = cached.cache_control.as_deref() {
            fallback[n] = Some(("cache-control", v));
            n += 1;
        }
        if let Some(v) = cached.expires.as_deref() {
            fallback[n] = Some(("expires", v));
            n += 1;
        }
        if !has_date && let Some(v) = cached.date.as_deref() {
            fallback[n] = Some(("date", v));
            n += 1;
        }
    }
    if !has_lm && let Some(v) = cached.last_modified.as_deref() {
        fallback[n] = Some(("last-modified", v));
        n += 1;
    }
    if !has_etag && let Some(v) = cached.etag.as_deref() {
        fallback[n] = Some(("etag", v));
        n += 1;
    }
    let lines = headers::response_lines(rhead)
        .filter(|(k, _)| {
            !k.eq_ignore_ascii_case("set-cookie") && !k.eq_ignore_ascii_case("set-cookie2")
        })
        .chain(fallback[..n].iter().flatten().copied());
    freshness::response_policy_lines(200, lines, false, cfg, now).unwrap_or(freshness::Policy {
        ttl: Duration::ZERO,
        validators: cached.etag.is_some() || cached.last_modified.is_some(),
        must_revalidate: cached.must_revalidate,
        age: 0,
    })
}

/// 裏の再検証で届いた 304 を保存済みの表現に当てる (T34.24)。validator が保存済みと違う (T32.9)・
/// 保存を禁じた (T29.0) なら消し、そうでなければ期限を延ばして先頭も書き直す (T28.2)。
/// 戻り値はログに書く結末。接続をプールへ戻すのは呼ぶ側 (この後)。
#[allow(clippy::too_many_arguments)]
fn apply_not_modified(
    cache: &Cache,
    key: CacheKey,
    url: &str,
    conn_id: usize,
    now: u64,
    cached: &freshness::CachedHead,
    cached_head: &[u8],
    rhead: &[u8],
) -> &'static str {
    // 304 の validator が保存済みと違う (T32.9): 延ばさずに消して終える (次の要求は普通のミス)
    if super::fetch::not_modified_conflicts_head(cached, rhead) {
        cache.remove(key);
        return "304 names another representation, removed";
    }
    // 304 が保存を禁じた: 延命せず消す (T29.0)。304 の `Set-Cookie` は誰にも渡さない
    // (裏の再検証の要求は利用者のものではない)
    if not_modified_forbids_storing_head(rhead) {
        cache.remove(key);
        return "304 forbids storing, removed";
    }
    let p = revalidated_policy_head(rhead, cached, cache.config(), now);
    // 304 のヘッダーで保存済みの先頭も書き直す (T28.2。同期の再検証と同じ)
    match headers::merge_not_modified(cached_head, rhead) {
        Some(new_head) => {
            cache.refresh_with_head(key, url, &new_head, p.ttl, p.age, conn_id);
        }
        None => {
            cache.refresh(key, p.ttl, p.age, conn_id);
        }
    }
    cache.note_background_revalidation();
    "304, refreshed"
}

/// 裏の再検証で届いた新しい表現 (`rhead` と本文) を保存し直す (T34.24)。本文が途中で切れたら保存を
/// 捨てて偽 (古い表現が残る)。読めなければ誤り。
#[allow(clippy::too_many_arguments)]
fn store_fresh_copy(
    cache: &Cache,
    key: CacheKey,
    url: &str,
    conn_id: usize,
    server: &mut OriginConn,
    framing: Framing,
    rhead: &[u8],
    p: &freshness::Policy,
) -> io::Result<bool> {
    let sanitized = headers::sanitize_response_head(rhead);
    let stored_head = sanitized.assemble(&[] as &[&str]);
    let expected = match framing {
        Framing::Length(n) => Some(n.saturating_add(stored_head.len() as u64)),
        _ => None,
    };
    let mut sink = cache.begin_store(key, url, p.ttl, p.age, p.validators, expected, conn_id);
    sink.write(&stored_head);
    let mut buf = super::buffers::CopyBuf::take();
    let clean = {
        let mut body = BodyReader::new(&mut *server, framing);
        loop {
            match body.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => sink.write(&buf[..n]),
                Err(e) => {
                    sink.abort();
                    return Err(e);
                }
            }
        }
        body.finished_cleanly()
    };
    if !clean {
        sink.abort();
        return Ok(false);
    }
    sink.finish();
    cache.note_background_revalidation();
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// T45.18: 不正・重複不一致の `Content-Length` と 101 応答を `InvalidData` で破棄する。
    #[test]
    fn validate_response_head_rejects_bad_cl_and_101() {
        // 正常系: 単一 CL / 重複一致 CL / chunked / Connection: close / HTTP/1.0
        assert_eq!(
            validate_response_head(200, b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n").unwrap(),
            (Framing::Length(5), true)
        );
        assert_eq!(
            validate_response_head(
                200,
                b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Length: 5\r\n\r\n"
            )
            .unwrap(),
            (Framing::Length(5), true)
        );
        assert_eq!(
            validate_response_head(
                200,
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
            )
            .unwrap(),
            (Framing::Chunked, false)
        );
        assert_eq!(
            validate_response_head(200, b"HTTP/1.0 200 OK\r\nContent-Length: 5\r\n\r\n").unwrap(),
            (Framing::Length(5), false)
        );

        // 異常系: 重複不一致 CL・非数値 CL・負の CL・101 応答
        for (status, head) in [
            (
                200u16,
                &b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Length: 10\r\n\r\n"[..],
            ),
            (200, b"HTTP/1.1 200 OK\r\nContent-Length: abc\r\n\r\n"),
            (200, b"HTTP/1.1 200 OK\r\nContent-Length: -1\r\n\r\n"),
            (
                101,
                b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\r\n",
            ),
        ] {
            assert_eq!(
                validate_response_head(status, head).unwrap_err().kind(),
                io::ErrorKind::InvalidData,
                "status={} head={:?}",
                status,
                String::from_utf8_lossy(head)
            );
        }
    }

    /// T45.18: 304 のゼロコピー方針判定が `response_pairs` を使う従来版と一致する。
    #[test]
    fn zero_copy_304_helpers_match_pairs_based_api() {
        let cached_head = b"HTTP/1.1 200 OK\r\nETag: \"v1\"\r\nCache-Control: max-age=60\r\n\r\n";
        let cached = freshness::parse_cached_head(cached_head);
        let cfg = crate::cache::CacheConfig::default();
        let now = 1_700_000_000;

        for rhead in [
            &b"HTTP/1.1 304 Not Modified\r\nETag: \"v1\"\r\nCache-Control: max-age=120\r\n\r\n"[..],
            b"HTTP/1.1 304 Not Modified\r\nETag: \"v1\"\r\nSet-Cookie: sid=1\r\n\r\n",
            b"HTTP/1.1 304 Not Modified\r\nCache-Control: no-store\r\n\r\n",
            b"HTTP/1.1 304 Not Modified\r\nVary: Cookie\r\n\r\n",
        ] {
            let pairs = headers::response_pairs(rhead);
            assert_eq!(
                not_modified_forbids_storing_head(rhead),
                freshness::not_modified_forbids_storing(&pairs)
            );
            assert_eq!(
                revalidated_policy_head(rhead, &cached, &cfg, now),
                freshness::revalidated_policy(&pairs, &cached, &cfg, now)
            );
        }
    }
}
