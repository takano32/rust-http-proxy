//! T46.8: 単一 IP 回転 CDN ホスト向け直近 IP 履歴リングとバックオフ拡張の単体試験。

use super::*;
use std::net::Ipv4Addr;

fn ip(last: u8) -> IpAddr {
    IpAddr::V4(Ipv4Addr::new(17, 253, 1, last))
}

/// T46.8: A -> B -> A -> B の単一 IP 交互回転で 2 周目以降に `OVERLAP_BACKOFF_CAP` (4 倍 = 240s)
/// までバックオフが効き、未知 IP の出現または `reset_backoff` (`stale_retries`) で即リセットされる。
#[test]
fn rotating_single_ip_cdn_backs_off_up_to_overlap_cap_and_resets_on_stale_retry() {
    let base_ttl = Duration::from_secs(60);
    let mut t = Instant::now();
    let mut e = Entry::empty(t, None);

    // 初回: [A]
    assert!(!e.apply_refresh(vec![ip(1)], t));
    assert_eq!(e.unchanged_streak, 0);
    assert_eq!(
        effective_ttl(base_ttl, e.unchanged_streak),
        Duration::from_secs(60)
    );

    // 1 回目回転: [A] -> [B] (B は初見なので streak = 0)
    t += Duration::from_secs(60);
    assert!(e.apply_refresh(vec![ip(2)], t));
    assert_eq!(e.unchanged_streak, 0);

    // 2 回目回転: [B] -> [A] (A は直近履歴にあるので streak = 1 -> 120s)
    t += Duration::from_secs(60);
    assert!(e.apply_refresh(vec![ip(1)], t));
    assert_eq!(e.unchanged_streak, 1);
    assert_eq!(
        effective_ttl(base_ttl, e.unchanged_streak),
        Duration::from_secs(120)
    );

    // 3 回目回転: [A] -> [B] (B は直近履歴にあるので streak = 2 -> 240s)
    t += Duration::from_secs(120);
    assert!(e.apply_refresh(vec![ip(2)], t));
    assert_eq!(e.unchanged_streak, 2);
    assert_eq!(
        effective_ttl(base_ttl, e.unchanged_streak),
        Duration::from_secs(240)
    );

    // 4 回目回転: [B] -> [A] (streak = 3 = OVERLAP_BACKOFF_CAP -> 480s、T48.6)
    t += Duration::from_secs(240);
    assert!(e.apply_refresh(vec![ip(1)], t));
    assert_eq!(e.unchanged_streak, OVERLAP_BACKOFF_CAP);
    assert_eq!(
        effective_ttl(base_ttl, e.unchanged_streak),
        Duration::from_secs(480)
    );

    // 5 回目回転: [A] -> [B] (上限 480s で頭打ち)
    t += Duration::from_secs(480);
    assert!(e.apply_refresh(vec![ip(2)], t));
    assert_eq!(e.unchanged_streak, OVERLAP_BACKOFF_CAP);

    // 未知 IP [C] の出現で即リセット
    t += Duration::from_secs(240);
    assert!(e.apply_refresh(vec![ip(3)], t));
    assert_eq!(e.unchanged_streak, 0);

    // 再び既知 [A] -> [B] で伸ばしたあと、`stale_retries` 相当の `reset_backoff()` で履歴ごと即リセット
    assert!(e.apply_refresh(vec![ip(1)], t));
    assert_eq!(e.unchanged_streak, 1);
    e.reset_backoff();
    assert_eq!(e.unchanged_streak, 0);
    assert!(e.recent_ips.is_empty());
    // 履歴も空なので直後に [B] へ切替わっても初見扱い (streak = 0)
    assert!(e.apply_refresh(vec![ip(2)], t));
    assert_eq!(e.unchanged_streak, 0);
}

/// T46.8: 直近 IP 履歴リングは `RECENT_IP_CAP` (8 件) で頭打ちになり最古から押し出される。
#[test]
fn recent_ip_ring_is_capped_at_recent_ip_cap() {
    let t = Instant::now();
    let mut e = Entry::empty(t, None);
    for i in 1..=(RECENT_IP_CAP as u8 + 2) {
        e.record_recent_ips(&[ip(i)]);
    }
    assert_eq!(e.recent_ips.len(), RECENT_IP_CAP);
    assert!(!e.recent_ips.contains(&ip(1)));
    assert!(!e.recent_ips.contains(&ip(2)));
    assert!(e.recent_ips.contains(&ip(RECENT_IP_CAP as u8 + 2)));
}

/// T51.3: 8 IP を返す回転 CDN (例: login.live.com) が 2 プール (計 16 IP) を交互に返しても
/// `RECENT_IP_CAP` (16) 内に収まり、`unchanged_streak` が 0 リセットされずバックオフが効く。
#[test]
fn t51_3_eight_ip_rotating_cdn_hits_overlap_backoff() {
    let t0 = Instant::now();
    let pool_a: Vec<IpAddr> = (1..=8).map(ip).collect();
    let pool_b: Vec<IpAddr> = (9..=16).map(ip).collect();
    let mut e = Entry::empty(t0, None);
    e.apply_refresh(pool_a.clone(), t0);
    // 2 回目: 完全に別プール B -> 初回は未知なので streak = 0、ただし A+B の 16 IP が履歴に残る
    e.apply_refresh(pool_b.clone(), t0 + Duration::from_secs(45));
    assert_eq!(e.unchanged_streak, 0);
    assert_eq!(e.recent_ips.len(), 16);
    // 3 回目: プール A へ戻る -> 履歴と重なるため streak = 1 へ伸びる
    e.apply_refresh(pool_a, t0 + Duration::from_secs(90));
    assert_eq!(e.unchanged_streak, 1);
    // 4 回目: プール B へ戻る -> streak = 2
    e.apply_refresh(pool_b, t0 + Duration::from_secs(180));
    assert_eq!(e.unchanged_streak, 2);
}
