//! First-error workspace-bounded source context extraction for failed verify/build logs.

use agyrs_core::budget::slice_safe_chars;
use agyrs_core::encoding::{RequestedEncoding, decode_text_buffer};
use agyrs_core::paths::{
    is_windows_drive_relative_path, is_windows_reserved_device_path, is_windows_unc_path,
    normalize_lexical, rel_posix_under, to_posix_path,
};
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::io::{BufRead, BufReader, Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const MAX_CONTEXT_FILE_BYTES: u64 = 2 * 1024 * 1024;
const CONTEXT_RADIUS_LINES: usize = 3;
const MAX_LINE_DISPLAY_CHARS: usize = 160;
const MAX_SCAN_LINES: usize = 400;

struct LocationPatterns {
    rust_arrow: Regex,
    python_file: Regex,
    ts_paren: Regex,
    colon_line: Regex,
}

fn patterns() -> &'static LocationPatterns {
    static PATS: OnceLock<LocationPatterns> = OnceLock::new();
    PATS.get_or_init(|| LocationPatterns {
        // Rust compiler: `  --> src/main.rs:42:5` or `  --> C:\My Repo\src\main.rs:42:5`
        rust_arrow: Regex::new(
            r"(?:-->|:::)\s+((?:[A-Za-z]:[\\/])?[^\r\n:]+?):(\d+)(?::\d+)?(?:\s|$)",
        )
        .expect("valid rust_arrow regex"),
        // Python traceback: `File "/path/to/app.py", line 42`
        python_file: Regex::new(r#"File "([^"]+)", line (\d+)"#).expect("valid python_file regex"),
        // TypeScript / MSVC: `src/app.ts(42,10): error TS...` or `main.cpp(42): fatal error C1083:`
        ts_paren: Regex::new(
            r#"(?:^|[\s(])((?:[A-Za-z]:[\\/])?[^\s()<>:"|?*]+?\.[A-Za-z0-9_]+)\((\d+)(?:,\d+)?\)"#,
        )
        .expect("valid ts_paren regex"),
        // Generic `file:///path/foo.ts:42:5`, `src/foo.rs:42:5`, `C:\a\b.rs:42:5`, `foo.go:42:`
        colon_line: Regex::new(
            r#"(?:^|[\s(\['"])((?:file:///)?(?:[A-Za-z]:[\\/])?[^\s()<>:"'|?*\[\]]+?\.[A-Za-z0-9_]+):(\d+)(?::\d+)?(?:$|[\s:)\],'"`])"#,
        )
        .expect("valid colon_line regex"),
    })
}

fn normalize_raw_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_matches(|c| matches!(c, '\'' | '"' | '`'));
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("node:")
        || trimmed.starts_with('<')
    {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix("file:///") {
        // On Windows `file:///D:/repo/a.ts` -> `D:/repo/a.ts`; on Unix preserve leading `/`.
        let is_win_drive = rest.as_bytes().get(1) == Some(&b':')
            && rest.as_bytes().first().is_some_and(u8::is_ascii_alphabetic);
        if is_win_drive {
            return Some(rest.to_string());
        }
        return Some(format!("/{rest}"));
    }
    Some(trimmed.to_string())
}

fn extract_line_candidates(line: &str) -> Vec<(String, usize)> {
    let bytes = line.as_bytes();
    let has_colon = bytes.contains(&b':');
    let has_paren = bytes.contains(&b'(');
    let has_quote = bytes.contains(&b'"');
    if !has_colon && !has_paren && !has_quote {
        return Vec::new();
    }
    let has_dot = bytes.contains(&b'.');
    let pats = patterns();
    let mut out = Vec::new();
    let mut push = |raw: &str, line_str: &str| {
        if let Some(norm) = normalize_raw_path(raw)
            && let Ok(line_no) = line_str.parse::<usize>()
            && line_no >= 1
        {
            out.push((norm, line_no));
        }
    };

    if has_colon
        && (line.contains("-->") || line.contains(":::"))
        && let Some(cap) = pats.rust_arrow.captures(line)
    {
        push(&cap[1], &cap[2]);
    }
    if has_quote
        && line.contains("File \"")
        && let Some(cap) = pats.python_file.captures(line)
    {
        push(&cap[1], &cap[2]);
    }
    if has_paren && has_dot {
        for cap in pats.ts_paren.captures_iter(line) {
            push(&cap[1], &cap[2]);
        }
    }
    if has_colon && has_dot {
        for cap in pats.colon_line.captures_iter(line) {
            push(&cap[1], &cap[2]);
        }
    }
    out
}

fn is_external_unc_rejected_lexically(raw_path: &str, cwd: &Path) -> bool {
    if !is_windows_unc_path(raw_path) {
        return false;
    }
    let cwd_str = cwd.to_string_lossy();
    let cwd_is_unc = is_windows_unc_path(&cwd_str)
        || cwd_str.starts_with(r"\\?\UNC\")
        || cwd_str.starts_with(r"\\?\unc\");
    if !cwd_is_unc {
        return true;
    }
    let norm_cand = normalize_lexical(Path::new(raw_path));
    let norm_cwd = normalize_lexical(cwd);
    !norm_cand.starts_with(&norm_cwd)
}

fn resolve_workspace_file(raw_path: &str, cwd: &Path, canon_cwd: &Path) -> Option<PathBuf> {
    if is_windows_reserved_device_path(raw_path)
        || is_windows_drive_relative_path(raw_path)
        || is_external_unc_rejected_lexically(raw_path, cwd)
    {
        return None;
    }
    let path = Path::new(raw_path);
    let candidate = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    };
    let meta = fs::metadata(&candidate).ok()?;
    if !meta.is_file() || meta.len() > MAX_CONTEXT_FILE_BYTES {
        return None;
    }
    let canon_file = fs::canonicalize(&candidate).ok()?;
    if !canon_file.starts_with(canon_cwd) {
        return None;
    }
    Some(canon_file)
}

fn read_text_file_bounded(path: &Path) -> Option<String> {
    let file = fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(MAX_CONTEXT_FILE_BYTES + 1)
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() as u64 > MAX_CONTEXT_FILE_BYTES {
        return None;
    }
    let has_utf16_bom = buf.starts_with(&[0xFF, 0xFE]) || buf.starts_with(&[0xFE, 0xFF]);
    let probe_len = buf.len().min(8_192);
    if !has_utf16_bom && buf[..probe_len].contains(&0) {
        return None;
    }
    let decoded = decode_text_buffer(
        &buf,
        &path.to_string_lossy(),
        RequestedEncoding::Auto,
        false,
    )
    .ok()?;
    Some(decoded.raw_content)
}

fn format_snippet_window(
    display_path: &str,
    target_line: usize,
    from: usize,
    window: &[String],
) -> String {
    let to = from + window.len() - 1;
    let width = to.to_string().len();
    let mut out = format!("Source context ({display_path}:{target_line}):");
    for (idx, line) in window.iter().enumerate() {
        let ln = from + idx;
        let marker = if ln == target_line { '>' } else { ' ' };
        let raw = line.trim_end_matches('\r');
        let _ = write!(out, "\n{marker} {ln:>width$} | ");
        if raw.chars().count() > MAX_LINE_DISPLAY_CHARS {
            out.push_str(slice_safe_chars(
                raw,
                MAX_LINE_DISPLAY_CHARS.saturating_sub(3),
            ));
            out.push_str("...");
        } else {
            out.push_str(raw);
        }
    }
    out
}

fn render_snippet(display_path: &str, content: &str, target_line: usize) -> Option<String> {
    let lines: Vec<&str> = content.split('\n').collect();
    let effective_len = if content.ends_with('\n') && lines.len() > 1 {
        lines.len() - 1
    } else {
        lines.len()
    };
    if target_line == 0 || target_line > effective_len {
        return None;
    }

    let from = target_line.saturating_sub(CONTEXT_RADIUS_LINES).max(1);
    let to = target_line
        .saturating_add(CONTEXT_RADIUS_LINES)
        .min(effective_len);
    let window: Vec<String> = lines[(from - 1)..to]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    Some(format_snippet_window(
        display_path,
        target_line,
        from,
        &window,
    ))
}

enum StreamSnippet {
    Snippet(String),
    OutOfRange,
    Unreadable,
}

/// Stream only up to `target_line + CONTEXT_RADIUS_LINES` for UTF-8 files, avoiding full-file
/// reads and full-buffer allocations when extracting a 7-line context window.
fn read_snippet_bounded(path: &Path, display_path: &str, target_line: usize) -> StreamSnippet {
    if target_line == 0 {
        return StreamSnippet::OutOfRange;
    }
    let mut file = match fs::File::open(path) {
        Ok(f) => f,
        Err(_) => return StreamSnippet::Unreadable,
    };
    let mut probe = [0u8; 8_192];
    let mut probe_len = 0usize;
    while probe_len < probe.len() {
        match file.read(&mut probe[probe_len..]) {
            Ok(0) => break,
            Ok(n) => probe_len += n,
            Err(_) => return StreamSnippet::Unreadable,
        }
    }
    let head = &probe[..probe_len];
    if head.starts_with(&[0xFF, 0xFE]) || head.starts_with(&[0xFE, 0xFF]) {
        return match read_text_file_bounded(path) {
            Some(content) => match render_snippet(display_path, &content, target_line) {
                Some(snippet) => StreamSnippet::Snippet(snippet),
                None => StreamSnippet::OutOfRange,
            },
            None => StreamSnippet::Unreadable,
        };
    }
    if head.contains(&0) {
        return StreamSnippet::Unreadable;
    }
    let skip_bom = usize::from(head.starts_with(&[0xEF, 0xBB, 0xBF]));
    if probe_len == skip_bom {
        return if target_line == 1 {
            StreamSnippet::Snippet(format_snippet_window(display_path, 1, 1, &[String::new()]))
        } else {
            StreamSnippet::OutOfRange
        };
    }

    let chained = Cursor::new(&head[skip_bom..])
        .chain(file.take((MAX_CONTEXT_FILE_BYTES + 1).saturating_sub(probe_len as u64)));
    let mut reader = BufReader::with_capacity(16 * 1024, chained);
    let from = target_line.saturating_sub(CONTEXT_RADIUS_LINES).max(1);
    let to = target_line.saturating_add(CONTEXT_RADIUS_LINES);
    let mut window: Vec<String> = Vec::with_capacity(to.saturating_sub(from) + 1);
    let mut line_buf: Vec<u8> = Vec::with_capacity(256);
    let mut bytes_seen: u64 = skip_bom as u64;
    let mut line_no = 0usize;

    while line_no < to {
        line_buf.clear();
        let n = match reader.read_until(b'\n', &mut line_buf) {
            Ok(n) => n,
            Err(_) => return StreamSnippet::Unreadable,
        };
        if n == 0 {
            break;
        }
        bytes_seen = bytes_seen.saturating_add(n as u64);
        if bytes_seen > MAX_CONTEXT_FILE_BYTES {
            return StreamSnippet::Unreadable;
        }
        line_no += 1;
        if line_no >= from {
            let trimmed = line_buf.strip_suffix(b"\n").unwrap_or(&line_buf);
            let trimmed = trimmed.strip_suffix(b"\r").unwrap_or(trimmed);
            window.push(String::from_utf8_lossy(trimmed).into_owned());
        }
    }

    if target_line > line_no || window.is_empty() {
        return StreamSnippet::OutOfRange;
    }
    StreamSnippet::Snippet(format_snippet_window(
        display_path,
        target_line,
        from,
        &window,
    ))
}

/// Extract a bounded `<= 7`-line source snippet around the first valid workspace-local
/// `file:line` diagnostic location found in `text`.
pub fn extract_first_error_source_context(text: &str, cwd: &Path) -> Option<String> {
    if text.trim().is_empty() || !cwd.is_dir() {
        return None;
    }
    let canon_cwd = fs::canonicalize(cwd).ok()?;
    let mut resolved_cache: HashMap<String, Option<PathBuf>> = HashMap::new();
    let mut unreadable_files: HashSet<PathBuf> = HashSet::new();
    for line in text.lines().take(MAX_SCAN_LINES) {
        for (raw_path, line_no) in extract_line_candidates(line) {
            let canon_file = match resolved_cache.get(&raw_path) {
                Some(Some(cached)) => cached.clone(),
                Some(None) => continue,
                None => {
                    let resolved = resolve_workspace_file(&raw_path, cwd, &canon_cwd);
                    resolved_cache.insert(raw_path.clone(), resolved.clone());
                    match resolved {
                        Some(p) => p,
                        None => continue,
                    }
                }
            };
            if unreadable_files.contains(&canon_file) {
                continue;
            }
            let display = rel_posix_under(&canon_cwd, &canon_file)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| to_posix_path(&raw_path));
            match read_snippet_bounded(&canon_file, &display, line_no) {
                StreamSnippet::Snippet(snippet) => return Some(snippet),
                StreamSnippet::OutOfRange => {}
                StreamSnippet::Unreadable => {
                    unreadable_files.insert(canon_file);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "agyrs-verify-ctx-{label}-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn extracts_workspace_bounded_context_across_languages_and_rejects_escapes() {
        let root = TempDir::new("langs");
        let work = root.path().join("repo");
        let outside = root.path().join("secret.rs");
        fs::create_dir_all(work.join("src")).expect("mkdir src");
        fs::write(&outside, "fn secret() {}\n").expect("write outside");

        let rs_file = work.join("src/lib.rs");
        fs::write(
            &rs_file,
            "fn l1() {}\nfn l2() {}\nfn l3() {}\nfn l4() { broken(); }\nfn l5() {}\nfn l6() {}\nfn l7() {}\n",
        )
        .expect("write lib.rs");

        // 1. Rust compiler arrow format.
        let rust_log = "error[E0425]: cannot find function `broken`\n --> src/lib.rs:4:11\n";
        let rust_ctx =
            extract_first_error_source_context(rust_log, &work).expect("rust source context");
        assert!(rust_ctx.contains("Source context (src/lib.rs:4):"));
        assert!(rust_ctx.contains("> 4 | fn l4() { broken(); }"));
        assert!(rust_ctx.contains("  1 | fn l1() {}"));
        assert!(rust_ctx.contains("  7 | fn l7() {}"));

        // 2. Python traceback format.
        let py_file = work.join("src/app.py");
        fs::write(&py_file, "x = 1\ny = 2\nraise ValueError('boom')\n").expect("write app.py");
        let py_log = format!(
            "Traceback (most recent call last):\n  File \"{}\", line 3, in <module>\nValueError: boom\n",
            py_file.display()
        );
        let py_ctx =
            extract_first_error_source_context(&py_log, &work).expect("python source context");
        assert!(py_ctx.contains("Source context (src/app.py:3):"));
        assert!(py_ctx.contains("> 3 | raise ValueError('boom')"));

        // 3. TypeScript `file(line,col)` format.
        let ts_file = work.join("src/index.ts");
        fs::write(&ts_file, "const a = 1;\nconst b: number = 'bad';\n").expect("write index.ts");
        let ts_log = "src/index.ts(2,7): error TS2322: Type 'string' is not assignable";
        let ts_ctx = extract_first_error_source_context(ts_log, &work).expect("ts source context");
        assert!(ts_ctx.contains("Source context (src/index.ts:2):"));
        assert!(ts_ctx.contains("> 2 | const b: number = 'bad';"));

        // 4. Rejects workspace escape (`../secret.rs` and absolute outside path) and URLs.
        let escape_log = format!(
            "error: see https://example.com/foo.rs:1:1\n --> ../secret.rs:1:1\n --> {}:1:1\n",
            outside.display()
        );
        assert!(
            extract_first_error_source_context(&escape_log, &work).is_none(),
            "outside-workspace files and URLs must be rejected"
        );

        // 5. Rejects binary files containing NUL bytes.
        let bin_file = work.join("src/data.bin");
        fs::write(&bin_file, b"\0\x01\x02hello\n").expect("write bin");
        assert!(
            extract_first_error_source_context("src/data.bin:1:1: err", &work).is_none(),
            "binary files must be skipped"
        );

        // 6. External UNC path is rejected lexically without SMB metadata calls on Windows
        //    (and never resolves to a workspace file on any OS), while Windows-spaced
        //    absolute paths & MSVC line-only diagnostics still resolve.
        if cfg!(windows) {
            assert!(
                is_external_unc_rejected_lexically(r"\\192.0.2.1\share\evil.rs", &work),
                "external UNC must be blocked lexically before fs::metadata"
            );
        }
        assert!(
            extract_first_error_source_context(
                "error: boom\n --> \\\\192.0.2.1\\share\\evil.rs:1:1\n",
                &work,
            )
            .is_none(),
            "UNC diagnostic path must never resolve to a workspace snippet"
        );
        let spaced_dir = work.join("my dir");
        fs::create_dir_all(&spaced_dir).expect("mkdir spaced");
        let spaced_rs = spaced_dir.join("mod.rs");
        fs::write(&spaced_rs, "fn ok() {}\nfn err() { bad(); }\n").expect("write spaced");
        let spaced_log = format!("error: boom\n --> {}:2:12\n", spaced_rs.display());
        let spaced_ctx = extract_first_error_source_context(&spaced_log, &work)
            .expect("spaced absolute path context");
        assert!(spaced_ctx.contains("> 2 | fn err() { bad(); }"));

        let cpp_file = work.join("src/main.cpp");
        fs::write(&cpp_file, "int a = 0;\n#include <missing.h>\n").expect("write cpp");
        let msvc_ctx = extract_first_error_source_context(
            "src/main.cpp(2): fatal error C1083: Cannot open include file",
            &work,
        )
        .expect("msvc line-only context");
        assert!(msvc_ctx.contains("> 2 | #include <missing.h>"));
    }
}
