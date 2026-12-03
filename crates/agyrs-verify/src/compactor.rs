//! Failure-line candidate compaction and budget-convergent command output rendering.

use crate::log_rules::{
    FailureLineSignal, PROTECTED_TAIL_LINES, classify_failure_line, fold_green_build_phase_lines,
    is_failure_noise_line, is_summary_line, normalize_terminal_output,
    parse_cargo_test_result_line,
};
use crate::source_context::extract_first_error_source_context;
use agyrs_core::budget::{
    slice_safe_chars, slice_safe_chars_tail, truncate_head_tail_with_byte_notice,
    truncate_head_tail_with_char_notice, truncate_with_char_notice,
};
use std::collections::BTreeSet;
use std::fmt::Write;
use std::path::Path;

const PASS_VERBATIM_MAX_LINES: usize = 20;
const PASS_VERBATIM_MAX_CHARS: usize = 2_000;
const PASS_SUMMARY_MAX_CHARS: usize = 1_200;
const MAX_PASS_SUMMARY_LINES: usize = 8;
const MAX_CARGO_EXTRA_SUMMARY_LINES: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreparedKind {
    Error,
    Timeout,
    PassEmpty,
    PassVerbatim,
    PassSummary,
    FailEmpty,
    FailLines,
}

#[derive(Debug, Clone)]
pub struct PreparedCommandOutput {
    pub kind: PreparedKind,
    pub body_text: String,
    pub folded_lines: Vec<String>,
    pub source_context: Option<String>,
}

impl PreparedCommandOutput {
    /// Attach a workspace-bounded source context snippet around the first diagnostic location
    /// when this prepared output represents failing command lines.
    pub fn attach_source_context(&mut self, cwd: &Path) {
        if self.kind == PreparedKind::FailLines && self.source_context.is_none() {
            self.source_context = extract_first_error_source_context(&self.body_text, cwd);
        }
    }

    /// Returns `true` when `rendered` contains the full prepared diagnostic without truncation
    /// (with or without the optional trailing source context block).
    pub fn is_unclipped_render(&self, rendered: &str) -> bool {
        if rendered == self.body_text {
            return true;
        }
        if let Some(ref ctx) = self.source_context {
            let expected_len = self.body_text.len() + 2 + ctx.len();
            if rendered.len() == expected_len
                && rendered.starts_with(&self.body_text)
                && rendered[self.body_text.len()..].starts_with("\n\n")
                && rendered.ends_with(ctx)
            {
                return true;
            }
        }
        false
    }
}

fn format_omitted_lines_marker(omitted: usize) -> String {
    format!("... [truncated: {omitted} lines omitted] ...")
}

fn render_selected_indices(lines: &[String], indices: &[usize], leading_omission: bool) -> String {
    if indices.is_empty() {
        return String::new();
    }
    let mut out = Vec::new();
    if leading_omission && indices[0] > 0 {
        out.push(format_omitted_lines_marker(indices[0]));
    }
    let mut prev: Option<usize> = None;
    for &idx in indices {
        if let Some(p) = prev
            && idx > p + 1
        {
            out.push(format_omitted_lines_marker(idx - p - 1));
        }
        out.push(lines[idx].clone());
        prev = Some(idx);
    }
    out.join("\n")
}

fn pack_tail_indices(
    lines: &[String],
    candidates: &[usize],
    budget_chars: usize,
    leading_omission: bool,
) -> (Vec<usize>, String) {
    if candidates.is_empty() || budget_chars == 0 {
        return (Vec::new(), String::new());
    }
    let mut chosen_rev: Vec<usize> = Vec::new();
    let mut used_chars = 0usize;

    for &idx in candidates.iter().rev() {
        let line_len = lines[idx].chars().count();
        let add = if let Some(&next_idx) = chosen_rev.last() {
            if next_idx > idx + 1 {
                line_len
                    + 2
                    + format_omitted_lines_marker(next_idx - idx - 1)
                        .chars()
                        .count()
            } else {
                line_len + 1
            }
        } else {
            line_len
        };
        let header_len = if leading_omission && idx > 0 {
            format_omitted_lines_marker(idx).chars().count() + 1
        } else {
            0
        };
        if used_chars + add + header_len <= budget_chars {
            chosen_rev.push(idx);
            used_chars += add;
        } else {
            break;
        }
    }

    chosen_rev.reverse();
    let text = render_selected_indices(lines, &chosen_rev, leading_omission);
    (chosen_rev, text)
}

