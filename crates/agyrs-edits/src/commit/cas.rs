//! Phase 2 compare-and-swap (CAS) disk snapshot verification and vacate propagation.

use crate::commit::fs_ops::{
    CappedReadError, canonicalize_link_path, canonicalize_target_path, find_matching_read_only_dir,
    is_git_internal_path, is_path_within_dir, normalize_path_key, read_file_bytes_capped,
};
use crate::lock_diagnostics::{LockConflicts, is_lock_conflict};
use crate::types::{CasMetadata, PlanKind, PlannedWrite};
use agyrs_core::paths::to_posix_path;
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub(crate) struct LockBoundaryPolicy<'a> {
    pub(crate) cwd_boundary: Option<(&'a Path, &'a Path)>,
    pub(crate) read_only_dirs: &'a [(PathBuf, PathBuf)],
}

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
) -> io::Result<bool> {
    let lst = fs::symlink_metadata(path)?;
    if !lst.is_file() || lst.len() != expected_bytes.len() as u64 {
        return Ok(false);
    }
    if let Some(meta) = expected_meta
        && (meta.len != lst.len() || meta.modified != lst.modified().ok())
    {
        return Ok(false);
    }
    match read_file_bytes_capped(path, expected_bytes.len() as u64) {
        Ok((cur, _)) => Ok(cur == expected_bytes),
        Err(CappedReadError::Io(err)) => Err(err),
        Err(CappedReadError::IsDir | CappedReadError::TooLarge { .. }) => Ok(false),
    }
}

fn verify_symlink_unchanged(path: &Path, expected_target: &Path) -> io::Result<bool> {
    if !fs::symlink_metadata(path)?.file_type().is_symlink() {
        return Ok(false);
    }
    Ok(fs::read_link(path)? == expected_target)
}

fn verify_path_absent(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(true)
        }
        Err(err) => Err(err),
    }
}

fn describe_cas_mismatch(
    unchanged: io::Result<bool>,
    path: &Path,
    label: &str,
    conflicts: &LockConflicts,
) -> Option<String> {
    match unchanged {
        Ok(true) => None,
        Err(err) if is_lock_conflict(&err) => Some(format!(
            "{label}: CAS could not re-read the file: {}",
            conflicts.format(path, &err)
        )),
        _ => Some(format_cas_conflict(label)),
    }
}

fn check_single_plan_cas(plan: &PlannedWrite, conflicts: &LockConflicts) -> Option<String> {
    if plan.is_no_op {
        return None;
    }

    let path = &plan.write_target_path;
    let source = if let Some(ref link) = plan.original_symlink_target {
        verify_symlink_unchanged(path, link)
    } else if plan.existed
        && let Some(ref bytes) = plan.original_bytes
    {
        verify_regular_file_unchanged(path, bytes, plan.original_meta.as_ref())
    } else if plan.kind == PlanKind::Write && !plan.existed && !plan.dest_was_vacated_in_batch {
        verify_path_absent(path)
    } else {
        Ok(true)
    };
    if let Some(error) = describe_cas_mismatch(source, path, &plan.rel_path, conflicts) {
        return Some(error);
    }

    if plan.kind == PlanKind::Rename
        && !plan.is_case_only_rename
        && !plan.dest_was_vacated_in_batch
        && let Some(ref dest_path) = plan.rename_target_path
    {
        let label = plan.rename_rel_path.as_deref().unwrap_or(&plan.rel_path);
        let dest = if let Some(ref link) = plan.dest_original_symlink_target {
            verify_symlink_unchanged(dest_path, link)
        } else if plan.dest_existed
            && let Some(ref bytes) = plan.dest_original_bytes
        {
            verify_regular_file_unchanged(dest_path, bytes, plan.dest_original_meta.as_ref())
        } else if !plan.dest_existed {
            verify_path_absent(dest_path)
        } else {
            Ok(true)
        };
        return describe_cas_mismatch(dest, dest_path, label, conflicts);
    }
    None
}

fn has_failed_vacated_ancestor(
    target: &Path,
    vacator_by_key: &HashMap<String, usize>,
    failed_indices: &HashSet<usize>,
) -> bool {
    let mut cur = target.parent();
    while let Some(dir) = cur {
        if let Some(idx) = vacator_by_key.get(&normalize_path_key(dir))
            && failed_indices.contains(idx)
        {
            return true;
        }
        cur = dir.parent();
    }
    false
}

fn plan_vacator_failed(
    plan: &PlannedWrite,
    vacator_by_key: &HashMap<String, usize>,
    failed_indices: &HashSet<usize>,
) -> bool {
    let dest_path = if plan.kind == PlanKind::Rename
        && let Some(ref ren_dst) = plan.rename_target_path
    {
        ren_dst.as_path()
    } else {
        plan.write_target_path.as_path()
    };
    if plan.dest_was_vacated_in_batch {
        let dep_key = normalize_path_key(dest_path);
        if vacator_by_key
            .get(&dep_key)
            .is_none_or(|idx| failed_indices.contains(idx))
        {
            return true;
        }
    }
    has_failed_vacated_ancestor(dest_path, vacator_by_key, failed_indices)
}

