//! 5 秒ごとに標本を取る記録スレッド (`history` スレッド)。
//!
//! **ここに置いてあるのは層の都合**: 1 周の中で状態ファイル ([`crate::persist`]) へ書き、
//! 日次 ([`crate::daily`])・スナップショット ([`crate::snapshots`])・異常 ([`crate::anomaly`])・
//! SLO ([`crate::slo`]) を呼ぶ = **いちばん上の層が全部要る**。窓そのもの
//! ([`crate::history`]) は下の層 (`proxy-metrics-core`) にあり、そちらは何も知らない
//! (T14.55 でクレートを割ったときに、この 1 関数だけを上へ出した)。

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::cache::{Cache, now_epoch};
use crate::history::{INTERVAL, Sample};
use crate::metrics::Metrics;

/// 定期的に記録するスレッドを起動する。記録先は `metrics.history`、`store` があれば状態ファイルにも。
pub fn spawn(
    metrics: Arc<Metrics>,
    cache: Arc<Cache>,
    store: Option<Arc<crate::persist::Store>>,
) -> JoinHandle<()> {
    spawn_every(metrics, cache, store, INTERVAL)
}

/// 周期を指定して起こす版 (**結合テスト用**。本番は [`spawn`] = [`INTERVAL`])。
///
/// 山の写真 (T14.6) を撮るのがこのスレッドなので、テストで 5 秒待たずに
/// 「越えた → 1 枚撮れた」を見るための口。
pub fn spawn_every(
    metrics: Arc<Metrics>,
    cache: Arc<Cache>,
    store: Option<Arc<crate::persist::Store>>,
    interval: Duration,
) -> JoinHandle<()> {
    let mut tick = Tick::new(store);
    tick.run(&metrics, &cache);
    thread::Builder::new()
        .name("history".into())
        .spawn(move || {
            loop {
                thread::sleep(interval);
                tick.run(&metrics, &cache);
            }
        })
        .expect("spawn history thread")
}

/// `history` スレッドの 1 周 (T34.37 で `spawn_every` の閉包から名前の付く段に割った)。
///
/// 段の順は割る前と同じ: 転送速度 → 窓を閉じる → 標本 → 標本を配る → 状態ファイル → 待ちの小仕事。
struct Tick {
    /// 前に転送速度を控えた時刻 (T14.39)。1 回目は `None` = 控えるだけで速さは出さない
    swept: Option<Instant>,
    /// 前の標本の通算 (`requests` / `bytes`)。**区間の値をここで作る** (T15.0)。
    /// リングから引き算で作らないのは、再起動の段差と欠けた標本で狂うため。
    /// 1 回目は `None` = 控えるだけで差は出さない (`swept` と同じ形)
    totals: Option<(u64, u64)>,
    store: Option<Arc<crate::persist::Store>>,
}

impl Tick {
    fn new(store: Option<Arc<crate::persist::Store>>) -> Tick {
        Tick {
            swept: None,
            totals: None,
            store,
        }
    }

    /// 1 周ぶんの仕事をする。
    fn run(&mut self, metrics: &Arc<Metrics>, cache: &Cache) {
        self.sweep_rates(metrics);
        roll_windows(metrics, cache);
        let sample = self.sample(metrics, cache);
        let pushed = publish(metrics, cache, sample);
        if let Some(st) = &self.store {
            persist(st, metrics, cache, &pushed);
        }
        // 利用者の要求が無い時間帯も待ちを測る (T14.10)。**ここでは測らない**
        // (名前解決と接続は `canary` スレッド 1 本の仕事で、この周期は止めない)
        crate::canary::tick(metrics);
        // 1 時間に 1 回、返していない空きのヒープを OS へ返す (T29.25。間隔に満たなければ原子 1 回)
        crate::sysinfo::trim_if_due(now_epoch());
    }

    /// いまの転送速度 (`/connections` の `rate_bps`。T14.39)。全 slot の `bytes` を
    /// 控えて差分 ÷ この周期を書く。**書くのはこのスレッドだけ**で、接続の経路は 0 増
    fn sweep_rates(&mut self, metrics: &Metrics) {
        metrics.conns.update_rates(
            self.swept
                .map_or(0, |t: Instant| t.elapsed().as_millis() as u64),
        );
        self.swept = Some(Instant::now());
    }

    /// 5 秒の標本を取り、通算を標本化した 2 列 (`requests` / `bytes`) の**区間の値**を埋める
    /// (T15.0)。既存の 2 列はそのまま残し、隣に足す
    fn sample(&mut self, metrics: &Metrics, cache: &Cache) -> Sample {
        let mut sample = take_sample(metrics, cache);
        if let Some((requests, bytes)) = self.totals {
            sample.requests_delta = sample.requests.saturating_sub(requests);
            sample.bytes_delta = sample.bytes.saturating_sub(bytes);
        }
        self.totals = Some((sample.requests, sample.bytes));
        sample
    }
}

