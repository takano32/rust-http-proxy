//! `negative` の単体テスト (T46.71 で `negative.rs` から分離)。

use super::*;

const KEY: &str = "mx.example.net:443";

fn timed_out(n: &Negative, key: &str, at: Instant) {
    let gate = n.admit(key, || at);
    assert!(matches!(gate, Gate::Pass { .. }), "{gate:?}");
    n.settle(key, gate, true, || at);
}

/// 1 回の時間切れでは断らない。2 回続けたら 30 秒のあいだ断り、時計を読むのは表に載った宛先だけ。
#[test]
fn two_timeouts_in_a_row_refuse_the_target_for_the_hold() {
    let n = Negative::new(Duration::from_secs(30));
    let t0 = Instant::now();
    assert_eq!(
        n.admit(KEY, || panic!("表が空なら時計を読まない")),
        Gate::Pass { tracked: false }
    );
    timed_out(&n, KEY, t0);
    assert_eq!(
        n.admit(KEY, || t0),
        Gate::Pass { tracked: true },
        "1 回目では断らない"
    );
    timed_out(&n, KEY, t0 + Duration::from_secs(3));
    let t1 = t0 + Duration::from_secs(3);
    assert_eq!(
        n.admit(KEY, || t1 + Duration::from_secs(10)),
        Gate::Skip(Duration::from_secs(20))
    );
    assert_eq!(
        n.admit("other.example.net:443", || panic!(
            "載っていない宛先は時計を読まない"
        )),
        Gate::Pass { tracked: false },
        "ほかの宛先は断らない"
    );
    assert_eq!(n.counters(), [1, 1]);
    assert!(
        n.status_json(t1)
            .starts_with("{\"secs\":30,\"entries\":1,\"blocked\":1,\"skipped\":1,\"opened\":1,"),
        "{}",
        n.status_json(t1)
    );
}

/// 期限が過ぎたら 1 本だけ通す。その 1 本が走っている間は断り続け、繋がれば忘れる。
#[test]
fn after_the_hold_one_probe_passes_and_success_forgets() {
    let n = Negative::new(Duration::from_secs(30));
    let t0 = Instant::now();
    timed_out(&n, KEY, t0);
    timed_out(&n, KEY, t0);
    let t1 = t0 + Duration::from_secs(30);
    let probe = n.admit(KEY, || t1);
    assert_eq!(
        probe,
        Gate::Pass { tracked: true },
        "30 秒過ぎたら 1 本通す"
    );
    assert!(
        matches!(n.admit(KEY, || t1 + Duration::from_secs(1)), Gate::Skip(_)),
        "試しの 1 本が走っている間はほかを断る"
    );
    n.settle(KEY, probe, false, || panic!("繋がったら時計は要らない"));
    assert_eq!(n.admit(KEY, || t1), Gate::Pass { tracked: false }, "忘れた");
    assert_eq!(n.counters(), [0, 1]);
    assert!(
        n.status_json(t1)
            .ends_with("\"probes\":1,\"recovered\":1,\"evicted\":0}")
    );
}

/// 試しの 1 本がまた時間切れなら、そこから同じ長さだけ断り直す。
#[test]
fn a_probe_that_times_out_again_refuses_for_another_hold() {
    let n = Negative::new(Duration::from_secs(30));
    let t0 = Instant::now();
    timed_out(&n, KEY, t0);
    timed_out(&n, KEY, t0);
    let t1 = t0 + Duration::from_secs(31);
    let probe = n.admit(KEY, || t1);
    let t2 = t1 + Duration::from_secs(3);
    n.settle(KEY, probe, true, || t2);
    // T47.4: 初回プローブ失敗から即座に 2 倍 (60s) へバックオフする
    assert_eq!(
        n.admit(KEY, || t2 + Duration::from_secs(59)),
        Gate::Skip(Duration::from_secs(1))
    );
    assert!(matches!(
        n.admit(KEY, || t2 + Duration::from_secs(60)),
        Gate::Pass { tracked: true }
    ));
}

