//! `ConnSlot` の閉じた個票生成・転送速度更新・`/connections` JSON 出力 (T46.61・T46.72)。

use super::*;

impl ConnSlot {
    /// 預かり所に入った (原子 2 回。**預ける瞬間だけ**で、要求ごとには触らない)。
    pub fn on_park(&self) {
        self.parks.fetch_add(1, Ordering::Relaxed);
        self.parked_at.store(
            self.started.elapsed().as_millis().min(u64::MAX as u128) as u64,
            Ordering::Relaxed,
        );
    }

    /// 預かり所から出た (起こされた / 期限切れ / 追い出された)。預かっていた時間を足す。
    pub fn on_unpark(&self) {
        let at = self.parked_at.swap(NOT_PARKED, Ordering::Relaxed);
        if at == NOT_PARKED {
            return;
        }
        let now = self.started.elapsed().as_millis().min(u64::MAX as u128) as u64;
        self.parked_ms
            .fetch_add(now.saturating_sub(at), Ordering::Relaxed);
    }

    /// 預かり所にいた合計 ms (**中継の時間を出すために引く**。T14.25)。
    ///
    /// 読むのはトンネルの終わり (`tunnel::report`) の 1 回だけ。原子の読み 2 回で、
    /// まだ預けられたままなら最後の 1 区間もここで足す ([`ConnSlot::closed_entry`]
    /// と同じ数え方。預かり所は落とす前に必ず `on_unpark` を通るので、普通は通らない)。
    pub fn parked_ms(&self) -> u64 {
        let ms = self.parked_ms.load(Ordering::Relaxed);
        let at = self.parked_at.load(Ordering::Relaxed);
        if at == NOT_PARKED {
            return ms;
        }
        let now = self.started.elapsed().as_millis().min(u64::MAX as u128) as u64;
        ms.saturating_add(now.saturating_sub(at))
    }

    /// 閉じた接続の個票を 1 件作る (`ConnTable` から外すときに 1 回だけ)。
    ///
    /// **自分宛て (`/status` `/dashboard` …) だけで終わった接続は `None`**: 宛先を 1 つも
    /// 選ばず要求も 1 本も代理していない接続で、監視が 5 秒おきに引くとリングが
    /// それだけで埋まってしまう (2,000 件 = 2.8 時間ぶん)。数は `/status` にあるので、
    /// 個票としては残さない。
    pub fn closed_entry(&self, now: Instant) -> Option<RecentEntry> {
        self.closed_entry_at(now, crate::cache::now_epoch())
    }

