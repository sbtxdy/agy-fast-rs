//! Compact unified diff generation powered by `similar::TextDiff`.

use crate::types::{PlanKind, PlannedWrite};
use agyrs_core::budget::{TruncateMode, fit_sections_to_byte_budget};
use similar::TextDiff;

const LARGE_WHOLE_FILE_DIFF_LINES: usize = 60;
const LARGE_WHOLE_FILE_DIFF_BYTES: usize = 2_400;
const LARGE_WHOLE_FILE_PREVIEW_LINES: usize = 16;

fn build_compact_unified_diff(
    old_text: &str,
    new_text: &str,
    old_label: &str,
    new_label: &str,
) -> String {
    let old_norm = old_text.replace("\r\n", "\n");
    let new_norm = new_text.replace("\r\n", "\n");
    if old_norm == new_norm {
        return String::new();
    }
    let diff = TextDiff::from_lines(&old_norm, &new_norm);
    let rendered = diff
        .unified_diff()
        .context_radius(2)
        .missing_newline_hint(false)
        .header(old_label, new_label)
        .to_string();
    rendered.trim_end_matches('\n').to_string()
}

fn format_compact_whole_file_diff(
    text: &str,
    old_label: &str,
    new_label: &str,
    is_created: bool,
) -> String {
    let norm = text.replace("\r\n", "\n");
    let trimmed = norm.strip_suffix('\n').unwrap_or(&norm);
    let lines: Vec<&str> = if trimmed.is_empty() {
        Vec::new()
    } else {
        trimmed.split('\n').collect()
    };

    if lines.len() <= LARGE_WHOLE_FILE_DIFF_LINES && text.len() <= LARGE_WHOLE_FILE_DIFF_BYTES {
        return if is_created {
            build_compact_unified_diff("", &norm, old_label, new_label)
        } else {
            build_compact_unified_diff(&norm, "", old_label, new_label)
        };
    }

    let sigil = if is_created { '+' } else { '-' };
    let kind = if is_created { "created" } else { "deleted" };
    let range_hdr = if is_created {
        format!("@@ -0,0 +1,{} @@", lines.len())
    } else {
        format!("@@ -1,{} +0,0 @@", lines.len())
    };
    let mut out = vec![
        format!("--- {old_label}"),
        format!("+++ {new_label}"),
        range_hdr,
    ];
    for &line in lines.iter().take(LARGE_WHOLE_FILE_PREVIEW_LINES) {
        out.push(format!("{sigil}{line}"));
    }
    let omitted = lines.len().saturating_sub(LARGE_WHOLE_FILE_PREVIEW_LINES);
    if omitted > 0 {
        out.push(format!(
            "... (+{omitted} more {kind} lines omitted; total {} lines)",
            lines.len()
        ));
    }
    out.join("\n")
}

pub(crate) fn build_plans_diff_section(plans: &[PlannedWrite], max_diff_bytes: usize) -> String {
    let mut blocks = Vec::new();
    for p in plans {
        if p.is_no_op {
            continue;
        }
        match p.kind {
            PlanKind::Delete => {
                if let Some(old_text) = p.diff_old_text.as_deref() {
                    let d = format_compact_whole_file_diff(
                        old_text,
                        &format!("a/{}", p.rel_path),
                        "/dev/null",
                        false,
                    );
                    if !d.is_empty() {
                        blocks.push(d);
                    }
                } else {
                    blocks.push(format!(
                        "--- a/{}\n+++ /dev/null\n(binary or symlink deleted)",
                        p.rel_path
                    ));
                }
            }
            PlanKind::Rename => {
                let rename_rel = p.rename_rel_path.as_deref().unwrap_or(&p.rel_path);
                let header = format!("rename from {}\nrename to {rename_rel}", p.rel_path);
                if let (Some(old_text), Some(new_text)) =
                    (p.diff_old_text.as_deref(), p.diff_new_text.as_deref())
                    && old_text != new_text
                {
                    let d = build_compact_unified_diff(
                        old_text,
                        new_text,
                        &format!("a/{}", p.rel_path),
                        &format!("b/{rename_rel}"),
                    );
                    if !d.is_empty() {
                        blocks.push(format!("{header}\n{d}"));
                    } else {
                        blocks.push(header);
                    }
                } else {
                    blocks.push(header);
                }
            }
            PlanKind::Write => {
                if p.created {
                    let text = p.diff_new_text.as_deref().unwrap_or("");
                    let d = format_compact_whole_file_diff(
                        text,
                        "/dev/null",
                        &format!("b/{}", p.rel_path),
                        true,
                    );
                    if !d.is_empty() {
                        blocks.push(d);
                    }
                } else if let (Some(old_text), Some(new_text)) =
                    (p.diff_old_text.as_deref(), p.diff_new_text.as_deref())
                {
                    let d = build_compact_unified_diff(
                        old_text,
                        new_text,
                        &format!("a/{}", p.rel_path),
                        &format!("b/{}", p.rel_path),
                    );
                    if !d.is_empty() {
                        blocks.push(d);
                    }
                }
            }
        }
    }

    if blocks.is_empty() {
        return String::new();
    }
    let prefix = "\n\nDiff:\n";
    let body_budget = max_diff_bytes.saturating_sub(prefix.len());
    if body_budget < 64 {
        return String::new();
    }
    let fitted = fit_sections_to_byte_budget(
        &blocks,
        body_budget,
        body_budget,
        "\n\n",
        TruncateMode::Head,
    );
    if fitted.is_empty() {
        String::new()
    } else {
        format!("{prefix}{fitted}")
    }
}