/// 標本より先に閉じる窓 (山の写真・出来事・閉じた接続・速さと半閉じ・ホスト別の時系列)。
fn roll_windows(metrics: &Metrics, cache: &Cache) {
    // 山の写真と、閉じた接続の分布の窓 (T14.6)。**標本より先に**撮るのは、
    // 越えてから撮るまでを 1 周期より短くするため
    metrics.take_burst_shot();
    // 下の層 (IPv4 優先の切替・圧迫・バラスト) の変わり目を出来事に 1 件 (T14.11)
    crate::events::poll(cache);
    let now = crate::cache::now_epoch();
    metrics.history.closed.roll(now);
    // 速さと半閉じの窓も同じ境目で閉じる (`closed` と時刻で突き合わせる。T14.25)
    metrics.history.transfer.roll(now);
    // ホスト別の時系列の窓送りと上位 16 の入れ替え (T14.22)。**5 分の境目でだけ**動く
    metrics.roll_host_series();
}

/// 標本を履歴に積み、日次・スナップショット・異常・SLO に配る。戻り値は各解像度に加わった標本。
fn publish(metrics: &Metrics, cache: &Cache, sample: Sample) -> crate::history::Pushed {
    // 日付が変わっていたら前日の要約を 1 行残す (T14.20)。書かない設定なら原子の読み 1 回
    crate::daily::tick(metrics, &sample);
    // 同じ境目で前日ぶんの `/snapshot` を 1 ファイル残す (T14.34)。こちらも
    // 書かない設定なら原子の読み 1 回で戻る (組むのは日付が変わったときだけ)
    crate::snapshots::tick(cache, &sample);
    let pushed = metrics.history.push(sample);
    // 積んだあとに、直近 5 分が直近 1 時間の基準値から外れていないかを見る (T14.23)
    crate::anomaly::check(metrics, &sample);
    // 同じ標本を SLO の 4 つの閾に当て、時間ごとの達成率に 1 本足す (`/slo`。T14.50)
    crate::slo::observe(&sample);
    // その時間の 443・80 宛てのエラーのいちばん多い宛先も渡す (`error_rate` が外す。T30.4)。
    // 時間の区切りを越えていればここで確定させる (エラーの来ない時間も確定する)
    let (prev, cur) = metrics.web_error_hours(sample.t);
    crate::slo::observe_destinations(prev.as_ref(), &cur);
    // 起動から 60 秒 (下の heap の基準と同じ待ち時間) で `/snapshot` を 1 枚残す (T28.20。
    // 締めの「0 時間」)。書かない設定と 2 回目からは原子の読み 1〜2 回で戻る
    crate::snapshots::take_start_if_due(
        cache,
        metrics.start_time.elapsed().as_secs() >= crate::persist::baseline_after_secs(),
    );
    pushed
}

/// 状態ファイルへ書く (標本・個票・起動 60 秒の heap の基準)。
fn persist(
    st: &crate::persist::Store,
    metrics: &Metrics,
    cache: &Cache,
    pushed: &crate::history::Pushed,
) {
    st.write_samples(pushed);
    st.write_recent(metrics);
    // 起動から 60 秒たった時点の heap を 1 回だけ状態ファイルに残す (T24.4)。
    // **キャッシュを知っているのはこのスレッド**なので、ここで読んで渡す
    st.write_baseline_if_due(cache, metrics.start_time.elapsed());
}

