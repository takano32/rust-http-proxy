//! 時刻と行の組み立て: UTC のタイムスタンプ (秒までは使い回す)、行の頭 (`… INFO  [conn#12] `)、
//! アクセスログの本体 (`ACCESS …`)。`String` を作らずに使い回しのバッファへ直に書く。
//! T34.56 で `log.rs` から移した (本体は変えていない)。

use super::{Access, Level};
use std::cell::RefCell;
use std::io::Write;
use std::time::{SystemTime, UNIX_EPOCH};

/// UTC のタイムスタンプ文字列 (`2026-09-02T01:23:45.678Z`) を生成する。
///
/// ログを 1 行出すだけなら [`log_line`] / [`access`] が使い回しのバッファへ直接書くので、
/// この関数は `String` が要る呼び出し元のためだけに残してある。
#[cfg(test)]
pub(crate) fn timestamp() -> String {
    let mut buf = Vec::with_capacity(24);
    push_timestamp(&mut buf);
    String::from_utf8(buf).unwrap_or_default()
}

/// UNIX epoch 秒を UTC の (年, 月, 日, 時, 分, 秒) へ変換する (Howard Hinnant のアルゴリズム)。
pub fn civil_from_epoch(secs: u64) -> (i64, u32, u32, u32, u32, u32) {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (h, mi, s) = (
        (rem / 3600) as u32,
        ((rem % 3600) / 60) as u32,
        (rem % 60) as u32,
    );

    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if mo <= 2 { y + 1 } else { y };

    (y, mo, d, h, mi, s)
}

