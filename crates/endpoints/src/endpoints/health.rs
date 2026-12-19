//! `/healthz` — **本当の健康診断** (T14.12)。
//!
//! 以前は `/status` の写し (同じ 20 KB の JSON、いつでも 200) だったので、
//! Pterodactyl やモニタが「生きているか」を 200 / 503 で判断できなかった。
//!
//! 7 つ調べて、**`fatal` な検査**が 1 つでも偽なら **503** を返す。読めないもの
//! (Linux 以外、`/proc/net` の無いコンテナ、状態ファイル無し、まだ名前解決をしていない、
//! **起動から 5 分に満たない** CPU の絞り) は `null` で、**検査に入れない**
//! (分からないことを理由に落とさない)。
//!
//! **`fatal` でない検査** (T15.0 の `cpu`) は本文の `ok` を偽にするが、状態は 200 の
//! まま。CPU の絞りは「遅いが動いている」状態で、パネルが 503 で再起動をかける作りだと
//! **再起動の輪に入る**ため (503 にするかは利用者が決める)。JSON では `"fatal":false` の
//! ときだけその鍵が出る (**無い = `fatal`**。既存の検査の形は 1 バイトも変わらない)。
//!
//! 応答は `/status` と別の**軽い JSON** (1 KiB 弱)。監視が 5 秒ごとに叩いても、
//! 読むのは `/proc/self/fd` を 1 回と、5 秒の標本が残したメモリ上の窓だけ。

use std::fmt::Write as _;
use std::sync::atomic::Ordering;

use super::Endpoint;
use crate::kernel;
use crate::metrics::SCHEMA_HEAD;

/// 記述子がこの割合を超えたら偽 (`fds` < `max_fds` の 90%)。
const FD_HEADROOM_NUM: u64 = 9;
const FD_HEADROOM_DEN: u64 = 10;

/// 名前解決の最後のミスがこれ以上かかっていたらリゾルバが死んでいるとみなす (ms)。
const RESOLVER_SLOW_MS: u64 = 2_000;

