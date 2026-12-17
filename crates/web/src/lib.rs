//! ブラウザで開くページの HTML (`/dashboard` `/inspect` `/probe.html`)。
//!
//! 中身は `src/*.html` を `build.rs` で空白・空行・コメント・不要な改行を削って `$OUT_DIR` へ
//! 書き出したもの (T44.9 / T46.65) を `include_str!` した const 3 つだけ。**ここに論理は置かない**
//! (T15.12 段 1: 163 KB の文字列定数を `proxy-endpoints` の rustc から外に出すため。
//! 逆依存はこのクレートを読む `proxy-endpoints` だけ)。
//!
//! 層ごとにクレートを分けてあるのは、`rustc` がクレート単位で全部を一度に抱えるため
//! (動作環境のメモリ上限は 120 MB)。**外部クレートは 1 つも使っていない。**

/// コントロールパネル (`/dashboard`)。
pub const DASHBOARD_HTML: &str = include_str!(concat!(env!("OUT_DIR"), "/dashboard.html"));

/// 「調査」ページ (T14.8)。`/dashboard` が「いま」を見る画面なのに対して、
/// **起きたことを時間軸で読む**ための別のページ (個票を描く)。
/// `--lite` でも 200 で返す (記録が無ければページの中で「記録していません」と出る)。
pub const INSPECT_HTML: &str = include_str!(concat!(env!("OUT_DIR"), "/inspect.html"));

/// 「端末から測る」ページ (T14.33)。プロキシ側の計測は「プロキシに届いてから」しか
/// 見えないので、**利用者のブラウザから** `/status` の往復と、プロキシ経由で小さな URL を
/// 取る時間を測り、`/clients` の自分の行 (T14.7) と `rtt_ms` (T14.5) に並べる。
/// 測った値はサーバーへ送らない (端末の中だけ)。`--lite` でも 200 で返す
/// (接続元を記録していないことはページの中で伝える)。
pub const PROBE_HTML: &str = include_str!(concat!(env!("OUT_DIR"), "/probe.html"));

/// T46.65: 埋め込み後 `dashboard.html` の上限 (76 KiB = 77,824 B)。
const DASHBOARD_EMBEDDED_MAX: usize = 76 * 1024;
const _: () = assert!(DASHBOARD_HTML.len() <= DASHBOARD_EMBEDDED_MAX);

#[cfg(test)]
mod tests {
    use super::*;

    /// T46.65: 生ファイル (88 KiB) と埋め込み後 (76 KiB) のサイズ上限。
    const DASHBOARD_RAW_MAX: usize = 88 * 1024;

    #[test]
    fn embedded_html_is_stripped_and_valid() {
        let cases = [
            (
                "dashboard.html",
                DASHBOARD_HTML,
                include_str!("dashboard.html"),
            ),
            ("inspect.html", INSPECT_HTML, include_str!("inspect.html")),
            ("probe.html", PROBE_HTML, include_str!("probe.html")),
        ];
        for (name, stripped, raw) in cases {
            assert!(
                stripped.len() < raw.len(),
                "{name} was not shrunk: {} >= {}",
                stripped.len(),
                raw.len()
            );
            assert!(stripped.contains("<script>"), "{name} missing <script>");
            assert!(stripped.contains("</script>"), "{name} missing </script>");
            for (idx, line) in stripped.lines().enumerate() {
                assert!(!line.is_empty(), "{name}:{} is blank", idx + 1);
                assert!(
                    !line.starts_with(' ') && !line.starts_with('\t'),
                    "{name}:{} has leading indentation",
                    idx + 1
                );
                assert!(
                    !line.starts_with("//"),
                    "{name}:{} is a full-line comment",
                    idx + 1
                );
            }
        }
    }

    #[test]
    fn dashboard_size_within_budget() {
        let raw = include_str!("dashboard.html");
        assert!(
            raw.len() <= DASHBOARD_RAW_MAX,
            "raw dashboard.html exceeded 88 KiB: {} > {}",
            raw.len(),
            DASHBOARD_RAW_MAX
        );
        assert!(
            DASHBOARD_HTML.len() <= DASHBOARD_EMBEDDED_MAX,
            "embedded dashboard.html exceeded 76 KiB: {} > {}",
            DASHBOARD_HTML.len(),
            DASHBOARD_EMBEDDED_MAX
        );
    }

    /// T45.70 / T46.67: `dashboard.html` と `inspect.html` が非表示タブでのポーリング停止
    /// (`document.hidden` / `visibilitychange`)、多重発火防止 (`inFlight`)、
    /// および手動操作時の 1 回再実行予約 (`pending`) を備えていること。
    #[test]
    fn pollers_guard_hidden_tabs_and_in_flight_requests() {
        for (name, html) in [
            ("dashboard.html", DASHBOARD_HTML),
            ("inspect.html", INSPECT_HTML),
        ] {
            assert!(
                html.contains("function makePoller("),
                "{name} missing makePoller"
            );
            assert!(html.contains("inFlight"), "{name} missing inFlight guard");
            assert!(
                html.contains("pending"),
                "{name} missing pending re-run guard"
            );
            assert!(
                html.contains("document.hidden"),
                "{name} missing document.hidden check"
            );
            assert!(
                html.contains("visibilitychange"),
                "{name} missing visibilitychange listener"
            );
        }
    }

    /// T46.66 / T46.68: `probe.html` の AbortController タイムアウトと
    /// `dashboard.html` の `pollBad` `/hosts` 化・タブ復帰時平準化を備えていること。
    #[test]
    fn probe_timeout_and_dashboard_hosts_stagger() {
        assert!(
            PROBE_HTML.contains("AbortController"),
            "probe.html missing AbortController timeout"
        );
        assert!(
            PROBE_HTML.contains(".catch("),
            "probe.html missing .catch() handler"
        );
        assert!(
            DASHBOARD_HTML.contains("/hosts?sort="),
            "dashboard.html pollBad missing /hosts?sort= endpoint"
        );
        assert!(
            DASHBOARD_HTML.contains("clearResume"),
            "dashboard.html missing staggered tab-resume timer management"
        );
    }
}