pub(crate) fn verify_plans_unchanged_on_disk(
    plans: Vec<PlannedWrite>,
    conflicts: &LockConflicts,
) -> CasVerificationResult {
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
        plans
            .par_iter()
            .map(|plan| check_single_plan_cas(plan, conflicts))
            .collect()
    } else {
        plans
            .iter()
            .map(|plan| check_single_plan_cas(plan, conflicts))
            .collect()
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
            if stale_indices.contains(&i) || plan.is_no_op {
                continue;
            }
            if plan_vacator_failed(plan, &vacator_by_key, &stale_indices) {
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

fn check_target_boundary_under_lock(
    target: &Path,
    label: &str,
    operates_on_link: bool,
    check_real_target: bool,
    policy: &LockBoundaryPolicy<'_>,
) -> Option<String> {
    let link_path = canonicalize_link_path(target);
    let real_path = canonicalize_target_path(target);
    let parent_real = target.parent().map(canonicalize_target_path);

    if is_git_internal_path(&link_path) || is_git_internal_path(&real_path) {
        return Some(format!(
            "{label}: target resolved into Git internal metadata (.git) before commit (TOCTOU guard)"
        ));
    }

    if let Some((norm_base, canon_base)) = policy.cwd_boundary {
        let link_ok = is_path_within_dir(&link_path, canon_base);
        let parent_ok = parent_real
            .as_deref()
            .is_none_or(|p| is_path_within_dir(p, canon_base));
        let real_ok = !check_real_target || is_path_within_dir(&real_path, canon_base);
        let unexpected_symlink_escape = !operates_on_link
            && fs::symlink_metadata(target).is_ok_and(|m| m.file_type().is_symlink())
            && !is_path_within_dir(&real_path, canon_base);
        if !link_ok || !parent_ok || !real_ok || unexpected_symlink_escape {
            let cwd_display = to_posix_path(&norm_base.to_string_lossy());
            return Some(format!(
                "{label}: target escaped workspace cwd ({cwd_display}) before commit (TOCTOU boundary guard)"
            ));
        }
    }

    if let Some(ro_dir) =
        find_matching_read_only_dir(target, &real_path, Some(&link_path), policy.read_only_dirs)
    {
        let ro_display = to_posix_path(&ro_dir.to_string_lossy());
        return Some(format!(
            "{label}: target resolved inside read-only directory ({ro_display}) before commit (TOCTOU guard)"
        ));
    }

    None
}

fn check_single_plan_boundary_under_lock(
    plan: &PlannedWrite,
    policy: &LockBoundaryPolicy<'_>,
) -> Option<String> {
    if plan.is_no_op {
        return None;
    }
    let operates_on_link = plan.kind != PlanKind::Write || plan.replace_symlink_entry;
    let check_real =
        (plan.kind == PlanKind::Write && !plan.replace_symlink_entry) || plan.hunk_count > 0;
    if let Some(err) = check_target_boundary_under_lock(
        &plan.write_target_path,
        &plan.rel_path,
        operates_on_link,
        check_real,
        policy,
    ) {
        return Some(err);
    }
    if plan.kind == PlanKind::Rename
        && let Some(ref dest_path) = plan.rename_target_path
    {
        let dest_label = plan.rename_rel_path.as_deref().unwrap_or(&plan.rel_path);
        if let Some(err) =
            check_target_boundary_under_lock(dest_path, dest_label, true, false, policy)
        {
            return Some(err);
        }
    }
    None
}

/// Re-verifies workspace confinement, `.git` protection, and `--read-only-dir` boundaries while
/// holding the transaction mutex and file locks, immediately before committing writes to disk.
pub(crate) fn verify_plans_boundaries_under_lock(
    plans: Vec<PlannedWrite>,
    policy: &LockBoundaryPolicy<'_>,
) -> CasVerificationResult {
    let mut failed_indices = HashSet::new();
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
        if let Some(err) = check_single_plan_boundary_under_lock(plan, policy) {
            failed_indices.insert(i);
            error_by_index.insert(i, err);
        }
    }

    loop {
        let mut changed = false;
        for (i, plan) in plans.iter().enumerate() {
            if failed_indices.contains(&i) || plan.is_no_op {
                continue;
            }
            if plan_vacator_failed(plan, &vacator_by_key, &failed_indices) {
                failed_indices.insert(i);
                error_by_index.insert(
                    i,
                    format!(
                        "{}: aborted because preceding vacate operation failed TOCTOU boundary check",
                        plan.rel_path
                    ),
                );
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
        if failed_indices.contains(&i) {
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
