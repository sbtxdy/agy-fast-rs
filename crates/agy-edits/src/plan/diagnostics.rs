//! Line indexing, char-level inline diff, EOF newline hints, and regex literal token scoring.

use agy_core::budget::{slice_safe_chars, slice_safe_chars_tail};
use std::borrow::Cow;
use std::cmp::Reverse;

const MAX_CONTEXT_CHARS: usize = 30;
const MAX_DIFF_SEGMENT_CHARS: usize = 80;

pub(crate) fn clip_chars_with_ellipsis(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_string()
    } else {
        format!(
            "{}...",
            slice_safe_chars(text, max_chars.saturating_sub(3).max(1))
        )
    }
}

pub(crate) fn compute_line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (idx, b) in text.bytes().enumerate() {
        if b == b'\n' {
            starts.push(idx + 1);
        }
    }
    starts
}

pub(crate) fn offset_to_line(line_starts: &[usize], offset: usize) -> usize {
    line_starts.partition_point(|&start| start <= offset).max(1)
}

pub(crate) fn get_content_line_count(content: &str, line_starts: &[usize]) -> usize {
    if content.is_empty() {
        0
    } else if content.ends_with('\n') && line_starts.len() > 1 {
        line_starts.len() - 1
    } else {
        line_starts.len()
    }
}

pub(crate) fn split_content_lines(normalized_content: &str) -> Vec<&str> {
    if normalized_content.is_empty() {
        return Vec::new();
    }
    if normalized_content == "\n" {
        return vec![""];
    }
    normalized_content
        .strip_suffix('\n')
        .unwrap_or(normalized_content)
        .split('\n')
        .collect()
}

pub(crate) fn format_match_line_range(
    line_starts: &[usize],
    offset: usize,
    byte_len: usize,
    prefix: &str,
) -> String {
    let start_line = offset_to_line(line_starts, offset);
    let end_offset = if byte_len > 0 { offset + byte_len - 1 } else { offset };
    let end_line = offset_to_line(line_starts, end_offset);
    if start_line == end_line {
        format!("{prefix}{start_line}")
    } else {
        format!("{prefix}{start_line}-{prefix}{end_line}")
    }
}

pub(crate) fn get_line_window_offsets(
    text: &str,
    line_starts: &[usize],
    start_line: Option<usize>,
    end_line: Option<usize>,
) -> Result<(usize, usize), String> {
    if let Some(s) = start_line
        && s < 1
    {
        return Err(format!("Invalid startLine: {s} (must be integer >= 1)"));
    }
    if let Some(e) = end_line
        && e < 1
    {
        return Err(format!("Invalid endLine: {e} (must be integer >= 1)"));
    }

    let total_lines = line_starts.len();
    let s_line = start_line.unwrap_or(1);
    if let Some(raw_end) = end_line
        && s_line > raw_end
    {
        return Err(format!(
            "Invalid line range: startLine ({s_line}) > endLine ({raw_end})"
        ));
    }

    let e_line = end_line.map_or(total_lines, |e| e.min(total_lines));
    if s_line > total_lines {
        return Ok((text.len(), text.len()));
    }

    let window_start = line_starts[s_line - 1];
    let window_end = if e_line < total_lines {
        line_starts[e_line]
    } else {
        text.len()
    };
    Ok((window_start, window_end))
}

