//! 配信の段 (ヘッダー組み立て): クライアント向けの枠組み判定、応答先頭の組み立て、
//! unsafe メソッド成功時のキャッシュ無効化 (T46.71)。

use super::super::Exchange;
use super::super::ctx::content_length_line;
use super::super::serve::age_line;
use crate::body::Framing;
use crate::headers;
use crate::request::parse_origin;

/// unsafe メソッドへの成功応答で、対象 URL と `Location` / `Content-Location` の先 (同じオリジンのもの) の
/// キャッシュを無効化する (RFC 9111 §4.4)。
#[inline]
pub(super) fn invalidate_targets(x: &Exchange<'_>, head: &[u8]) {
    x.cache.invalidate(x.ctx.url, x.ctx.conn_id);
    for name in ["location", "content-location"] {
        if let Some(target) = headers::response_value(head, name)
            && let Ok(o) = parse_origin(target, None)
            && o.scheme == x.origin.scheme
            && o.server_addr() == x.server_addr
        {
            x.cache.invalidate(&o.url(), x.ctx.conn_id);
        }
    }
}

/// クライアント向けの枠組み: 長さが分かればそのまま、分からなければ HTTP/1.1 には再 chunk。
/// 最後が chunked でない TE の応答 (`unframed_te`) は、オリジンの TE の行を残して閉じるまでを本文にする
/// (T28.35。`gzip, chunked` に包み直してもよいが、バイト列をオリジンのまま渡す方を選んだ)
#[inline]
pub(super) fn client_framing(framing: Framing, unframed_te: bool, http11: bool) -> Framing {
    match framing {
        Framing::None | Framing::Length(_) => framing,
        Framing::Close if unframed_te => Framing::Close,
        Framing::Chunked | Framing::Close => {
            if http11 {
                Framing::Chunked
            } else {
                Framing::Close
            }
        }
    }
}

/// クライアントへ返す応答の先頭を組む。オリジンの先頭から hop-by-hop と枠組みの名前を落とし、
/// 自分で決めた枠組み・`Date` (無ければ)・`Age`・`Via`・`Connection` の行を足す。
#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn build_client_head(
    head: &[u8],
    sanitized: Option<&headers::ResponseHead>,
    client_framing: Framing,
    unframed_te: Option<&str>,
    head_only: bool,
    http11: bool,
    has_date: bool,
    age_secs: Option<u64>,
    connection: &'static str,
) -> Vec<u8> {
    // 足すヘッダー行は借用のまま持つ (`Vec<String>` と `format!` を要求ごとに作らない)
    let mut cl_buf = [0u8; 40];
    // HEAD のときだけ確保する (それ以外は 1 バイトも作らない)
    let cl_owned;
    let mut age_buf = [0u8; 32];
    let mut date_buf = [0u8; 35];
    let mut extra: [&str; 5] = [""; 5];
    let mut n_extra = 0usize;
    match client_framing {
        Framing::Length(len) => {
            extra[0] = content_length_line(&mut cl_buf, len);
            n_extra = 1;
        }
        Framing::Chunked => {
            extra[0] = "Transfer-Encoding: chunked";
            n_extra = 1;
        }
        Framing::Close if let Some(te) = unframed_te => {
            extra[0] = te;
            n_extra = 1;
        }
        Framing::None if head_only => {
            // HEAD: GET と同じヘッダーを返す (本文は無い)。TE があれば GET と同じく、最後が chunked なら
            // `Transfer-Encoding: chunked`、そうでなければオリジンの並びを 1 行で (HTTP/1.1 のクライアントだけ。
            // T28.36)。TE が無ければ `Content-Length`
            let te = if http11 {
                Framing::response_transfer_encoding_line(head)
            } else {
                None
            };
            if let Some(te) = te {
                let chunked = te
                    .rsplit(',')
                    .next()
                    .is_some_and(|t| t.trim_ascii().eq_ignore_ascii_case("chunked"));
                cl_owned = if chunked {
                    "Transfer-Encoding: chunked".to_string()
                } else {
                    te
                };
                extra[0] = &cl_owned;
                n_extra = 1;
            } else if let Some(v) = headers::response_value(head, "content-length") {
                cl_owned = format!("Content-Length: {}", v);
                extra[0] = &cl_owned;
                n_extra = 1;
            }
        }
        _ => {}
    }
    // 応答にも自分の `Via` を足す (RFC 9110 §7.6.3。T28.10)。保存する先頭 (`cached_head`) には入れない
    // `Date` の無い応答には自分で付ける (RFC 9110 §6.6.1: 時計を持つ送り手は付けなければならない。T29.9)。
    // 有無は枠組みと同じ 1 回の走査で見ているので、`Date` のある応答 (ほとんど全部) には何も足さない
    if !has_date {
        extra[n_extra] = crate::httpdate::date_line(&mut date_buf);
        n_extra += 1;
    }
    if let Some(age) = age_secs {
        extra[n_extra] = age_line(&mut age_buf, age);
        n_extra += 1;
    }
    extra[n_extra] = crate::via::field();
    n_extra += 1;
    extra[n_extra] = connection;
    n_extra += 1;
    let extra = &extra[..n_extra];
    match sanitized {
        Some(h) => h.assemble(extra),
        None => {
            let mut out = Vec::with_capacity(head.len() + 96);
            headers::write_response_head(&mut out, head, None, &[], extra);
            out
        }
    }
}
