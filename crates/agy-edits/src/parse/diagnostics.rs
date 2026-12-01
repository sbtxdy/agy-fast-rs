//! Strict unknown-key rejection with `did you mean` suggestions for `apply_edits` parsing.

use serde_json::{Map, Value};

pub const TOP_LEVEL_KEYS: &[&str] = &[
    "cwd",
    "edits",
    "dryRun",
    "bestEffort",
    "showDiff",
    "syntaxCheck",
    "rollbackOnVerifyFail",
    "verify",
    "verifyTimeoutSec",
    "maxVerifyChars",
];

// Host-injected metadata allowed silently on top-level MCP tool calls.
pub(crate) const TOP_LEVEL_EXTRA_ALLOWED: &[&str] = &["toolSummary"];

pub const VERIFY_SPEC_KEYS: &[&str] = &["command", "cwd", "timeoutSec"];

pub const EDIT_ENTRY_KEYS: &[&str] = &[
    "path",
    "hunks",
    "create",
    "overwrite",
    "delete",
    "renameTo",
];

pub const HUNK_KEYS: &[&str] = &[
    "target",
    "replacement",
    "endTarget",
    "insert",
    "startLine",
    "endLine",
    "replaceAll",
    "ignoreIndentation",
    "regex",
    "regexFlags",
];

// Preserves accepted legacy aliases (`oldText`/`old_string`, `newText`/`new_string`).
const HUNK_EXTRA_ALLOWED: &[&str] = &["oldText", "old_string", "newText", "new_string"];

const HUNK_ALIAS_FOLDED_HINTS: &[(&str, &str)] = &[
    ("oldtext", "target"),
    ("oldstring", "target"),
    ("newtext", "replacement"),
    ("newstring", "replacement"),
];

fn fold_key_ident(key: &str) -> String {
    key.chars()
        .filter(|&c| c != '_' && c != '-')
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn damerau_levenshtein(a: &[char], b: &[char]) -> usize {
    let (m, n) = (a.len(), b.len());
    if m == 0 {
        return n;
    }
    if n == 0 {
        return m;
    }
    let mut prev_prev = vec![0usize; n + 1];
    let mut prev: Vec<usize> = (0..=n).collect();
    let mut curr = vec![0usize; n + 1];

    for i in 1..=m {
        curr[0] = i;
        for j in 1..=n {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut best = (prev[j] + 1).min(curr[j - 1] + 1).min(prev[j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(prev_prev[j - 2] + 1);
            }
            curr[j] = best;
        }
        std::mem::swap(&mut prev_prev, &mut prev);
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[n]
}

fn suggest_known_key(
    unknown: &str,
    candidates: &[&'static str],
    extra_folded_hints: &[(&str, &'static str)],
) -> Option<&'static str> {
    let folded = fold_key_ident(unknown);
    if folded.is_empty() {
        return None;
    }
    if let Some(&cand) = candidates.iter().find(|&&c| fold_key_ident(c) == folded) {
        return Some(cand);
    }
    if let Some(&(_, canonical)) = extra_folded_hints.iter().find(|&&(h, _)| h == folded) {
        return Some(canonical);
    }

    let u_chars: Vec<char> = folded.chars().collect();
    let mut best: Option<(&'static str, usize)> = None;
    for &cand in candidates {
        let c_chars: Vec<char> = fold_key_ident(cand).chars().collect();
        let max_dist = match u_chars.len().min(c_chars.len()) {
            0..=2 => 0,
            3..=4 => 1,
            5..=8 => 2,
            _ => 3,
        };
        if max_dist == 0 || u_chars.len().abs_diff(c_chars.len()) > max_dist {
            continue;
        }
        let dist = damerau_levenshtein(&u_chars, &c_chars);
        if dist <= max_dist && best.is_none_or(|(_, best_dist)| dist < best_dist) {
            best = Some((cand, dist));
        }
    }
    best.map(|(cand, _)| cand)
}

pub(crate) fn collect_unknown_key_errors(
    obj: &Map<String, Value>,
    suggest_candidates: &[&'static str],
    extra_allowed: &[&str],
    extra_folded_hints: &[(&str, &'static str)],
    key_prefix: &str,
) -> Vec<String> {
    let mut errors = Vec::new();
    for key in obj.keys() {
        if suggest_candidates.contains(&key.as_str()) || extra_allowed.contains(&key.as_str()) {
            continue;
        }
        let display_key = if key_prefix.is_empty() {
            key.clone()
        } else {
            format!("{key_prefix}{key}")
        };
        if let Some(suggestion) = suggest_known_key(key, suggest_candidates, extra_folded_hints) {
            errors.push(format!(
                "Unknown parameter '{display_key}' (did you mean '{suggestion}'?)"
            ));
        } else {
            errors.push(format!("Unknown parameter '{display_key}'"));
        }
    }
    errors
}

pub(crate) fn collect_unknown_hunk_key_errors(obj: &Map<String, Value>) -> Vec<String> {
    collect_unknown_key_errors(
        obj,
        HUNK_KEYS,
        HUNK_EXTRA_ALLOWED,
        HUNK_ALIAS_FOLDED_HINTS,
        "",
    )
}