pub(crate) fn format_char_level_mismatch_diagnostic(
    target_block: &str,
    candidate_block: &str,
    candidate_start_line: usize,
) -> String {
    let target_lines: Vec<&str> = target_block.split('\n').collect();
    let cand_lines: Vec<&str> = candidate_block.split('\n').collect();
    let common_count = target_lines.len().min(cand_lines.len());

    let (target_line, cand_line, line_num) =
        if let Some(idx) = (0..common_count).find(|&i| target_lines[i] != cand_lines[i]) {
            (target_lines[idx], cand_lines[idx], candidate_start_line + idx)
        } else if target_lines.len() != cand_lines.len() {
            let t_extra = target_lines.get(common_count).copied().unwrap_or("");
            let c_extra = cand_lines.get(common_count).copied().unwrap_or("");
            if t_extra.is_empty() && c_extra.is_empty() {
                let line_num = candidate_start_line + common_count;
                return if target_lines.len() > cand_lines.len() {
                    format!(
                        "Diff L{line_num}: {{-\\n-}} (target has extra trailing newline / blank line)"
                    )
                } else {
                    format!(
                        "Diff L{line_num}: {{+\\n+}} (file has extra trailing newline / blank line)"
                    )
                };
            }
            (t_extra, c_extra, candidate_start_line + common_count)
        } else {
            return String::new();
        };

    let t_chars: Vec<char> = target_line.chars().collect();
    let c_chars: Vec<char> = cand_line.chars().collect();
    let min_len = t_chars.len().min(c_chars.len());
    let prefix_len = t_chars
        .iter()
        .zip(c_chars.iter())
        .take_while(|(a, b)| a == b)
        .count();
    let suffix_len = t_chars
        .iter()
        .rev()
        .zip(c_chars.iter().rev())
        .take(min_len - prefix_len)
        .take_while(|(a, b)| a == b)
        .count();

    let raw_prefix: String = t_chars[..prefix_len].iter().collect();
    let removed: String = t_chars[prefix_len..t_chars.len() - suffix_len].iter().collect();
    let added: String = c_chars[prefix_len..c_chars.len() - suffix_len].iter().collect();
    let raw_suffix: String = t_chars[t_chars.len() - suffix_len..].iter().collect();

    let bounded_prefix = if raw_prefix.chars().count() <= MAX_CONTEXT_CHARS {
        raw_prefix
    } else {
        format!("...{}", slice_safe_chars_tail(&raw_prefix, MAX_CONTEXT_CHARS))
    };
    let bounded_suffix = if raw_suffix.chars().count() <= MAX_CONTEXT_CHARS {
        raw_suffix
    } else {
        format!("{}...", slice_safe_chars(&raw_suffix, MAX_CONTEXT_CHARS))
    };
    let bounded_removed = clip_chars_with_ellipsis(&removed, MAX_DIFF_SEGMENT_CHARS);
    let bounded_added = clip_chars_with_ellipsis(&added, MAX_DIFF_SEGMENT_CHARS);

    let mut mid = String::new();
    if !bounded_removed.is_empty() {
        mid.push_str(&format!("{{-{bounded_removed}-}}"));
    }
    if !bounded_added.is_empty() {
        mid.push_str(&format!("{{+{bounded_added}+}}"));
    }
    format!("Diff L{line_num}: {bounded_prefix}{mid}{bounded_suffix}")
}

pub(crate) fn detect_eof_trailing_newline_mismatch_hint(
    normalized_content: &str,
    norm_target: &str,
    window_start: usize,
    window_end: usize,
) -> Option<String> {
    let stripped = norm_target.strip_suffix('\n')?;
    if stripped.is_empty() {
        return None;
    }
    let window_slice = &normalized_content[window_start..window_end];
    if !normalized_content.ends_with('\n') {
        if window_end == normalized_content.len() && window_slice.ends_with(stripped) {
            return Some(
                "target has a trailing newline ('\\n') but the file ends without a trailing newline at EOF; omit the trailing '\\n' in target."
                    .to_string(),
            );
        }
        if normalized_content.ends_with(stripped) {
            return Some(
                "target has a trailing newline ('\\n') and the file ends without a trailing newline at EOF; omit the trailing '\\n' in target (and check startLine/endLine)."
                    .to_string(),
            );
        }
    } else if stripped.ends_with('\n')
        && !normalized_content.ends_with("\n\n")
        && window_end == normalized_content.len()
        && window_slice.ends_with(stripped)
    {
        return Some(
            "target has an extra trailing newline ('\\n') at EOF; remove the extra trailing '\\n' in target."
                .to_string(),
        );
    }
    None
}