/// 時間切れの間に時間切れでない結末 (断られた・繋がった) がはさまれば、続けてではない。
#[test]
fn another_outcome_in_between_breaks_the_streak() {
    let n = Negative::new(Duration::from_secs(30));
    let t0 = Instant::now();
    timed_out(&n, KEY, t0);
    let gate = n.admit(KEY, || t0);
    n.settle(KEY, gate, false, || t0);
    timed_out(&n, KEY, t0);
    assert_eq!(
        n.admit(KEY, || t0),
        Gate::Pass { tracked: true },
        "まだ 1 回目"
    );
}

/// `0` なら覚えない。途中で `0` にしたら、覚えていた宛先もその場で断らなくなる。
#[test]
fn zero_turns_it_off_and_drops_the_table() {
    let n = Negative::new(Duration::ZERO);
    let t0 = Instant::now();
    timed_out(&n, KEY, t0);
    timed_out(&n, KEY, t0);
    assert_eq!(n.admit(KEY, || t0), Gate::Pass { tracked: false });
    n.set_hold(Duration::from_secs(30));
    timed_out(&n, KEY, t0);
    timed_out(&n, KEY, t0);
    assert!(matches!(n.admit(KEY, || t0), Gate::Skip(_)));
    n.set_hold(Duration::ZERO);
    assert_eq!(n.admit(KEY, || t0), Gate::Pass { tracked: false });
    assert_eq!(n.counters()[0], 0);
}

/// 表は [`MAX_ENTRIES`] で頭打ち。溢れたら最後の時間切れが一番古い宛先を忘れる。
#[test]
fn the_table_is_capped_and_forgets_the_oldest() {
    let n = Negative::new(Duration::from_secs(30));
    let t0 = Instant::now();
    for i in 0..MAX_ENTRIES {
        timed_out(
            &n,
            &format!("h{i}:443"),
            t0 + Duration::from_millis(i as u64),
        );
    }
    timed_out(&n, "new:443", t0 + Duration::from_secs(1));
    assert_eq!(n.counters()[0], MAX_ENTRIES as u64);
    assert_eq!(
        n.admit("h0:443", || t0),
        Gate::Pass { tracked: false },
        "一番古いのを忘れた"
    );
    assert_eq!(n.admit("h1:443", || t0), Gate::Pass { tracked: true });
    assert!(n.status_json(t0).ends_with("\"evicted\":1}"));
}

/// 断ったエラーは `TimedOut` で、見分けられ、残りの秒を切り上げて書く。
#[test]
fn the_skip_error_is_a_timeout_that_can_be_told_apart() {
    let e = skipped_error(Duration::from_millis(200), STRIKES);
    assert_eq!(e.kind(), io::ErrorKind::TimedOut);
    assert!(is_skipped(&e));
    assert!(e.to_string().contains("not trying again for 1 s"), "{e}");
    assert!(!is_skipped(&io::Error::from(io::ErrorKind::TimedOut)));
}

