//! Post-commit inline `verify` execution, rollback-on-failure glue, and budget-aware rendering.

use crate::commit::file_lock::{
    DEFAULT_LOCK_TIMEOUT, acquire_for_paths_with_timeout, collect_plan_lock_paths,
};
use crate::commit::transaction::{
    CommitReceipt, RollbackFailure, commit_mutex, rollback_committed_receipt,
};
use crate::plan::syntax_check::SyntaxWarningEntry;
use crate::render::diff::build_plans_diff_section;
use crate::render::format::{
    SummaryOmitReason, compact_summary_lines_to_bytes, format_applied_summary_compact,
};
use crate::render::{render_cleanup_warnings_budgeted, render_syntax_warnings_budgeted};
use crate::types::{PlannedWrite, VerifySpec};
use agyrs_core::ToolOutput;
use agyrs_core::budget::{clamp_output_to_bytes, truncate_with_byte_notice};
use agyrs_core::paths::resolve_path;
use agyrs_verify::{execute_and_prepare_verify, render_prepared_to_bytes};
use std::path::{Path, PathBuf};

pub(crate) struct InlineVerifyContext<'a> {
    pub(crate) spec: &'a VerifySpec,
    pub(crate) base_cwd: &'a Path,
    pub(crate) verify_timeout_sec: u64,
    pub(crate) max_verify_chars: usize,
    pub(crate) show_diff: bool,
    pub(crate) rollback_on_verify_fail: bool,
    pub(crate) commit_receipt: Option<&'a CommitReceipt>,
    pub(crate) plans: &'a [PlannedWrite],
    pub(crate) header: &'a str,
    pub(crate) applied_full: &'a str,
    pub(crate) summary_lines: &'a [String],
    pub(crate) no_op_count: usize,
    pub(crate) syntax_warnings: &'a [SyntaxWarningEntry],
    pub(crate) max_bytes: usize,
}

fn format_incomplete_verify_rollback_header(
    rollback_failures: &[RollbackFailure],
    max_bytes: usize,
) -> String {
    let prefix = format!(
        "Verify failed — incomplete rollback ({} rollback failure(s)) [effects: unknown — inspect disk state before retrying]: ",
        rollback_failures.len()
    );
    let details = rollback_failures
        .iter()
        .map(|r| format!("{}: {}", r.path, r.reason))
        .collect::<Vec<_>>()
        .join("; ");
    let full = format!("{prefix}{details}");
    if full.len() <= max_bytes {
        return full;
    }
    truncate_with_byte_notice(&full, max_bytes)
}

