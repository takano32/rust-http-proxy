//! `/snapshot` サイズ上限超過時の部分切り詰め・間引き処理 (T49.25)。

use super::*;

/// 既に取得済みの全量 JSON から `MAX_BODY` (256 KiB) 境界の有効要素へ切り詰める (T45.64)。
///
/// ロックを再取得せず (`Endpoint` を受け取らない)、`dns`・`hosts`・`recent` は先頭から、
/// `profile` は末尾 (新しい標本側) から `MAX_BODY` の予算に収まる件数だけを残して
/// 末尾の `shown` / `truncated` / `next_offset` (`recent` は `count` も) を更新する。
pub(super) fn cut_part(name: &str, whole: &str) -> String {
    match name {
        "recent" => cut_prefix_array(whole, "\"recent\":[", true),
        "dns" => cut_prefix_array(whole, "\"entries\":[", false),
        "hosts" => cut_prefix_array(whole, "\"hosts\":[", false),
        "profile" => cut_profile_array(whole),
        _ => unreachable!("切った形の無い部: {}", name),
    }
}

/// JSON 配列 `[...]` のトップレベル要素のバイト範囲 `(start, end)` と閉じ `]` の位置を返す。
fn scan_json_array(s: &str, open_bracket: usize) -> Option<(Vec<(usize, usize)>, usize)> {
    let bytes = s.as_bytes();
    if bytes.get(open_bracket).copied() != Some(b'[') {
        return None;
    }
    let start_pos = open_bracket + 1;
    if bytes.get(start_pos).copied() == Some(b']') {
        return Some((Vec::new(), start_pos));
    }
    let mut spans = Vec::new();
    let mut elem_start = start_pos;
    let mut depth = 0usize;
    let mut in_str = false;
    let mut escape = false;
    for (i, &b) in bytes.iter().enumerate().skip(start_pos) {
        if in_str {
            if escape {
                escape = false;
            } else if b == b'\\' {
                escape = true;
            } else if b == b'"' {
                in_str = false;
            }
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'[' | b'{' => depth += 1,
            b']' | b'}' => {
                if depth == 0 {
                    if b != b']' {
                        return None;
                    }
                    spans.push((elem_start, i));
                    return Some((spans, i));
                }
                depth -= 1;
            }
            b',' if depth == 0 => {
                spans.push((elem_start, i));
                elem_start = i + 1;
            }
            _ => {}
        }
    }
    None
}

/// JSON 末尾のプリミティブ欄 `"<key>":<val>` を `new_val` に差し替える。
pub(super) fn replace_json_field(tail: &str, key: &str, new_val: &str) -> String {
    let needle = format!("\"{}\":", key);
    let Some(pos) = tail.rfind(&needle) else {
        return tail.to_string();
    };
    let val_start = pos + needle.len();
    let val_end = tail[val_start..]
        .find([',', '}'])
        .map_or(tail.len(), |i| val_start + i);
    let mut out = String::with_capacity(tail.len() - (val_end - val_start) + new_val.len());
    out.push_str(&tail[..val_start]);
    out.push_str(new_val);
    out.push_str(&tail[val_end..]);
    out
}

/// `dns`・`hosts`・`recent` 用: 先頭から `MAX_BODY - TRAILER` に収まる要素だけを残す。
fn cut_prefix_array(whole: &str, arr_key: &str, update_count: bool) -> String {
    let Some(key_pos) = whole.find(arr_key) else {
        return whole.to_string();
    };
    let open_bracket = key_pos + arr_key.len() - 1;
    let Some((spans, close_bracket)) = scan_json_array(whole, open_bracket) else {
        return whole.to_string();
    };
    let budget = MAX_BODY - TRAILER;
    let mut out_len = open_bracket + 1;
    let mut shown = 0usize;
    let mut cut = false;
    let mut cut_end = open_bracket + 1;
    for &(start, end) in &spans {
        let item_len = end - start;
        if out_len + item_len + 2 > budget {
            cut = true;
            break;
        }
        if shown > 0 {
            out_len += 1;
        }
        out_len += item_len;
        cut_end = end;
        shown += 1;
    }
    if !cut {
        return whole.to_string();
    }
    let shown_s = shown.to_string();
    let mut tail = whole[close_bracket + 1..].to_string();
    if update_count {
        tail = replace_json_field(&tail, "count", &shown_s);
    }
    tail = replace_json_field(&tail, "shown", &shown_s);
    tail = replace_json_field(&tail, "truncated", "true");
    tail = replace_json_field(&tail, "next_offset", &shown_s);
    let mut out = String::with_capacity(cut_end + 1 + tail.len());
    out.push_str(&whole[..cut_end]);
    out.push(']');
    out.push_str(&tail);
    out
}

/// `profile` 用: 新しい方 (配列末尾) から `MAX_BODY - HEADER_ROOM` に収まる標本だけを残す。
fn cut_profile_array(whole: &str) -> String {
    const ARR_KEY: &str = "\"samples\":[";
    let Some(key_pos) = whole.find(ARR_KEY) else {
        return whole.to_string();
    };
    let open_bracket = key_pos + ARR_KEY.len() - 1;
    let Some((spans, close_bracket)) = scan_json_array(whole, open_bracket) else {
        return whole.to_string();
    };
    let budget = MAX_BODY.saturating_sub(profile::HEADER_ROOM);
    let mut used = 0usize;
    let mut shown = 0usize;
    let mut cut = false;
    let mut keep_start = close_bracket;
    for &(start, end) in spans.iter().rev() {
        let row_len = end - start;
        if used + row_len + 1 > budget {
            cut = true;
            break;
        }
        used += row_len + 1;
        keep_start = start;
        shown += 1;
    }
    if !cut {
        return whole.to_string();
    }
    let shown_s = shown.to_string();
    let mut tail = whole[close_bracket + 1..].to_string();
    tail = replace_json_field(&tail, "shown", &shown_s);
    tail = replace_json_field(&tail, "truncated", "true");
    tail = replace_json_field(&tail, "next_offset", &shown_s);
    let kept = if shown == 0 {
        ""
    } else {
        &whole[keep_start..close_bracket]
    };
    let mut out = String::with_capacity(open_bracket + 1 + kept.len() + 1 + tail.len());
    out.push_str(&whole[..open_bracket + 1]);
    out.push_str(kept);
    out.push(']');
    out.push_str(&tail);
    out
}

/// 頭 (`taken_at` など) と鍵の飾りぶんの余白。
pub(super) fn overhead_of(part: &[(&'static str, String)]) -> usize {
    512 + part.iter().map(|(k, _)| k.len() + 8).sum::<usize>()
}

/// 合計が `limit` を越えていたら [`DROP_ORDER`] の順に `null` へ置き換え、落とした名前を返す。
///
/// 落とす順は「大きい割に後から取り直せるもの」から: `recent` (2,000 件) →
/// `log` (1,000 行) → `history.5` (5 秒標本 720 本。60 秒と 3600 秒があれば形は見える)。
pub(super) fn drop_to_fit(part: &mut [(&'static str, String)], limit: usize) -> Vec<&'static str> {
    let mut total: usize = overhead_of(part) + part.iter().map(|(_, v)| v.len()).sum::<usize>();
    let mut dropped = Vec::new();
    for name in DROP_ORDER {
        if total <= limit {
            break;
        }
        if let Some((_, body)) = part.iter_mut().find(|(k, _)| *k == name) {
            total = total - body.len() + 4;
            *body = "null".to_string();
            dropped.push(name);
        }
    }
    dropped
}