/// T45.15: プローブが連続して時間切れになると断る期間が段階延長され (30s→30s→60s→120s→240s→300s 上限)、
/// 非タイムアウトまたは成功で即座にリセットされる。上限件数は 1,024。
#[test]
fn consecutive_probe_timeouts_back_off_exponentially_and_reset_on_recovery() {
    assert_eq!(MAX_ENTRIES, 1024);
    let n = Negative::new(Duration::from_secs(30));
    let mut t = Instant::now();
    // 2 回連続タイムアウト -> 初回オープン (30s)
    timed_out(&n, KEY, t);
    timed_out(&n, KEY, t);
    assert_eq!(
        n.admit(KEY, || t + Duration::from_secs(29)),
        Gate::Skip(Duration::from_secs(1))
    );

    // プローブ連続失敗ごとの期待ブロック長 (T47.4): 60s -> 120s -> 240s -> 480s -> 600s -> 600s (上限)
    for (i, expected_secs) in [60u64, 120, 240, 480, 600, 600].into_iter().enumerate() {
        // 期限直後にプローブ 1 本通過
        let prev_wait = match i {
            0 => 30,
            1 => 60,
            2 => 120,
            3 => 240,
            4 => 480,
            _ => 600,
        };
        t += Duration::from_secs(prev_wait);
        let probe = n.admit(KEY, || t);
        assert_eq!(probe, Gate::Pass { tracked: true }, "probe {i}");
        t += Duration::from_secs(1);
        n.settle(KEY, probe, true, || t);
        assert_eq!(
            n.admit(KEY, || t + Duration::from_secs(expected_secs - 1)),
            Gate::Skip(Duration::from_secs(1)),
            "probe {i} 後の延長は {expected_secs}s"
        );
    }

    // 成功 (非タイムアウト) で即リセットされ、次のオープンは再び 30s から
    t += Duration::from_secs(600);
    let probe = n.admit(KEY, || t);
    assert_eq!(probe, Gate::Pass { tracked: true });
    n.settle(KEY, probe, false, || t);
    assert_eq!(n.counters()[0], 0);

    timed_out(&n, KEY, t);
    timed_out(&n, KEY, t);
    assert_eq!(
        n.admit(KEY, || t + Duration::from_secs(29)),
        Gate::Skip(Duration::from_secs(1))
    );
    assert_eq!(
        n.admit(KEY, || t + Duration::from_secs(30)),
        Gate::Pass { tracked: true }
    );
}

/// T45.33: 宛先キーのホスト部は大文字・小文字を同一視する (DNS 名・IPv6 リテラルとも)。
#[test]
fn destination_keys_are_matched_case_insensitively() {
    let n = Negative::new(Duration::from_secs(30));
    let t0 = Instant::now();

    timed_out(&n, "Example.COM:443", t0);
    timed_out(&n, "EXAMPLE.com:443", t0);
    assert_eq!(n.counters()[0], 1, "同一宛先として 1 行に畳まれる");
    assert_eq!(
        n.admit("example.com:443", || t0 + Duration::from_secs(5)),
        Gate::Skip(Duration::from_secs(25))
    );

    // 大文字キーでの回復も小文字行を正しく消す
    let probe = n.admit("EXAMPLE.COM:443", || t0 + Duration::from_secs(30));
    assert_eq!(probe, Gate::Pass { tracked: true });
    n.settle("EXAMPLE.COM:443", probe, false, || {
        t0 + Duration::from_secs(30)
    });
    assert_eq!(n.counters()[0], 0);

    // IPv6 リテラルの 16 進文字も同一視する
    timed_out(&n, "[2001:DB8::1]:443", t0);
    timed_out(&n, "[2001:db8::1]:443", t0);
    assert_eq!(n.counters()[0], 1);
    assert!(matches!(
        n.admit("[2001:Db8::1]:443", || t0 + Duration::from_secs(1)),
        Gate::Skip(_)
    ));
}

