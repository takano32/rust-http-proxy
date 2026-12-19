//! `/history` の標本 1 本 ([`Sample`]) と列の名前・読み方 ([`KEYS`]・[`KEY_KINDS`])、
//! 1 行の書き出しと粗い解像度への畳み方 (T34.28 で `history.rs` から移した)。

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Sample {
    pub t: u64,
    pub requests: u64,
    pub bytes: u64,
    pub active: usize,
    pub hits: u64,
    pub misses: u64,
    pub stores: u64,
    pub evictions: u64,
    pub mem_used: u64,
    pub mem_limit: u64,
    pub disk_used: u64,
    pub disk_limit: u64,
    pub rss: u64,
    /// その区間に確立した CONNECT トンネルの確立時間 (T12.4。Phase 13 の主指標)
    pub connect: Window,
    /// その区間に転送した要求の初バイトまでの時間
    pub forward: Window,
    /// その区間のエラー件数と、その原因別の内訳
    pub errors: u64,
    pub errors_by_cause: [u64; crate::metrics::ERR_CAUSES],
    /// その区間に OS へ問い合わせた名前解決の回数と、その合計 ms
    pub dns_misses: u64,
    pub dns_ms_sum: u64,
    /// プロセス全体のスレッド数 (`/proc/self/status` の `Threads`)
    pub threads: u64,
    /// 開いている記述子の数 (`/proc/self/fd`) と、その上限 (`RLIMIT_NOFILE`)
    pub fds: u64,
    pub max_fds: u64,
    /// ゲージの山。**粗い解像度では平均に畳むと山が消える**ので最大値も持つ
    pub active_max: u64,
    pub threads_max: u64,
    pub fds_max: u64,
    /// 上限に当たって暇なトンネルを追い出した回数の累計 (T13.2)。
    ///
    /// **レコードの末尾に足した** (T14.2)。版 2 では 63 項目 × 8 B = 504 B が
    /// 領域の 508 B ぎりぎりだったが、版 3 (T14.14) で 1 レコードが 1,024 B になり、
    /// **ここから先に予備が 64 項目ぶん**ある ([`SAMPLE_SPARE_ITEMS`])。
    /// 版 2 で書かれた古いレコードはこの位置がゼロ埋めなので 0 として読み戻る
    pub evicted_idle: u64,
    /// その区間の**利用者が待つ時間** (`queue + client_read + dns + connect` の ms。
    /// CONNECT だけ。T15.0 が `proxy_metrics_core::metrics::Interval::wait` を埋め、
    /// T15.0 がここに列として出した)。
    ///
    /// [`Self::connect`] は `open()` の入口 (要求行を読んだ後) からしか測らないので、
    /// accept してワーカーが動き出すまでの待ちも名前解決も入っていない。
    /// **見出しの「利用者が待った時間」はこちらを読むこと**
    pub wait: Window,
    /// その標本の瞬間の **warm な名前の件数** (`/status` の `dns.warm`。T15.0)。
    ///
    /// **件数のゲージ**で、`config.dns_warm` (窓の**秒数**) とは意味が違う。
    /// 裏の引き直しの速さ (`refreshes/h`) をこの数で割ると 1 名前あたりになる
    /// (通算の平均で割ると実勢を 35〜60% 過小に見せる)
    pub dns_warm: u64,
    /// **その区間に増えた**要求数とバイト数 (T15.0)。
    ///
    /// [`Self::requests`] / [`Self::bytes`] は**通算を標本化した値**なので、
    /// 同じ表の中で [`Self::connect`] や [`Self::errors`] などの区間の値と混ざっていた。
    /// 差は**標本を作るときに**取る (リングから引き算で作ると、再起動の段差と
    /// 欠けた標本で狂う)。既存の 2 列は消していない
    pub requests_delta: u64,
    pub bytes_delta: u64,
    /// その区間の同時接続の**真の山** (T15.0)。
    ///
    /// [`Self::active_max`] は 5 秒ごとの瞬間値の最大なので、5 秒より短い山を
    /// 取りこぼす。こちらは接続を数え上げるたびに更新した値
    /// (`Metrics::inc_active_conn`) を 5 秒ごとに読み取ったもの
    pub active_peak: u64,
    /// その区間の **warm な名前の件数の最大** (T16.0)。
    ///
    /// [`Self::dns_warm`] は平均で畳むので、`MAX_WARM` (32) がバーストで埋まったかは
    /// 60 秒 / 1 時間の窓からは読めなかった (5 秒のリングは 6 時間ぶんしか無い)。
    /// 5 秒の標本では `dns_warm` と同じ値
    pub dns_warm_max: u64,
    /// その区間の `dns_warm` の**合計**と、畳んだ 5 秒の標本の数 (T16.0)。
    ///
    /// 平均を `u64` の割り算で 2 段 (5 秒 → 60 秒 → 1 時間) 切り捨てると下に偏るので、
    /// 平均は `round(Σ dns_warm_sum / Σ gauge_n)` で出す。`gauge_n` はほかのゲージ 8 つ
    /// (`active` / `mem_used` / … / `fds`) の重みにも使う。5 秒の標本は `sum = 値, n = 1`。
    /// **古いレコード (T16.0 より前) はどちらも 0** で読み戻るので、`gauge_n == 0` は
    /// `(値, 1)` として読む ([`Sample::gauge_weight`])
    pub dns_warm_sum: u64,
    pub gauge_n: u64,
    /// その区間に閉じた CONNECT 1 本ごとの **「確立 − オリジン側のカーネルの RTT」** (ms。T28.45)。
    ///
    /// 確立は `dns + connect` の段 (入口の ACL が先に引いた名前解決も含む = `/recent` の
    /// `ms.dns + ms.connect`)、RTT はトンネルの終わりに読む `tcpi_rtt` (`/recent` の
    /// `rtt_ms.origin`)。差を ms に**切り上げ**、負なら 0。**RTT が読めなかった接続と
    /// 失敗した接続は入れない**ので `excess.count <= connect.count`。
    /// [`Self::connect`] の p50 は 1 RTT = 距離で決まる (tokyo は 18 ms) ので、`/slo` の
    /// `connect_p50_ms` / `connect_p95_ms` はこちらで判定する (T28.16 段 1 の模型)。
    /// **T28.45 より前のレコードはゼロ埋め** = 空の窓で読み戻る
    pub excess: Window,
    /// その区間の [`Self::dns_misses`] のうち、**名前解決に失敗した試み** (`errors_by_cause`
    /// の `dns`) が払ったミス (T28.45)。`/slo` の `dns_miss_per_connect` は
    /// `(dns_misses − dns_fail_misses) ÷ 確立` (メール宛の総当たりの NXDOMAIN を数えない)。
    /// T28.45 より前のレコードは 0
    pub dns_fail_misses: u64,
    /// その区間に閉じた CONNECT 1 本ごとの **「確立 (`connect` の段だけ) − オリジン側のカーネルの RTT」**
    /// (ms。T29.12)。[`Self::excess`] から**名前解決を除いた**もので、本数は同じ。
    /// 10-26 の tokyo で excess が 50 ms を越えた成功 36 本の excess の合計 19,789 ms のうち 15,159 ms (77%) が
    /// 名前解決 (34 本がメール宛) だったので、`/slo` の `connect_p50_ms` / `connect_p95_ms` はこちらで判定し、
    /// 名前解決の遅れは `dns_slow` (異常検知) に任せる。**T29.12 より前のレコードはゼロ埋め** = 空の窓
    pub conn_excess: Window,
    /// その区間の、名前解決に成功した試み (確立・転送の成功と、原因 `dns` 以外のエラー) のうち
    /// **宛先のポートが 443・80 以外**の本数と、そのうちエラーで終わった本数 (T30.3)。
    /// `/slo` の `error_rate` は今までの分子と分母からこの 2 つを引いた **443・80 宛てだけ**で判定する
    /// (利用者の決定。10-28 の tokyo で外れの大半はメール宛 `:993`・`:995`・`:143` の確立の時間切れ)。
    /// **T30.3 より前のレコードはゼロ埋め** = 引くものが無いので、旧の数え方 (全部のポート) で読み戻る
    pub other_port_attempts: u64,
    pub other_port_errors: u64,
    /// その区間の [`Self::dns_ms_sum`] のうち、**名前解決に失敗した試み**が払った ms (T32.16)。
    /// 異常検知の `dns_slow` は `(dns_ms_sum − dns_fail_ms_sum) ÷ (dns_misses − dns_fail_misses)` で読む
    /// (0.30.4 の 62 件は nxdomain の 2 秒級の失敗で鳴っていた)。**T32.16 より前のレコードは 0**
    /// = 今までどおり失敗のぶんの ms も成功したミスに入ったまま読み戻る
    pub dns_fail_ms_sum: u64,
    /// その区間の、名前解決に**成功した**ミス (`dns_misses − dns_fail_misses`) のうち、**宛先のポートが 443・80**
    /// のものの回数と ms の合計 (T33.3。鍵の末尾の見分けは [`Self::other_port_attempts`] と同じ)。
    /// 異常検知の `dns_slow` はこの 2 つで判定する (利用者の決定。0.32.39 の 48 時間の 15 件はどれも NAT の接続元が
    /// 初めて引いたメールのホスト (`:993`・`:995`・`:143`) の遅い名前解決で鳴っていた)。
    /// **T33.3 より前のレコードは 0** で読み戻る (= `dns_slow` はその標本では立たない)
    pub web_dns_misses: u64,
    pub web_dns_ms_sum: u64,
    /// その区間の、**前に一度でもつながった相手** (ホスト別の表のその鍵の行で `misses + bypass` が 1 以上) への
    /// 443・80 宛ての、名前解決に成功した (原因 `dns` 以外の) エラーの件数 (T41.1)。判定表 `T41` の接続のエラーの
    /// 行の分子。表に行が無い相手 (初めての相手と、満杯の表から追い出された相手) は数えない。原因別の内訳と
    /// 443・80 以外の分は `/status` の `known_peer_errors` と `/metrics` だけが持つ (予備が 3 項目しか無いので
    /// 1 項目だけ足した)。**T41.1 より前のレコードは 0** で読み戻る
    pub known_peer_web_errors: u64,
    /// その区間の `web_dns_misses` のうち、1 回の名前解決が 100 ms 以上かかった回数 (T44.8)。
    /// `dns_slow` の単発外れ値による誤検知を防ぐため、窓の中で 3 回以上あることを要求する。
    /// **T44.8 より前のレコードは 0** で読み戻る
    pub web_dns_slow_misses: u64,
}