fn head_tail_fold_with_joiner(
    line: &str,
    avail: usize,
    joiner: &str,
    min_head: usize,
    min_tail: usize,
) -> String {
    let content_avail = avail.saturating_sub(joiner.chars().count());
    let head_chars = ((content_avail * 28) / 100).max(min_head);
    let tail_chars = content_avail.saturating_sub(head_chars).max(min_tail);
    format!(
        "{}{joiner}{}",
        slice_safe_chars(line, head_chars),
        slice_safe_chars_tail(line, tail_chars)
    )
}

fn compact_single_oversized_error_line(line: &str, line_idx: usize, limit_chars: usize) -> String {
    let raw_prefix = if line_idx > 0 {
        format!("{}\n", format_omitted_lines_marker(line_idx))
    } else {
        String::new()
    };
    let prefix = if limit_chars >= raw_prefix.chars().count() + 40 {
        raw_prefix
    } else {
        String::new()
    };
    let avail = limit_chars.saturating_sub(prefix.chars().count());
    let line_chars = line.chars().count();
    if line_chars <= avail {
        return format!("{prefix}{line}");
    }
    let max_folded_marker = format!(" ... [truncated: folded {line_chars} chars] ... ");
    if avail >= max_folded_marker.chars().count() + 24 {
        let content_avail = avail - max_folded_marker.chars().count();
        let head = slice_safe_chars(line, ((content_avail * 28) / 100).max(8));
        let tail = slice_safe_chars_tail(
            line,
            content_avail.saturating_sub(head.chars().count()).max(16),
        );
        let omitted = line_chars
            .saturating_sub(head.chars().count() + tail.chars().count())
            .max(1);
        return format!("{prefix}{head} ... [truncated: folded {omitted} chars] ... {tail}");
    }
    if avail <= 7 {
        return format!("{prefix}{}", slice_safe_chars_tail(line, avail));
    }
    format!(
        "{prefix}{}",
        head_tail_fold_with_joiner(line, avail, " ... ", 1, 1)
    )
}

fn join_head_and_tail_clamped(
    head: &str,
    head_last: usize,
    tail_first: usize,
    tail: &str,
    max_chars: usize,
) -> String {
    let omitted = tail_first.saturating_sub(head_last + 1);
    let sep = if omitted > 0 {
        format!("\n{}\n", format_omitted_lines_marker(omitted))
    } else {
        "\n".to_string()
    };
    let combined = format!("{head}{sep}{tail}");
    if combined.chars().count() <= max_chars {
        combined
    } else {
        slice_safe_chars(&combined, max_chars).to_string()
    }
}