/// T45.33: `sweep` は期限切れのブロック行・単発タイムアウト行を掃除し、
/// `entries == 0` となれば `admit` が再びロックレス高速経路へ戻る。
#[test]
fn sweep_removes_expired_entries_and_restores_lockless_fast_path() {
    let n = Negative::new(Duration::from_secs(30));
    let t0 = Instant::now();

    // 1. 単発タイムアウト行 (t0 + 30s で期限切れ)
    timed_out(&n, "single.example:443", t0);
    // 2. ブロック行 (t0 + 30s で期限切れ)
    timed_out(&n, "blocked.example:443", t0);
    timed_out(&n, "blocked.example:443", t0);
    // 3. プローブ実行中の行 (t0 + 30s に通過し until = t0 + 60s)
    timed_out(&n, "probing.example:443", t0);
    timed_out(&n, "probing.example:443", t0);

    assert_eq!(n.counters()[0], 3);
    assert_eq!(n.sweep(t0 + Duration::from_secs(10)), 0, "期限内は消さない");

    // t0 + 30s で probing だけプローブ通過 (until が t0 + 60s へ延びる)
    let probe = n.admit("probing.example:443", || t0 + Duration::from_secs(30));
    assert_eq!(probe, Gate::Pass { tracked: true });

    // T46.0: t0 + 45s (ブロック満了から 15 秒後) の掃除では猶予窓内のため 1 件も消えない
    assert_eq!(n.sweep(t0 + Duration::from_secs(45)), 0);
    assert_eq!(n.counters()[0], 3);

    // t0 + 120s (hold * 4): 単発タイムアウト行だけ消える
    assert_eq!(n.sweep(t0 + Duration::from_secs(120)), 1);
    assert_eq!(n.counters()[0], 2);

    // t0 + 630s (blocked の until = t0+30s + MAX_BACKOFF_HOLD 600s): blocked が消え、probing (until = t0+60s) は残る
    assert_eq!(n.sweep(t0 + Duration::from_secs(630)), 1);
    assert_eq!(n.counters()[0], 1);

    // t0 + 660s (probing の until = t0+60s + MAX_BACKOFF_HOLD 600s): 残り 1 件も消えて entries == 0 -> ロックレス高速経路に戻る
    assert_eq!(n.sweep(t0 + Duration::from_secs(660)), 1);
    assert_eq!(n.counters()[0], 0);
    assert_eq!(
        n.admit("any.example:443", || panic!(
            "entries == 0 なら時計も鍵も読まない"
        )),
        Gate::Pass { tracked: false }
    );
    // 空のときの sweep は 0 を返す
    assert_eq!(n.sweep(t0 + Duration::from_secs(690)), 0);
}

/// T46.0: 30 秒ブロック満了の 15 秒後に `sweep()` が走っても `strikes` 履歴が保持され、
/// 3 回目→4 回目の連続失敗で 60 秒以上へ指数バックオフ延長される。
#[test]
fn sweep_after_block_expiry_preserves_strikes_for_exponential_backoff() {
    let n = Negative::new(Duration::from_secs(30));
    let t0 = Instant::now();

    // strikes = 1 -> 2 (30s ブロック開始: until = t0 + 30s)
    timed_out(&n, KEY, t0);
    timed_out(&n, KEY, t0);
    // 期限満了 + 15s 後に sweep が走っても履歴を消さない
    assert_eq!(n.sweep(t0 + Duration::from_secs(45)), 0);

    // strikes = 3 (1 回目のプローブ失敗: T47.4 で 60s ブロック: until = t1 + 60s)
    let t1 = t0 + Duration::from_secs(46);
    let p1 = n.admit(KEY, || t1);
    assert_eq!(p1, Gate::Pass { tracked: true });
    n.settle(KEY, p1, true, || t1);

    // 再び満了 + 15s 後に sweep が走っても strikes = 3 を保持
    assert_eq!(n.sweep(t1 + Duration::from_secs(75)), 0);

    // strikes = 3 -> 4 (2 回目のプローブ失敗: 120s へ延長)
    let t2 = t1 + Duration::from_secs(76);
    let p2 = n.admit(KEY, || t2);
    assert_eq!(p2, Gate::Pass { tracked: true });
    n.settle(KEY, p2, true, || t2);

    assert_eq!(
        n.admit(KEY, || t2 + Duration::from_secs(119)),
        Gate::Skip(Duration::from_secs(1)),
        "strikes 3->4 で 120 秒へ延長されること"
    );
}

