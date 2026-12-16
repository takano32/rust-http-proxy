use super::super::tests::with_ep;
use super::*;
use crate::metrics::Metrics;

use crate::recent::{CloseReason, ConnTally, MAX_RECENT, SIDES, STAGES};

/// 環 (`MAX_RECENT` = 2,000 件) を `worst` なら最悪の値、そうでなければデプロイ先に
/// ありがちな 1 件 (tokyo 10-25 の `/recent` の 1 行の形: IPv4 の接続元・IP の宛先・
/// 数 KB の上り下り・RTT 250 ms) で埋める。
fn fill(m: &Metrics, worst: bool) {
    let now = Instant::now();
    let long_host = format!("{}.example.net:65535", "sub.".repeat(30));
    for i in 0..(MAX_RECENT as u64) {
        let (client, host) = if worst {
            (
                "2001:0db8:0000:0000:0000:ff00:0042:8329%enp0s31f6",
                long_host.as_str(),
            )
        } else {
            ("10.255.0.1", "40.126.31.0:443")
        };
        let slot = m.conns.register(i, client, now).expect("登録できる");
        slot.begin_tunnel(host);
        let tally = if worst {
            ConnTally {
                up: u64::MAX,
                down: u64::MAX,
                status: 599,
                stage_ms: [u64::MAX; STAGES],
                rtt_us: [u32::MAX; SIDES],
                retrans: [u32::MAX; SIDES],
                syn_retrans: u8::MAX,
                stall_ms: [u32::MAX; SIDES],
            }
        } else {
            ConnTally {
                up: 4_497,
                down: 5_176,
                status: 0,
                stage_ms: [249; STAGES],
                rtt_us: [248_790, 248_313],
                retrans: [0; SIDES],
                syn_retrans: 0,
                stall_ms: [0; SIDES],
            }
        };
        let reason = if worst {
            CloseReason::Error(crate::metrics::ErrCause::Unreachable)
        } else {
            CloseReason::ClientEof
        };
        slot.finish(reason, tally, if worst { u32::MAX } else { 0 });
        m.record_closed(i);
    }
}

/// T39.8 より前のいつもの `/snapshot` の形 (部ごと 256 KiB で切り、全体は 4 MiB)。
fn cut_snapshot(ep: &Endpoint<'_>) -> String {
    build_snapshot(ep, None, false, 4 * 1024 * 1024).2
}

/// スナップショットの `recent` の部 (その部の閉じ括弧までではなく、部の始まりから最後まで)。
fn part_of(body: &str) -> &str {
    let at = body
        .find(",\"recent\":{\"schema\":")
        .expect("recent の部が無い");
    &body[at..]
}

/// スナップショットの `recent` の部の大きさ (`"hosts"` の部の手前まで)。
fn recent_bytes(body: &str) -> usize {
    let p = part_of(body);
    p.find(",\"hosts\":").expect("hosts の部が無い")
}

/// **T28.46 の受け入れ基準**: 日次の 1 枚 (`recent_max` = `DAILY_RECENT_MAX`) は
/// `recent` を 1 MiB まで持ち、ありがちな行なら**環の 2,000 件が全部入る**
/// (いつもの `/snapshot` は 256 KiB で切って 2,000 件を割る)。最悪の値の行は 1 MiB で切る。
#[test]
fn the_daily_snapshot_keeps_the_whole_ring_within_one_mib() {
    let daily = Some(crate::snapshots::DAILY_RECENT_MAX);
    assert_eq!(crate::snapshots::DAILY_RECENT_MAX, 1024 * 1024);
    let m = Metrics::new();
    fill(&m, false);
    let (usual, day) = with_ep(&m, |ep| {
        (
            cut_snapshot(ep),
            build_snapshot(ep, daily, false, crate::snapshots::DAILY_MAX_FILE as usize).2,
        )
    });
    println!(
        "T28.46 recent 2,000 件 (ありがちな行): いつものスナップショット {} B (recent {} B) / 日次 {} B (recent {} B)",
        usual.len(),
        recent_bytes(&usual),
        day.len(),
        recent_bytes(&day)
    );
    assert!(part_of(&usual).contains("\"truncated\":true"));
    let p = part_of(&day);
    assert!(p.contains("\"truncated\":false"), "{}", &p[..300]);
    assert!(p.contains(&format!("\"shown\":{}", MAX_RECENT)));
    assert!(recent_bytes(&day) <= crate::snapshots::DAILY_RECENT_MAX);
    assert!(day.contains("\"dropped\":[]"));

    // 最悪の値の行は 1 MiB で切る (停止の 1 枚のように 4 MiB までは持たない)
    let m = Metrics::new();
    fill(&m, true);
    let day = with_ep(&m, |ep| {
        build_snapshot(ep, daily, false, crate::snapshots::DAILY_MAX_FILE as usize).2
    });
    let p = part_of(&day);
    assert!(p.contains("\"truncated\":true"), "{}", &p[..300]);
    assert!(recent_bytes(&day) <= crate::snapshots::DAILY_RECENT_MAX);
    assert!(recent_bytes(&day) > MAX_BODY, "256 KiB より多く持つ");
}