pub fn compact_long_failure_lines(lines: &[String], max_chars: usize) -> String {
    if max_chars == 0 || lines.is_empty() {
        return String::new();
    }
    let full_text = lines.join("\n");
    if full_text.chars().count() <= max_chars {
        return full_text;
    }
    if max_chars < 80 {
        if max_chars <= 3 {
            return slice_safe_chars_tail(&full_text, max_chars).to_string();
        }
        return format!("...{}", slice_safe_chars_tail(&full_text, max_chars - 3));
    }

    let mut first_root_cause_idx: Option<usize> = None;
    let mut first_error_idx: Option<usize> = None;
    let mut keep = BTreeSet::new();
    for (i, line) in lines.iter().enumerate() {
        match classify_failure_line(line) {
            FailureLineSignal::RootCause => {
                if first_root_cause_idx.is_none() {
                    first_root_cause_idx = Some(i);
                }
                for j in i.saturating_sub(1)..=(i + 8).min(lines.len() - 1) {
                    keep.insert(j);
                }
            }
            FailureLineSignal::Error => {
                if first_error_idx.is_none() {
                    first_error_idx = Some(i);
                }
                for j in i.saturating_sub(1)..=(i + 3).min(lines.len() - 1) {
                    keep.insert(j);
                }
            }
            FailureLineSignal::None => {}
        }
    }

    let tail_start = lines.len().saturating_sub(PROTECTED_TAIL_LINES);
    for i in tail_start..lines.len() {
        keep.insert(i);
    }

    let Some(first_err) = first_root_cause_idx.or(first_error_idx) else {
        let all_indices: Vec<usize> = (0..lines.len()).collect();
        let (_, tail_text) = pack_tail_indices(lines, &all_indices, max_chars, true);
        if !tail_text.is_empty() {
            return tail_text;
        }
        return compact_single_oversized_error_line(
            &lines[lines.len() - 1],
            lines.len() - 1,
            max_chars,
        );
    };

    let candidates: Vec<usize> = keep.into_iter().collect();
    let full_cand = render_selected_indices(lines, &candidates, true);
    if full_cand.chars().count() <= max_chars {
        return full_cand;
    }

    let (tail_only_indices, tail_only_text) =
        pack_tail_indices(lines, &candidates, max_chars, true);
    if tail_only_indices
        .first()
        .is_some_and(|&idx| idx <= first_err)
    {
        return tail_only_text;
    }

    if candidates.last() == Some(&first_err) {
        return compact_single_oversized_error_line(&lines[first_err], first_err, max_chars);
    }

    let max_sep_len = format!("\n{}\n", format_omitted_lines_marker(lines.len()))
        .chars()
        .count();
    let head_budget = (max_chars.saturating_sub(max_sep_len) * 28) / 100;

    let mut head_indices = Vec::new();
    if head_budget >= 24
        && let Some(first_pos) = candidates.iter().position(|&c| c == first_err)
    {
        if first_err > 0 {
            let prev_idx = first_err - 1;
            let lead_len = if prev_idx > 0 {
                format_omitted_lines_marker(prev_idx).chars().count() + 1
            } else {
                0
            };
            let prev_len = lines[prev_idx].chars().count();
            let first_len = lines[first_err].chars().count();
            if prev_len <= (head_budget * 35) / 100
                && lead_len + prev_len + 1 + first_len <= head_budget
            {
                head_indices.push(prev_idx);
            }
        }
        for &idx in &candidates[first_pos..] {
            if let Some(&last_h) = head_indices.last()
                && idx > last_h + 1
            {
                break;
            }
            head_indices.push(idx);
            if render_selected_indices(lines, &head_indices, true)
                .chars()
                .count()
                > head_budget
            {
                head_indices.pop();
                break;
            }
        }
    }

    let head_last = head_indices.last().copied().unwrap_or(first_err);
    let rem: Vec<usize> = candidates
        .iter()
        .copied()
        .filter(|&idx| idx > head_last)
        .collect();

    if head_indices.is_empty() {
        let tail_budget = max_chars.saturating_sub(head_budget.max(40) + max_sep_len);
        let (tail_idx, tail_txt) = pack_tail_indices(lines, &rem, tail_budget, false);
        if let Some(&tail_first) = tail_idx.first() {
            let omitted = tail_first.saturating_sub(first_err + 1);
            let sep_chars = if omitted > 0 {
                format_omitted_lines_marker(omitted).chars().count() + 2
            } else {
                1
            };
            let avail_first = max_chars.saturating_sub(tail_txt.chars().count() + sep_chars);
            if avail_first >= 24 {
                let first_rendered =
                    compact_single_oversized_error_line(&lines[first_err], first_err, avail_first);
                return join_head_and_tail_clamped(
                    &first_rendered,
                    first_err,
                    tail_first,
                    &tail_txt,
                    max_chars,
                );
            }
        }
        return if !tail_only_text.is_empty() {
            tail_only_text
        } else {
            compact_single_oversized_error_line(&lines[first_err], first_err, max_chars)
        };
    }

    let head_text = render_selected_indices(lines, &head_indices, true);
    let tail_budget = max_chars.saturating_sub(head_text.chars().count() + max_sep_len);
    let (tail_idx, tail_txt) = pack_tail_indices(lines, &rem, tail_budget, false);

    if let Some(&tail_first) = tail_idx.first() {
        return join_head_and_tail_clamped(&head_text, head_last, tail_first, &tail_txt, max_chars);
    }

    if head_text.chars().count() <= max_chars {
        head_text
    } else {
        slice_safe_chars(&head_text, max_chars).to_string()
    }
}

