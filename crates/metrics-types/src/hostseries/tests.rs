use super::*;

/// `requests` が `n` のホスト表を作る。
fn table(rows: &[(&str, u64)]) -> HashMap<String, HostStats> {
    rows.iter()
        .map(|(h, n)| {
            (
                h.to_string(),
                HostStats {
                    requests: *n,
                    ..HostStats::default()
                },
            )
        })
        .collect()
}

/// 最初の 1 回は基準を置くだけ (`.rrd` から読み戻した通算で上位を決めない)。
#[test]
fn the_first_rotation_only_takes_a_baseline() {
    let mut s = HostSeries::default();
    let mut hosts = table(&[("a", 1_000_000)]);
    s.rotate(0, &mut hosts);
    assert_eq!(s.tracked(), 0, "読み戻した通算では上位にしない");
    assert_eq!(hosts["a"].series_slot, None);
    // 次の窓では「この 5 分の差分」だけが効く (差分 0 なので上がらない)
    s.rotate(WINDOW_SECS, &mut hosts);
    assert_eq!(s.tracked(), 0);
}

/// 要求のあったホストが上位に入り、旗が立ち、標本に足せること。
#[test]
fn a_busy_host_gets_a_slot_and_samples() {
    let mut s = HostSeries::default();
    let mut hosts = table(&[]);
    s.rotate(0, &mut hosts);
    hosts = table(&[("a", 5), ("b", 3)]);
    s.rotate(WINDOW_SECS, &mut hosts);
    assert_eq!(hosts["a"].series_slot, Some(0));
    assert_eq!(hosts["b"].series_slot, Some(1));
    s.add(0, 12, 3, false);
    s.add(0, 20, 0, true);
    let v = s.view(None, SLOTS);
    assert_eq!(v.series.len(), 2);
    assert_eq!(v.series[0].host, "a");
    assert_eq!(v.series[0].totals(), [2, 32, 20, 3, 1]);
    assert_eq!(v.series[1].totals(), [0, 0, 0, 0, 0]);
    // いちばん新しい標本に入っている
    assert_eq!(*v.series[0].rows.last().unwrap(), [2, 32, 20, 3, 1]);
}

/// 窓の境目で標本が進む (前の窓の値は前の標本に残る)。
#[test]
fn samples_move_on_at_the_window_boundary() {
    let mut s = HostSeries::default();
    let mut hosts = table(&[]);
    s.rotate(0, &mut hosts);
    hosts = table(&[("a", 1)]);
    s.rotate(WINDOW_SECS, &mut hosts);
    s.add(0, 10, 0, false);
    hosts.get_mut("a").unwrap().requests += 1;
    s.rotate(WINDOW_SECS * 2, &mut hosts);
    s.add(0, 40, 0, false);
    s.add(0, 50, 0, false);
    let v = s.view(None, SLOTS);
    let rows = &v.series[0].rows;
    assert_eq!(rows[SAMPLES - 2], [1, 10, 10, 0, 0], "前の窓");
    assert_eq!(rows[SAMPLES - 1], [2, 90, 50, 0, 0], "いまの窓");
    assert_eq!(v.series[0].totals(), [3, 100, 50, 0, 0]);
}

/// 上位から落ちたホストの標本は捨てる (再び上がれば 0 から)。
#[test]
fn a_host_that_drops_out_loses_its_samples() {
    let mut s = HostSeries::default();
    let mut hosts = table(&[]);
    s.rotate(0, &mut hosts);
    // 17 番目のホストが入ると、いちばん低いものが押し出される
    let mut rows: Vec<(&str, u64)> = Vec::new();
    let names: Vec<String> = (0..SLOTS).map(|i| format!("h{:02}", i)).collect();
    for (i, n) in names.iter().enumerate() {
        rows.push((n.as_str(), (SLOTS - i) as u64 * 10));
    }
    hosts = table(&rows);
    s.rotate(WINDOW_SECS, &mut hosts);
    assert_eq!(s.tracked(), SLOTS);
    let last = hosts["h15"].series_slot.unwrap();
    s.add(last, 99, 0, false);
    assert_eq!(s.view(Some("h15"), SLOTS).series[0].totals()[0], 1);
    // 押し出す (要求が 1 件も無かった `h15` は落ちる)
    for (i, n) in names.iter().enumerate() {
        hosts.get_mut(n.as_str()).unwrap().requests += (SLOTS - i) as u64 * 10;
    }
    hosts.insert(
        "newcomer".to_string(),
        HostStats {
            requests: 1_000,
            ..HostStats::default()
        },
    );
    // `h15` だけ増やさない
    hosts.get_mut("h15").unwrap().requests -= 10;
    s.rotate(WINDOW_SECS * 2, &mut hosts);
    assert_eq!(hosts["newcomer"].series_slot, Some(last), "空いた枠に入る");
    assert_eq!(hosts["h15"].series_slot, None, "落ちたら旗は下りる");
    assert_eq!(
        s.view(Some("newcomer"), SLOTS).series[0].totals(),
        [0, 0, 0, 0, 0],
        "前の住人の標本は残さない"
    );
}