#[path = "sample_keys.rs"]
mod sample_keys;
pub use sample_keys::{KEY_KINDS, KEYS};

impl Sample {
    /// 1 標本を配列 1 行として書く ([`KEYS`] の順)。
    pub(super) fn push_row(&self, out: &mut String) {
        let _ = write!(
            out,
            "[{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
            self.t,
            self.requests,
            self.bytes,
            self.active,
            self.active_max,
            self.hits,
            self.misses,
            self.stores,
            self.evictions,
            self.mem_used,
            self.mem_limit,
            self.disk_used,
            self.disk_limit,
            self.rss
        );
        self.connect.push_json(out);
        self.forward.push_json(out);
        let _ = write!(out, ",{},[", self.errors);
        for (i, c) in self.errors_by_cause.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let _ = write!(out, "{}", c);
        }
        let _ = write!(
            out,
            "],{},{},{},{},{},{},{},{}",
            self.dns_misses,
            self.dns_ms_sum,
            self.threads,
            self.threads_max,
            self.fds,
            self.fds_max,
            self.max_fds,
            self.evicted_idle
        );
        // **末尾に足すこと** (T15.0)。`connect` / `forward` と同じ 4 列の形
        self.wait.push_json(out);
        let _ = write!(
            out,
            ",{},{},{},{},{},{},{}",
            self.dns_warm,
            self.requests_delta,
            self.bytes_delta,
            self.active_peak,
            // T16.0 で末尾に足したもの
            self.dns_warm_max,
            self.dns_warm_sum,
            self.gauge_n
        );
        // T28.45 で末尾に足したもの (`connect` と同じ 4 列の形 + 1 列)
        self.excess.push_json(out);
        let _ = write!(out, ",{}", self.dns_fail_misses);
        // T29.12 で末尾に足したもの
        self.conn_excess.push_json(out);
        // T30.3 で末尾に足したもの
        let _ = write!(
            out,
            ",{},{}",
            self.other_port_attempts, self.other_port_errors
        );
        // T32.16 で末尾に足したもの
        let _ = write!(out, ",{}", self.dns_fail_ms_sum);
        // T33.3 で末尾に足したもの
        let _ = write!(out, ",{},{}", self.web_dns_misses, self.web_dns_ms_sum);
        // T41.1 で末尾に足したもの
        let _ = write!(out, ",{}", self.known_peer_web_errors);
        // T44.8 で末尾に足したもの
        let _ = write!(out, ",{}]", self.web_dns_slow_misses);
    }

    /// ゲージを畳むときの重み (= その行に畳んだ 5 秒の標本の数。T16.0)。
    /// 古いレコード (`gauge_n` が 0) は 1 本ぶんとして読む。
    fn gauge_weight(&self) -> u64 {
        self.gauge_n.max(1)
    }

    /// `dns_warm` の合計 (T16.0)。古いレコード (`gauge_n` が 0) は値そのものを 1 本ぶんの合計として読む。
    fn dns_warm_total(&self) -> u64 {
        if self.gauge_n == 0 {
            self.dns_warm
        } else {
            self.dns_warm_sum
        }
    }

    /// 窓の標本をひとつにまとめる: 累計は最後の値、ゲージは平均 (山は最大値)、
    /// 区間の値は足し合わせ、時刻は窓の先頭。
    ///
    /// **ゲージの平均は標本の数で重みを付けて四捨五入する** (T16.0)。前は `Σ / 行数` の
    /// 切り捨てで、5 秒 → 60 秒 → 1 時間 の 2 段で最大 2 近く下に偏っていた (1 時間の行は
    /// 60 秒の行をどれも同じ重みで平均していたので、途中で欠けた分も同じ重みだった)。
    /// `dns_warm` は合計 (`dns_warm_sum`) を持つので `round(Σ合計 / Σ標本数)` で**真の平均 ±0.5**。
    /// ほかの 8 つは 60 秒の行の平均が丸めてあるので、1 時間の行は最悪 ±1.0。
    #[cfg(test)]
    pub(super) fn downsample(window: &[Sample], t: u64) -> Sample {
        Self::downsample_iter(window.iter(), t).unwrap_or(Sample {
            t,
            ..Sample::default()
        })
    }

    /// イテレータから `Vec<Sample>` を確保せずに直接 1 パスで畳み込む (T45.66)。
    /// 要素が 0 件なら `None` を返す。
    pub(super) fn downsample_iter<'a>(
        iter: impl Iterator<Item = &'a Sample>,
        t: u64,
    ) -> Option<Sample> {
        let mut last: Option<&Sample> = None;
        let mut gauge_n: u64 = 0;
        let mut active_sum: u128 = 0;
        let mut mem_used_sum: u128 = 0;
        let mut mem_limit_sum: u128 = 0;
        let mut disk_used_sum: u128 = 0;
        let mut disk_limit_sum: u128 = 0;
        let mut rss_sum: u128 = 0;
        let mut threads_sum: u128 = 0;
        let mut fds_sum: u128 = 0;
        let mut dns_warm_sum: u64 = 0;
        let mut errors: u64 = 0;
        let mut dns_misses: u64 = 0;
        let mut dns_ms_sum: u64 = 0;
        let mut active_max: u64 = 0;
        let mut threads_max: u64 = 0;
        let mut fds_max: u64 = 0;
        let mut requests_delta: u64 = 0;
        let mut bytes_delta: u64 = 0;
        let mut active_peak: u64 = 0;
        let mut dns_warm_max: u64 = 0;
        let mut dns_fail_misses: u64 = 0;
        let mut other_port_attempts: u64 = 0;
        let mut other_port_errors: u64 = 0;
        let mut dns_fail_ms_sum: u64 = 0;
        let mut web_dns_misses: u64 = 0;
        let mut web_dns_ms_sum: u64 = 0;
        let mut known_peer_web_errors: u64 = 0;
        let mut web_dns_slow_misses: u64 = 0;
        let mut folded = Folded::default();

        for s in iter {
            last = Some(s);
            let w = s.gauge_weight();
            let w128 = w as u128;
            gauge_n += w;
            active_sum += s.active as u128 * w128;
            mem_used_sum += s.mem_used as u128 * w128;
            mem_limit_sum += s.mem_limit as u128 * w128;
            disk_used_sum += s.disk_used as u128 * w128;
            disk_limit_sum += s.disk_limit as u128 * w128;
            rss_sum += s.rss as u128 * w128;
            threads_sum += s.threads as u128 * w128;
            fds_sum += s.fds as u128 * w128;
            dns_warm_sum += s.dns_warm_total();
            errors += s.errors;
            dns_misses += s.dns_misses;
            dns_ms_sum += s.dns_ms_sum;
            active_max = active_max.max(s.active_max);
            threads_max = threads_max.max(s.threads_max);
            fds_max = fds_max.max(s.fds_max);
            requests_delta += s.requests_delta;
            bytes_delta += s.bytes_delta;
            active_peak = active_peak.max(s.active_peak);
            dns_warm_max = dns_warm_max.max(s.dns_warm_max.max(s.dns_warm));
            dns_fail_misses += s.dns_fail_misses;
            other_port_attempts += s.other_port_attempts;
            other_port_errors += s.other_port_errors;
            dns_fail_ms_sum += s.dns_fail_ms_sum;
            web_dns_misses += s.web_dns_misses;
            web_dns_ms_sum += s.web_dns_ms_sum;
            known_peer_web_errors += s.known_peer_web_errors;
            web_dns_slow_misses += s.web_dns_slow_misses;
            folded.push(s);
        }

        let last = last?;
        let n = gauge_n.max(1) as u128;
        let round = |total: u128| ((total + n / 2) / n) as u64;
        Some(Sample {
            t,
            requests: last.requests,
            bytes: last.bytes,
            active: round(active_sum) as usize,
            hits: last.hits,
            misses: last.misses,
            stores: last.stores,
            evictions: last.evictions,
            mem_used: round(mem_used_sum),
            mem_limit: round(mem_limit_sum),
            disk_used: round(disk_used_sum),
            disk_limit: round(disk_limit_sum),
            rss: round(rss_sum),
            connect: folded.connect,
            forward: folded.forward,
            errors,
            errors_by_cause: folded.errors_by_cause,
            dns_misses,
            dns_ms_sum,
            threads: round(threads_sum),
            fds: round(fds_sum),
            // 上限は `gauge` だが**窓の最後の値** (`RLIMIT_NOFILE` はほぼ定数。
            // [`KEY_KINDS`] の `gauge` の行に但し書きがある)
            max_fds: last.max_fds,
            active_max,
            threads_max,
            fds_max,
            // 累計カウンタなので窓の最後の値 (`requests` と同じ。ブラウザ側で差分を取る)
            evicted_idle: last.evicted_idle,
            wait: folded.wait,
            // warm な名前の**件数のゲージ**。平均で畳むのは、受け入れ基準の
            // 「`refreshes/h ÷ その時間の平均 warm`」がそのまま読めるようにするため。
            // T16.0 から平均は合計 ÷ 標本数 (行ごとの丸めを重ねない)
            dns_warm: round(dns_warm_sum as u128),
            // 区間の値なので足し合わせ (通算の `requests` / `bytes` とは畳み方が違う)
            requests_delta,
            bytes_delta,
            // 山なので最大 (平均に畳むと消える。`active_max` と同じ扱い)
            active_peak,
            // T16.0。古いレコードは `dns_warm_max` が 0 なので、平均の値を下限にする
            dns_warm_max,
            dns_warm_sum,
            gauge_n,
            excess: folded.excess,
            dns_fail_misses,
            conn_excess: folded.conn_excess,
            other_port_attempts,
            other_port_errors,
            dns_fail_ms_sum,
            web_dns_misses,
            web_dns_ms_sum,
            known_peer_web_errors,
            web_dns_slow_misses,
        })
    }
}