/// 停止のスナップショット (`recent_max` = [`MAX_SNAPSHOT`]) は `recent` の 2,000 件を切らずに全部入れ、
/// 部ごとに切る形 (T39.8 より前のいつもの `/snapshot`) は 256 KiB で切る (T28.20)。行は最悪の値で埋める。
#[test]
fn the_shutdown_snapshot_keeps_every_recent_row() {
    let m = Metrics::new();
    fill(&m, true);
    let (usual, full, took) = with_ep(&m, |ep| {
        let usual = cut_snapshot(ep);
        let full = build_snapshot(ep, Some(MAX_SNAPSHOT), false, MAX_SNAPSHOT).2;
        let t = Instant::now();
        let _ = build_snapshot(ep, Some(MAX_SNAPSHOT), false, MAX_SNAPSHOT);
        (usual, full, t.elapsed())
    });
    println!(
        "T28.20 recent 2,000 件 (最悪の値): いつものスナップショット {} B / 停止のスナップショット {} B、停止の 1 枚を組むのに {:.1} ms (debug ビルド)",
        usual.len(),
        full.len(),
        took.as_secs_f64() * 1000.0
    );
    assert!(part_of(&usual).contains("\"truncated\":true"));
    let p = part_of(&full);
    assert!(p.contains("\"truncated\":false"), "{}", &p[..300]);
    assert!(p.contains(&format!("\"shown\":{}", MAX_RECENT)));
    assert!(full.len() <= MAX_SNAPSHOT, "{} B", full.len());
    assert!(
        full.contains("\"dropped\":[]"),
        "全部入れても何も落とさない"
    );

    // 全部入れて上限を越えるなら、切った `recent` に戻す (部ごと `null` にはしない)
    let mut part = vec![("status", "s".repeat(100)), ("recent", "r".repeat(1000))];
    let cut = |_: &str, _: &str| "cut".to_string();
    assert!(fit_whole_parts(&mut part, 4096, &["recent"], cut).is_empty());
    assert_eq!(part[1].1.len(), 1000, "収まるなら全部のまま");
    assert_eq!(
        fit_whole_parts(&mut part, 1000, &["recent"], cut),
        ["recent"]
    );
    assert_eq!(part[1], ("recent", "cut".to_string()));
}