fn extract_regex_literal_tokens(pattern: &str) -> Vec<String> {
    let chars: Vec<char> = pattern.chars().collect();
    let (mut runs, mut current, mut i) = (Vec::new(), String::new(), 0usize);
    let flush = |cur: &mut String, out: &mut Vec<String>| {
        let trimmed = cur.trim();
        if trimmed.chars().count() >= 2 && !out.iter().any(|s| s == trimmed) {
            out.push(trimmed.to_string());
        }
        cur.clear();
    };

    while i < chars.len() {
        match chars[i] {
            '\\' if i + 1 < chars.len() => {
                let esc = chars[i + 1];
                if esc.is_ascii_alphanumeric() {
                    flush(&mut current, &mut runs);
                } else {
                    current.push(esc);
                }
                i += 2;
            }
            '[' => {
                flush(&mut current, &mut runs);
                i += 1;
                while i < chars.len() && chars[i] != ']' {
                    i += if chars[i] == '\\' { 2 } else { 1 };
                }
                i = (i + 1).min(chars.len());
            }
            '(' if chars.get(i + 1) == Some(&'?') => {
                flush(&mut current, &mut runs);
                i += 2;
                while i < chars.len() && !matches!(chars[i], ':' | '>' | ')') {
                    i += 1;
                }
                i = (i + 1).min(chars.len());
            }
            '{' => {
                flush(&mut current, &mut runs);
                while i < chars.len() && chars[i] != '}' {
                    i += 1;
                }
                i = (i + 1).min(chars.len());
            }
            '(' | ')' | '|' | '^' | '$' | '.' | '+' | '\\' => {
                flush(&mut current, &mut runs);
                i += 1;
            }
            '*' | '?' => {
                current.pop();
                flush(&mut current, &mut runs);
                i += 1;
            }
            ch => {
                current.push(ch);
                i += 1;
            }
        }
    }
    flush(&mut current, &mut runs);
    runs.sort_by(|a, b| {
        b.chars()
            .any(char::is_alphanumeric)
            .cmp(&a.chars().any(char::is_alphanumeric))
            .then_with(|| b.chars().count().cmp(&a.chars().count()))
    });
    runs
}

fn score_lines_for_tokens(
    file_lines: &[&str],
    tokens: &[String],
    scan_start: usize,
    scan_end: usize,
    case_insensitive: bool,
) -> Option<usize> {
    if tokens.is_empty() || scan_start > scan_end || scan_end >= file_lines.len() {
        return None;
    }
    let probe: Vec<(String, usize)> = tokens
        .iter()
        .take(8)
        .map(|t| {
            let key = if case_insensitive { t.to_lowercase() } else { t.clone() };
            (key, t.chars().count())
        })
        .collect();

    let mut best: Option<(usize, usize)> = None;
    for (idx, &raw_line) in file_lines.iter().enumerate().take(scan_end + 1).skip(scan_start) {
        if raw_line.trim().is_empty() {
            continue;
        }
        let haystack: Cow<'_, str> = if case_insensitive {
            Cow::Owned(raw_line.to_lowercase())
        } else {
            Cow::Borrowed(raw_line)
        };
        let score: usize = probe
            .iter()
            .enumerate()
            .filter(|(_, (tok, _))| haystack.contains(tok.as_str()))
            .map(|(pos, (_, weight))| *weight + usize::from(pos == 0) * 2)
            .sum();
        if score > 0 && best.is_none_or(|(_, best_score)| score > best_score) {
            best = Some((idx + 1, score));
        }
    }
    best.map(|(line_num, _)| line_num)
}

pub(crate) fn find_best_line_for_regex_pattern(
    file_lines: &[&str],
    pattern: &str,
    scan_start: usize,
    scan_end: usize,
    case_insensitive: bool,
) -> Option<usize> {
    if file_lines.is_empty() || scan_start > scan_end {
        return None;
    }
    let clamped_end = scan_end.min(file_lines.len() - 1);
    if scan_start > clamped_end {
        return None;
    }
    let tokens = extract_regex_literal_tokens(pattern);
    if tokens.is_empty() {
        return None;
    }
    let mut subtokens: Vec<String> = Vec::new();
    for tok in &tokens {
        for part in tok.split(|c: char| !c.is_alphanumeric() && c != '_') {
            if part.chars().count() >= 3 && !subtokens.iter().any(|s| s == part) {
                subtokens.push(part.to_string());
            }
        }
    }
    subtokens.sort_by_key(|s| Reverse(s.chars().count()));

    let mut attempts = vec![(&tokens, case_insensitive), (&subtokens, case_insensitive)];
    if !case_insensitive {
        attempts.push((&tokens, true));
        attempts.push((&subtokens, true));
    }
    attempts
        .into_iter()
        .find_map(|(toks, ci)| score_lines_for_tokens(file_lines, toks, scan_start, clamped_end, ci))
}
