//! 配信の段: 保存の方針を決め、クライアント向けの先頭を組み、本文を運びながら保存し、
//! オリジンの接続の後始末と状態の文字列・アクセスログまで。

mod body;
mod head;

use std::borrow::Cow;
use std::io::{self, Write};

#[cfg(test)]
use self::body::flush_buffered_prefix;
use self::body::{read_small_body_first, relay_body};
use self::head::{build_client_head, client_framing, invalidate_targets};
use super::fetch::Fetched;
use super::lookup::CacheState;
use super::reply::HeadFacts;
use super::{ClientWriter, Exchange, Stage};
use crate::body::Framing;
use crate::cache::{FetchOutcome, StoreSink};
use crate::freshness;
use crate::headers;

/// 応答を配信しつつ保存し、後始末とアクセスログまで済ませる。戻り値はクライアント接続を次の要求に使えるか。
#[inline]
pub(super) fn deliver(
    x: &mut Exchange<'_>,
    client: &mut ClientWriter<'_>,
    cs: &mut CacheState<'_>,
    fetched: Fetched,
    facts: HeadFacts,
) -> Stage<bool> {
    let Fetched {
        server,
        head,
        status,
        request_body_bytes,
        ..
    } = fetched;
    // 応答の先頭を見た段 (`reply`) が 304 で接続を手放すときは `Done` で抜けているので、通常は必ず持っている。
    // 万一の不整合でも panic せず I/O エラーで安全に閉じる (T46.50)
    let Some(mut server) = server else {
        return Err(io::Error::other("origin connection missing in deliver").into());
    };
    let HeadFacts {
        framing,
        age_secs,
        has_date,
        origin_reusable,
        unframed_te,
    } = facts;
    let key = cs.key;
    let (cache, conn_id) = (x.cache, x.ctx.conn_id);
    let (http11, head_only, url) = (x.http11, x.ctx.head_only, x.ctx.url);

    // ---- 配信しつつ保存 ----
    let policy = storage_plan(x, cs, status, &head, unframed_te.is_some());
    // 保存するのは元の Location のまま (配信時に必要なら書き換える)。
    // マッピング形式でなければ String を 1 本ずつ作らずに直接バイト列へ書く。
    // **保存しないなら組み立てもしない**: 素通しの経路では、この 1 本のために
    // 応答ヘッダーをもう一度なめて Vec を育て直していた (要求ごとに確保 5 回)
    let cached_head = policy.is_some().then(|| {
        let mut out = Vec::with_capacity(head.len() + 64);
        headers::write_response_head(&mut out, &head, None, &[], &[] as &[&str]);
        out
    });
    let sanitized = x.origin.mapped.then(|| {
        let mut h = headers::sanitize_response_head(&head);
        crate::request::map_locations(&mut h.lines);
        h
    });
    let client_framing = client_framing(framing, unframed_te.is_some(), http11);
    if client_framing == Framing::Close {
        x.ctx.keep_client = false;
    }
    let client_head = build_client_head(
        &head,
        sanitized.as_ref(),
        client_framing,
        unframed_te.as_deref(),
        head_only,
        http11,
        has_date,
        age_secs,
        x.ctx.connection_line(),
    );
    let expected = match framing {
        Framing::Length(n) => cached_head
            .as_ref()
            .map(|h| n.saturating_add(h.len() as u64)),
        _ => None,
    };
    let mut sink =
        policy.map(|p| cache.begin_store(key, url, p.ttl, p.age, p.validators, expected, conn_id));
    if let (Some(s), Some(h)) = (sink.as_mut(), cached_head.as_ref()) {
        s.write(h);
    }

    let (mut pre_buf, early) = read_small_body_first(
        x,
        client,
        &mut server,
        &mut sink,
        framing,
        client_framing,
        head_only,
    )?;

    client.write_all(&client_head)?;
    let mut body_bytes = early as u64;
    if let Some(buf) = pre_buf.as_ref()
        && early > 0
    {
        // 先に読み切った本文 (ヘッダーのすぐ後ろに置く)
        client.write_all(&buf[..early])?;
    }
    let (moved, clean) = relay_body(
        x,
        client,
        &mut server,
        &mut sink,
        &mut pre_buf,
        early,
        framing,
        client_framing,
        head_only,
    )?;
    body_bytes += moved;
    if clean && client_framing == Framing::Chunked {
        crate::body::write_last_chunk(client)?;
    }
    client.flush()?;

    if clean && origin_reusable {
        x.shared
            .upstream
            .pool
            .put(x.ctx.pool_key, server, x.shared.timeout);
    }
    let total = client_head.len() as u64 + body_bytes;
    let keep = finish(
        x,
        cs,
        policy.as_ref(),
        &mut sink,
        clean,
        (status, total, request_body_bytes),
    );
    Ok(keep)
}

