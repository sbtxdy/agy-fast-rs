//! Phase 3 output rendering, unified diff formatting, and post-commit inline verification.

pub(crate) mod diff;
pub(crate) mod format;
pub(crate) mod inline_verify;

use crate::plan::syntax_check::SyntaxWarningEntry;
use crate::render::diff::build_plans_diff_section;
use crate::render::format::{
    SummaryOmitReason, compact_summary_lines_to_bytes, format_syntax_warnings_section,
};
use crate::types::PlannedWrite;
use agyrs_core::ToolOutput;
use agyrs_core::budget::{clamp_output_to_bytes, truncate_with_byte_notice};

pub(crate) struct SuccessFormatParams<'a> {
    pub(crate) dry_run: bool,
    pub(crate) show_diff: bool,
    pub(crate) plans: &'a [PlannedWrite],
    pub(crate) header: &'a str,
    pub(crate) applied_full: &'a str,
    pub(crate) summary_lines: &'a [String],
    pub(crate) no_op_count: usize,
    pub(crate) syntax_warnings: &'a [SyntaxWarningEntry],
    pub(crate) max_bytes: usize,
}

pub(crate) fn render_syntax_warnings_budgeted(
    warnings: &[SyntaxWarningEntry],
    max_bytes: usize,
    share_pct: usize,
    min_budget: usize,
    upper_cap: usize,
) -> String {
    if warnings.is_empty() {
        return String::new();
    }
    let warnings_budget =
        ((max_bytes * share_pct) / 100).clamp(min_budget.min(upper_cap), upper_cap);
    format_syntax_warnings_section(warnings, warnings_budget)
}

pub(crate) fn format_success_without_verify(params: &SuccessFormatParams<'_>) -> ToolOutput {
    if !params.show_diff {
        if params.syntax_warnings.is_empty() {
            return clamp_output_to_bytes(
                ToolOutput::ok(truncate_with_byte_notice(
                    params.applied_full,
                    params.max_bytes,
                )),
                params.max_bytes,
            );
        }
        let header_floor = params.header.len().min(params.max_bytes / 2) + 32;
        let warnings_upper = params.max_bytes.saturating_sub(header_floor);
        let warnings_section = render_syntax_warnings_budgeted(
            params.syntax_warnings,
            params.max_bytes,
            40,
            160,
            warnings_upper,
        );
        let applied_budget = params
            .max_bytes
            .saturating_sub(warnings_section.len())
            .max(64);
        let applied_section = if params.applied_full.len() <= applied_budget {
            params.applied_full.to_string()
        } else {
            compact_summary_lines_to_bytes(
                params.header,
                params.summary_lines,
                params.no_op_count,
                applied_budget,
                params.dry_run,
                SummaryOmitReason::SyntaxWarnings,
            )
        };
        let full_text = format!("{applied_section}{warnings_section}");
        return clamp_output_to_bytes(ToolOutput::ok(full_text), params.max_bytes);
    }

    let header_floor = params.header.len().min(params.max_bytes / 2) + 32;
    let warnings_upper = params.max_bytes.saturating_sub(header_floor);
    let warnings_section = render_syntax_warnings_budgeted(
        params.syntax_warnings,
        params.max_bytes,
        30,
        160,
        warnings_upper,
    );
    let budget_without_warnings = params.max_bytes.saturating_sub(warnings_section.len());

    let applied_section = compact_summary_lines_to_bytes(
        params.header,
        params.summary_lines,
        params.no_op_count,
        ((budget_without_warnings * 4) / 10).max(128),
        params.dry_run,
        SummaryOmitReason::Diff,
    );
    let chosen_applied = if params.applied_full.len() <= budget_without_warnings.saturating_sub(256)
    {
        params.applied_full.to_string()
    } else {
        applied_section
    };
    let rem_for_diff = budget_without_warnings.saturating_sub(chosen_applied.len());
    let fitted_diff = if rem_for_diff >= 120 {
        build_plans_diff_section(params.plans, rem_for_diff)
    } else {
        String::new()
    };
    let full_text = format!("{chosen_applied}{fitted_diff}{warnings_section}");
    clamp_output_to_bytes(ToolOutput::ok(full_text), params.max_bytes)
}
