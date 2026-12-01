//! Pre-commit Tree-sitter syntax preflight check with delta multiset filtering
//! and byte-budgeted warning rendering.

use crate::commit::fs_ops::normalize_path_key;
use crate::render::format::pack_lines_within_bytes;
use crate::types::{PlanKind, PlannedWrite, SyntaxCheckMode};
use agyrs_core::budget::truncate_with_byte_notice;
use agyrs_core::encoding::{RequestedEncoding, decode_text_buffer};
use agyrs_core::{AstAnalyzer, SyntaxIssue};
use rayon::prelude::*;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone)]
pub(crate) struct SyntaxWarningEntry {
    pub(crate) target_key: String,
    pub(crate) rel_path: String,
    pub(crate) issue: SyntaxIssue,
}

pub(crate) struct SyntaxPreflightResult {
    pub(crate) valid_plans: Vec<PlannedWrite>,
    pub(crate) errors: Vec<String>,
    pub(crate) warnings: Vec<SyntaxWarningEntry>,
}

fn plan_target_key(plan: &PlannedWrite) -> String {
    normalize_path_key(
        plan.rename_target_path
            .as_deref()
            .unwrap_or(&plan.write_target_path),
    )
}

fn filter_net_new_syntax_issues(
    old_issues: Vec<SyntaxIssue>,
    new_issues: Vec<SyntaxIssue>,
) -> Vec<SyntaxIssue> {
    if old_issues.is_empty() || new_issues.is_empty() {
        return new_issues;
    }
    let mut old_counts: HashMap<(String, String), usize> = HashMap::with_capacity(old_issues.len());
    for issue in old_issues {
        *old_counts.entry((issue.kind, issue.snippet)).or_insert(0) += 1;
    }
    let mut net_new = Vec::new();
    for issue in new_issues {
        let key = (issue.kind.clone(), issue.snippet.clone());
        if let Some(count) = old_counts.get_mut(&key)
            && *count > 0
        {
            *count -= 1;
            continue;
        }
        net_new.push(issue);
    }
    net_new
}

fn format_issue_line(prefix: &str, rel_path: &str, issue: &SyntaxIssue, sep: &str) -> String {
    if issue.snippet.is_empty() {
        format!(
            "{prefix}{rel_path}:{}:{} [{}]",
            issue.line, issue.column, issue.kind
        )
    } else {
        format!(
            "{prefix}{rel_path}:{}:{} [{}]{sep}{}",
            issue.line, issue.column, issue.kind, issue.snippet
        )
    }
}

fn check_plan_net_new_issues(plan: &PlannedWrite, analyzer: &dyn AstAnalyzer) -> Vec<SyntaxIssue> {
    if plan.kind == PlanKind::Delete
        || plan.is_no_op
        || (plan.kind == PlanKind::Rename && plan.original_symlink_target.is_some())
    {
        return Vec::new();
    }

    let target_path = plan
        .rename_target_path
        .as_deref()
        .unwrap_or(&plan.write_target_path);
    if !analyzer.is_supported_path(target_path) {
        return Vec::new();
    }
    let display_path = plan.rename_rel_path.as_deref().unwrap_or(&plan.rel_path);
    let new_text: Cow<'_, str> = if let Some(ref pre) = plan.diff_new_text {
        Cow::Borrowed(pre.as_str())
    } else {
        let Ok(new_decoded) =
            decode_text_buffer(&plan.new_bytes, display_path, RequestedEncoding::Auto, true)
        else {
            return Vec::new();
        };
        Cow::Owned(new_decoded.raw_content)
    };
    let new_report = analyzer.check_syntax(target_path, &new_text);
    if !new_report.supported || new_report.issues.is_empty() {
        return Vec::new();
    }

    let old_issues = if plan.existed {
        let old_text: Option<Cow<'_, str>> = if let Some(ref pre) = plan.diff_old_text {
            Some(Cow::Borrowed(pre.as_str()))
        } else if let Some(ref orig_bytes) = plan.original_bytes {
            decode_text_buffer(orig_bytes, &plan.rel_path, RequestedEncoding::Auto, true)
                .ok()
                .map(|d| Cow::Owned(d.raw_content))
        } else {
            None
        };
        if let Some(old_src) = old_text {
            let old_report = analyzer.check_syntax(&plan.write_target_path, &old_src);
            if old_report.supported {
                old_report.issues
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };

    filter_net_new_syntax_issues(old_issues, new_report.issues)
}

