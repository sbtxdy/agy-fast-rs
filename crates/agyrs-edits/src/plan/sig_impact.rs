//! Lightweight post-edit exported-API signature change detection using `AstAnalyzer`.
//!
//! Runs strictly on in-memory before/after text from already-planned writes (zero extra disk I/O
//! and zero cross-crate dependency on `agyrs-analyze`). Emits a single-line hint only when an
//! exported symbol's signature changes or disappears, guiding callers to run `diff_impact`.

use crate::types::{CasMetadata, PlanKind, PlannedWrite};
use agyrs_core::lang::is_code_file_for_callers;
use agyrs_core::workspace::{FileAstCache, FileFingerprint};
use agyrs_core::{AstAnalyzer, AstBundleRequest, OutlineSymbol};
use rayon::prelude::*;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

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

fn fingerprint_from_cas_meta(meta: &CasMetadata) -> FileFingerprint {
    let mtime_ns = meta
        .modified
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i128)
        .unwrap_or(0);
    FileFingerprint {
        len: meta.len,
        mtime_ns,
    }
}

fn is_eligible_for_sig_impact(plan: &PlannedWrite, analyzer: &dyn AstAnalyzer) -> bool {
    if plan.kind == PlanKind::Delete || plan.created || plan.is_no_op || plan.hunk_count == 0 {
        return false;
    }
    let target_path = plan
        .rename_target_path
        .as_deref()
        .unwrap_or(&plan.write_target_path);
    if !is_code_file_for_callers(target_path) || !analyzer.is_supported_path(target_path) {
        return false;
    }
    let (Some(old_text), Some(new_text)) =
        (plan.diff_old_text.as_deref(), plan.diff_new_text.as_deref())
    else {
        return false;
    };
    old_text.len() <= MAX_SIG_IMPACT_FILE_BYTES && new_text.len() <= MAX_SIG_IMPACT_FILE_BYTES
}

/// Snapshots pre-edit cached symbols from `ast_cache` BEFORE `notify_paths_mutated`
/// invalidates them, avoiding redundant Tree-sitter parses of the unchanged "before" text.
pub(crate) fn prefetch_cached_old_symbols(
    plans: &[PlannedWrite],
    analyzer: &dyn AstAnalyzer,
    ast_cache: &FileAstCache,
) -> Vec<Option<Arc<Vec<OutlineSymbol>>>> {
    let want = AstBundleRequest {
        symbols: true,
        noise_spans: false,
        imports: false,
    };
    let mut out = Vec::new();
    for plan in plans {
        if out.len() >= MAX_SIG_IMPACT_FILES {
            break;
        }
        if !is_eligible_for_sig_impact(plan, analyzer) {
            continue;
        }
        let target_path = plan
            .rename_target_path
            .as_deref()
            .unwrap_or(&plan.write_target_path);
        let cached = if plan.original_symlink_target.is_none()
            && plan.write_target_path.extension() == target_path.extension()
            && let Some(meta) = plan.original_meta.as_ref()
        {
            let fp = fingerprint_from_cas_meta(meta);
            ast_cache
                .get_cached_bundle_canonical(&plan.write_target_path, fp, want)
                .and_then(|b| b.symbols)
        } else {
            None
        };
        out.push(cached);
    }
    out
}

fn compute_plan_sig_deltas(
    plan: &PlannedWrite,
    analyzer: &dyn AstAnalyzer,
    cached_old_syms: Option<&Vec<OutlineSymbol>>,
    warm_ast_cache: Option<&FileAstCache>,
) -> Vec<ExportedSigDelta> {
    let (Some(old_text), Some(new_text)) =
        (plan.diff_old_text.as_deref(), plan.diff_new_text.as_deref())
    else {
        return Vec::new();
    };
    if old_text == new_text {
        return Vec::new();
    }
    let target_path = plan
        .rename_target_path
        .as_deref()
        .unwrap_or(&plan.write_target_path);

    let owned_old_syms;
    let old_syms: &[OutlineSymbol] = if let Some(cached) = cached_old_syms {
        cached.as_slice()
    } else {
        owned_old_syms = analyzer.extract_symbols_from_str(target_path, old_text);
        &owned_old_syms
    };
    let old_map = collect_exported_map(old_syms, old_text);
    if old_map.is_empty() {
        return Vec::new();
    }

    let new_syms = analyzer.extract_symbols_from_str(target_path, new_text);
    let new_map = collect_exported_map(&new_syms, new_text);

    // Warm FileAstCache with the freshly parsed post-edit symbols so subsequent
    // `apply_edits`, `quick_outline`, `batch_search`, and `diff_impact` avoid re-parsing.
    if let Some(cache) = warm_ast_cache
        && plan.kind == PlanKind::Write
        && plan.original_symlink_target.is_none()
        && !new_text.contains('\r')
        && let Ok(meta) = std::fs::metadata(target_path)
        && meta.len() == plan.new_bytes.len() as u64
    {
        let new_fp = FileFingerprint::from_metadata(&meta);
        cache.put_outline_canonical(target_path, new_fp, Arc::from(new_text), Arc::new(new_syms));
    }

    let display_path = plan.rename_rel_path.as_deref().unwrap_or(&plan.rel_path);
    let mut deltas = Vec::new();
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
    deltas
}

/// Detect exported symbol signature changes or removals across modified code files.
pub(crate) fn collect_exported_sig_deltas(
    plans: &[PlannedWrite],
    analyzer: &dyn AstAnalyzer,
    cached_old_syms: &[Option<Arc<Vec<OutlineSymbol>>>],
    warm_ast_cache: Option<&FileAstCache>,
) -> Vec<ExportedSigDelta> {
    let candidates: Vec<(usize, &PlannedWrite)> = plans
        .iter()
        .filter(|plan| is_eligible_for_sig_impact(plan, analyzer))
        .take(MAX_SIG_IMPACT_FILES)
        .enumerate()
        .collect();
    if candidates.is_empty() {
        return Vec::new();
    }

    let inspect_one = |(idx, plan): &(usize, &PlannedWrite)| -> Vec<ExportedSigDelta> {
        let cached_old = cached_old_syms.get(*idx).and_then(|opt| opt.as_deref());
        compute_plan_sig_deltas(plan, analyzer, cached_old, warm_ast_cache)
    };

    let per_file: Vec<Vec<ExportedSigDelta>> = if candidates.len() >= 4 {
        candidates.par_iter().map(inspect_one).collect()
    } else {
        candidates.iter().map(inspect_one).collect()
    };
    per_file.into_iter().flatten().collect()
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
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}