/// 10 進で書き足す (`{:0width$}` と同じ。桁が足りなければ先頭に `0` を詰める)。
/// `Display` を通さないので `String` を作らない。
pub(super) fn push_padded(buf: &mut Vec<u8>, v: u64, width: usize) {
    let mut digits = [0u8; 20];
    let mut i = digits.len();
    let mut n = v;
    loop {
        i -= 1;
        digits[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    for _ in digits.len() - i..width {
        buf.push(b'0');
    }
    buf.extend_from_slice(&digits[i..]);
}

thread_local! {
    /// 直近に組み立てた「秒まで」のタイムスタンプ (`2026-09-02T01:23:45.`) と、その epoch 秒。
    /// 秒が変わらない限り作り直さない (`civil_from_epoch` の除算とゼロ詰めは要求ごとに効く)。
    static SECOND: RefCell<(u64, Vec<u8>)> = const { RefCell::new((u64::MAX, Vec::new())) };
}

/// 秒までの部分 (`2026-09-02T01:23:45.`) を書き足す。
pub(super) fn push_second(buf: &mut Vec<u8>, secs: u64) {
    let (y, mo, d, h, mi, s) = civil_from_epoch(secs);
    // epoch 秒は u64 なので年は必ず 1970 以降 (負にはならない)
    push_padded(buf, y.max(0) as u64, 4);
    buf.push(b'-');
    push_padded(buf, mo as u64, 2);
    buf.push(b'-');
    push_padded(buf, d as u64, 2);
    buf.push(b'T');
    push_padded(buf, h as u64, 2);
    buf.push(b':');
    push_padded(buf, mi as u64, 2);
    buf.push(b':');
    push_padded(buf, s as u64, 2);
    buf.push(b'.');
}

/// `2026-09-02T01:23:45.678Z` を書き足す (秒までは使い回す)。
pub(super) fn push_timestamp_at(buf: &mut Vec<u8>, secs: u64, millis: u32) {
    SECOND.with(|cell| match cell.try_borrow_mut() {
        Ok(mut c) => {
            if c.0 != secs || c.1.is_empty() {
                c.1.clear();
                push_second(&mut c.1, secs);
                c.0 = secs;
            }
            buf.extend_from_slice(&c.1);
        }
        // 借用に失敗するのはログの中からログを呼んだときだけ (通常は起きない)
        Err(_) => push_second(buf, secs),
    });
    push_padded(buf, millis as u64, 3);
    buf.push(b'Z');
}

/// 現在時刻の `2026-09-02T01:23:45.678Z` を書き足す。
pub(super) fn push_timestamp(buf: &mut Vec<u8>) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    push_timestamp_at(buf, now.as_secs(), now.subsec_millis());
}

/// 1 行の頭 (`2026-09-02T01:23:45.678Z INFO  [conn#12] `) を書き足す。
pub(super) fn push_prefix(buf: &mut Vec<u8>, level: Level, conn_id: Option<usize>) {
    push_timestamp(buf);
    buf.push(b' ');
    buf.extend_from_slice(level.as_str().as_bytes());
    match conn_id {
        Some(id) => {
            buf.extend_from_slice(b" [conn#");
            push_padded(buf, id as u64, 1);
            buf.extend_from_slice(b"] ");
        }
        None => buf.extend_from_slice(b" [main] "),
    }
}

/// アクセスログの本体 (`ACCESS ...`) を書き足す。行の頭と改行は付けない。
pub(super) fn push_access(buf: &mut Vec<u8>, rec: &Access<'_>) {
    buf.extend_from_slice(b"ACCESS ");
    buf.extend_from_slice(rec.client.as_bytes());
    buf.extend_from_slice(b" \"");
    buf.extend_from_slice(rec.method.as_bytes());
    buf.push(b' ');
    buf.extend_from_slice(rec.target.as_bytes());
    buf.push(b' ');
    buf.extend_from_slice(rec.version.as_bytes());
    buf.extend_from_slice(b"\" ");
    buf.extend_from_slice(rec.status.as_bytes());
    buf.push(b' ');
    push_padded(buf, rec.bytes, 1);
    buf.extend_from_slice(b"B ");
    // `{:.1}` の丸め (最近接・偶数) を自前で真似ると 1 バイト変わることがあるので、
    // 小数だけは std に任せる (`Vec<u8>` への `write!` は確保しない)
    let _ = write!(buf, "{:.1}", rec.duration_ms);
    buf.extend_from_slice(b"ms cache=");
    buf.extend_from_slice(rec.cache.as_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    /// T46.75: `civil_from_epoch` のうるう年 (4 年 / 100 年 / 400 年)・2038 年超・日境境界。
    #[test]
    fn civil_from_epoch_leap_years_and_post_2038() {
        // UNIX epoch と初日の末尾
        assert_eq!(civil_from_epoch(0), (1970, 1, 1, 0, 0, 0));
        assert_eq!(civil_from_epoch(86_399), (1970, 1, 1, 23, 59, 59));
        assert_eq!(civil_from_epoch(86_400), (1970, 1, 2, 0, 0, 0));

        // 2000 年 (400 の倍数: うるう年)
        assert_eq!(civil_from_epoch(951_782_400), (2000, 2, 29, 0, 0, 0));
        assert_eq!(civil_from_epoch(951_868_799), (2000, 2, 29, 23, 59, 59));
        assert_eq!(civil_from_epoch(951_868_800), (2000, 3, 1, 0, 0, 0));

        // 2023 年 (平年: 2/28 -> 3/1)
        assert_eq!(civil_from_epoch(1_677_628_799), (2023, 2, 28, 23, 59, 59));
        assert_eq!(civil_from_epoch(1_677_628_800), (2023, 3, 1, 0, 0, 0));

        // 2024 年 (4 の倍数: うるう年)
        assert_eq!(civil_from_epoch(1_709_164_800), (2024, 2, 29, 0, 0, 0));
        assert_eq!(civil_from_epoch(1_709_251_200), (2024, 3, 1, 0, 0, 0));

        // 2038 年問題境界 (`i32::MAX` とその 1 秒後)
        assert_eq!(civil_from_epoch(2_147_483_647), (2038, 1, 19, 3, 14, 7));
        assert_eq!(civil_from_epoch(2_147_483_648), (2038, 1, 19, 3, 14, 8));

        // 2100 年 (100 の倍数かつ 400 の倍数でない: 平年)
        assert_eq!(civil_from_epoch(4_107_456_000), (2100, 2, 28, 0, 0, 0));
        assert_eq!(civil_from_epoch(4_107_542_400), (2100, 3, 1, 0, 0, 0));

        // 2400 年 (400 の倍数: うるう年)
        assert_eq!(civil_from_epoch(13_574_563_200), (2400, 2, 29, 0, 0, 0));
    }

    #[test]
    fn push_timestamp_at_formats_iso8601_and_reuses_second_cache() {
        let mut a = Vec::new();
        push_timestamp_at(&mut a, 2_147_483_648, 7);
        assert_eq!(std::str::from_utf8(&a).unwrap(), "2038-01-19T03:14:08.007Z");

        let mut b = Vec::new();
        push_timestamp_at(&mut b, 2_147_483_648, 999);
        assert_eq!(std::str::from_utf8(&b).unwrap(), "2038-01-19T03:14:08.999Z");
    }
}