    /// [`ConnSlot::closed_entry`] の本体 (T34.48)。`epoch` は閉じた時刻 (epoch 秒) で、
    /// 開いた時刻は `epoch − 寿命` で出す (時計を中で読まないので、試験が時刻を縛れる)。
    #[inline]
    pub(crate) fn closed_entry_at(&self, now: Instant, epoch: u64) -> Option<RecentEntry> {
        let target = clip(&self.target.locked(), MAX_RECENT_TARGET);
        let requests = self.requests.load(Ordering::Relaxed);
        if target.is_empty() && requests == 0 {
            return None;
        }
        let age = now.saturating_duration_since(self.started);
        // 預けられたまま閉じた接続は、最後の 1 区間もここで足す (`on_unpark` を通らない)
        let mut parked_ms = self.parked_ms.load(Ordering::Relaxed);
        let at = self.parked_at.load(Ordering::Relaxed);
        if at != NOT_PARKED {
            parked_ms = parked_ms
                .saturating_add((age.as_millis().min(u64::MAX as u128) as u64).saturating_sub(at));
        }
        let mut stage_ms = [0u64; STAGES];
        for (out, cell) in stage_ms.iter_mut().zip(self.stage_ms.iter()) {
            *out = cell.load(Ordering::Relaxed) as u64;
        }
        // 覗いた SNI (T14.38)。空 (覗いていない / 読めなかった) なら個票では `null`
        let sni = {
            let s = self.sni.locked();
            (!s.is_empty()).then(|| s.as_str().into())
        };
        Some(RecentEntry {
            id: self.id,
            // 開いた時刻は「いま − 寿命」で出す (接続を受けるときに時計を読まない)
            at: epoch.saturating_sub(age.as_secs()),
            client: self.client.clone(),
            target,
            connect: self.is_connect(),
            secs: age.as_secs().min(MAX_SECS),
            requests,
            up: self.up.load(Ordering::Relaxed),
            down: self.down.load(Ordering::Relaxed),
            reason: CloseReason::from_code(self.close.load(Ordering::Relaxed)),
            status: self.status.load(Ordering::Relaxed),
            parked_secs: (parked_ms / 1000).min(MAX_SECS),
            parks: self.parks.load(Ordering::Relaxed),
            stage_ms,
            rtt_us: [
                self.rtt_us[CLIENT_SIDE].load(Ordering::Relaxed),
                self.rtt_us[ORIGIN_SIDE].load(Ordering::Relaxed),
            ],
            retrans: [
                self.retrans[CLIENT_SIDE].load(Ordering::Relaxed),
                self.retrans[ORIGIN_SIDE].load(Ordering::Relaxed),
            ],
            sni,
            syn_retrans: self.syn_retrans.load(Ordering::Relaxed),
            // 中継の詰まりの向き (T14.42)。トンネルでなければ両方 0
            stall_ms: [
                self.stall_ms[CLIENT_SIDE].load(Ordering::Relaxed),
                self.stall_ms[ORIGIN_SIDE].load(Ordering::Relaxed),
            ],
            // 空回りの証拠 (T15.0)。トンネルでなければ 0
            spins: self.spins.load(Ordering::Relaxed),
            // 半閉じの向きと、そこから閉じる (= いま) までの ms。半閉じしていなければ `None`
            // (`Idle::first_eof` と同じ値になるので、T14.25 の分布と突き合わせられる)
            half_closed: self.half_closed_at().map(|(side, at)| {
                (
                    side,
                    (age.as_millis().min(u64::MAX as u128) as u64)
                        .saturating_sub(at)
                        .min(MAX_MS),
                )
            }),
        })
    }

    pub fn is_connect(&self) -> bool {
        self.connect.load(Ordering::Relaxed)
    }

