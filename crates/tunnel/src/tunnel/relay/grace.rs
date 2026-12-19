//! トンネル預け入れ猶予時間 (park grace) の適応計算 (T49.31)。

use super::*;

/// 預ける前に同じスレッドで待ってみる猶予の下限 (`PROXY_PARK_GRACE_MS` が短くてもこれ以上)。
///
/// トンネルの預け入れは HTTP の keep-alive より往復が高い (記述子 2 本の epoll 出し入れ、
/// 中継パイプの作り直し、ワーカーの受け渡し) 一方、預けたいのは「秒〜分の単位で暇な
/// トンネル」なので、100 ms 待って損はない。実測 (`--only connect`、短命トンネル):
/// 猶予 3 ms だと CPU/本 175.2 → 190.2 us (+8.6%)、p99 1.709 → 2.263 ms (+32%) で、
/// 「閉じられる直前に預けて、すぐ起こされる」ぶんを丸ごと払っていた。
pub(crate) const MIN_PARK_GRACE: Duration = Duration::from_millis(100);
/// 猶予を伸ばす上限 (T32.19)。
///
/// 預けて **[`SHORT_PARK`] 未満で起こされた**トンネルは、次の猶予を倍にしていく
/// (100 → 200 → 400 → 800 → 1,000 ms)。0.5 秒ごとに小さく往復するトンネル
/// (tokyo の login.live.com は 220 秒に 407 回預けていた) は数回で預けなくなり、
/// 預けて引き上げる 1 往復 (epoll_ctl 4・futex 約 4・スレッドの起床 3、実測 約 115 us)
/// を払わなくなる。秒〜分の単位で暇なトンネルは預けたあと長く眠るので、
/// 起こされた時点で猶予は下限に戻る (預かりの数とスレッドの数は今のまま)
pub(super) const MAX_PARK_GRACE: Duration = Duration::from_secs(1);
/// これより短く預けられていたら「預けたのは損だった」とみなす (T32.19)。
pub(super) const SHORT_PARK: Duration = Duration::from_secs(1);

/// 接続相手の RTT (us) から最初の預け猶予を決める (T44.7)。
///
/// RTT が取れていれば 2 倍を `[base, MAX_PARK_GRACE.max(base)]` に収める。
/// 高 RTT (~250 ms) のクライアントで 1 往復の合間に早すぎ預け (`LOCK_PARK` の競合) が
/// 起きるのを防ぎ、低 RTT のクライアントは従来どおり `base` (既定 100 ms) のままにする。
/// 低負荷・近傍 RTT (< 30 ms) 時に適用する適応猶予 (T46.11)。
const NEAR_RTT_US: u32 = 30_000;
const NEAR_RTT_GRACE: Duration = Duration::from_millis(25);

pub(super) fn initial_grace(base: Duration, rtt_us: Option<u32>) -> Duration {
    let ceiling = MAX_PARK_GRACE.max(base);
    let Some(us) = rtt_us.filter(|&us| us > 0) else {
        return base;
    };
    let derived = Duration::from_micros(u64::from(us).saturating_mul(2));
    derived.clamp(base, ceiling)
}

/// ワーカー使用率 (< 50% のとき `low_load == true`) と相手 RTT から適応 `park_grace` を決める (T46.11)。
///
/// 低負荷かつ近傍 RTT (< 30 ms) では `base` を最低 25 ms へ引き上げて `park`/`unpark` の
/// 往復を減らし、高負荷時は `base` (既定 3 ms あるいはトンネル下限) へ戻す。
pub(crate) fn adaptive_initial_grace(
    base: Duration,
    rtt_us: Option<u32>,
    low_load: bool,
) -> Duration {
    if base.is_zero() || !low_load {
        return base;
    }
    let effective_base = match rtt_us {
        Some(us) if us > 0 && us < NEAR_RTT_US && !base.is_zero() => base.max(NEAR_RTT_GRACE),
        _ => base,
    };
    initial_grace(effective_base, rtt_us)
}

/// 起こされたあとの次の猶予 (T32.19、T44.7)。`parked` は預けられていた時間、`base` は下限。
///
/// 短く預けられて起こされた (`parked < SHORT_PARK`) ときは倍にして [`MAX_PARK_GRACE`]
/// (設定の下限がそれより長ければその値) まで伸ばし、長く眠ったあとは一気に下限へ戻さず
/// 半分ずつ減衰させる (下限は割らない)。
pub(super) fn next_grace(grace: Duration, base: Duration, parked: Duration) -> Duration {
    let ceiling = MAX_PARK_GRACE.max(base);
    if parked < SHORT_PARK {
        grace.saturating_mul(2).min(ceiling)
    } else {
        (grace / 2).max(base)
    }
}