pub fn describe_fatal_exit_code(exit_code: Option<i32>) -> Option<&'static str> {
    match exit_code {
        Some(137) => Some("exit 137 / SIGKILL - possible OOM"),
        Some(139) => Some("exit 139 / SIGSEGV - segmentation fault"),
        Some(134) => Some("exit 134 / SIGABRT - process aborted"),
        Some(-1073741819) => Some("exit 0xC0000005 / STATUS_ACCESS_VIOLATION"),
        Some(-1073741571) => Some("exit 0xC00000FD / STATUS_STACK_OVERFLOW"),
        Some(-1073740791) => Some("exit 0xC0000409 / STATUS_STACK_BUFFER_OVERRUN"),
        _ => None,
    }
}

pub fn format_exit_failure_label(exit_code: Option<i32>) -> String {
    if let Some(fatal) = describe_fatal_exit_code(exit_code) {
        return fatal.to_string();
    }
    match exit_code {
        Some(code) => format!("exit {code}"),
        None => "exit err".to_string(),
    }
}

fn summarize_passing_output(combined: &str) -> String {
    let lines: Vec<&str> = combined
        .split('\n')
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        return "OK".to_string();
    }

    let mut cargo_targets = 0usize;
    let mut cargo_passed = 0u64;
    let mut cargo_failed = 0u64;
    let mut cargo_ignored = 0u64;
    let mut cargo_measured = 0u64;
    let mut cargo_filtered = 0u64;
    let mut other_summaries: Vec<&str> = Vec::new();

    for &line in &lines {
        if let Some(res) = parse_cargo_test_result_line(line) {
            cargo_targets += 1;
            cargo_passed = cargo_passed.saturating_add(res.passed);
            cargo_failed = cargo_failed.saturating_add(res.failed);
            cargo_ignored = cargo_ignored.saturating_add(res.ignored);
            cargo_measured = cargo_measured.saturating_add(res.measured);
            cargo_filtered = cargo_filtered.saturating_add(res.filtered);
        } else if is_summary_line(line) {
            other_summaries.push(line);
        }
    }

    if cargo_targets > 0 {
        let target_word = if cargo_targets == 1 {
            "target"
        } else {
            "targets"
        };
        let mut agg = format!(
            "{cargo_targets} {target_word}: {cargo_passed} passed, {cargo_failed} failed, {cargo_ignored} ignored"
        );
        if cargo_measured > 0 {
            let _ = write!(agg, ", {cargo_measured} measured");
        }
        if cargo_filtered > 0 {
            let _ = write!(agg, ", {cargo_filtered} filtered out");
        }
        let mut out = vec![agg];
        let tail_start = other_summaries
            .len()
            .saturating_sub(MAX_CARGO_EXTRA_SUMMARY_LINES);
        out.extend(
            other_summaries[tail_start..]
                .iter()
                .map(ToString::to_string),
        );
        return out.join("\n");
    }

    let (label, source) = if !other_summaries.is_empty() {
        ("earlier summary lines omitted", other_summaries.as_slice())
    } else {
        ("earlier lines omitted", lines.as_slice())
    };
    if source.len() <= MAX_PASS_SUMMARY_LINES {
        return source.join("\n");
    }
    let omitted = source.len() - MAX_PASS_SUMMARY_LINES;
    format!("... [{omitted} {label}]\n{}", source[omitted..].join("\n"))
}