/// **T29.16**: 日次の 1 枚だけ上限は 6 MiB (T43.1 から 8 MiB)。0.28.48 の日次 `2026-10-26` の大きさ (全体 3,692,328 B、
/// `history` 1,550,971 B・`recent` 896,914 B) に `history` が 60 万 B 増えて 4 MiB を越えても、日次なら
/// `recent` の 2,000 行を切らずに持つ (4 MiB の上限では 256 KiB の `recent` に黙って戻っていた)。
#[test]
fn the_daily_snapshot_has_room_above_four_mib() {
    let daily = crate::snapshots::DAILY_MAX_FILE as usize;
    assert!(daily >= 6 * 1024 * 1024, "{} B", daily);
    let parts = || {
        vec![
            ("history.60", "h".repeat(1_550_971 + 600_000)),
            ("hosts", "o".repeat(3_692_328 - 1_550_971 - 896_914)),
            ("recent", "r".repeat(896_914)),
        ]
    };
    let cut = |_: &str, _: &str| "cut".to_string();
    let mut four = parts();
    assert_eq!(
        fit_whole_parts(&mut four, 4 * 1024 * 1024, &["recent"], cut),
        ["recent"]
    );
    let mut six = parts();
    assert!(fit_whole_parts(&mut six, daily, &["recent"], cut).is_empty());
    assert_eq!(six[2].1.len(), 896_914, "recent は全部のまま");
    assert!(drop_to_fit(&mut six, daily).is_empty());
    let total: usize = overhead_of(&six) + six.iter().map(|(_, v)| v.len()).sum::<usize>();
    // 実際の 3,692,328 B は 6 MiB の 58.7% (受け入れ基準の 70% 以下)、60 万 B 増えても 68.2%
    assert!(total * 100 <= daily * 70, "{} B", total);
    assert!(3_692_328 * 100 <= daily * 70);
}

/// `recent`・`dns`・`hosts`・`profile` の 4 つの部を、どれも 256 KiB を越える中身で埋める (T38.7)。
///
/// `dns` の表はプロセスに 1 つ (大域) なので、ほかの試験と混ざらない名前で置く。
fn fill_four_parts(m: &Metrics) {
    use crate::metrics::{Detail, HostOutcome, MAX_HOSTS};
    use crate::profile::{ROLES, RoleWindow, Sample};
    use std::time::Duration;

    fill(m, false);
    for i in 0..MAX_HOSTS {
        m.record_host_detail(
            &format!("connect://host{:04}.t38-7.example.net:443", i),
            HostOutcome::Bypass,
            98_765_432,
            Some(Duration::from_millis(12)),
            Detail {
                dns_ms: 3,
                connect_ms: 9,
                family_v6: Some(false),
                ..Detail::default()
            },
        );
    }
    let v4: std::net::IpAddr = "93.184.216.34".parse().unwrap();
    let v6: std::net::IpAddr = "2001:db8:85a3:8d3:1319:8a2e:370:7348".parse().unwrap();
    for i in 0..1_200 {
        crate::dns::put_answer_for_test(
            &format!("name{:04}.t38-7-snapshot.example.com", i),
            &[v4, v6],
            Duration::from_secs(30),
        );
    }
    let role = RoleWindow {
        cpu_us: 123_456,
        user_us: 98_765,
        samples: 1_000,
        states: [99; crate::profile::NSTATES],
    };
    for i in 0..crate::profile::RESOLUTIONS[0].1 as u64 {
        m.profile.push(Sample {
            t: 1_700_000_000 + i * 5,
            requests: 1_234,
            cpu_us: 456_789,
            threads: [role; ROLES.len()],
            ..Sample::default()
        });
    }
}

/// スナップショットの部 `name` の中身 (次の部 `next` の手前まで)。
fn section<'a>(body: &'a str, name: &str, next: &str) -> &'a str {
    let from = body
        .find(&format!(",\"{}\":{{\"schema\":", name))
        .unwrap_or_else(|| panic!("{} の部が無い", name));
    let rest = &body[from..];
    let to = rest
        .find(&format!(",\"{}\":", next))
        .unwrap_or_else(|| panic!("{} の部が無い", next));
    &rest[..to]
}

/// 部の末尾の `truncated` (行の中ではなく、その口の応答の最後の欄)。
fn cut_of(part: &str) -> bool {
    let at = part.rfind("\"truncated\":").expect("truncated が無い");
    part[at..].starts_with("\"truncated\":true")
}

/// 4 つの部の名前と、その次の部の名前 (部の並びは [`collect_parts`] の順)。
const FOUR: [(&str, &str); 4] = [
    ("dns", "errors"),
    ("recent", "hosts"),
    ("hosts", "hosts_series"),
    ("profile", "events"),
];

