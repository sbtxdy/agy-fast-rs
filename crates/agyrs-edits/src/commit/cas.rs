//! Phase 2 compare-and-swap (CAS) disk snapshot verification and vacate propagation.

use crate::commit::fs_ops::{normalize_path_key, read_file_bytes_capped};
use crate::types::{CasMetadata, PlanKind, PlannedWrite};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::Path;

pub(crate) struct CasVerificationResult {
    pub(crate) fresh_plans: Vec<PlannedWrite>,
    pub(crate) stale_count: usize,
    pub(crate) errors: Vec<String>,
}

fn format_cas_conflict(rel_path: &str) -> String {
    format!("{rel_path} changed on disk since planning; re-read before retrying")
}

fn verify_regular_file_unchanged(
    path: &Path,
    expected_bytes: &[u8],
    expected_meta: Option<&CasMetadata>,
) -> bool {
    let Ok(lst) = fs::symlink_metadata(path) else {
        return false;
    };
    if !lst.is_file() || lst.len() != expected_bytes.len() as u64 {
        return false;
    }
    if let Some(meta) = expected_meta
        && (meta.len != lst.len() || meta.modified != lst.modified().ok())
    {
        return false;
    }
    read_file_bytes_capped(path, expected_bytes.len() as u64)
        .is_ok_and(|(cur, _)| cur == expected_bytes)
}

fn verify_symlink_unchanged(path: &Path, expected_target: &Path) -> bool {
    let Ok(lst) = fs::symlink_metadata(path) else {
        return false;
    };
    if !lst.file_type().is_symlink() {
        return false;
    }
    fs::read_link(path).is_ok_and(|cur| cur == expected_target)
}

fn verify_path_absent(path: &Path) -> bool {
    matches!(
        fs::symlink_metadata(path),
        Err(err) if matches!(err.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory)
    )
}

fn check_single_plan_cas(plan: &PlannedWrite) -> Option<String> {
    if plan.is_no_op {
        return None;
    }

    if let Some(ref sym_target) = plan.original_symlink_target {
        if !verify_symlink_unchanged(&plan.write_target_path, sym_target) {
            return Some(format_cas_conflict(&plan.rel_path));
        }
    } else if plan.existed
        && let Some(ref orig_bytes) = plan.original_bytes
    {
        if !verify_regular_file_unchanged(
            &plan.write_target_path,
            orig_bytes,
            plan.original_meta.as_ref(),
        ) {
            return Some(format_cas_conflict(&plan.rel_path));
        }
    } else if plan.kind == PlanKind::Write
        && !plan.existed
        && !plan.dest_was_vacated_in_batch
        && !verify_path_absent(&plan.write_target_path)
    {
        return Some(format_cas_conflict(&plan.rel_path));
    }

    if plan.kind == PlanKind::Rename
        && !plan.is_case_only_rename
        && !plan.dest_was_vacated_in_batch
        && let Some(ref dest_path) = plan.rename_target_path
    {
        let dest_label = plan.rename_rel_path.as_deref().unwrap_or(&plan.rel_path);
        if let Some(ref dst_sym) = plan.dest_original_symlink_target {
            if !verify_symlink_unchanged(dest_path, dst_sym) {
                return Some(format_cas_conflict(dest_label));
            }
        } else if plan.dest_existed
            && let Some(ref dst_bytes) = plan.dest_original_bytes
        {
            if !verify_regular_file_unchanged(
                dest_path,
                dst_bytes,
                plan.dest_original_meta.as_ref(),
            ) {
                return Some(format_cas_conflict(dest_label));
            }
        } else if !plan.dest_existed && !verify_path_absent(dest_path) {
            return Some(format_cas_conflict(dest_label));
        }
    }

    None
}

pub(crate) fn verify_plans_unchanged_on_disk(plans: Vec<PlannedWrite>) -> CasVerificationResult {
    let mut stale_indices = HashSet::new();
    let mut error_by_index: HashMap<usize, String> = HashMap::new();
    let mut vacator_by_key: HashMap<String, usize> = HashMap::new();

    for (i, plan) in plans.iter().enumerate() {
        if plan.is_no_op {
            continue;
        }
        if plan.kind == PlanKind::Delete
            || (plan.kind == PlanKind::Rename && !plan.is_case_only_rename)
        {
            vacator_by_key.insert(normalize_path_key(&plan.write_target_path), i);
        }
    }

    let cas_checks: Vec<Option<String>> = if plans.len() >= 2 {
        plans.par_iter().map(check_single_plan_cas).collect()
    } else {
        plans.iter().map(check_single_plan_cas).collect()
    };
    for (i, err_opt) in cas_checks.into_iter().enumerate() {
        if let Some(err) = err_opt {
            stale_indices.insert(i);
            error_by_index.insert(i, err);
        }
    }

    loop {
        let mut changed = false;
        for (i, plan) in plans.iter().enumerate() {
            if stale_indices.contains(&i) || plan.is_no_op || !plan.dest_was_vacated_in_batch {
                continue;
            }
            let dep_key = if plan.kind == PlanKind::Rename
                && let Some(ref ren_dst) = plan.rename_target_path
            {
                normalize_path_key(ren_dst)
            } else {
                normalize_path_key(&plan.write_target_path)
            };
            let vacator_stale = vacator_by_key
                .get(&dep_key)
                .is_none_or(|idx| stale_indices.contains(idx));
            if vacator_stale {
                stale_indices.insert(i);
                error_by_index.insert(i, format_cas_conflict(&plan.rel_path));
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    let mut fresh_plans = Vec::with_capacity(plans.len());
    let mut errors = Vec::new();
    let mut seen_errors = HashSet::new();
    let mut stale_count = 0usize;

    for (i, plan) in plans.into_iter().enumerate() {
        if stale_indices.contains(&i) {
            stale_count += 1;
            if let Some(msg) = error_by_index.remove(&i)
                && seen_errors.insert(msg.clone())
            {
                errors.push(msg);
            }
        } else {
            fresh_plans.push(plan);
        }
    }

    CasVerificationResult {
        fresh_plans,
        stale_count,
        errors,
    }
}
