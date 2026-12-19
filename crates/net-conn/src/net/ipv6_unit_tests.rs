//! `ipv6` モジュールの単体試験 (T49.34)。

use super::*;

const T0: u64 = 1_800_000_000;

/// 3 連敗 (勝ち無し) で IPv4 優先に落ち、warn は最初の 1 回だけ。探りは 600 秒に 1 回 (T12.1)。
#[test]
fn three_losses_without_a_win_switch_to_v4_first_and_probe_every_600_s() {
    let p = Ipv6Policy::new();
    assert!(p.first_for_new_host(|| panic!("v4_first でなければ時計は読まない")));
    assert!(
        !p.note_loss(|| T0) && !p.note_loss(|| T0),
        "2 連敗までは落ちない"
    );
    assert!(!p.v4_first());
    assert!(p.note_loss(|| T0), "3 連敗で落ち、warn を 1 行出す");
    assert!(p.v4_first());
    assert_eq!(p.counters(), [0, 0, 3]);
    // 予約は 600 秒後。それまでは探らず、来たら 1 回だけ探る
    assert!(!p.first_for_new_host(|| T0 + 599));
    assert!(p.first_for_new_host(|| T0 + 600), "600 秒たったら 1 回探る");
    assert!(
        !p.first_for_new_host(|| T0 + 600),
        "同じ時刻の 2 本目は探らない"
    );
    assert_eq!(p.request_probes.load(Ordering::Relaxed), 1);
    assert_eq!(p.request_probe_at.load(Ordering::Relaxed), T0 + 600);
    assert!(p.first_for_new_host(|| T0 + 1200));
    // 4 連敗目は warn を繰り返さない
    assert!(!p.note_loss(|| T0 + 1200));
}

/// 1 度でも勝てば連敗は 0 に戻り、以後 3 連敗しても (勝ちがあるので) IPv4 優先には落ちない。
#[test]
fn a_win_clears_the_streak_and_a_won_process_never_falls_back() {
    let p = Ipv6Policy::new();
    assert!(!p.note_loss(|| T0) && !p.note_loss(|| T0));
    p.note_win();
    assert_eq!(p.loss_streak.load(Ordering::Relaxed), 0);
    for _ in 0..5 {
        assert!(!p.note_loss(|| T0));
    }
    assert!(!p.v4_first(), "勝ったことのあるプロセスは落ちない");
    assert_eq!(p.counters(), [0, 1, 7]);
    assert!(p.first_for_new_host(|| panic!("時計は読まない")));
}

/// canary が探っている間 (600 秒以内) は利用者の経路で探らず、繋がったら `v4_first` が解ける (T17.7)。
#[test]
fn the_canary_takes_over_probing_while_it_is_fresh_and_lifts_v4_first_when_it_connects() {
    let p = Ipv6Policy::new();
    for _ in 0..LOSS_LIMIT {
        p.note_loss(|| T0);
    }
    assert!(p.v4_first());
    // 繋がらない canary: 印だけ更新。予約の時刻が来ていても利用者の経路では探らない
    assert!(!p.note_canary(T0 + 700, false));
    assert!(!p.first_for_new_host(|| T0 + 700));
    assert_eq!(p.request_probes.load(Ordering::Relaxed), 0);
    assert!(
        p.status_json(T0 + 700)
            .contains(",\"v4_first\":true,\"probe_by\":\"canary\",")
    );
    // 600 秒たって古くなれば利用者の経路に戻る
    assert!(
        p.status_json(T0 + 1300)
            .contains("\"probe_by\":\"request\"")
    );
    assert!(p.first_for_new_host(|| T0 + 1300));
    // 繋がった canary: 解けた最初の 1 回だけ info (2 回目は出さない)
    assert!(p.note_canary(T0 + 1400, true));
    assert!(!p.v4_first());
    assert!(!p.note_canary(T0 + 1460, true));
    assert_eq!(p.counters(), [0, 0, 3], "canary は勝敗に数えない");
}

/// `/status` の鍵の順は固定で、新しい 2 つは末尾 (T18.1)。
#[test]
fn status_json_keeps_the_key_order() {
    let p = Ipv6Policy::new();
    assert_eq!(
        p.status_json(T0),
        "{\"attempts\":0,\"wins\":0,\"losses\":0,\"v4_first\":false,\"probe_by\":\"request\",\"request_probes\":0,\"request_probe_at\":0}"
    );
    p.note_attempt();
    p.note_win();
    assert_eq!(
        p.status_json(T0),
        "{\"attempts\":1,\"wins\":1,\"losses\":0,\"v4_first\":false,\"probe_by\":\"request\",\"request_probes\":0,\"request_probe_at\":0}"
    );
}

/// `v4_first` かつ canary 監視中だけ `V4OnlyIfAvailable` を選び、解除や canary 失効で交互配置に戻る (T44.5)。
#[test]
fn candidate_plan_excludes_v6_only_when_v4_first_and_canary_active() {
    let p = Ipv6Policy::new();
    // 起動直後 (`v4_first` でない): 時計を読まずに通常の交互配置
    assert_eq!(
        p.candidate_plan(None, || panic!("v4_first でなければ時計は読まない")),
        CandidatePlan::InterleaveV6First
    );
    assert_eq!(
        p.candidate_plan(Some(false), || panic!("v4_first でなければ時計は読まない")),
        CandidatePlan::InterleaveV4First
    );
    assert_eq!(
        p.candidate_plan(Some(true), || panic!(
            "preferred=Some(true) は時計を読まない"
        )),
        CandidatePlan::InterleaveV6First
    );

    // 3 連敗で `v4_first`、canary 監視中 (`probe_by_canary == true`)
    for _ in 0..LOSS_LIMIT {
        p.note_loss(|| T0);
    }
    assert!(!p.note_canary(T0 + 100, false));
    assert_eq!(
        p.candidate_plan(None, || T0 + 100),
        CandidatePlan::V4OnlyIfAvailable
    );
    assert_eq!(
        p.candidate_plan(Some(false), || T0 + 100),
        CandidatePlan::V4OnlyIfAvailable
    );
    assert_eq!(
        p.candidate_plan(Some(true), || panic!(
            "preferred=Some(true) は時計を読まない"
        )),
        CandidatePlan::InterleaveV6First
    );

    // canary が 600 秒たって古くなれば通常の交互配置に戻る (`Some(false)` は探り枠を消費しない)
    assert_eq!(
        p.candidate_plan(Some(false), || T0 + 100 + PROBE_SECS),
        CandidatePlan::InterleaveV4First
    );
    assert_eq!(p.request_probes.load(Ordering::Relaxed), 0);
    assert_eq!(
        p.candidate_plan(None, || T0 + 100 + PROBE_SECS),
        CandidatePlan::InterleaveV6First
    );
    assert_eq!(p.request_probes.load(Ordering::Relaxed), 1);
    assert_eq!(
        p.candidate_plan(None, || T0 + 100 + PROBE_SECS),
        CandidatePlan::InterleaveV4First
    );

    // canary が繋がって `v4_first` が解けたら即座に通常の交互配置へ戻る
    assert!(p.note_canary(T0 + 100 + PROBE_SECS + 10, true));
    assert_eq!(
        p.candidate_plan(None, || panic!("解除後は時計を読まない")),
        CandidatePlan::InterleaveV6First
    );
    assert_eq!(
        p.candidate_plan(Some(false), || panic!("解除後は時計を読まない")),
        CandidatePlan::InterleaveV4First
    );
}