/// **T38.7 の受け入れ基準**: 止めるときの 1 枚 (ディスクに書く 1 枚) は `recent`・`dns`・`hosts`・`profile` の
/// 4 つの部を `truncated` にせず全部入れ、全体の上限は 6 MiB (T43.1 から 8 MiB)。**T39.8 からいつもの `/snapshot` も同じ**
/// (前は 4 つとも 256 KiB で切っていた)。
#[test]
fn the_shutdown_snapshot_keeps_the_four_parts_whole() {
    let daily = crate::snapshots::DAILY_MAX_FILE as usize;
    let m = Metrics::new();
    fill_four_parts(&m);
    // 組む時間 (止めるときの後始末の上限は 3 秒。T43.1 で上限を 8 MiB にしても組む中身は同じ)
    let (usual, (disk, took), cut) = with_ep(&m, |ep| {
        let t = Instant::now();
        let disk = disk_snapshot(ep, Some(daily), daily).2;
        (snapshot(ep).2, (disk, t.elapsed()), cut_snapshot(ep))
    });
    let sizes: Vec<String> = FOUR
        .iter()
        .map(|(name, next)| format!("{} {} B", name, section(&disk, name, next).len()))
        .collect();
    println!(
        "T38.7 4 つの部を埋めた 1 枚: いつもの /snapshot {} B / 止めるときの 1 枚 {} B ({}、組むのに {:?})",
        usual.len(),
        disk.len(),
        sizes.join("、"),
        took
    );
    assert!(disk.contains(&format!("\"limit_bytes\":{}", daily)));
    assert!(disk.contains("\"dropped\":[]"), "{}", &disk[..300]);
    assert!(disk.len() <= daily, "{} B", disk.len());
    for (name, next) in FOUR {
        let whole = section(&disk, name, next);
        assert!(!cut_of(whole), "{} が切れている", name);
        assert!(whole.len() > MAX_BODY, "{} は 256 KiB を越えて入る", name);
        assert!(
            !cut_of(section(&usual, name, next)),
            "いつもの /snapshot の {} も切らない (T39.8)",
            name
        );
        assert!(
            cut_of(section(&cut, name, next)),
            "前の形の {} は切る",
            name
        );
    }
    assert!(usual.len() <= MAX_SNAPSHOT, "{} B", usual.len());
    assert_eq!(
        MAX_SNAPSHOT, daily,
        "/snapshot の上限はディスクの 1 枚と同じ (T39.8)"
    );
    assert!(usual.contains(&format!("\"limit_bytes\":{}", daily)));
    assert!(usual.contains("\"dropped\":[]"), "{}", &usual[..300]);
}

/// 全部入れた 4 つの部で全体の上限を越えるなら、`profile` → `hosts` → `dns` → `recent` の順に
/// 1 つずつ切った形へ戻し、収まったらそこで止める (部ごと `null` にはしない。T38.7)。
#[test]
fn the_disk_snapshot_cuts_whole_parts_back_before_dropping() {
    let daily = crate::snapshots::DAILY_MAX_FILE as usize;
    let m = Metrics::new();
    fill_four_parts(&m);
    // 上限を、全部入れた 1 枚より 100,000 B 小さくする (`profile` を戻せば約 37 万 B 減るので収まり、
    // ほかの 3 つは全部のまま)。前は 1 B だけ小さくしていたが、名前解決の表はプロセスで 1 つなので、
    // 並んで走るほかの試験が 2 回組むあいだに表を変えると 2 回目が数 B 縮み、`profile` を戻さずに
    // 収まって CI で落ちた (T39.8)
    let (full, tight) = with_ep(&m, |ep| {
        let full = disk_snapshot(ep, Some(daily), daily).2;
        let limit = full.len() - 100_000;
        (full.len(), disk_snapshot(ep, Some(daily), limit).2)
    });
    assert!(tight.len() < full);
    assert!(tight.contains("\"dropped\":[]"), "{}", &tight[..300]);
    assert!(
        cut_of(section(&tight, "profile", "events")),
        "profile は切った形"
    );
    for (name, next) in &FOUR[..3] {
        assert!(
            !cut_of(section(&tight, name, next)),
            "{} は全部のまま",
            name
        );
    }

    // 作り物の部 (8 MiB を越える。T43.1 の前は 6 MiB で `history.60` が 2,700,000 B): 戻す順と、
    // 戻したぶんで収まれば何も落とさないこと
    let parts = || {
        vec![
            ("history.60", "h".repeat(4_700_000)),
            ("dns", "d".repeat(1_500_000)),
            ("recent", "r".repeat(1_000_000)),
            ("hosts", "o".repeat(1_000_000)),
            ("profile", "p".repeat(1_000_000)),
            ("log", "l".repeat(200_000)),
        ]
    };
    let opened = ["recent", "dns", "hosts", "profile"];
    let cut = |name: &str, _: &str| format!("cut-{}", name);
    let mut part = parts();
    assert_eq!(
        fit_whole_parts(&mut part, daily, &opened, cut),
        ["profile", "hosts"]
    );
    assert_eq!(part[4].1, "cut-profile");
    assert_eq!(part[3].1, "cut-hosts");
    assert_eq!(part[1].1.len(), 1_500_000, "dns は全部のまま");
    assert_eq!(part[2].1.len(), 1_000_000, "recent は全部のまま");
    assert!(drop_to_fit(&mut part, daily).is_empty());
    // 4 つとも戻しても越えるなら、そのあとでいつもの順に落とす
    let mut part = parts();
    assert_eq!(
        fit_whole_parts(&mut part, 2_000_000, &opened, cut),
        ["profile", "hosts", "dns", "recent"]
    );
    assert_eq!(drop_to_fit(&mut part, 2_000_000), ["recent", "log"]);
    // 部の上限を外していない部は戻さない (いつもの `/snapshot` の形の `recent_max` だけ)
    let mut part = parts();
    assert_eq!(
        fit_whole_parts(&mut part, daily, &["recent"], cut),
        ["recent"]
    );
    assert_eq!(part[4].1.len(), 1_000_000);
}