pub(crate) fn run_syntax_preflight(
    plans: Vec<PlannedWrite>,
    mode: SyntaxCheckMode,
    analyzer: &dyn AstAnalyzer,
    best_effort: bool,
) -> SyntaxPreflightResult {
    match mode {
        SyntaxCheckMode::Off => SyntaxPreflightResult {
            valid_plans: plans,
            errors: Vec::new(),
            warnings: Vec::new(),
        },
        SyntaxCheckMode::Warn => {
            let issues_per_plan: Vec<Vec<SyntaxIssue>> = if plans.len() >= 2 {
                plans
                    .par_iter()
                    .map(|plan| check_plan_net_new_issues(plan, analyzer))
                    .collect()
            } else {
                plans
                    .iter()
                    .map(|plan| check_plan_net_new_issues(plan, analyzer))
                    .collect()
            };
            let mut warnings = Vec::new();
            for (plan, net_new) in plans.iter().zip(issues_per_plan) {
                if net_new.is_empty() {
                    continue;
                }
                let rel_path = plan
                    .rename_rel_path
                    .as_deref()
                    .unwrap_or(&plan.rel_path)
                    .to_string();
                let target_key = plan_target_key(plan);
                for issue in net_new {
                    warnings.push(SyntaxWarningEntry {
                        target_key: target_key.clone(),
                        rel_path: rel_path.clone(),
                        issue,
                    });
                }
            }
            SyntaxPreflightResult {
                valid_plans: plans,
                errors: Vec::new(),
                warnings,
            }
        }
        SyntaxCheckMode::Strict => {
            let issues_per_plan: Vec<Vec<SyntaxIssue>> = if plans.len() >= 2 {
                plans
                    .par_iter()
                    .map(|plan| check_plan_net_new_issues(plan, analyzer))
                    .collect()
            } else {
                plans
                    .iter()
                    .map(|plan| check_plan_net_new_issues(plan, analyzer))
                    .collect()
            };
            let mut valid_plans = Vec::with_capacity(plans.len());
            let mut errors = Vec::new();
            let mut dropped_vacator_keys: HashMap<String, String> = HashMap::new();

            for (plan, net_new) in plans.into_iter().zip(issues_per_plan) {
                if net_new.is_empty() {
                    valid_plans.push(plan);
                    continue;
                }
                let rel_path = plan.rename_rel_path.as_deref().unwrap_or(&plan.rel_path);
                for issue in &net_new {
                    errors.push(format_issue_line("", rel_path, issue, " "));
                }
                if best_effort && plan.kind == PlanKind::Rename && !plan.is_case_only_rename {
                    dropped_vacator_keys.insert(
                        normalize_path_key(&plan.write_target_path),
                        plan.rel_path.clone(),
                    );
                }
            }

            // In bestEffort mode, skip any remaining plan whose destination depended on a dropped rename.
            if best_effort && !dropped_vacator_keys.is_empty() {
                loop {
                    let mut changed = false;
                    let mut next_valid = Vec::with_capacity(valid_plans.len());
                    for plan in valid_plans {
                        if !plan.is_no_op
                            && plan.dest_was_vacated_in_batch
                            && let Some(vacator_rel) =
                                dropped_vacator_keys.get(&plan_target_key(&plan)).cloned()
                        {
                            errors.push(format!(
                                "{}: skipped because vacating rename '{vacator_rel}' failed syntax check",
                                plan.rel_path
                            ));
                            if plan.kind == PlanKind::Rename && !plan.is_case_only_rename {
                                dropped_vacator_keys.insert(
                                    normalize_path_key(&plan.write_target_path),
                                    plan.rel_path.clone(),
                                );
                            }
                            changed = true;
                            continue;
                        }
                        next_valid.push(plan);
                    }
                    valid_plans = next_valid;
                    if !changed {
                        break;
                    }
                }
            }

            SyntaxPreflightResult {
                valid_plans,
                errors,
                warnings: Vec::new(),
            }
        }
    }
}

pub(crate) fn retain_warnings_for_plans(
    warnings: Vec<SyntaxWarningEntry>,
    active_plans: &[PlannedWrite],
) -> Vec<SyntaxWarningEntry> {
    if warnings.is_empty() {
        return warnings;
    }
    let active_keys: HashSet<String> = active_plans
        .iter()
        .filter(|p| p.kind != PlanKind::Delete && !p.is_no_op)
        .map(plan_target_key)
        .collect();
    warnings
        .into_iter()
        .filter(|w| active_keys.contains(&w.target_key))
        .collect()
}

pub(crate) fn format_syntax_warnings_section(
    warnings: &[SyntaxWarningEntry],
    max_bytes: usize,
) -> String {
    if warnings.is_empty() || max_bytes == 0 {
        return String::new();
    }
    let heading = format!("\n\nSyntax warnings ({} issue(s)):", warnings.len());
    let bullets: Vec<String> = warnings
        .iter()
        .map(|w| format_issue_line("- ", &w.rel_path, &w.issue, ": "))
        .collect();
    let full = format!("{heading}\n{}", bullets.join("\n"));
    if full.len() <= max_bytes {
        return full;
    }
    pack_lines_within_bytes(&format!("{heading}\n"), &bullets, max_bytes, |rem| {
        format!("\n... (+{rem} more syntax warning(s) omitted)")
    })
    .unwrap_or_else(|| truncate_with_byte_notice(&full, max_bytes))
}