/// 24 時間より長く空けたら、1 日前の値は残らない。
#[test]
fn a_long_gap_clears_the_whole_ring() {
    let mut s = HostSeries::default();
    let mut hosts = table(&[]);
    s.rotate(0, &mut hosts);
    hosts = table(&[("a", 1)]);
    s.rotate(WINDOW_SECS, &mut hosts);
    s.add(0, 10, 0, false);
    hosts.get_mut("a").unwrap().requests += 1;
    s.rotate(WINDOW_SECS * (SAMPLES as u64 + 5), &mut hosts);
    assert_eq!(s.view(None, SLOTS).series[0].totals(), [0, 0, 0, 0, 0]);
}

/// 旗が立っていなければ何も確保しない (`--lite` と、まだ誰も上位に居ないとき)。
#[test]
fn nothing_is_allocated_before_the_first_slot() {
    let mut s = HostSeries::default();
    let mut hosts = table(&[]);
    s.rotate(0, &mut hosts);
    s.rotate(WINDOW_SECS, &mut hosts);
    assert!(s.data.is_none());
    assert!(s.view(None, SLOTS).series.is_empty());
}

/// 窓はテストから差し替えられる。
#[test]
fn the_window_can_be_shortened_for_tests() {
    let mut s = HostSeries::default();
    s.set_window(1);
    assert_eq!(s.window_secs(), 1);
    let mut hosts = table(&[]);
    s.rotate(100, &mut hosts);
    hosts = table(&[("a", 2)]);
    s.rotate(101, &mut hosts);
    assert_eq!(hosts["a"].series_slot, Some(0));
    assert_eq!(s.view(None, SLOTS).window_secs, 1);
}

fn scores(rows: &[(&str, u32)]) -> HashMap<String, Recent> {
    rows.iter()
        .map(|(n, h)| {
            let mut r = Recent::default();
            r.hits[0] = *h;
            (n.to_string(), r)
        })
        .collect()
}

/// 同点は名前の順で崩し、0 のホストは選ばない (T34.36)。
#[test]
fn ties_are_broken_by_name_and_silent_hosts_are_not_picked() {
    let r = scores(&[("c", 5), ("a", 5), ("b", 9), ("z", 0)]);
    assert_eq!(pick_top(&r, &[]), vec!["b", "a", "c"]);
}

/// 選ぶのは 16 まで (17 番目は落ちる。T34.36)。
#[test]
fn the_top_is_cut_at_sixteen() {
    let rows: Vec<(String, u32)> = (0..20).map(|i| (format!("h{:02}", i), 100 - i)).collect();
    let r = scores(
        &rows
            .iter()
            .map(|(n, h)| (n.as_str(), *h))
            .collect::<Vec<_>>(),
    );
    let top = pick_top(&r, &[]);
    assert_eq!(top.len(), SLOTS);
    assert_eq!(top.first().map(String::as_str), Some("h00"));
    assert_eq!(top.last().map(String::as_str), Some("h15"));
}

/// 枠が余っていれば今の住人は残し、満ちていれば忙しいホストを押しのけない (T34.36)。
#[test]
fn residents_keep_the_spare_slots_but_never_push_out_a_busy_host() {
    let r = scores(&[("busy", 7)]);
    let residents = vec![String::new(), "night".to_string(), "busy".to_string()];
    assert_eq!(pick_top(&r, &residents), vec!["busy", "night"]);
    let rows: Vec<(String, u32)> = (0..16).map(|i| (format!("h{:02}", i), 50)).collect();
    let r = scores(
        &rows
            .iter()
            .map(|(n, h)| (n.as_str(), *h))
            .collect::<Vec<_>>(),
    );
    let top = pick_top(&r, &["night".to_string()]);
    assert_eq!(top.len(), SLOTS);
    assert!(!top.iter().any(|h| h == "night"));
}