/// T45.64: `cut_part` がロックを再取得せずに、取得済み全量 JSON から `MAX_BODY` 版と完全一致する
/// 切り詰め結果 (`recent` / `hosts` / `profile` / `dns`) を生成すること。
#[test]
fn cut_part_truncates_whole_json_without_relocking() {
    let m = Metrics::new();
    fill_four_parts(&m);
    let daily = crate::snapshots::DAILY_MAX_FILE as usize;
    with_ep(&m, |ep| {
        // recent
        let whole_recent = recent_within(ep, Some(RECENT_QUERY), daily).2;
        let direct_recent = recent(ep, Some(RECENT_QUERY)).2;
        let trimmed_recent = cut_part("recent", &whole_recent);
        assert_eq!(trimmed_recent, direct_recent);
        assert!(trimmed_recent.len() <= MAX_BODY);

        // hosts (uptime_secs が秒境界をまたぐ可能性だけ除いて比較)
        let whole_hosts = hosts_within(ep, Some(HOSTS_QUERY), daily).2;
        let direct_hosts = hosts(ep, Some(HOSTS_QUERY)).2;
        let trimmed_hosts = cut_part("hosts", &whole_hosts);
        assert_eq!(
            replace_json_field(&trimmed_hosts, "uptime_secs", "0"),
            replace_json_field(&direct_hosts, "uptime_secs", "0")
        );
        assert!(trimmed_hosts.len() <= MAX_BODY);

        // profile (新しい側の標本を残す)
        let whole_profile = profile::profile_within(ep, Some(PROFILE_QUERY), daily).2;
        let direct_profile = profile::profile(ep, Some(PROFILE_QUERY)).2;
        let trimmed_profile = cut_part("profile", &whole_profile);
        assert_eq!(trimmed_profile, direct_profile);
        assert!(trimmed_profile.len() <= MAX_BODY);

        // dns (大域テーブルなので他テストの並行挿入に影響されないよう、切り詰め後の構造とサイズを検証)
        let whole_dns = dns_within(Some(DNS_QUERY), daily).2;
        let trimmed_dns = cut_part("dns", &whole_dns);
        assert!(trimmed_dns.len() <= MAX_BODY, "{} B", trimmed_dns.len());
        assert!(cut_of(&trimmed_dns));
        assert!(trimmed_dns.contains("\"next_offset\":"));
        assert!(!trimmed_dns.contains("\"next_offset\":null"));
    });
}