/// T46.3: 非 Web ポート (`:993`) は初回タイムアウトで即 `Skip`、`:443`/`:80` は 2 回目まで試行する。
/// `set_nonweb_strikes` で閾値を変更できる。
#[test]
fn nonweb_port_skips_after_first_timeout_while_web_ports_try_twice() {
    let n = Negative::new(Duration::from_secs(30));
    let t0 = Instant::now();

    // :993 (非 Web ポート): 1 回目のタイムアウトで即 Skip
    timed_out(&n, "imap.example.net:993", t0);
    assert_eq!(
        n.admit("imap.example.net:993", || t0 + Duration::from_secs(5)),
        Gate::Skip(Duration::from_secs(55))
    );

    // :443 / :80 (Web ポート): 1 回目ではまだ Pass、2 回目で Skip
    for web in ["web.example.net:443", "web.example.net:80"] {
        timed_out(&n, web, t0);
        assert_eq!(
            n.admit(web, || t0 + Duration::from_secs(1)),
            Gate::Pass { tracked: true },
            "{web} は 1 回目では断らない"
        );
        timed_out(&n, web, t0 + Duration::from_secs(2));
        assert!(
            matches!(n.admit(web, || t0 + Duration::from_secs(3)), Gate::Skip(_)),
            "{web} は 2 回目で断る"
        );
    }

    // setter で非 Web ポート閾値を 2 に上げれば :995 も 2 回目まで試行する
    n.set_nonweb_strikes(2);
    assert_eq!(n.nonweb_strikes(), 2);
    timed_out(&n, "pop3.example.net:995", t0);
    assert_eq!(
        n.admit("pop3.example.net:995", || t0 + Duration::from_secs(1)),
        Gate::Pass { tracked: true }
    );
}

/// T48.5: 非 Web ポートは初回遮断から 2 倍長 (既定 60s) で保持し、Web ポート (30s) と区別する。
#[test]
fn nonweb_port_starts_with_double_initial_hold() {
    let n = Negative::new(Duration::from_secs(30));
    let t0 = Instant::now();
    // 非 Web ポート: 1 回目で開き、60 秒間 Skip (30 秒時点ではまだ Skip)
    let g = n.admit("mail.example:993", || t0);
    n.settle("mail.example:993", g, true, || t0);
    assert!(matches!(
        n.admit("mail.example:993", || t0 + Duration::from_secs(30)),
        Gate::Skip(_)
    ));
    assert_eq!(
        n.admit("mail.example:993", || t0 + Duration::from_secs(60)),
        Gate::Pass { tracked: true }
    );
    // Web ポート: 2 回目で開き、30 秒後にプローブ可能 (従来どおり)
    let g1 = n.admit("web.example:443", || t0);
    n.settle("web.example:443", g1, true, || t0);
    let g2 = n.admit("web.example:443", || t0);
    n.settle("web.example:443", g2, true, || t0);
    assert!(matches!(
        n.admit("web.example:443", || t0 + Duration::from_secs(29)),
        Gate::Skip(_)
    ));
    assert_eq!(
        n.admit("web.example:443", || t0 + Duration::from_secs(30)),
        Gate::Pass { tracked: true }
    );
}

#[test]
fn t52_4_nonweb_port_backoff_cap_and_recovery_resets_strikes() {
    let n = Negative::new(Duration::from_secs(30));
    let key = "imap.uol.com.br:993";
    let t0 = Instant::now();
    let g0 = n.admit(key, || t0);
    assert_eq!(g0, Gate::Pass { tracked: false });
    // 非 Web ポート (:993) は 1 回目のタイムアウトで即遮断開始 (30s)
    n.settle(key, g0, true, || t0);
    assert!(matches!(
        n.admit(key, || t0 + Duration::from_secs(10)),
        Gate::Skip(_)
    ));
    // 連続プローブ失敗で 60s -> 120s -> 240s -> 480s -> 600s 上限まで伸びる
    let mut t = t0 + Duration::from_secs(60);
    for expected in [120u64, 240, 480, 600, 600] {
        let p = n.admit(key, || t);
        assert_eq!(p, Gate::Pass { tracked: true });
        n.settle(key, p, true, || t);
        match n.admit(key, || t) {
            Gate::Skip(rem) => assert_eq!(rem, Duration::from_secs(expected)),
            other => panic!("expected Skip({expected}s), got {other:?}"),
        }
        t += Duration::from_secs(expected);
    }
    // プローブ成功で復帰しエントリがリセットされる
    let p_ok = n.admit(key, || t);
    assert_eq!(p_ok, Gate::Pass { tracked: true });
    n.settle(key, p_ok, false, || t);
    assert_eq!(
        n.admit(key, || t + Duration::from_secs(1)),
        Gate::Pass { tracked: false }
    );
}