pub(crate) async fn run_inline_verify(ctx: InlineVerifyContext<'_>) -> ToolOutput {
    let verify_cwd = ctx.spec.cwd.as_deref().map_or_else(
        || ctx.base_cwd.to_path_buf(),
        |c| resolve_path(c, ctx.base_cwd),
    );
    let timeout_ms = ctx.verify_timeout_sec.saturating_mul(1_000);

    let executed =
        execute_and_prepare_verify(&ctx.spec.command, &verify_cwd, timeout_ms, ctx.max_bytes).await;
    let passed = executed.passed;
    let failed = !passed;
    let verify_prefix = if failed && !ctx.rollback_on_verify_fail {
        format!(
            "\n\nVerify [{} in {}ms] `{}` [effects: applied — edits committed; do NOT re-apply, fix forward]:\n",
            executed.status, executed.duration_ms, executed.display_cmd
        )
    } else {
        format!(
            "\n\nVerify [{} in {}ms] `{}`:\n",
            executed.status, executed.duration_ms, executed.display_cmd
        )
    };
    let prepared = executed.prepared;

    if failed
        && ctx.rollback_on_verify_fail
        && let Some(receipt) = ctx.commit_receipt
    {
        let rollback_failures = {
            let _guard = commit_mutex().lock().await;
            let lock_paths = collect_plan_lock_paths(ctx.plans);
            let lock_res = tokio::task::spawn_blocking(move || {
                let refs: Vec<&Path> = lock_paths.iter().map(PathBuf::as_path).collect();
                acquire_for_paths_with_timeout(&refs, DEFAULT_LOCK_TIMEOUT)
            })
            .await
            .unwrap_or_else(|join_err| Err(format!("Failed to join edit lock task: {join_err}")));
            match lock_res {
                Ok(_file_locks) => rollback_committed_receipt(receipt, ctx.plans),
                Err(lock_err) => vec![RollbackFailure {
                    path: "edit-lock".to_string(),
                    reason: lock_err,
                }],
            }
        };
        let written_count = ctx.plans.len().saturating_sub(ctx.no_op_count);
        let rollback_header = if rollback_failures.is_empty() {
            format!(
                "Verify failed — rolled back {written_count} file(s) to pre-edit state. [effects: none]"
            )
        } else {
            format_incomplete_verify_rollback_header(
                &rollback_failures,
                (ctx.max_bytes / 2).max(128),
            )
        };
        let raw_avail_verify_bytes = ctx
            .max_bytes
            .saturating_sub(rollback_header.len() + verify_prefix.len());
        let max_verify_body_bytes = raw_avail_verify_bytes.max(128);
        let formatted =
            render_prepared_to_bytes(&prepared, ctx.max_verify_chars, max_verify_body_bytes);
        let combined = format!("{rollback_header}{verify_prefix}{formatted}");
        let final_text = if combined.len() <= ctx.max_bytes {
            combined
        } else {
            truncate_with_byte_notice(&combined, ctx.max_bytes)
        };
        return clamp_output_to_bytes(ToolOutput::err(final_text), ctx.max_bytes);
    }

    let cleanup_warnings: &[String] = ctx
        .commit_receipt
        .map(|r| r.cleanup_warnings.as_slice())
        .unwrap_or(&[]);
    let cleanup_section = render_cleanup_warnings_budgeted(cleanup_warnings, ctx.max_bytes);
    let warnings_section = render_syntax_warnings_budgeted(
        ctx.syntax_warnings,
        ctx.max_bytes,
        25,
        160,
        ctx.max_bytes / 3,
    );
    let budget_after_warnings = ctx
        .max_bytes
        .saturating_sub(warnings_section.len() + cleanup_section.len());

    let effective_header = if failed {
        format!(
            "{} [VERIFY {} — fix before proceeding]",
            ctx.header, executed.status
        )
    } else {
        ctx.header.to_string()
    };
    let effective_applied_full = if failed {
        format!("{effective_header}\n{}", ctx.summary_lines.join("\n"))
    } else {
        ctx.applied_full.to_string()
    };

    let min_applied = format!(
        "{effective_header} ({}; list omitted to preserve verify diagnostics)",
        format_applied_summary_compact(ctx.summary_lines.len(), ctx.no_op_count, false)
    );
    let reserved_for_applied = if passed {
        effective_applied_full
            .len()
            .min(budget_after_warnings.saturating_sub(512))
    } else {
        let min_badge_floor = effective_header
            .len()
            .min(budget_after_warnings.saturating_sub(128));
        effective_applied_full
            .len()
            .min(min_applied.len())
            .max(min_badge_floor)
    };
    let raw_avail_verify_bytes =
        budget_after_warnings.saturating_sub(reserved_for_applied + verify_prefix.len());
    let max_verify_body_bytes = if warnings_section.is_empty() {
        raw_avail_verify_bytes.max(256)
    } else {
        raw_avail_verify_bytes.max(128)
    };

    let formatted =
        render_prepared_to_bytes(&prepared, ctx.max_verify_chars, max_verify_body_bytes);
    let verify_section = format!("{verify_prefix}{formatted}");
    let header_floor = effective_header
        .len()
        .min(budget_after_warnings / 2)
        .max(64);
    let applied_section = compact_summary_lines_to_bytes(
        &effective_header,
        ctx.summary_lines,
        ctx.no_op_count,
        budget_after_warnings
            .saturating_sub(verify_section.len())
            .max(header_floor),
        false,
        SummaryOmitReason::Verify,
    );

    let mut combined =
        format!("{applied_section}{verify_section}{warnings_section}{cleanup_section}");
    if ctx.show_diff {
        let rem_for_diff = ctx.max_bytes.saturating_sub(combined.len());
        if rem_for_diff >= 120 {
            let fitted_diff = build_plans_diff_section(ctx.plans, rem_for_diff);
            if !fitted_diff.is_empty() {
                combined = format!(
                    "{applied_section}{fitted_diff}{verify_section}{warnings_section}{cleanup_section}"
                );
            }
        }
    }

    let final_text = if combined.len() <= ctx.max_bytes {
        combined
    } else {
        truncate_with_byte_notice(&combined, ctx.max_bytes)
    };

    // Edits have already committed atomically; report verify status inline with is_error = false
    // so callers never misinterpret a failed check as an aborted edit and retry blindly.
    clamp_output_to_bytes(ToolOutput::ok(final_text), ctx.max_bytes)
}