/// **T43.1 の受け入れ基準**: tokyo のスナップショット (2026-11-19〜12-11 の日次・起動・停止・いつもの
/// `/snapshot`、45 枚) の部ごとの最大を足した 1 枚 (6.07 MB) は、6 MiB では 96.6% で警告の線を越えるが、
/// 8 MiB なら 75% 以下で何も切らずに収まる。部はどれも行の数に上限がある (`dns` は表の 4,096 名前、
/// `history` は 3 つの環、`recent` 2,000 件、`hosts` 1,000 件、`profile` 720 標本) ので、これより育たない。
#[test]
fn the_snapshot_has_room_above_the_tokyo_parts() {
    let daily = crate::snapshots::DAILY_MAX_FILE as usize;
    assert_eq!(daily, 8 * 1024 * 1024);
    // 部ごとの最大 (B)。`rest` は `status` の 3 通り・`errors`・`events`・`hosts_series` などの残り
    let parts = || {
        vec![
            ("history.5", "a".repeat(522_194)),
            ("history.60", "b".repeat(1_108_861)),
            ("history.3600", "c".repeat(306_547)),
            ("dns", "d".repeat(1_512_269)),
            ("rest", "e".repeat(330_000)),
            ("recent", "r".repeat(906_596)),
            ("hosts", "o".repeat(455_362)),
            ("profile", "p".repeat(748_605)),
            ("log", "l".repeat(184_704)),
        ]
    };
    let opened = ["recent", "dns", "hosts", "profile"];
    let cut = |name: &str, _: &str| format!("cut-{}", name);
    let total = |part: &[(&'static str, String)]| {
        overhead_of(part) + part.iter().map(|(_, v)| v.len()).sum::<usize>()
    };
    let mut eight = parts();
    assert!(fit_whole_parts(&mut eight, daily, &opened, cut).is_empty());
    assert!(drop_to_fit(&mut eight, daily).is_empty());
    let size = total(&eight);
    assert!(size * 100 <= daily * 75, "{} B", size);
    // T43.1 の前の 6 MiB では、収まりはするが警告の線 (90%。`snapshot-summary.py --size-check`) を越え、
    // 残りは 22 万 B ほど (欄を 1 つ足すか行の中身が長くなれば `profile` から切れ始める)
    let six = 6 * 1024 * 1024;
    assert!(size * 100 > six * 90, "{} B", size);
    assert!(six - size < 250_000, "{} B", size);
}

/// 4 MiB を越えたら `/recent` → `/log` → `/history?res=5` の順に落とすこと (T14.4)。
#[test]
fn the_snapshot_drops_the_biggest_parts_in_order() {
    let build = || {
        vec![
            ("status", "s".repeat(100)),
            ("history.5", "a".repeat(400)),
            ("history.60", "b".repeat(400)),
            ("recent", "c".repeat(500)),
            ("log", "d".repeat(300)),
        ]
    };
    // 収まっていれば 1 つも落とさない
    let mut part = build();
    assert!(drop_to_fit(&mut part, MAX_SNAPSHOT).is_empty());
    assert_eq!(part[3].1.len(), 500);

    // いちばん大きい `recent` から順に落ちる
    let total = overhead_of(&part) + 1700;
    let mut part = build();
    assert_eq!(drop_to_fit(&mut part, total - 1), ["recent"]);
    assert_eq!(part[3], ("recent", "null".to_string()));
    assert_eq!(part[4].1.len(), 300, "log はまだ残る");

    let mut part = build();
    assert_eq!(drop_to_fit(&mut part, total - 700), ["recent", "log"]);
    let mut part = build();
    assert_eq!(
        drop_to_fit(&mut part, 1),
        ["recent", "log", "history.5"],
        "3 つ落としてもこれ以上は落とさない"
    );
    assert_eq!(part[0].1.len(), 100, "`/status` は落とさない");
    assert_eq!(part[2].1.len(), 400, "60 秒の履歴は落とさない");
}

/// 偽の部を組むと、頭・`parts`・`dropped` と、`history.*` の入れ子がそのまま出る (T34.91)。
#[test]
fn the_snapshot_renders_parts_and_nests_history() {
    let part = vec![
        ("status", "{\"s\":1}".to_string()),
        ("history.5", "[5]".to_string()),
        ("history.60", "[60]".to_string()),
        ("recent", "null".to_string()),
        ("log", "{\"l\":2}".to_string()),
    ];
    let out = render_snapshot("1.2.\"3\"", 42, 1_700_000_000, 4096, &part, &["recent"]);
    assert_eq!(
        out,
        concat!(
            "{\"schema\":1,\"taken_at\":1700000000,\"version\":\"1.2.\\\"3\\\"\",",
            "\"uptime_secs\":42,\"limit_bytes\":4096,",
            "\"parts\":[\"status\",\"history.5\",\"history.60\",\"recent\",\"log\"],",
            "\"dropped\":[\"recent\"],",
            "\"status\":{\"s\":1},\"history\":{\"5\":[5],\"60\":[60]},",
            "\"recent\":null,\"log\":{\"l\":2}}"
        )
    );
}

/// `history.*` が最後の部でも入れ子を閉じ、何も落とさなければ `dropped` は空 (T34.91)。
#[test]
fn the_snapshot_closes_a_trailing_history() {
    let part = vec![
        ("history.3600", "[1]".to_string()),
        ("dns", "{}".to_string()),
        ("history.5", "null".to_string()),
    ];
    let out = render_snapshot("v", 0, 0, 1, &part, &[]);
    assert!(
        out.ends_with(
            "\"dropped\":[],\"history\":{\"3600\":[1]},\"dns\":{},\"history\":{\"5\":null}}"
        ),
        "{}",
        out
    );
    // 部が 1 つも無くても形は崩れない
    let empty = render_snapshot("v", 0, 0, 1, &[], &[]);
    assert!(empty.ends_with("\"parts\":[],\"dropped\":[]}"), "{}", empty);
}

/// T44.8: `/snapshot` は `/status` の共通部を 1 回だけ組み立て、3 通りの部 (`status` / `status_errors` /
/// `status_dns`) に同じ殻と並び順ごとの `hosts[]` を出す。
#[test]
fn the_snapshot_computes_the_status_envelope_only_once() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    let m = Metrics::new();
    for _ in 0..4 {
        m.record_host_detail(
            "connect://a.example:443",
            crate::metrics::HostOutcome::Bypass,
            100,
            Some(Duration::from_millis(5)),
            crate::metrics::Detail::default(),
        );
    }
    m.record_host_detail(
        "connect://b.example:443",
        crate::metrics::HostOutcome::Error,
        0,
        Some(Duration::from_millis(5)),
        crate::metrics::Detail::default(),
    );
    m.record_host_detail(
        "connect://c.example:443",
        crate::metrics::HostOutcome::Bypass,
        100,
        Some(Duration::from_millis(5)),
        crate::metrics::Detail {
            dns_misses: 3,
            dns_ms: 450,
            ..crate::metrics::Detail::default()
        },
    );

    let cache = crate::cache::Cache::new(crate::cache::CacheConfig::disabled());
    let calls = AtomicUsize::new(0);
    let concurrency = || {
        calls.fetch_add(1, Ordering::Relaxed);
        crate::metrics::Concurrency {
            max_conns: 100,
            max_threads: 16,
            live_threads: 4,
            idle_threads: 2,
            queued_jobs: 0,
        }
    };
    let ep = Endpoint {
        metrics: &m,
        cache: &cache,
        conn_id: 0,
        port: 8080,
        host: None,
        client: None,
        pac_direct: &[],
        lite: false,
        readonly: false,
        version: "test",
        build: "test",
        concurrency: &concurrency,
    };

    let body = snapshot(&ep).2;
    assert_eq!(
        calls.load(Ordering::Relaxed),
        1,
        "/snapshot 1 回で /status の共通計算は 1 回だけ"
    );
    let s_req = section(&body, "status", "status_errors");
    let s_err = section(&body, "status_errors", "status_dns");
    let s_dns = section(&body, "status_dns", "history");
    assert!(s_req.contains("\"hosts\":[{\"host\":\"connect://a.example:443\","));
    assert!(s_err.contains("\"hosts\":[{\"host\":\"connect://b.example:443\","));
    assert!(s_dns.contains("\"hosts\":[{\"host\":\"connect://c.example:443\","));
}