pub fn prepare_compact_command_output(
    stdout: &str,
    stderr: &str,
    exit_code: Option<i32>,
    timed_out: bool,
    error: Option<&str>,
) -> PreparedCommandOutput {
    let out = normalize_terminal_output(stdout);
    let err = normalize_terminal_output(stderr);
    let combined = match (out.is_empty(), err.is_empty()) {
        (true, true) => String::new(),
        (false, true) => out,
        (true, false) => err,
        (false, false) => format!("{out}\n{err}"),
    };

    if let Some(spawn_err) = error {
        return PreparedCommandOutput {
            kind: PreparedKind::Error,
            body_text: format!("spawn error: {spawn_err}"),
            folded_lines: Vec::new(),
            source_context: None,
        };
    }

    if timed_out {
        let tail = if combined.is_empty() {
            String::new()
        } else {
            let all: Vec<&str> = combined.split('\n').collect();
            all[all.len().saturating_sub(20)..].join("\n")
        };
        return PreparedCommandOutput {
            kind: PreparedKind::Timeout,
            body_text: if tail.is_empty() {
                "TIMED OUT (no output)".to_string()
            } else {
                format!("TIMED OUT\n{tail}")
            },
            folded_lines: Vec::new(),
            source_context: None,
        };
    }

    if exit_code == Some(0) {
        if combined.is_empty() {
            return PreparedCommandOutput {
                kind: PreparedKind::PassEmpty,
                body_text: "OK".to_string(),
                folded_lines: Vec::new(),
                source_context: None,
            };
        }
        let line_count = combined.split('\n').count();
        if line_count <= PASS_VERBATIM_MAX_LINES
            && combined.chars().count() <= PASS_VERBATIM_MAX_CHARS
        {
            return PreparedCommandOutput {
                kind: PreparedKind::PassVerbatim,
                body_text: combined,
                folded_lines: Vec::new(),
                source_context: None,
            };
        }
        return PreparedCommandOutput {
            kind: PreparedKind::PassSummary,
            body_text: summarize_passing_output(&combined),
            folded_lines: Vec::new(),
            source_context: None,
        };
    }

    if combined.is_empty() {
        let body = if let Some(fatal) = describe_fatal_exit_code(exit_code) {
            format!("Terminated ({fatal})")
        } else {
            match exit_code {
                Some(code) => format!("Exited with code {code}"),
                None => "Exited with code unknown".to_string(),
            }
        };
        return PreparedCommandOutput {
            kind: PreparedKind::FailEmpty,
            body_text: body,
            folded_lines: Vec::new(),
            source_context: None,
        };
    }

    let split_lines: Vec<String> = combined.split('\n').map(ToString::to_string).collect();
    let filtered: Vec<String> = split_lines
        .iter()
        .filter(|l| !is_failure_noise_line(l))
        .cloned()
        .collect();
    let cleaned = if filtered.is_empty() {
        split_lines
    } else {
        filtered
    };
    let folded_lines = fold_green_build_phase_lines(&cleaned);
    let body_text = folded_lines.join("\n");
    PreparedCommandOutput {
        kind: PreparedKind::FailLines,
        body_text,
        folded_lines,
        source_context: None,
    }
}

fn render_prepared_to_chars(prepared: &PreparedCommandOutput, max_chars: usize) -> String {
    match prepared.kind {
        PreparedKind::Error | PreparedKind::FailEmpty | PreparedKind::PassEmpty => {
            truncate_with_char_notice(&prepared.body_text, max_chars)
        }
        PreparedKind::Timeout => {
            truncate_head_tail_with_char_notice(&prepared.body_text, max_chars)
        }
        PreparedKind::PassVerbatim => {
            let cap = max_chars.min(PASS_VERBATIM_MAX_CHARS);
            if prepared.body_text.chars().count() <= cap {
                prepared.body_text.clone()
            } else {
                let summary = summarize_passing_output(&prepared.body_text);
                truncate_with_char_notice(&summary, max_chars.min(PASS_SUMMARY_MAX_CHARS))
            }
        }
        PreparedKind::PassSummary => {
            truncate_with_char_notice(&prepared.body_text, max_chars.min(PASS_SUMMARY_MAX_CHARS))
        }
        PreparedKind::FailLines => {
            if prepared.body_text.chars().count() <= max_chars {
                prepared.body_text.clone()
            } else {
                compact_long_failure_lines(&prepared.folded_lines, max_chars)
            }
        }
    }
}