/// 5 秒の標本を 1 本取る (`history` スレッドと状態ファイルが使う 1 本)。
///
/// **ここに置いてあるのは層の都合** (T14.55): 窓そのもの ([`crate::history::Sample`]) は
/// 下の層 (`proxy-metrics-window`) に居て、[`Metrics`] は 1 つ上のクレートに居る。
/// 読むのは `Metrics` の原子 6 本と区間の合計、キャッシュの使用量、`/proc` の 3 つ。
pub fn take_sample(metrics: &Metrics, cache: &Cache) -> Sample {
    let (mem_used, _) = cache.mem_usage();
    let (disk_used, _) = cache.disk_usage();
    let active = metrics.active_connections.load(Ordering::Relaxed);
    let iv = metrics.take_interval();
    // `/proc` を読むのは 5 秒の標本のときだけ (要求ごとには読まない)
    let (threads, fds, max_fds) = process_counts();
    // 瞬間値を 1 回だけ読む (平均・最大・合計の 3 列に同じ値を入れる。T16.0)
    let dns_warm = crate::dns::warm_count() as u64;
    // カーネルと cgroup の窓 (`/proc/net`・cgroup・PSI) もこの標本のときだけ進める (T14.12)
    crate::kernel::sample(now_epoch());
    Sample {
        t: now_epoch(),
        requests: metrics.total_requests.load(Ordering::Relaxed),
        bytes: metrics.bytes_forwarded.load(Ordering::Relaxed),
        active,
        hits: metrics.cache_hits.load(Ordering::Relaxed),
        misses: metrics.cache_misses.load(Ordering::Relaxed),
        stores: cache.counters().stores(),
        evictions: cache.counters().evictions(),
        mem_used,
        mem_limit: cache.mem_capacity(),
        disk_used,
        disk_limit: cache.disk_capacity(),
        rss: cache.snapshot().rss.unwrap_or(0),
        connect: iv.connect,
        forward: iv.forward,
        errors: iv.errors,
        errors_by_cause: iv.errors_by_cause,
        dns_misses: iv.dns_misses,
        dns_ms_sum: iv.dns_ms_sum,
        threads,
        fds,
        max_fds,
        active_max: active as u64,
        threads_max: threads,
        fds_max: fds,
        evicted_idle: metrics.evicted_idle.load(Ordering::Relaxed),
        // 利用者が待つ時間 (`queue + client_read + dns + connect`。T15.0 が埋めた)
        wait: iv.wait,
        // いま warm な名前の**件数** (`/status` の `dns.warm` と同じ数。T15.0)。
        // `config.dns_warm` は窓の**秒数**で意味が違う
        dns_warm,
        // 区間の値は `spawn_every` のクロージャが前回の通算との差で埋める (T15.0)。
        // ここで `take_sample` 単体を呼ぶ道 (`/history?summary=1` の道具など) では 0
        requests_delta: 0,
        bytes_delta: 0,
        // 5 秒より短い山も落とさない同時接続の山 (T15.0)。読むと今の本数に戻る
        active_peak: metrics.take_active_peak() as u64,
        // 5 秒の標本は「1 本ぶん」: 最大も合計も値そのもの、標本数 1 (T16.0)。
        // 粗い解像度へは最大・合計・合計で畳み、平均は合計 ÷ 標本数で出す
        dns_warm_max: dns_warm,
        dns_warm_sum: dns_warm,
        gauge_n: 1,
        // 「確立 − カーネルの RTT」と名前解決に失敗した試みのミス (T28.45。`/slo` が読む)
        excess: iv.excess,
        dns_fail_misses: iv.dns_fail_misses,
        // 名前解決を除いた「確立 − RTT」(T29.12。`/slo` の確立の 2 つが読む)
        conn_excess: iv.conn_excess,
        // 443・80 以外の宛先への試みとそのエラー (T30.3。`/slo` の `error_rate` が引く)
        other_port_attempts: iv.other_port_attempts,
        other_port_errors: iv.other_port_errors,
        // 名前解決に失敗した試みが払った ms (T32.16。`dns_slow` が引く)
        dns_fail_ms_sum: iv.dns_fail_ms_sum,
        // 443・80 宛ての、名前解決に成功したミスの回数と ms (T33.3。`dns_slow` が読む)
        web_dns_misses: iv.web_dns_misses,
        web_dns_ms_sum: iv.web_dns_ms_sum,
        // 前に一度でもつながった相手への 443・80 宛てのエラー (T41.1。判定表 `T41` が読む)
        known_peer_web_errors: iv.known_web_errors,
        // 443・80 宛ての成功した DNS ミスのうち 100 ms 以上の回数 (T44.8。`dns_slow` が読む)
        web_dns_slow_misses: iv.web_dns_slow_misses,
    }
}

/// プロセス全体のスレッド数 / 開いている記述子の数 / その上限。
/// **5 秒の標本のときだけ**呼ぶこと (`/proc` を 2 つ読み、ディレクトリを 1 つ数える)。
fn process_counts() -> (u64, u64, u64) {
    let threads = crate::sysinfo::process_threads().unwrap_or(0);
    let (fds, max_fds) = crate::sysinfo::process_fds().unwrap_or((0, 0));
    (threads, fds, max_fds)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2 周回すと、2 本目の `requests_delta` / `bytes_delta` は 1 周目からの差になる (T34.37)。
    /// 1 本目は控えるだけで 0。
    #[test]
    fn the_second_tick_carries_the_difference_of_the_totals() {
        let metrics = Arc::new(Metrics::new());
        let cache = Cache::new(crate::cache::CacheConfig::disabled());
        let mut tick = Tick::new(None);
        for _ in 0..3 {
            metrics.inc_requests();
        }
        metrics.add_bytes(1_000);
        tick.run(&metrics, &cache);
        for _ in 0..5 {
            metrics.inc_requests();
        }
        metrics.add_bytes(234);
        tick.run(&metrics, &cache);
        let mut got = Vec::new();
        metrics.history.for_each_in(0, 0, u64::MAX, |s| {
            got.push((s.requests, s.requests_delta, s.bytes, s.bytes_delta))
        });
        assert_eq!(got, vec![(3, 0, 1_000, 0), (8, 5, 1_234, 234)]);
    }
}