/// 保存の方針を決める (保存してよい要求で、閉じるまでの TE でない応答だけ)。保存しないと決まった
/// 新しい表現 (2xx / 3xx) が届いたら古い表現も捨て、unsafe メソッドへの成功応答では対象のキャッシュを
/// 無効化する (T34.19)。
#[inline]
fn storage_plan(
    x: &Exchange<'_>,
    cs: &CacheState<'_>,
    status: u16,
    head: &[u8],
    unframed_te: bool,
) -> Option<freshness::Policy> {
    let (cache, head_only) = (x.cache, x.ctx.head_only);
    let (key, now, cfg, cache_on) = (cs.key, cs.now, cs.cfg, cs.cache_on);
    let policy = if cs.store_allowed && !unframed_te {
        freshness::response_policy_lines(
            status,
            headers::response_lines(head),
            x.ctx.req.cookie,
            cfg,
            now,
        )
    } else {
        None
    };
    if policy.is_none() && cs.stale.is_some() && (200..400).contains(&status) && status != 206 {
        // 新しい表現が届いたのに保存できないので、古い表現も捨てる (4xx/5xx では残す)。
        // `Range` 要求への 206 は全体の置き換えではないので残す (T34.143。捨てると次の素の GET が
        // 再検証で延ばせずに MISS になる)
        cache.remove(key);
    }
    // unsafe メソッドへの成功応答は対象 URL (と Location 先) のキャッシュを無効化する (RFC 9111 §4.4)
    if !x.is_get && !head_only && (200..400).contains(&status) && cache_on {
        invalidate_targets(x, head);
    }
    policy
}

/// 本文を運び終えたあとの始末: 保存を締め (または捨て)、合流を待つ要求へ結果を知らせ、バイトを数えて
/// アクセスログを書く (使い回せる接続をプールへ戻すのは呼ぶ側で、この前)。戻り値はクライアント接続を
/// 次の要求に使えるか。
///
/// `(status, total, request_body_bytes)` の `total` はクライアントへ書いた先頭と本文のバイト数。
#[inline]
fn finish(
    x: &mut Exchange<'_>,
    cs: &mut CacheState<'_>,
    policy: Option<&freshness::Policy>,
    sink: &mut Option<StoreSink<'_>>,
    clean: bool,
    (status, total, request_body_bytes): (u16, u64, u64),
) -> bool {
    let (cache, metrics) = (x.cache, x.ctx.metrics);
    let (key, now, lookup_allowed) = (cs.key, cs.now, cs.lookup_allowed);
    let cache_state: Cow<'static, str> = if clean {
        match (policy, sink.take()) {
            (Some(p), Some(s)) => {
                let out = s.finish();
                if out.memory || out.disk {
                    if let Some(guard) = cs.leader.take() {
                        guard.complete(FetchOutcome::Stored);
                    }
                    // 保存できたときだけ組み立てる (素通しの経路では確保しない)
                    Cow::Owned(format!("MISS stored ttl={}s", p.ttl.as_secs()))
                } else {
                    Cow::Borrowed("MISS")
                }
            }
            _ if !lookup_allowed => Cow::Borrowed("BYPASS"),
            _ => Cow::Borrowed("MISS"),
        }
    } else {
        // 途中で切れた本文はクライアントにもそれと分かる形 (終端チャンク無し / 短い本文) で伝わる
        if let Some(s) = sink.take() {
            s.abort();
        }
        x.ctx.keep_client = false;
        Cow::Borrowed("MISS truncated")
    };

    // 保存されなかった場合は待っている要求に自分で取りに行かせる (Drop でも通知される)
    if let Some(guard) = cs.leader.take() {
        // この鍵は保存されないと分かったので覚えておく (次の同時ミスは合流させない。T11.9)。
        // 途中で切れた転送は一時的な失敗なので覚えない (次はうまくいくかもしれない)
        if clean {
            cache.remember_not_stored(key, now);
        }
        guard.complete(FetchOutcome::NotStored);
    }
    // 起動時の自己ベンチ (T14.43) が自分で打った要求のバイトは合計に足さない
    // (`/status` の `bytes_forwarded` と `/history` の `bytes` に 20 MB の山が立つため)。
    // 費用は自己ベンチが回っていないときの原子の読み 1 回
    if !proxy_metrics::selfbench::is_target(x.ctx.pool_key) {
        metrics.add_bytes(total + request_body_bytes);
    }
    // 個票の「上り」は要求の本文ぶん (ヘッダーぶんは本体クレートが足す。T14.4)
    x.ctx.up_bytes = request_body_bytes;
    x.ctx.log(status, total, &cache_state);
    x.ctx.keep_client
}

#[cfg(test)]
mod tests;
