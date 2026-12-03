//! Lightweight post-edit exported-API signature change detection using `AstAnalyzer`.
//!
//! Runs strictly on in-memory before/after text from already-planned writes (zero extra disk I/O
//! and zero cross-crate dependency on `agyrs-analyze`). Emits a single-line hint only when an
//! exported symbol's signature changes or disappears, guiding callers to run `diff_impact`.

use crate::types::{PlanKind, PlannedWrite};
use agyrs_core::lang::is_code_file_for_callers;
use agyrs_core::{AstAnalyzer, OutlineSymbol};
use std::collections::{BTreeMap, HashSet};

const MAX_SIG_IMPACT_FILES: usize = 12;
const MAX_SIG_IMPACT_FILE_BYTES: usize = 512 * 1024;
const MAX_DISPLAY_ITEMS: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExportedSigDelta {
    pub(crate) rel_path: String,
    pub(crate) symbol: String,
    pub(crate) kind_tag: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ExportedEntry {
    qualified_name: String,
    fingerprint: String,
}

/// Detect exported symbol signature changes or removals across modified code files.
pub(crate) fn collect_exported_sig_deltas(
    plans: &[PlannedWrite],
    analyzer: &dyn AstAnalyzer,
) -> Vec<ExportedSigDelta> {
    let mut deltas = Vec::new();
    let mut inspected = 0usize;

    for plan in plans {
        if inspected >= MAX_SIG_IMPACT_FILES {
            break;
        }
        if plan.kind == PlanKind::Delete || plan.created || plan.is_no_op || plan.hunk_count == 0 {
            continue;
        }
        let target_path = plan
            .rename_target_path
            .as_deref()
            .unwrap_or(&plan.write_target_path);
        if !is_code_file_for_callers(target_path) || !analyzer.is_supported_path(target_path) {
            continue;
        }
        let (Some(old_text), Some(new_text)) =
            (plan.diff_old_text.as_deref(), plan.diff_new_text.as_deref())
        else {
            continue;
        };
        if old_text.len() > MAX_SIG_IMPACT_FILE_BYTES || new_text.len() > MAX_SIG_IMPACT_FILE_BYTES
        {
            continue;
        }
        inspected += 1;

        let old_syms = analyzer.extract_symbols_from_str(target_path, old_text);
        let new_syms = analyzer.extract_symbols_from_str(target_path, new_text);
        let old_map = collect_exported_map(&old_syms, old_text);
        if old_map.is_empty() {
            continue;
        }
        let new_map = collect_exported_map(&new_syms, new_text);
        let display_path = plan.rename_rel_path.as_deref().unwrap_or(&plan.rel_path);

        for (key, old_sigs) in &old_map {
            match new_map.get(key) {
                None => {
                    deltas.push(ExportedSigDelta {
                        rel_path: display_path.to_string(),
                        symbol: key.0.clone(),
                        kind_tag: "removed",
                    });
                }
                Some(new_sigs) if old_sigs != new_sigs => {
                    deltas.push(ExportedSigDelta {
                        rel_path: display_path.to_string(),
                        symbol: key.0.clone(),
                        kind_tag: "sig changed",
                    });
                }
                Some(_) => {}
            }
        }
    }

    deltas
}

/// Format a compact single-line API-impact hint if `deltas` is non-empty and fits `max_bytes`.
pub(crate) fn format_sig_impact_hint(deltas: &[ExportedSigDelta], max_bytes: usize) -> String {
    if deltas.is_empty() || max_bytes < 80 {
        return String::new();
    }
    let mut items = Vec::with_capacity(MAX_DISPLAY_ITEMS.min(deltas.len()));
    let mut seen = HashSet::new();
    for d in deltas {
        let label = format!("{}:{} [{}]", d.rel_path, d.symbol, d.kind_tag);
        if seen.insert(label.clone()) {
            items.push(label);
            if items.len() == MAX_DISPLAY_ITEMS {
                break;
            }
        }
    }
    let total = deltas.len();
    let suffix = if total > items.len() {
        format!(", +{} more", total - items.len())
    } else {
        String::new()
    };
    let line = format!(
        "\n[api-impact: {total} exported symbol(s) changed/removed: {}{suffix} — run diff_impact to check callers]",
        items.join(", ")
    );
    if line.len() <= max_bytes {
        line
    } else {
        let short = format!(
            "\n[api-impact: {total} exported symbol(s) changed/removed — run diff_impact to check callers]"
        );
        if short.len() <= max_bytes {
            short
        } else {
            String::new()
        }
    }
}

fn collect_exported_map(
    symbols: &[OutlineSymbol],
    source: &str,
) -> BTreeMap<(String, String), Vec<String>> {
    let lines: Vec<&str> = source.lines().collect();
    let mut entries = Vec::new();
    flatten_exported(symbols, &lines, None, &mut entries);
    let mut map: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    for (kind, entry) in entries {
        map.entry((entry.qualified_name, kind))
            .or_default()
            .push(entry.fingerprint);
    }
    for sigs in map.values_mut() {
        sigs.sort();
    }
    map
}

fn is_container_only_kind(kind: &str) -> bool {
    matches!(
        kind.to_ascii_lowercase().as_str(),
        "mod" | "module" | "namespace" | "impl" | "package"
    )
}

fn flatten_exported(
    symbols: &[OutlineSymbol],
    lines: &[&str],
    parent: Option<&str>,
    out: &mut Vec<(String, ExportedEntry)>,
) {
    for sym in symbols {
        let qualified = match parent {
            Some(p) => format!("{p}::{}", sym.name),
            None => sym.name.clone(),
        };
        if sym.exported && !is_container_only_kind(&sym.kind) {
            let fingerprint = build_signature_fingerprint(sym, lines);
            out.push((
                sym.kind.clone(),
                ExportedEntry {
                    qualified_name: qualified.clone(),
                    fingerprint,
                },
            ));
        }
        if !sym.children.is_empty() {
            flatten_exported(&sym.children, lines, Some(qualified.as_str()), out);
        }
    }
}

fn build_signature_fingerprint(sym: &OutlineSymbol, lines: &[&str]) -> String {
    let decl_idx = sym.decl_line_or_start().saturating_sub(1);
    let end_idx = sym.end_line.max(sym.decl_line_or_start()).min(lines.len());
    let max_idx = (decl_idx + 8).min(end_idx);

    let mut header = String::new();
    if decl_idx < max_idx {
        let first_trimmed = lines[decl_idx].trim_start();
        let is_python_decl = first_trimmed.starts_with("def ")
            || first_trimmed.starts_with("async def ")
            || first_trimmed.starts_with("class ");
        let is_value_binding = matches!(
            sym.kind.to_ascii_lowercase().as_str(),
            "const" | "static" | "var" | "variable"
        );
        let mut paren_depth = 0usize;
        let mut angle_depth = 0usize;
        let mut bracket_depth = 0usize;
        let mut saw_paren = false;
        'outer: for &line in &lines[decl_idx..max_idx] {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if !header.is_empty() {
                header.push(' ');
            }
            let chars: Vec<char> = trimmed.chars().collect();
            let mut in_quote: Option<char> = None;
            let mut escaped = false;
            let mut idx = 0usize;
            while idx < chars.len() {
                let ch = chars[idx];
                if let Some(q) = in_quote {
                    header.push(ch);
                    if escaped {
                        escaped = false;
                    } else if ch == '\\' {
                        escaped = true;
                    } else if ch == q {
                        in_quote = None;
                    }
                    idx += 1;
                    continue;
                }
                if ch == '/' && chars.get(idx + 1) == Some(&'/') {
                    break;
                }
                if ch == '"' || ch == '`' {
                    in_quote = Some(ch);
                    header.push(ch);
                    idx += 1;
                    continue;
                }
                let next = chars.get(idx + 1).copied();
                let prev = idx.checked_sub(1).and_then(|p| chars.get(p).copied());
                match ch {
                    '(' => {
                        paren_depth += 1;
                        saw_paren = true;
                        header.push(ch);
                    }
                    ')' => {
                        paren_depth = paren_depth.saturating_sub(1);
                        header.push(ch);
                    }
                    '<' if !matches!(next, Some('<' | '=')) => {
                        angle_depth += 1;
                        header.push(ch);
                    }
                    '>' if prev != Some('-') && !matches!(next, Some('>' | '=')) => {
                        angle_depth = angle_depth.saturating_sub(1);
                        header.push(ch);
                    }
                    '[' => {
                        bracket_depth += 1;
                        header.push(ch);
                    }
                    ']' => {
                        bracket_depth = bracket_depth.saturating_sub(1);
                        header.push(ch);
                    }
                    '=' if is_value_binding
                        && next != Some('=')
                        && prev != Some('!')
                        && paren_depth == 0
                        && angle_depth == 0
                        && bracket_depth == 0 =>
                    {
                        break 'outer;
                    }
                    '{' | ';' if paren_depth == 0 && angle_depth == 0 && bracket_depth == 0 => {
                        break 'outer;
                    }
                    ':' if is_python_decl
                        && (saw_paren || first_trimmed.starts_with("class "))
                        && paren_depth == 0
                        && angle_depth == 0
                        && bracket_depth == 0 =>
                    {
                        break 'outer;
                    }
                    _ => header.push(ch),
                }
                idx += 1;
            }
        }
    }

    let normalized_header = collapse_ws(&header);
    if sym.fields.is_empty() {
        normalized_header
    } else {
        let normalized_fields: Vec<String> = sym.fields.iter().map(|f| collapse_ws(f)).collect();
        format!("{normalized_header} | {}", normalized_fields.join("; "))
    }
}

fn collapse_ws(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_space = false;
    for ch in input.chars() {
        if ch.is_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}
