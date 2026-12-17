//! 埋め込み HTML をビルド時に整形して `$OUT_DIR` へ書き出す (T44.9 / T46.65)。
//!
//! ソース側 (`src/*.html`) は読みやすさと注釈をそのまま保ち、バイナリへ埋め込む
//! 文字列からだけ行頭・行末の空白、空行、HTML/CSS コメント、行頭・行末の `//` コメント、
//! および HTML タグ間・CSS 行間の改行を削る。文字列リテラル内の `//` (`http://` 等) は触らない。
//! 外部クレートは使わない。

use std::env;
use std::fs;
use std::path::Path;

const HTML_FILES: [&str; 3] = ["dashboard.html", "inspect.html", "probe.html"];

fn strip_inline_js_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut in_backtick = false;
    let mut escaped = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if in_single || in_double || in_backtick {
            if b == b'\\' {
                escaped = true;
            } else if (in_single && b == b'\'')
                || (in_double && b == b'"')
                || (in_backtick && b == b'`')
            {
                in_single = false;
                in_double = false;
                in_backtick = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'\'' => in_single = true,
            b'"' => in_double = true,
            b'`' => in_backtick = true,
            b'/' if i + 1 < bytes.len()
                && bytes[i + 1] == b'/'
                && i > 0
                && matches!(bytes[i - 1], b' ' | b'\t') =>
            {
                return line[..i].trim_end_matches([' ', '\t']);
            }
            _ => {}
        }
        i += 1;
    }
    line
}

fn strip_block_comments(s: &str, open: &str, close: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find(open) {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + open.len()..];
        if let Some(end) = after_open.find(close) {
            rest = &after_open[end + close.len()..];
        } else {
            return out;
        }
    }
    out.push_str(rest);
    out
}

fn strip_html(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut in_script = false;
    let mut in_style = false;
    let mut style_buf = String::new();
    let mut prev_ended_tag = false;

    for raw_line in src.lines() {
        let trimmed = raw_line.trim_matches([' ', '\t']);
        if trimmed.is_empty() {
            continue;
        }

        if in_style {
            if trimmed == "</style>" {
                let cleaned = strip_block_comments(&style_buf, "/*", "*/");
                for css_line in cleaned.lines() {
                    let c = css_line.trim_matches([' ', '\t']);
                    if !c.is_empty() {
                        out.push_str(c);
                    }
                }
                out.push_str("</style>\n");
                style_buf.clear();
                in_style = false;
                prev_ended_tag = true;
                continue;
            }
            style_buf.push_str(trimmed);
            style_buf.push('\n');
            continue;
        }

        if in_script {
            if trimmed == "</script>" {
                out.push_str("</script>\n");
                in_script = false;
                prev_ended_tag = true;
                continue;
            }
            if trimmed.starts_with("//") {
                continue;
            }
            let code = strip_inline_js_comment(trimmed);
            if code.is_empty() {
                continue;
            }
            out.push_str(code);
            out.push('\n');
            prev_ended_tag = false;
            continue;
        }

        if trimmed == "<style>" {
            if prev_ended_tag && out.ends_with('\n') {
                out.pop();
            }
            out.push_str("<style>");
            in_style = true;
            prev_ended_tag = false;
            continue;
        }

        if trimmed == "<script>" {
            out.push_str("<script>\n");
            in_script = true;
            prev_ended_tag = false;
            continue;
        }

        if trimmed.starts_with("//") {
            continue;
        }
        let cleaned = strip_block_comments(trimmed, "<!--", "-->");
        let cleaned = cleaned.trim_matches([' ', '\t']);
        if cleaned.is_empty() {
            continue;
        }
        if prev_ended_tag && cleaned.starts_with('<') && out.ends_with('\n') {
            out.pop();
        }
        out.push_str(cleaned);
        out.push('\n');
        prev_ended_tag = cleaned.ends_with('>');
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
