//! Terminal output normalization, failure-line classification, and green build/pass folding.

use agyrs_core::budget::{slice_safe_chars, slice_utf8_bytes_tail};
use regex::{Captures, Regex};
use std::sync::OnceLock;

const MIN_FOLD_RUN_LINES: usize = 4;
pub const PROTECTED_TAIL_LINES: usize = 15;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureLineSignal {
    RootCause,
    Error,
    None,
}

pub use agyrs_core::budget::strip_ansi;

macro_rules! static_re {
    ($pat:expr) => {{
        static RE: OnceLock<Regex> = OnceLock::new();
        RE.get_or_init(|| Regex::new($pat).expect("valid regex"))
    }};
}

pub fn normalize_terminal_output(raw: &str) -> String {
    let line_erase_re = static_re!(r"\x1b\[(?:2K|0?K)");
    let leading_clear_re = static_re!(r"^(?:\x1b\[0?K)+");
    let norm = raw.replace("\r\n", "\n");
    let mut normalized_lines = Vec::new();

    for raw_line in norm.split('\n') {
        if raw_line.is_empty() {
            normalized_lines.push(String::new());
            continue;
        }
        let had_line_erase = line_erase_re.is_match(raw_line);
        let working = raw_line
            .rfind("\x1b[2K")
            .map_or(raw_line, |pos| &raw_line[pos + 4..]);
        if !working.contains('\r') && !had_line_erase {
            normalized_lines.push(strip_ansi(working));
            continue;
        }

        let mut current_frame = String::new();
        for (idx, raw_seg) in working.split('\r').enumerate() {
            if idx > 0 && leading_clear_re.is_match(raw_seg) {
                current_frame = strip_ansi(&leading_clear_re.replace(raw_seg, ""));
                continue;
            }
            let clean_seg = strip_ansi(raw_seg);
            if !clean_seg.is_empty() {
                current_frame = clean_seg;
            }
        }
        if had_line_erase && current_frame.is_empty() {
            continue;
        }
        normalized_lines.push(current_frame);
    }

    normalized_lines.join("\n").trim_end().to_string()
}

fn strip_matches<'a>(
    re: &Regex,
    text: &'a str,
    pred: impl Fn(usize, usize, &str) -> bool,
) -> std::borrow::Cow<'a, str> {
    re.replace_all(text, |caps: &Captures<'_>| match caps.get(0) {
        Some(m) if pred(m.start(), m.end(), m.as_str()) => " ",
        Some(m) => &text[m.start()..m.end()],
        None => "",
    })
}

fn strip_benign_zero_counts(line: &str) -> String {
    let zero_entity_re = static_re!(
        r"(?i)\b(?:worker|task|step|job|shard|rank|stage|attempt|node|process|test|check|thread|agent|container|pod|case|suite|phase|index|slot|cpu|gpu|core|port|channel|client|server|host|peer)(?:\s+#?|-)\s*$"
    );
    let after_leading =
        strip_matches(
            static_re!(r"(?i)\b(?:0|no)\s+(?:errors?|warnings?|fail(?:ed|ures?|ing)?)(?:\(s\))?"),
            line,
            |start, end, _| {
                line[end..].chars().next().is_none_or(|c| {
                    c.is_whitespace() || matches!(c, ',' | ';' | '.' | ')' | ']' | '|')
                }) && !zero_entity_re.is_match(slice_utf8_bytes_tail(&line[..start], 32))
            },
        );
    let s = after_leading.as_ref();
    strip_matches(
        static_re!(
            r"(?i)\b(?:errors|error\(s\)|warnings|warning\(s\)|failures|failure\(s\)|failed|failing)\s*(?:(?::|=)\s*0|\(\s*0\s*\))"
        ),
        s,
        |_, end, matched| {
            let rest = s[end..].trim_start();
            matched.ends_with(')')
                || rest.is_empty()
                || rest.starts_with([',', ';', ')', ']', '|'])
                || (rest.starts_with('.') && !rest[1..].starts_with(|c: char| c.is_ascii_digit()))
                || [
                    "skipped", "warning", "error", "failure", "total", "ignored", "pending",
                ]
                .iter()
                .any(|kw| {
                    rest.as_bytes()
                        .get(..kw.len())
                        .is_some_and(|head| head.eq_ignore_ascii_case(kw.as_bytes()))
                })
        },
    )
    .into_owned()
}

