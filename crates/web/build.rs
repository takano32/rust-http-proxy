//! 埋め込み HTML をビルド時に整形して `$OUT_DIR` へ書き出す (T44.9)。
//!
//! ソース側 (`src/*.html`) は読みやすさと注釈をそのまま保ち、バイナリへ埋め込む
//! 文字列からだけ行頭の空白・空行・行全体が `//` のコメントを削る。
//! 行途中の `//` (`http://` 等) は触らない。外部クレートは使わない。

use std::env;
use std::fs;
use std::path::Path;

const HTML_FILES: [&str; 3] = ["dashboard.html", "inspect.html", "probe.html"];

fn strip_html(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    for line in src.lines() {
        let trimmed = line.trim_start_matches([' ', '\t']);
        if trimmed.is_empty() || trimmed.starts_with("//") {
            continue;
        }
        out.push_str(trimmed);
        out.push('\n');
    }
    out
}

fn main() {
    let out_dir = env::var("OUT_DIR").expect("OUT_DIR must be set by Cargo");
    let out_dir = Path::new(&out_dir);
    for name in HTML_FILES {
        let src_rel = format!("src/{name}");
        println!("cargo:rerun-if-changed={src_rel}");
        let raw = fs::read_to_string(&src_rel)
            .unwrap_or_else(|e| panic!("failed to read {src_rel}: {e}"));
        let stripped = strip_html(&raw);
        let dst = out_dir.join(name);
        fs::write(&dst, stripped)
            .unwrap_or_else(|e| panic!("failed to write {}: {e}", dst.display()));
    }
}
