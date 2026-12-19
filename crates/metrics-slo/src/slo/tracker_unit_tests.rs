use super::*;

/// 1 時間の積み上げに閾を当てる: 比を満たせば `met` は速さを満たした 5 秒の数、比を外せばその時間の
/// 5 秒を全部「達成していない」と数え、分母 0 の比は判定しない (T29.33。T34.2 で直に押さえる)。
#[test]
fn tally_turns_a_slot_into_an_hour_with_the_rates_judged_on_the_sum() {
    let th = super::super::DEFAULT;
    let slot = Slot {
        t: 3600,
        judged: 720,
        fast: 700,
        miss_speed: [20, 5],
        worst_speed: [7.5, 60.0],
        // error_rate 4 / 1,004 = 0.0040 (満たす)、dns_miss 10 / 1,000 = 0.01 (満たす)
        num: [4, 10],
        den: [1004, 1000],
    };
    let h = slot.tally(&th, None);
    assert_eq!((h.t, h.judged, h.met), (3600, 720, 700));
    assert_eq!(h.miss, [20, 5, 0, 0]);
    assert_eq!(h.worst, [7.5, 60.0, 0.0, 0.0]);
    assert_eq!(h.rate_hours, [[1, 0], [1, 0]]);
    assert_eq!((h.excluded, h.excluded_hours), ([0, 0], 0));
    // エラー率を外す時間 (6 / 1,006 = 0.0060 > 0.005): その時間の 5 秒は全部達成していない
    let bad = Slot {
        num: [6, 10],
        den: [1006, 1000],
        ..slot
    };
    let h = bad.tally(&th, None);
    assert_eq!(h.met, 0);
    assert_eq!(h.miss, [20, 5, 720, 0]);
    assert!((h.worst[2] - 6.0 / 1006.0).abs() < 1e-12);
    assert_eq!(h.rate_hours, [[0, 1], [1, 0]]);
    // 分母 0 の比はどちらにも数えない
    let quiet = Slot {
        num: [0, 0],
        den: [0, 0],
        ..slot
    };
    assert_eq!(quiet.tally(&th, None).rate_hours, [[0, 0], [0, 0]]);
    // 偏った宛先を外すと分子と分母から引かれ、外した数が残る (T30.4)
    let dest = DestHour {
        hour: 3600,
        errors: 6,
        destination: "connect://x:443".to_string(),
        top_errors: 5,
        top_attempts: 5,
    };
    let h = bad.tally(&th, Some(&dest));
    assert_eq!((h.num[0], h.den[0]), (1, 1001));
    assert_eq!((h.excluded, h.excluded_hours), ([5, 5], 1));
    assert_eq!(h.met, 700, "外したら 1 / 1,001 で満たす");
}

/// 日・期間へ足すときは数は和、最悪の値は最大 (T34.2 で直に押さえる)。
#[test]
fn hours_add_up_and_keep_the_worst_value() {
    let mut a = Hour {
        t: 0,
        judged: 10,
        met: 8,
        miss: [1, 2, 0, 0],
        worst: [3.0, 9.0, 0.0, 0.0],
        num: [1, 2],
        den: [100, 10],
        rate_hours: [[1, 0], [1, 0]],
        excluded: [0, 0],
        excluded_hours: 0,
    };
    let b = Hour {
        t: 3600,
        judged: 5,
        met: 0,
        miss: [0, 0, 5, 0],
        worst: [0.0, 12.0, 0.5, 0.0],
        num: [3, 0],
        den: [6, 0],
        rate_hours: [[0, 1], [0, 0]],
        excluded: [2, 2],
        excluded_hours: 1,
    };
    a.add(&b);
    assert_eq!((a.t, a.judged, a.met), (0, 15, 8), "`t` は動かない");
    assert_eq!(a.miss, [1, 2, 5, 0]);
    assert_eq!(a.worst, [3.0, 12.0, 0.5, 0.0]);
    assert_eq!((a.num, a.den), ([4, 2], [106, 10]));
    assert_eq!(a.rate_hours, [[1, 1], [1, 0]]);
    assert_eq!((a.excluded, a.excluded_hours), ([2, 2], 1));
}

fn dest(top_errors: u64, top_attempts: u64) -> DestHour {
    DestHour {
        hour: 3600,
        errors: top_errors,
        destination: "connect://x.example.net:443".to_string(),
        top_errors,
        top_attempts,
    }
}