fn is_root_cause_header_line(line: &str) -> bool {
    static_re!(
        r"(?i)(?:^\s*(?:description|action):|caused by:|application failed to start|⎯\s*failed tests|compilation error|^thread '[^']*' panicked at)"
    )
    .is_match(line)
        || static_re!(
            r"^(?:={3,}[ \t]+(?:FAILURES|ERRORS)[ \t]+={3,}$|E\s{2,}(?:assert\b|(?:[A-Za-z_][\w.]*)?(?:Error|Exception)(?:Group)?\b))"
        )
        .is_match(line.trim())
}

fn is_error_line_cleaned(raw_line: &str, cleaned: &str) -> bool {
    if static_re!(
        r"(?i)(?:\berr!|\b(?:errors?|fail(?:ed|ing|ure|ures)?|exception|traceback|panic(?:ked)?|fatal|assertion|syntaxerror|typeerror|referenceerror|zoderror|validationerror|ts\d{4}|e\d{4}|cannot find|not found|unexpected|undefined)\b|^\s*(?:not ok\b|[✖✕✘✗×]\s+\S)|caused by:|application failed to start|compilation error|<<<\s*(?:failure|error)|找不到符号|符号:|位置:)"
    )
    .is_match(cleaned)
    {
        return true;
    }
    if raw_line.trim().strip_prefix("● ").is_some_and(|rest| {
        !rest.is_empty()
            && rest != "Console"
            && !["(SSG)", "(Static)", "(Dynamic)", "(ISR)"]
                .iter()
                .any(|p| rest.starts_with(p))
    }) {
        return true;
    }
    static_re!(
        r#"(?:-->\s+\S+:\d+:\d+|File\s+"[^"]+",\s+line\s+\d+|(?:^|[\s(\[])(?:file:///)?(?:[A-Za-z]:[\\/])?[^\s()\[\]:"<>|]+\.(?:rs|ts|tsx|js|jsx|mjs|cjs|py|go|java|kt|c|cc|cpp|h|hpp|cs|rb|php|swift|vue|svelte|json|toml|yaml|yml):\d+(?::\d+)?(?::|\s|\)|\]|$)|(?:[\(\[])(?:file:///)?(?:[A-Za-z]:[\\/])[^\r\n()\[\]:"<>|]+\.(?:rs|ts|tsx|js|jsx|mjs|cjs|py|go|java|kt|c|cc|cpp|h|hpp|cs|rb|php|swift|vue|svelte|json|toml|yaml|yml):\d+(?::\d+)?(?:[\)\]])|(?:^|\s)(?:[A-Za-z]:[\\/])?[^\s()\[\]:"<>|]+\.(?:ts|tsx|js|jsx|cs)\(\d+,\d+\):)"#
    )
    .is_match(raw_line)
}

fn is_error_line(line: &str) -> bool {
    is_error_line_cleaned(line, &strip_benign_zero_counts(line))
}

fn has_fold_danger_token(line: &str) -> bool {
    let cleaned = strip_benign_zero_counts(line);
    is_error_line_cleaned(line, &cleaned)
        || static_re!(
            r"(?i)(?:\b(?:warns?|warnings?|exceptions|tracebacks|panics|fatals|assertions|killed|sigkill|sigsegv|sigabrt|oom|out of memory|timed out|timeout|refused|denied|permission|unhandled|mismatched|mismatch)\b|\bexit\s+(?:status|code)\s+[1-9]\d*\b|[✖✕✘✗×]\s+|错误|失败|异常|警告)"
        )
        .is_match(&cleaned)
}