/// 粗い解像度へ畳むときの、区間の値の足し合わせ (T34.28 で [`Sample::downsample_iter`] から割った「畳む段」)。
#[derive(Default)]
struct Folded {
    connect: Window,
    forward: Window,
    wait: Window,
    excess: Window,
    conn_excess: Window,
    errors_by_cause: [u64; crate::metrics::ERR_CAUSES],
}

impl Folded {
    fn push(&mut self, s: &Sample) {
        self.connect.merge(&s.connect);
        self.forward.merge(&s.forward);
        self.wait.merge(&s.wait);
        self.excess.merge(&s.excess);
        self.conn_excess.merge(&s.conn_excess);
        for (a, b) in self
            .errors_by_cause
            .iter_mut()
            .zip(s.errors_by_cause.iter())
        {
            *a = a.saturating_add(*b);
        }
    }
}

#[cfg(test)]
mod t49_tests {
    use super::*;

    #[test]
    fn t49_9_20_folded_push_saturates_error_counts() {
        let mut f = Folded::default();
        let mut s1 = Sample::default();
        let mut s2 = Sample::default();
        s1.errors_by_cause[0] = u64::MAX - 1;
        s2.errors_by_cause[0] = 10;
        f.push(&s1);
        f.push(&s2);
        assert_eq!(f.errors_by_cause[0], u64::MAX);
    }
}