/// 検査の詳細をヒープ確保なしで `body` へ直接書くための表現 (T46.63)。
#[derive(Clone, Copy, Debug)]
enum Detail {
    Empty,
    Port(u16),
    Fds(u64, u64),
    Conns(u64, u64),
    U64(&'static str, u64),
    Cpu(u64, u64, f64),
    #[cfg(test)]
    Raw(&'static str),
}

impl Detail {
    fn is_empty(self) -> bool {
        matches!(self, Detail::Empty)
    }

    fn push_into(self, body: &mut String) {
        match self {
            Detail::Empty => {}
            Detail::Port(port) => {
                let _ = write!(body, "\"port\":{}", port);
            }
            Detail::Fds(open, max) => {
                let _ = write!(body, "\"open\":{},\"max\":{}", open, max);
            }
            Detail::Conns(active, max) => {
                let _ = write!(body, "\"active\":{},\"max\":{}", active, max);
            }
            Detail::U64(k, v) => {
                let _ = write!(body, "\"{}\":{}", k, v);
            }
            Detail::Cpu(throttled, periods, pct) => {
                let _ = write!(
                    body,
                    "\"throttled_5m\":{},\"periods_5m\":{},\"percent\":{:.0}",
                    throttled, periods, pct
                );
            }
            #[cfg(test)]
            Detail::Raw(s) => body.push_str(s),
        }
    }

    #[cfg(test)]
    fn render(self) -> String {
        let mut s = String::new();
        self.push_into(&mut s);
        s
    }
}

/// 1 つの検査。`None` = この環境では調べられない (`null` を出して `ok` に入れない)。
struct Check {
    name: &'static str,
    ok: Option<bool>,
    /// `"key":value` の並び (`ok` の隣に出す数字)
    detail: Detail,
    /// この検査が偽のとき **503 にするか** (T15.0)。
    /// `false` の検査は本文の `ok` だけを偽にして、状態は 200 のまま
    fatal: bool,
}

impl Check {
    fn new(name: &'static str, ok: bool, detail: Detail) -> Check {
        Check {
            name,
            ok: Some(ok),
            detail,
            fatal: true,
        }
    }

    /// 偽でも 503 にしない検査 (T15.0)。
    fn soft(name: &'static str, ok: bool, detail: Detail) -> Check {
        Check {
            fatal: false,
            ..Check::new(name, ok, detail)
        }
    }

    fn skipped(name: &'static str) -> Check {
        Check {
            name,
            ok: None,
            detail: Detail::Empty,
            fatal: true,
        }
    }
}

/// 検査の一覧から `(本文の ok, 200 で出すか)` を決める (T15.0)。
///
/// **本文の `ok` は全部込み、状態は `fatal` な検査だけ**。`None` (この環境では
/// 調べられない) はどちらにも入れない — 分からないことを理由に落とさない。
/// 2 行の取り違え (soft な検査で 503) は口の振舞いを変えてしまうので、
/// ここだけ切り出して単体テストで縛ってある。
fn verdict(checks: &[Check]) -> (bool, bool) {
    let ok = checks.iter().all(|c| c.ok != Some(false));
    let serving = checks.iter().all(|c| !c.fatal || c.ok != Some(false));
    (ok, serving)
}

/// `"checks"` の中身を書く (`{` と `}` は呼ぶ側)。
///
/// `"fatal":false` は **soft な検査のときだけ**出す (**無い = `fatal`**。
/// 既存の検査の形を 1 バイトも変えないため。T15.0)。
fn write_checks(body: &mut String, checks: &[Check]) {
    for (i, c) in checks.iter().enumerate() {
        if i > 0 {
            body.push(',');
        }
        let _ = write!(body, "\"{}\":", c.name);
        match c.ok {
            Some(v) => {
                let _ = write!(body, "{{\"ok\":{}", v);
                if !c.fatal {
                    body.push_str(",\"fatal\":false");
                }
                if !c.detail.is_empty() {
                    body.push(',');
                    c.detail.push_into(body);
                }
                body.push('}');
            }
            // 調べられないものは `null` (Linux 以外、状態ファイル無し、ミスがまだ無い)
            None => body.push_str("null"),
        }
    }
}

/// `/healthz` の検査に入る測り (T34.83)。読むのは [`read`] だけで、判定 ([`checks_for`])
/// はこの値だけから決まる。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Readings {
    /// 自分の待ち受けポート
    port: u16,
    /// 開いている接続の数 (**自分 = いまの `/healthz` の接続を除く**)
    others: u64,
    /// 接続数の上限 (`0` = 無制限)
    max_conns: u64,
    /// 開いている記述子と上限 (`/proc/self/fd` が読めなければ `(0, 0)`)
    fds: u64,
    max_fds: u64,
    /// カーネルと状態ファイルの 5 分の窓
    kernel: kernel::Health,
}

/// いまの値を読む (`/proc/self/fd` を 1 回と、5 秒の標本が残したメモリ上の窓)。
fn read(ep: &Endpoint<'_>) -> Readings {
    let conc = (ep.concurrency)();
    let active = ep.metrics.active_connections.load(Ordering::Relaxed);
    // `/proc/self/fd` はここで 1 回だけ数える (`/status` も同じことをしている)
    let (fds, max_fds) = crate::sysinfo::process_fds().unwrap_or((0, 0));
    Readings {
        port: ep.port,
        // **自分 (いまの `/healthz` の接続) を除く**。上限に当たっている最中でも、
        // この接続は T13.2 の「上限 + 4 本」の枠で届いているので、そのまま比べると
        // 上限に当たっていなくても偽になる
        others: active.saturating_sub(1) as u64,
        max_conns: conc.max_conns as u64,
        fds,
        max_fds,
        kernel: kernel::health(),
    }
}

/// 測りから 7 つの検査を決める (I/O の無い純粋な関数。閾はここだけにある。T34.83)。
fn checks_for(r: &Readings) -> [Check; 7] {
    [
        // この応答が届いている = 待ち受けは生きていて accept できている
        Check::new("listening", true, Detail::Port(r.port)),
        match r.max_fds {
            0 => Check::skipped("fds"),
            max => Check::new(
                "fds",
                r.fds * FD_HEADROOM_DEN < max * FD_HEADROOM_NUM,
                Detail::Fds(r.fds, max),
            ),
        },
        match r.max_conns {
            // 0 = 無制限 (上限が無いので当たりようがない)
            0 => Check::new("connections", true, Detail::Conns(r.others, 0)),
            max => Check::new("connections", r.others < max, Detail::Conns(r.others, max)),
        },
        match r.kernel.state_file_errors_5m {
            None => Check::skipped("state_file"),
            Some(n) => Check::new("state_file", n == 0, Detail::U64("write_errors_5m", n)),
        },
        match r.kernel.listen_overflows_5m {
            None => Check::skipped("listen_overflows"),
            Some(n) => Check::new("listen_overflows", n == 0, Detail::U64("delta_5m", n)),
        },
        match r.kernel.dns_miss_ms {
            None => Check::skipped("resolver"),
            Some(ms) => Check::new(
                "resolver",
                ms < RESOLVER_SLOW_MS,
                Detail::U64("last_miss_ms", ms),
            ),
        },
        // CPU の絞り (T15.0)。**`fatal` ではない**ので 503 にはしない。
        // 27 時間絞られ続けていたのに、この口にも異常の規則にも CPU が無かった
        match (r.kernel.cpu_throttled_ratio(), r.kernel.cpu_throttled_5m) {
            // **窓が 5 分ぶん溜まってから**だけ答える (異常の規則と同じ物差し。
            // `cpu_throttled_5m` は「いちばん新しい標本から 300 秒ぶん」を足すだけなので、
            // 起動 10 秒後 (標本 2 本) でもその 5 秒の割合で `ok:false` を出してしまう)
            (Some(ratio), Some((throttled, periods)))
                if r.kernel
                    .sampled_secs
                    .is_some_and(crate::anomaly::cpu_window_is_full) =>
            {
                Check::soft(
                    "cpu",
                    ratio < crate::anomaly::CPU_THROTTLED,
                    Detail::Cpu(throttled, periods, ratio * 100.0),
                )
            }
            // cgroup v1 / Linux 以外 / 履歴スレッドが動いていない / まだ 1 期間も過ぎていない /
            // 起動から 5 分に満たない
            _ => Check::skipped("cpu"),
        },
    ]
}

/// `/healthz` の本体。**`fatal` な検査**が偽なら 503 (本文の `ok` は全部込み)。
pub(super) fn healthz(ep: &Endpoint<'_>) -> (u16, &'static str, String) {
    let checks = checks_for(&read(ep));
    let (ok, serving) = verdict(&checks);
    let mut body = String::with_capacity(512);
    // 応答の形の版は**いちばん先頭の鍵** (T14.49)。`ok` は今までどおりその次
    body.push_str(SCHEMA_HEAD);
    let _ = write!(body, "\"ok\":{},\"checks\":{{", ok);
    write_checks(&mut body, &checks);
    let _ = write!(
        body,
        "}},\"uptime_secs\":{},\"version\":\"{}\"}}",
        ep.metrics.start_time.elapsed().as_secs(),
        crate::json::escape(ep.version)
    );
    (if serving { 200 } else { 503 }, "application/json", body)
}

#[cfg(test)]
#[path = "health_tests.rs"]
mod tests;