    pub fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }

    /// 直近の周期の転送速度 (バイト/秒)。**history スレッドが書いた最後の値**を読むだけ。
    pub fn rate_bps(&self) -> u64 {
        self.rate_bps.load(Ordering::Relaxed)
    }

    /// 直近の周期に空回りした回数 (T15.0)。[`ConnSlot::rate_bps`] と同じで、
    /// **history スレッドが書いた最後の値**を読むだけ。
    pub fn spins_delta(&self) -> u64 {
        self.spins_delta.load(Ordering::Relaxed)
    }

    /// 半閉じの向きの名前 (まだなら `None`。T15.0)。
    pub(crate) fn half_closed_side(&self) -> Option<&'static str> {
        self.half_closed_at().map(|(side, _)| SIDE_NAMES[side])
    }

    /// いまの `bytes` を控え、前に控えた値との差分 ÷ `ms` を [`ConnSlot::rate_bps`] に書く。
    ///
    /// **呼ぶのは history スレッドの周期だけ** ([`ConnTable::update_rates`](super::super::ConnTable::update_rates))。1 本あたり
    /// 原子の読み 1 回・入れ替え 1 回・書き 1 回で、接続の経路には 1 命令も増えない
    /// (`bytes` は中継が暇になるたびに置いている累計をそのまま使う)。
    /// `ms == 0` (起動直後の 1 回目) は控えるだけで速さを出さない — 割る幅が無いので、
    /// 「起動より前から居る接続の累計 ÷ 0」という嘘の値を出さないため。
    pub fn sweep_rate(&self, ms: u64) -> u64 {
        // 空回りの**この周期ぶん** (T15.0)。同じ原子 1 対で `bytes` と同じ流儀
        let spins_now = self.spins.load(Ordering::Relaxed);
        let spins_prev = self.spins_prev.swap(spins_now, Ordering::Relaxed);
        self.spins_delta
            .store(spins_now.saturating_sub(spins_prev), Ordering::Relaxed);
        let now = self.bytes.load(Ordering::Relaxed);
        let prev = self.bytes_prev.swap(now, Ordering::Relaxed);
        // 1 バイトも動かなかった周期を足す (T15.0)。動いたら 0 に戻す。
        // **数えるのは history スレッドだけ**で、接続の経路には 1 命令も増えない
        if now == prev {
            self.idle_ms.fetch_add(ms, Ordering::Relaxed);
        } else {
            self.idle_ms.store(0, Ordering::Relaxed);
        }
        // `ms == 0` は `checked_div` が `None` = 速さ 0 (控えるだけ)
        let bps = now
            .saturating_sub(prev)
            .saturating_mul(1000)
            .checked_div(ms)
            .unwrap_or(0);
        self.rate_bps.store(bps, Ordering::Relaxed);
        bps
    }

    /// `/connections` の 1 要素。
    ///
    /// **T15.0 で足した 5 つ (`tid` / `spins` / `revents` / `half_closed` +
    /// `half_closed_secs` / `idle_secs`) は、既定のままの行では 1 バイトも出さない。**
    /// `/connections` は「256 KiB に 1,000 本入る」を守る口で、実測の余りは
    /// **1 行あたり 4.7 B しか無い** (1,000 本で 256,918 B / 予算 261,632 B) —
    /// `,"tid":0` の 8 B すら常には置けない。`/recent` の `ms` が 0 の段を出さないのと
    /// 同じ作法で、**無い = 既定値** と読む (`tid` 0 = 預かり中 / 不明、`spins` 0、
    /// 旗なし、半閉じなし、`idle_secs` 0 または http の行)。
    pub fn to_json(&self, now: Instant) -> String {
        let mut out = String::with_capacity(256);
        self.push_json(now, &mut out);
        out
    }

    /// `/connections` の 1 要素を直接 `out` へ書き込む (T46.61)。
    pub fn push_json(&self, now: Instant, out: &mut String) {
        use std::fmt::Write as _;
        let connect = self.is_connect();
        let age = now.saturating_duration_since(self.started);
        let _ = write!(
            out,
            "{{\"id\":{},\"client\":\"{}\",\"target\":\"{}\",\"kind\":\"{}\",\"state\":\"{}\",\"age_secs\":{},\"bytes\":{},\"fds\":{},\"rate_bps\":{}",
            self.id,
            crate::json::escape(&self.client),
            crate::json::escape(&self.target.locked()),
            if connect { "connect" } else { "http" },
            self.state().name(),
            age.as_secs(),
            self.bytes(),
            // トンネルはクライアントとオリジンの 2 本、keep-alive はクライアントの 1 本
            if connect { 2 } else { 1 },
            // 直近の周期の転送速度 (T14.39)。`bytes` が累計なのに対しこちらは「いま」
            self.rate_bps(),
        );
        // 受け持っているスレッド (T15.0)。`/profile` の `threads_top` と同じ番号
        let tid = self.tid.load(Ordering::Relaxed);
        if tid != 0 {
            let _ = write!(out, ",\"tid\":{}", tid);
        }
        // 起こされたのに進まなかった回数 (T15.0)
        let spins = self.spins.load(Ordering::Relaxed);
        if spins != 0 {
            let _ = write!(out, ",\"spins\":{}", spins);
        }
        // 前の周の `poll` が返した旗 (T15.0)
        let revents = self.revents.load(Ordering::Relaxed);
        if revents != 0 {
            let _ = write!(
                out,
                ",\"revents\":{{\"client\":\"{}\",\"origin\":\"{}\"}}",
                revents_names(revents, CLIENT_SIDE),
                revents_names(revents, ORIGIN_SIDE),
            );
        }
        // 半閉じの向きと、そこから経った秒 (T15.0)
        if let Some((side, at)) = self.half_closed_at() {
            let _ = write!(
                out,
                ",\"half_closed\":\"{}\",\"half_closed_secs\":{}",
                SIDE_NAMES[side],
                age.as_secs().saturating_sub(at / 1000),
            );
        }
        // 1 バイトも動いていない秒 (T15.0)。keep-alive の HTTP の `bytes` も
        // 要求を書き終えた回にしか動かない (T24.5) が、**この欄は CONNECT の行だけ**に
        // 出す — トンネルの「止まっている」とは意味が違う (要求が来ないだけの
        // keep-alive を「止まっている」と読ませたくない) ので、出さない = `null` と読む
        if connect {
            let idle_ms = self.idle_ms.load(Ordering::Relaxed);
            if idle_ms != 0 {
                let _ = write!(out, ",\"idle_secs\":{}", idle_ms / 1000);
            }
        }
        out.push('}');
    }
}