pub fn is_failure_noise_line(line: &str) -> bool {
    if static_re!(
        r"(?i)^(?:\[ERROR\]\s*(?:To see the full stack trace|Re-run Maven using the -X|For more information about the errors|\[Help \d+\]|->\s*\[Help \d+\])|\(node:\d+\)\s*ExperimentalWarning:|\(Use `node --trace-warnings)"
    )
    .is_match(line)
    {
        return true;
    }
    static_re!(
        r#"(?i)^\s*\{(?:"level"\s*:\s*(?:10|20|30)\b|[^}]*"level"\s*:\s*"(?:trace|debug|info)")"#
    )
    .is_match(line)
        && !static_re!(r#"(?i)"statusCode"\s*:\s*5\d\d|\b(?:error|exception|failed|fatal)\b"#)
            .is_match(&strip_benign_zero_counts(line))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CargoTestResult {
    pub passed: u64,
    pub failed: u64,
    pub ignored: u64,
    pub measured: u64,
    pub filtered: u64,
}

pub fn parse_cargo_test_result_line(line: &str) -> Option<CargoTestResult> {
    let caps = static_re!(
        r"^test result:\s+ok\.\s+(\d+)\s+passed;\s+(\d+)\s+failed(?:;\s+(\d+)\s+ignored)?(?:;\s+(\d+)\s+measured)?(?:;\s+(\d+)\s+filtered out)?"
    )
    .captures(line.trim())?;
    let parse_u64 = |idx: usize| caps.get(idx)?.as_str().parse::<u64>().ok();
    Some(CargoTestResult {
        passed: parse_u64(1)?,
        failed: parse_u64(2)?,
        ignored: parse_u64(3).unwrap_or(0),
        measured: parse_u64(4).unwrap_or(0),
        filtered: parse_u64(5).unwrap_or(0),
    })
}

fn is_test_pass_item_line(trimmed: &str) -> bool {
    if let Some(rest) = trimmed
        .strip_prefix("✓ ")
        .or_else(|| trimmed.strip_prefix("✔ "))
    {
        let r = rest.trim_start();
        let lower = r.to_ascii_lowercase();
        if !r.is_empty()
            && !lower.starts_with("built ")
            && !lower.starts_with("done ")
            && !lower.contains("modules transformed")
        {
            return true;
        }
    }
    static_re!(
        r"^(?:---\s+PASS:\s+\S|ok\s+\d+\s+-\s+\S|test\s+\S+\s+\.\.\.\s+ok\b|PASS\s+\S+\.(?:[cm]?[jt]sx?|py|go|rs|rb|java|kt|cs|php|vue|svelte)\b|PASS[ \t]+\[[ \t]{0,8}\d+(?:\.\d+)?(?:ms|s|m)\][ \t]+\S|(?:[A-Za-z]:[\\/])?[^\s:]+\.py::[^\s\[\]]+(?:\[(?:[^\[\]\r\n]|\[[^\[\]\r\n]*\])+\])?[ \t]+PASSED(?:[ \t]+\[[ \t]*\d+%\])?$|(?:[A-Za-z]:[\\/])?[^\s:]+\.py[ \t]+\.+(?:[ \t]+\[[ \t]*\d+%\])?$|[A-Za-z_]\w*[ \t]+\([A-Za-z_][\w.<>]*\)[ \t]+\.\.\.[ \t]+ok$)"
    )
    .is_match(trimmed)
}

/// Progress lines shared between non-summary filtering and green build-phase folding.
fn is_shared_build_progress_line(trimmed: &str) -> bool {
    static_re!(
        r"^(?:(?:Compiling|Checking|Downloading|Downloaded|Updating|Fresh|Locking|Packaging|Documenting)\s+\S|(?i:running\s+\d+\s+tests?$)|===\s+(?:RUN|PAUSE|CONT)\s+\S)"
    )
    .is_match(trimmed)
}

fn is_non_summary_progress_or_item_line(trimmed: &str) -> bool {
    is_shared_build_progress_line(trimmed)
        || is_test_pass_item_line(trimmed)
        || static_re!(r"^(?:(?i:doc-tests)(?:\s|$)|Running\s+\S|test\s+\S+\s+\.\.\.\s+ignored\b)")
            .is_match(trimmed)
}

fn strip_monorepo_prefix(trimmed: &str) -> Option<(&str, &str)> {
    let m = static_re!(r"^(?:@[\w.-]+/)?[\w./-]+(?::[A-Za-z][\w.-]*|\s+[A-Za-z][\w.-]*):\s+")
        .find(trimmed)?;
    let inner = trimmed[m.end()..].trim();
    (!inner.is_empty()).then_some((m.as_str(), inner))
}

fn is_unambiguous_test_pass_line(trimmed: &str) -> bool {
    !trimmed.is_empty()
        && !trimmed.contains(['✖', '✕', '✘', '✗', '×'])
        && (is_test_pass_item_line(trimmed) || static_re!(r"^ok\t\S").is_match(trimmed))
}

fn is_green_phase_line(trimmed: &str) -> bool {
    is_shared_build_progress_line(trimmed)
        || static_re!(
            r"^(?:Finished\s+\S|Running\s+(?:unittests|tests/|benches/)\S*|Doc-tests\s+\S|test result:\s+ok\.|go:\s+downloading\s+\S|PASS\s+\S|[✓✔]\s+\S|(?i:(?:vite|rollup|esbuild|webpack|rspack|parcel|tsup|rolldown)\s+v?\d)|(?i:(?:transforming|rendering chunks|bundling|minifying))|>\s+(?:@[\w.-]+/)?[\w.-]+@|(?i:\[INFO\]\s*(?:Building|Compiling|Downloading|Downloaded|Tests run:\s*\d+,\s*Failures:\s*0,\s*Errors:\s*0|BUILD SUCCESS)))"
        )
        .is_match(trimmed)
}

pub fn is_summary_line(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty()
        || is_non_summary_progress_or_item_line(trimmed)
        || strip_monorepo_prefix(trimmed)
            .is_some_and(|(_, inner)| is_non_summary_progress_or_item_line(inner))
    {
        return false;
    }
    static_re!(
        r"(?i)(?:\b(?:passed|passing|tests?|specs?|suites?|ok|warnings?|errors?|built in|compiled|done in|finished|build success(?:ful)?)\b|^(?:duration|time:?)\s+\d|^ℹ\s+(?:pass|fail|cancelled|skipped|todo|duration_ms)\s+\d)"
    )
    .is_match(trimmed)
}

fn is_green_build_or_pass_line(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return false;
    }
    if is_unambiguous_test_pass_line(trimmed) {
        return true;
    }
    let mono_inner = strip_monorepo_prefix(trimmed).map(|(_, inner)| inner);
    if mono_inner.is_some_and(is_unambiguous_test_pass_line) {
        return true;
    }
    if is_root_cause_header_line(trimmed) || has_fold_danger_token(trimmed) {
        return false;
    }
    is_green_phase_line(trimmed)
        || mono_inner.is_some_and(|inner| {
            !is_root_cause_header_line(inner) && (inner == "Done" || is_green_phase_line(inner))
        })
}

pub fn classify_failure_line(line: &str) -> FailureLineSignal {
    let trimmed = line.trim();
    if is_unambiguous_test_pass_line(trimmed) {
        return FailureLineSignal::None;
    }
    let mono = strip_monorepo_prefix(trimmed);
    if mono.is_some_and(|(_, inner)| is_unambiguous_test_pass_line(inner)) {
        return FailureLineSignal::None;
    }
    let colon_inner = mono
        .filter(|(pref, _)| !pref.trim_end().contains(char::is_whitespace))
        .map(|(_, inner)| inner);
    if is_root_cause_header_line(line) || colon_inner.is_some_and(is_root_cause_header_line) {
        FailureLineSignal::RootCause
    } else if is_error_line(line) || colon_inner.is_some_and(is_error_line) {
        FailureLineSignal::Error
    } else {
        FailureLineSignal::None
    }
}

fn format_last_collapsed_preview(line: &str) -> String {
    let trimmed = line.trim();
    if trimmed.chars().count() <= 120 {
        trimmed.to_string()
    } else {
        format!("{}...", slice_safe_chars(trimmed, 117))
    }
}

pub fn fold_green_build_phase_lines(lines: &[String]) -> Vec<String> {
    let foldable_end = lines.len().saturating_sub(PROTECTED_TAIL_LINES);
    if foldable_end < MIN_FOLD_RUN_LINES {
        return lines.to_vec();
    }
    let mut out = Vec::with_capacity(lines.len());
    let mut i = 0usize;
    while i < foldable_end {
        if !is_green_build_or_pass_line(&lines[i]) {
            out.push(lines[i].clone());
            i += 1;
            continue;
        }
        let start = i;
        let mut last_green = i;
        let mut green_count = 1usize;
        i += 1;
        while i < foldable_end {
            if is_green_build_or_pass_line(&lines[i]) {
                last_green = i;
                green_count += 1;
            } else if !lines[i].trim().is_empty() {
                break;
            }
            i += 1;
        }
        let run = &lines[start..=last_green];
        if green_count >= MIN_FOLD_RUN_LINES {
            let placeholder = format!(
                "... (collapsed {} build/pass lines; last: {})",
                run.len(),
                format_last_collapsed_preview(&lines[last_green])
            );
            let orig_chars: usize =
                run.iter().map(|l| l.chars().count()).sum::<usize>() + (run.len() - 1);
            if placeholder.chars().count() < orig_chars {
                out.push(placeholder);
                i = last_green + 1;
                continue;
            }
        }
        out.extend_from_slice(run);
        i = last_green + 1;
    }
    out.extend_from_slice(&lines[foldable_end..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_terminal_output_handles_erase_and_cr_frames() {
        let raw = "\x1b[32mStep 1\x1b[0m\r\nprogress 10%\rprogress 100%\nold\x1b[2K\x1b[31mfinal\x1b[0m\n\x1b[2K\nkept";
        assert_eq!(
            normalize_terminal_output(raw),
            "Step 1\nprogress 100%\nfinal\nkept"
        );
    }

    #[test]
    fn strip_benign_zero_counts_avoids_false_positives_and_preserves_entities() {
        assert_eq!(
            classify_failure_line("Build succeeded: 0 errors, 0 warnings, failed: 0"),
            FailureLineSignal::None
        );
        assert_eq!(
            classify_failure_line("worker 0 failed to connect"),
            FailureLineSignal::Error
        );
        assert_eq!(
            classify_failure_line("errors: 0.5 threshold exceeded"),
            FailureLineSignal::Error
        );
        assert_eq!(
            classify_failure_line("1 error generated"),
            FailureLineSignal::Error
        );
    }

    #[test]
    fn classify_failure_line_detects_root_cause_windows_paths_and_ignores_passes() {
        assert_eq!(
            classify_failure_line("thread 'main' panicked at src/lib.rs:42:9"),
            FailureLineSignal::RootCause
        );
        assert_eq!(
            classify_failure_line("=== FAILURES ==="),
            FailureLineSignal::RootCause
        );
        assert_eq!(
            classify_failure_line("Caused by: connection refused"),
            FailureLineSignal::RootCause
        );
        assert_eq!(
            classify_failure_line(r"    at D:\repo\src\app.ts:42:5"),
            FailureLineSignal::Error
        );
        assert_eq!(
            classify_failure_line(r"    at run (D:\repo\src\bare_only.ts:42)"),
            FailureLineSignal::Error
        );
        assert_eq!(
            classify_failure_line(r"    at [D:\repo\src\bracketed.ts:42]"),
            FailureLineSignal::Error
        );
        assert_eq!(
            classify_failure_line(r"    at run (C:\Users\示例用户\My Project\src\app.ts:42:5)"),
            FailureLineSignal::Error
        );
        assert_eq!(
            classify_failure_line("    at run (file:///D:/repo/src/app.mjs:42:5)"),
            FailureLineSignal::Error
        );
        assert_eq!(
            classify_failure_line("    at handler (node_modules/@org/pkg/index.js:12:3)"),
            FailureLineSignal::Error
        );
        assert_eq!(
            classify_failure_line(r#"  File "D:\repo\src\app.py", line 42, in handle"#),
            FailureLineSignal::Error
        );
        assert_eq!(
            classify_failure_line(
                "tests/test_auth.py::test_login[invalid_error_token] PASSED [ 12%]"
            ),
            FailureLineSignal::None
        );
        assert_eq!(
            classify_failure_line(r"C:\workspace\src\index.ts(10,3): something wrong"),
            FailureLineSignal::Error
        );
        assert_eq!(
            classify_failure_line("@pkg/web:build: Caused by: missing env"),
            FailureLineSignal::RootCause
        );
        assert_eq!(
            classify_failure_line("✓ handles error recovery cleanly"),
            FailureLineSignal::None
        );
        assert_eq!(
            classify_failure_line("test suite::error_case ... ok"),
            FailureLineSignal::None
        );
    }

    #[test]
    fn is_failure_noise_line_filters_info_json_but_keeps_5xx_or_errors() {
        assert!(is_failure_noise_line(
            "[ERROR] To see the full stack trace of the errors, re-run Maven with the -e switch."
        ));
        assert!(is_failure_noise_line(
            r#"{"level":"info","msg":"listening on 3000","errors":0}"#
        ));
        assert!(!is_failure_noise_line(
            r#"{"level":"info","statusCode":500,"msg":"internal boom"}"#
        ));
        assert!(!is_failure_noise_line(
            r#"{"level":30,"msg":"unhandled error in route"}"#
        ));
    }

    #[test]
    fn fold_green_build_phase_lines_folds_long_green_runs_and_protects_tail() {
        let mut lines: Vec<String> = (0..10)
            .map(|i| format!("   Compiling crate-{i} v0.1.0 (very long padding padding)"))
            .collect();
        lines.push("error[E0308]: mismatched types".to_string());
        for i in 0..PROTECTED_TAIL_LINES {
            lines.push(format!("   Compiling tail-{i} v0.1.0"));
        }

        let folded = fold_green_build_phase_lines(&lines);
        assert!(
            folded
                .iter()
                .any(|l| l.contains("collapsed 10 build/pass lines")),
            "expected leading 10 green lines collapsed: {folded:#?}"
        );
        assert!(folded.iter().any(|l| l.contains("mismatched types")));
        assert!(folded.iter().any(|l| l.contains("tail-14")));
    }

    #[test]
    fn parse_cargo_test_result_line_handles_full_and_abbreviated_formats() {
        assert_eq!(
            parse_cargo_test_result_line(
                "test result: ok. 17 passed; 0 failed; 2 ignored; 1 measured; 3 filtered out; finished in 0.02s"
            ),
            Some(CargoTestResult {
                passed: 17,
                failed: 0,
                ignored: 2,
                measured: 1,
                filtered: 3,
            })
        );
        assert_eq!(
            parse_cargo_test_result_line("  test result: ok. 12 passed; 0 failed  "),
            Some(CargoTestResult {
                passed: 12,
                failed: 0,
                ignored: 0,
                measured: 0,
                filtered: 0,
            })
        );
        assert_eq!(
            parse_cargo_test_result_line("test result: FAILED. 10 passed; 1 failed; 0 ignored"),
            None
        );
        assert_eq!(parse_cargo_test_result_line("Doc-tests agyrs_verify"), None);
    }

    #[test]
    fn is_summary_line_rejects_doc_tests_headers_and_per_test_lines() {
        assert!(!is_summary_line("   Doc-tests agyrs_snapshot"));
        assert!(!is_summary_line("   Doc-tests agyrs_verify"));
        assert!(!is_summary_line(
            "     Running tests/cli_integration.rs (target/debug/deps/cli_integration-abc)"
        ));
        assert!(!is_summary_line("running 17 tests"));
        assert!(!is_summary_line("test compactor::tests::foo ... ok"));
        assert!(!is_summary_line("   Compiling my-tests v0.1.0"));
        assert!(!is_summary_line("PASS src/app.test.ts"));
        assert!(!is_summary_line("✓ src/app.test.ts (5 tests) 12ms"));
        assert!(!is_summary_line("--- PASS: TestAlpha (0.00s)"));
        assert!(!is_summary_line("tests/test_a.py::test_ok PASSED [ 50%]"));
        assert!(!is_summary_line(
            "tests/test_a.py::test_param[case_1] PASSED [ 50%]"
        ));

        assert!(is_summary_line("ℹ pass 25"));
        assert!(is_summary_line("ℹ fail 0"));
        assert!(is_summary_line("ℹ duration_ms 123.4"));
        assert!(is_summary_line(
            "test result: ok. 17 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.02s"
        ));
        assert!(is_summary_line(
            "    Finished `test` profile [unoptimized + debuginfo] target(s) in 0.45s"
        ));
        assert!(is_summary_line("Test Files  5 passed (5)"));
        assert!(is_summary_line("Duration  1.45s (transform 120ms)"));
        assert!(is_summary_line("✓ built in 1.23s"));
        assert!(is_summary_line("ok  \tgithub.com/org/pkg\t0.012s"));
    }

    #[test]
    fn folds_pytest_dot_and_nested_verbose_passes_while_preserving_failures() {
        // Pure-dot pytest pass lines and nested-bracket verbose PASSED lines count as pass items.
        assert!(is_unambiguous_test_pass_line(
            "tests/test_a.py ..... [ 20%]"
        ));
        assert!(is_unambiguous_test_pass_line(
            "tests/test_error_paths.py .... [ 50%]"
        ));
        assert!(is_unambiguous_test_pass_line(
            "tests/test_matrix.py::test_fn[[1, 2]] PASSED [ 50%]"
        ));
        assert!(!is_summary_line("tests/test_a.py ..... [ 20%]"));
        assert!(!is_summary_line(
            "tests/test_matrix.py::test_fn[[1, 2]] PASSED [ 50%]"
        ));
        // Filename containing `error` on a pure-dot pass line must NOT classify as an error.
        assert_eq!(
            classify_failure_line("tests/test_error_paths.py .... [ 50%]"),
            FailureLineSignal::None
        );

        // Any F/E/x/X/s marker in pytest dot progress MUST NOT be treated as a pure pass line.
        for non_pure in [
            "tests/test_bad.py ..F. [ 60%]",
            "tests/test_bad.py .E. [ 60%]",
            "tests/test_bad.py .x. [ 60%]",
            "tests/test_bad.py .s. [ 60%]",
        ] {
            assert!(
                !is_unambiguous_test_pass_line(non_pure),
                "must not treat non-pure dot line as pass: {non_pure}"
            );
        }

        // Green-phase folding collapses runs of pure-dot + nested-bracket pass lines while keeping `..F.` intact.
        let mut lines: Vec<String> = (1..=10)
            .map(|n| format!("tests/test_{n}.py ..... [ {:>2}%]", n * 5))
            .collect();
        lines.push("tests/test_matrix.py::test_fn[[1, 2]] PASSED [ 55%]".to_string());
        lines.push("tests/test_matrix.py::test_fn[[3, 4]] PASSED [ 60%]".to_string());
        lines.push("tests/test_bad.py ..F. [ 65%]".to_string());
        lines.push(
            "=================================== FAILURES ==================================="
                .to_string(),
        );
        lines.push(
            "__________________________________ test_bad ____________________________________"
                .to_string(),
        );
        for frame in 1..=8 {
            lines.push(format!("    frame_{frame}()"));
        }
        lines.push(">       assert 1 == 2".to_string());
        lines.push("E       AssertionError: expected 1 == 2".to_string());
        lines.push("tests/test_bad.py:42: AssertionError".to_string());
        lines.push(
            "=========================== short test summary info ============================"
                .to_string(),
        );
        lines.push(
            "FAILED tests/test_bad.py::test_bad - AssertionError: expected 1 == 2".to_string(),
        );
        lines.push("1 failed, 52 passed in 0.84s".to_string());

        let folded = fold_green_build_phase_lines(&lines);
        assert!(
            folded
                .iter()
                .any(|l| l.contains("collapsed 12 build/pass lines")),
            "expected 12 pytest passing lines to fold: {folded:?}"
        );
        assert!(
            folded.iter().any(|l| l == "tests/test_bad.py ..F. [ 65%]"),
            "must preserve failing pytest dot line: {folded:?}"
        );
        assert!(
            folded
                .iter()
                .any(|l| l.contains("AssertionError: expected 1 == 2")),
            "must preserve assertion error: {folded:?}"
        );
    }
}