/// 前の時間が窓に半分掛かれば、エラーも試行も半分を引く (T34.52)。
#[test]
fn apportioned_takes_the_share_of_the_window() {
    assert_eq!(
        apportioned(&dest(10, 40), HOUR / 2, 100, 1000),
        Some((5, 20))
    );
    // いまの時間 (まるごと) はそのまま
    assert_eq!(apportioned(&dest(10, 40), HOUR, 100, 1000), Some((10, 40)));
    // 試行がエラーより少なく数えられていても、エラーより少なくは引かない
    assert_eq!(apportioned(&dest(10, 4), HOUR, 100, 1000), Some((10, 10)));
}

/// 窓に掛かるぶんのエラーが 0 なら試行も引かない (`None`)。
#[test]
fn apportioned_is_none_without_errors_in_the_window() {
    assert_eq!(apportioned(&dest(1, 40), HOUR / 4, 100, 1000), None);
    assert_eq!(apportioned(&dest(0, 40), HOUR, 100, 1000), None);
    // 窓の分子が 0 (引けるエラーが無い) も同じ
    assert_eq!(apportioned(&dest(10, 40), HOUR, 0, 1000), None);
}

/// T46.4: 同一親ドメイン配下のランダムサブドメイン 5 件で計 200 件のエラーが出た時間は
/// 親ドメイングループ (`*.example.net`) として `excluded` 扱いになり、
/// 親ドメインが分散した一般エラーは除外されないこと。
#[test]
fn parent_domain_subdomain_storm_is_excluded_while_general_errors_are_not() {
    use crate::metrics::{Detail, ErrCause, HostOutcome, Metrics};
    use std::time::Duration;
    let th = super::super::DEFAULT;
    let err_detail = Detail {
        cause: Some(ErrCause::Refused),
        ..Detail::default()
    };
    let now = crate::cache::now_epoch();

    // 1. 同一親ドメインのランダムサブドメイン 5 件 × 40 エラー = 200 エラー + 一般エラー 10 件
    let m = Metrics::new();
    for sub in ["s1", "s2", "s3", "s4", "s5"] {
        let host = format!("connect://{sub}.edge.example.net:443");
        for _ in 0..40 {
            m.record_host_detail(
                &host,
                HostOutcome::Error,
                0,
                Some(Duration::from_millis(10)),
                err_detail,
            );
        }
    }
    for i in 0..10 {
        m.record_host_detail(
            &format!("connect://other{i}.org:443"),
            HostOutcome::Error,
            0,
            Some(Duration::from_millis(10)),
            err_detail,
        );
    }
    let (_, d) = m.web_error_hours(now);
    assert_eq!(d.destination, "*.example.net");
    assert_eq!(d.top_errors, 200);
    assert_eq!(d.errors, 210);

    // 1 時間に 10,000 試行・210 エラー (除外前 2.1% > 0.5% → 除外後 10/9,800 = 0.10% <= 0.5%)
    let slot = Slot {
        t: d.hour,
        judged: 720,
        fast: 720,
        num: [210, 0],
        den: [10_000, 10_000],
        ..Slot::default()
    };
    let h = slot.tally(&th, Some(&d));
    assert_eq!(h.excluded_hours, 1);
    assert_eq!(h.excluded, [200, 200]);
    assert!(!h.breached(), "親ドメイン除外後は SLO 達成");

    // 2. 5 つの無関係な親ドメインに 40 件ずつ分散した 200 エラー (各 20% < 50%) → 除外しない
    let m2 = Metrics::new();
    for dom in ["a.com", "b.net", "c.org", "d.io", "e.dev"] {
        let host = format!("connect://www.{dom}:443");
        for _ in 0..40 {
            m2.record_host_detail(
                &host,
                HostOutcome::Error,
                0,
                Some(Duration::from_millis(10)),
                err_detail,
            );
        }
    }
    let (_, dg) = m2.web_error_hours(now);
    let hg = slot.tally(&th, Some(&dg));
    assert_eq!(hg.excluded_hours, 0);
    assert_eq!(hg.excluded, [0, 0]);
    assert!(hg.breached(), "分散エラーは除外されず違反のまま");
}

/// 窓の分子・分母を越えては引かない (`num0`・`den0` で頭打ち)。
#[test]
fn apportioned_is_capped_by_the_window_totals() {
    assert_eq!(apportioned(&dest(10, 40), HOUR, 3, 1000), Some((3, 40)));
    assert_eq!(apportioned(&dest(10, 40), HOUR, 100, 25), Some((10, 25)));
    // 分母がエラーより小さければ分母で止める (エラーより少なくしないのは分母の内側で)
    assert_eq!(apportioned(&dest(10, 40), HOUR, 100, 6), Some((10, 6)));
}