pub fn render_prepared_to_bytes(
    prepared: &PreparedCommandOutput,
    max_chars: usize,
    max_bytes: usize,
) -> String {
    if max_chars == 0 || max_bytes == 0 {
        return String::new();
    }
    let ctx_block = prepared.source_context.as_deref().filter(|ctx| {
        let needed_bytes = ctx.len().saturating_add(2);
        let needed_chars = ctx.chars().count().saturating_add(2);
        // Only reserve space for source context when ample room remains for primary diagnostics.
        max_bytes >= needed_bytes.saturating_add(240)
            && max_chars >= needed_chars.saturating_add(240)
            && needed_bytes <= (max_bytes / 2)
    });
    let main_max_bytes = match ctx_block {
        Some(ctx) => max_bytes.saturating_sub(ctx.len() + 2),
        None => max_bytes,
    };
    let main_max_chars = match ctx_block {
        Some(ctx) => max_chars.saturating_sub(ctx.chars().count() + 2),
        None => max_chars,
    };

    let mut target_chars = main_max_chars.min(main_max_bytes).max(1);
    let mut text = render_prepared_to_chars(prepared, target_chars);
    for _ in 0..4 {
        let cur_bytes = text.len();
        if cur_bytes <= main_max_bytes || target_chars <= 1 {
            break;
        }
        let basis_chars = target_chars.min(text.chars().count());
        if basis_chars <= 1 {
            text = render_prepared_to_chars(prepared, 1);
            break;
        }
        let scaled =
            ((basis_chars as f64) * (main_max_bytes as f64 / cur_bytes as f64) * 0.98) as usize;
        target_chars = scaled.min(basis_chars - 1).max(1);
        text = render_prepared_to_chars(prepared, target_chars);
    }
    if text.len() > main_max_bytes {
        text = truncate_head_tail_with_byte_notice(&text, main_max_bytes);
    }
    if let Some(ctx) = ctx_block
        && !text.is_empty()
        && text.len() + 2 + ctx.len() <= max_bytes
        && text.chars().count() + 2 + ctx.chars().count() <= max_chars
    {
        text.push_str("\n\n");
        text.push_str(ctx);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fatal_exit_code_descriptions_cover_unix_and_windows_crashes() {
        assert_eq!(
            format_exit_failure_label(Some(137)),
            "exit 137 / SIGKILL - possible OOM"
        );
        assert_eq!(
            format_exit_failure_label(Some(139)),
            "exit 139 / SIGSEGV - segmentation fault"
        );
        assert_eq!(
            format_exit_failure_label(Some(-1073741819)),
            "exit 0xC0000005 / STATUS_ACCESS_VIOLATION"
        );
        assert_eq!(format_exit_failure_label(Some(2)), "exit 2");
        assert_eq!(format_exit_failure_label(None), "exit err");
    }

    #[test]
    fn prepare_compact_command_output_covers_all_prepared_kinds() {
        let spawn_err =
            prepare_compact_command_output("", "", None, false, Some("binary not found"));
        assert_eq!(spawn_err.kind, PreparedKind::Error);
        assert!(spawn_err.body_text.contains("binary not found"));

        let timed = prepare_compact_command_output("line1\nline2", "", None, true, None);
        assert_eq!(timed.kind, PreparedKind::Timeout);
        assert!(timed.body_text.starts_with("TIMED OUT\n"));

        let timed_empty = prepare_compact_command_output("", "", None, true, None);
        assert_eq!(timed_empty.kind, PreparedKind::Timeout);
        assert_eq!(timed_empty.body_text, "TIMED OUT (no output)");

        let pass_empty = prepare_compact_command_output("", "", Some(0), false, None);
        assert_eq!(pass_empty.kind, PreparedKind::PassEmpty);
        assert_eq!(pass_empty.body_text, "OK");

        let pass_verbatim = prepare_compact_command_output(
            "running 12 tests\ntest a ... ok\ntest result: ok. 12 passed; 0 failed",
            "",
            Some(0),
            false,
            None,
        );
        assert_eq!(pass_verbatim.kind, PreparedKind::PassVerbatim);
        assert!(pass_verbatim.body_text.contains("running 12 tests"));
        assert!(pass_verbatim.body_text.contains("12 passed"));

        let mut long_pass = String::new();
        for i in 0..25 {
            let _ = writeln!(long_pass, "test suite::case_{i} ... ok");
        }
        long_pass.push_str("test result: ok. 25 passed; 0 failed; 0 ignored\n");
        let pass_sum = prepare_compact_command_output(&long_pass, "", Some(0), false, None);
        assert_eq!(pass_sum.kind, PreparedKind::PassSummary);
        assert!(pass_sum.body_text.contains("1 target: 25 passed, 0 failed"));

        let fail_empty = prepare_compact_command_output("", "", Some(137), false, None);
        assert_eq!(fail_empty.kind, PreparedKind::FailEmpty);
        assert!(fail_empty.body_text.contains("SIGKILL"));

        let fail_lines =
            prepare_compact_command_output("", "error: broken build", Some(1), false, None);
        assert_eq!(fail_lines.kind, PreparedKind::FailLines);
        assert!(fail_lines.body_text.contains("broken build"));
    }

    #[test]
    fn compact_long_failure_lines_folds_oversized_single_line_and_keeps_head_and_tail() {
        let huge_error = format!("error: {}END_MARKER", "x".repeat(2_000));
        let single_out = compact_long_failure_lines(&[huge_error], 200);
        assert!(single_out.chars().count() <= 200);
        assert!(single_out.contains("error:"));
        assert!(single_out.contains("END_MARKER"));

        let mut lines = Vec::new();
        for i in 0..30 {
            lines.push(format!("info preamble line {i}"));
        }
        lines.push("Caused by: FIRST_ROOT_CAUSE_TOKEN".to_string());
        for i in 0..120 {
            lines.push(format!("error: intermediate noise #{i} {}", "z".repeat(40)));
        }
        lines.push("error: FINAL_SUMMARY_TOKEN".to_string());

        let compacted = compact_long_failure_lines(&lines, 600);
        assert!(
            compacted.chars().count() <= 600,
            "len={}",
            compacted.chars().count()
        );
        assert!(
            compacted.contains("FIRST_ROOT_CAUSE_TOKEN"),
            "lost first root cause:\n{compacted}"
        );
        assert!(
            compacted.contains("FINAL_SUMMARY_TOKEN"),
            "lost final summary:\n{compacted}"
        );
    }

    #[test]
    fn render_prepared_to_bytes_converges_cleanly_on_multibyte_cjk_logs() {
        let mut cjk = String::new();
        for i in 0..150 {
            cjk.push_str(&format!("错误：第{i}行 找不到符号 `示例变量_{i}`\n"));
        }
        let prepared = prepare_compact_command_output("", &cjk, Some(1), false, None);
        let rendered = render_prepared_to_bytes(&prepared, 1_200, 600);
        assert!(rendered.len() <= 600, "bytes={}", rendered.len());
        assert!(rendered.contains("错误"), "{rendered}");
    }

    #[test]
    fn short_multiline_passing_output_is_preserved_verbatim() {
        let short_out = format!(
            "src/new.md: Unicode text, UTF-8 text\n# Heading {}$\nline 2 {}$\nline 3 {}$\n M crates/agyrs-verify/src/compactor.rs\n?? src/new.md",
            "a".repeat(90),
            "b".repeat(90),
            "c".repeat(90)
        );
        assert!(short_out.chars().count() > 320);

        let prepared = prepare_compact_command_output(&short_out, "", Some(0), false, None);
        assert_eq!(prepared.kind, PreparedKind::PassVerbatim);
        assert_eq!(render_prepared_to_bytes(&prepared, 4_000, 9_600), short_out);

        let tight = render_prepared_to_bytes(&prepared, 160, 160);
        assert!(tight.len() <= 160, "bytes={}", tight.len());
        assert!(
            tight.chars().count() <= 160,
            "chars={}",
            tight.chars().count()
        );
    }

    #[test]
    fn cargo_workspace_test_output_aggregates_targets_and_ignores_doc_test_headers() {
        let mut stdout = String::new();
        let target_counts: [u64; 16] = [17, 15, 22, 31, 28, 19, 14, 24, 22, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(target_counts.iter().sum::<u64>(), 192);

        for (t_idx, &count) in target_counts.iter().enumerate() {
            let _ = writeln!(stdout, "\nrunning {count} tests");
            for i in 0..count.min(3) {
                let _ = writeln!(stdout, "test target_{t_idx}::case_{i} ... ok");
            }
            let _ = writeln!(
                stdout,
                "\ntest result: ok. {count} passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s"
            );
        }

        let stderr = concat!(
            "   Compiling agyrs-core v0.3.2\n",
            "   Compiling agyrs-verify v0.3.2\n",
            "    Finished `test` profile [unoptimized + debuginfo] target(s) in 0.85s\n",
            "     Running unittests src/lib.rs (target/debug/deps/agyrs_core-111)\n",
            "     Running tests/cli_integration.rs (target/debug/deps/cli_integration-222)\n",
            "   Doc-tests agyrs_core\n",
            "   Doc-tests agyrs_snapshot\n",
            "   Doc-tests agyrs_verify\n"
        );

        let prepared = prepare_compact_command_output(&stdout, stderr, Some(0), false, None);
        assert_eq!(prepared.kind, PreparedKind::PassSummary);
        let rendered = render_prepared_to_bytes(&prepared, 4_000, 9_600);
        assert!(
            rendered.contains("16 targets: 192 passed, 0 failed, 0 ignored"),
            "missing aggregated cargo target count:\n{rendered}"
        );
        assert!(rendered.contains("Finished `test` profile"), "{rendered}");
        assert!(
            !rendered.contains("Doc-tests agyrs_snapshot")
                && !rendered.contains("Doc-tests agyrs_verify"),
            "Doc-tests headers should not pollute summary:\n{rendered}"
        );
    }

    #[test]
    fn non_cargo_long_test_outputs_keep_full_summaries_beyond_320_chars() {
        let mut vitest = String::new();
        for i in 0..25 {
            let _ = writeln!(vitest, " ✓ src/module_{i}.test.ts (6 tests) 10ms");
        }
        let _ = writeln!(vitest, " Test Files  25 passed (25)");
        let _ = writeln!(vitest, "      Tests  150 passed (150)");
        let _ = writeln!(
            vitest,
            "  Duration  1.45s (transform 120ms, setup 0ms, collect 300ms, {})",
            "detail=ok ".repeat(35)
        );

        let prepared = prepare_compact_command_output(&vitest, "", Some(0), false, None);
        assert_eq!(prepared.kind, PreparedKind::PassSummary);
        let rendered = render_prepared_to_bytes(&prepared, 4_000, 9_600);
        assert!(
            rendered.chars().count() > 320,
            "clamped at 320:\n{rendered}"
        );
        assert!(
            rendered.contains("Test Files  25 passed (25)"),
            "{rendered}"
        );
        assert!(rendered.contains("Tests  150 passed (150)"), "{rendered}");
        assert!(rendered.contains("Duration  1.45s"), "{rendered}");
        assert!(!rendered.contains("module_0.test.ts"), "{rendered}");
    }

    #[test]
    fn root_cause_panic_takes_priority_over_earlier_test_failed_progress_tick() {
        let mut lines = Vec::new();
        lines.push("running 80 tests".to_string());
        lines.push("test auth::rejects_expired ... FAILED".to_string());
        for i in 0..75 {
            lines.push(format!("test suite::pass_{i} ... ok"));
        }
        lines.push("failures:".to_string());
        lines.push("---- auth::rejects_expired stdout ----".to_string());
        lines.push("thread 'auth::rejects_expired' panicked at src/auth.rs:88:9:".to_string());
        lines.push("assertion `left == right` failed: EXPIRED_TOKEN_ROOT_CAUSE".to_string());
        lines.push("  left: 200".to_string());
        lines.push(" right: 401".to_string());
        for i in 0..40 {
            lines.push(format!(
                "error: secondary cascading failure #{i} {}",
                "z".repeat(45)
            ));
        }
        lines.push("test result: FAILED. 75 passed; 5 failed; 0 ignored".to_string());

        let compacted = compact_long_failure_lines(&lines, 900);
        assert!(compacted.chars().count() <= 900);
        assert!(
            compacted.contains("EXPIRED_TOKEN_ROOT_CAUSE"),
            "root cause panic must not be dropped behind early FAILED tick:\n{compacted}"
        );
    }

    #[test]
    fn pass_verbatim_boundaries_and_node_test_summary_are_accurate() {
        let twenty_lines = (1..=20)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let p20 = prepare_compact_command_output(&twenty_lines, "", Some(0), false, None);
        assert_eq!(p20.kind, PreparedKind::PassVerbatim);

        let twenty_one_lines = (1..=21)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let p21 = prepare_compact_command_output(&twenty_one_lines, "", Some(0), false, None);
        assert_eq!(p21.kind, PreparedKind::PassSummary);

        let mut node_test = String::new();
        for i in 0..25 {
            let _ = writeln!(node_test, "✔ case {i} (1.2ms)");
        }
        node_test.push_str("ℹ tests 25\nℹ suites 4\nℹ pass 25\nℹ fail 0\nℹ duration_ms 142.5\n");
        let node_prep = prepare_compact_command_output(&node_test, "", Some(0), false, None);
        assert_eq!(node_prep.kind, PreparedKind::PassSummary);
        assert!(
            node_prep.body_text.contains("ℹ pass 25"),
            "{}",
            node_prep.body_text
        );
        assert!(
            node_prep.body_text.contains("ℹ fail 0"),
            "{}",
            node_prep.body_text
        );
        assert!(
            node_prep.body_text.contains("ℹ duration_ms 142.5"),
            "{}",
            node_prep.body_text
        );
    }
}
