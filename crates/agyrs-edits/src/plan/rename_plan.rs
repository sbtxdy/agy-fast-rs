//! Phase 1 rename planning with chained/cyclic fixed-point vacate confirmation
//! and Windows case-only rename handling.

use crate::commit::fs_ops::{
    CappedReadError, canonicalize_target_path, has_windows_parent_dir_case_change,
    normalize_path_key, read_file_bytes_capped, resolve_actual_disk_path,
};
use crate::lock_diagnostics::LockConflicts;
use crate::plan::planner::{
    build_write_plan_from_hunks, cas_meta_from_fs, check_max_edit_file_size,
    read_and_plan_text_hunks,
};
use crate::types::{CasMetadata, MAX_EDIT_FILE_BYTES, MergedEditEntry, PlanKind, PlannedWrite};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Default)]
struct RenameDestInfo {
    dest_existed: bool,
    dest_was_vacated_in_batch: bool,
    dest_original_path: Option<PathBuf>,
    dest_original_bytes: Option<Vec<u8>>,
    dest_original_meta: Option<CasMetadata>,
    dest_original_symlink_target: Option<PathBuf>,
}

impl RenameDestInfo {
    fn vacated() -> Self {
        Self {
            dest_was_vacated_in_batch: true,
            ..Default::default()
        }
    }
}

#[derive(Default)]
struct MoveSourceState {
    effective_src_path: PathBuf,
    original_bytes: Option<Vec<u8>>,
    original_meta: Option<CasMetadata>,
    original_symlink_target: Option<PathBuf>,
    new_bytes: Vec<u8>,
    hunk_count: usize,
    line_delta: isize,
    match_notes: Vec<String>,
    diff_old_text: Option<String>,
    diff_new_text: Option<String>,
}

fn inspect_rename_destination(
    item: &MergedEditEntry,
    effective_dest_path: &Path,
    conflicts: &LockConflicts,
) -> Result<RenameDestInfo, String> {
    let rename_rel = item.rename_rel_path.as_deref().unwrap_or(&item.rel_path);
    let dst_lst = match fs::symlink_metadata(effective_dest_path) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(RenameDestInfo::default()),
        Err(err) => {
            return Err(format!(
                "{}: {}",
                item.rel_path,
                conflicts.format(effective_dest_path, &err)
            ));
        }
    };

    if dst_lst.is_dir() {
        return Err(format!(
            "{}: rename destination '{rename_rel}' is a directory",
            item.rel_path
        ));
    }
    if !item.overwrite {
        return Err(format!(
            "{}: rename destination '{rename_rel}' already exists (set overwrite: true to replace it)",
            item.rel_path
        ));
    }

    let dest_original_path = resolve_actual_disk_path(effective_dest_path);
    if dst_lst.file_type().is_symlink() {
        let link_target = fs::read_link(effective_dest_path).map_err(|e| {
            format!(
                "{}: {}",
                item.rel_path,
                conflicts.format(effective_dest_path, &e)
            )
        })?;
        return Ok(RenameDestInfo {
            dest_existed: true,
            dest_original_path,
            dest_original_symlink_target: Some(link_target),
            ..Default::default()
        });
    }

    if dst_lst.len() > MAX_EDIT_FILE_BYTES {
        return Err(format!(
            "{}: rename destination '{rename_rel}' exceeds maximum size ({} bytes > {MAX_EDIT_FILE_BYTES} bytes)",
            item.rel_path,
            dst_lst.len()
        ));
    }
    let (bytes, read_meta) = match read_file_bytes_capped(effective_dest_path, MAX_EDIT_FILE_BYTES)
    {
        Ok(pair) => pair,
        Err(CappedReadError::IsDir) => {
            return Err(format!(
                "{}: rename destination '{rename_rel}' is a directory",
                item.rel_path
            ));
        }
        Err(CappedReadError::TooLarge { actual, limit }) => {
            return Err(format!(
                "{}: rename destination '{rename_rel}' exceeds maximum size ({actual} bytes > {limit} bytes)",
                item.rel_path
            ));
        }
        Err(CappedReadError::Io(e)) => {
            return Err(format!(
                "{}: {}",
                item.rel_path,
                conflicts.format(effective_dest_path, &e)
            ));
        }
    };
    Ok(RenameDestInfo {
        dest_existed: true,
        dest_original_path,
        dest_original_bytes: Some(bytes),
        dest_original_meta: Some(cas_meta_from_fs(&read_meta)),
        ..Default::default()
    })
}

fn inspect_rename_source(
    item: &MergedEditEntry,
    effective_src_path: PathBuf,
    conflicts: &LockConflicts,
) -> Result<MoveSourceState, Vec<String>> {
    let src_lst = match fs::symlink_metadata(&effective_src_path) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(vec![format!(
                "{}: file does not exist (cannot rename)",
                item.rel_path
            )]);
        }
        Err(err) => {
            return Err(vec![format!(
                "{}: {}",
                item.rel_path,
                conflicts.format(&effective_src_path, &err)
            )]);
        }
    };
    if src_lst.is_dir() {
        return Err(vec![format!(
            "{}: refusing to rename a directory",
            item.rel_path
        )]);
    }

    let is_symlink = src_lst.file_type().is_symlink();
    if item.hunks.is_empty() {
        if !is_symlink && !src_lst.is_file() {
            return Err(vec![format!(
                "{}: not a regular file (cannot rename)",
                item.rel_path
            )]);
        }
        if is_symlink {
            let link_target = fs::read_link(&effective_src_path).map_err(|e| {
                vec![format!(
                    "{}: {}",
                    item.rel_path,
                    conflicts.format(&effective_src_path, &e)
                )]
            })?;
            return Ok(MoveSourceState {
                effective_src_path,
                original_symlink_target: Some(link_target),
                ..Default::default()
            });
        }
        check_max_edit_file_size(&item.rel_path, src_lst.len()).map_err(|e| vec![e])?;
        let (orig_buf, read_meta) =
            match read_file_bytes_capped(&effective_src_path, MAX_EDIT_FILE_BYTES) {
                Ok(pair) => pair,
                Err(CappedReadError::IsDir) => {
                    return Err(vec![format!(
                        "{}: refusing to rename a directory",
                        item.rel_path
                    )]);
                }
                Err(CappedReadError::TooLarge { actual, limit }) => {
                    return Err(vec![format!(
                        "{}: File exceeds maximum size ({actual} bytes > {limit} bytes)",
                        item.rel_path
                    )]);
                }
                Err(CappedReadError::Io(e)) => {
                    return Err(vec![format!(
                        "{}: {}",
                        item.rel_path,
                        conflicts.format(&effective_src_path, &e)
                    )]);
                }
            };
        return Ok(MoveSourceState {
            effective_src_path,
            original_bytes: Some(orig_buf.clone()),
            original_meta: Some(cas_meta_from_fs(&read_meta)),
            new_bytes: orig_buf,
            ..Default::default()
        });
    }

    if is_symlink {
        return Err(vec![format!(
            "{}: cannot combine 'renameTo' with 'hunks' on a symlink (rename the symlink alone, or edit the target file separately)",
            item.rel_path
        )]);
    }
    let planned = read_and_plan_text_hunks(&effective_src_path, item, true, conflicts)?;
    Ok(MoveSourceState {
        effective_src_path,
        original_bytes: Some(planned.raw_bytes),
        original_meta: Some(planned.meta),
        new_bytes: planned.new_bytes,
        hunk_count: planned.applied_matches,
        line_delta: planned.line_delta,
        match_notes: planned.match_notes,
        diff_old_text: Some(planned.normalized_original),
        diff_new_text: Some(planned.new_normalized),
        ..Default::default()
    })
}

fn build_rename_plan(
    item: &MergedEditEntry,
    source: MoveSourceState,
    effective_dest_path: PathBuf,
    is_case_only_rename: bool,
    dest_info: RenameDestInfo,
) -> PlannedWrite {
    let mut plan = PlannedWrite::new(
        PlanKind::Rename,
        source.effective_src_path,
        item.rel_path.clone(),
    );
    plan.rename_target_path = Some(effective_dest_path);
    plan.rename_rel_path = item.rename_rel_path.clone();
    plan.is_case_only_rename = is_case_only_rename;
    plan.original_bytes = source.original_bytes;
    plan.original_meta = source.original_meta;
    plan.original_symlink_target = source.original_symlink_target;
    plan.dest_existed = dest_info.dest_existed;
    plan.dest_was_vacated_in_batch = dest_info.dest_was_vacated_in_batch;
    plan.dest_original_path = dest_info.dest_original_path;
    plan.dest_original_bytes = dest_info.dest_original_bytes;
    plan.dest_original_meta = dest_info.dest_original_meta;
    plan.dest_original_symlink_target = dest_info.dest_original_symlink_target;
    plan.new_bytes = source.new_bytes;
    plan.hunk_count = source.hunk_count;
    plan.line_delta = source.line_delta;
    plan.match_notes = source.match_notes;
    plan.diff_old_text = source.diff_old_text;
    plan.diff_new_text = source.diff_new_text;
    plan
}

fn plan_same_key_rename(
    item: &MergedEditEntry,
    plans: &mut Vec<PlannedWrite>,
    errors: &mut Vec<String>,
    conflicts: &LockConflicts,
) {
    let Some(rename_to_abs) = item.rename_to_abs.as_deref() else {
        return;
    };
    let actual_src = resolve_actual_disk_path(&item.write_target_path);
    let src_path = actual_src
        .clone()
        .unwrap_or_else(|| item.write_target_path.clone());

    if has_windows_parent_dir_case_change(&item.abs_path, rename_to_abs) {
        let kind_label = if item.abs_path.file_name() == rename_to_abs.file_name() {
            "directory-only case change"
        } else {
            "directory case change"
        };
        let ren_rel = item.rename_rel_path.as_deref().unwrap_or(&item.rel_path);
        errors.push(format!(
            "{}: {kind_label} ('{}' -> '{ren_rel}') is not supported; renameTo only renames files, not parent directories",
            item.rel_path, item.rel_path
        ));
        return;
    }

    let src_base = src_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let dst_base = rename_to_abs
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let is_case_only = cfg!(windows)
        && actual_src.is_some()
        && src_base.to_lowercase() == dst_base.to_lowercase()
        && src_base != dst_base;

    if is_case_only {
        let effective_dest = src_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(&dst_base);
        match inspect_rename_source(item, src_path, conflicts) {
            Ok(source) => plans.push(build_rename_plan(
                item,
                source,
                effective_dest,
                true,
                RenameDestInfo::default(),
            )),
            Err(errs) => errors.extend(errs),
        }
        return;
    }

    if item.hunks.is_empty() {
        match fs::symlink_metadata(&src_path) {
            Ok(lst) if lst.is_dir() => {
                errors.push(format!("{}: refusing to rename a directory", item.rel_path));
                return;
            }
            Ok(lst) if !lst.is_file() && !lst.file_type().is_symlink() => {
                errors.push(format!(
                    "{}: not a regular file (cannot rename)",
                    item.rel_path
                ));
                return;
            }
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                errors.push(format!(
                    "{}: file does not exist (cannot rename)",
                    item.rel_path
                ));
                return;
            }
            Err(err) => {
                errors.push(format!(
                    "{}: {}",
                    item.rel_path,
                    conflicts.format(&src_path, &err)
                ));
                return;
            }
        }
        let mut plan = PlannedWrite::new(PlanKind::Rename, src_path.clone(), item.rel_path.clone());
        plan.rename_target_path = Some(src_path);
        plan.rename_rel_path = item.rename_rel_path.clone();
        plan.is_no_op = true;
        plans.push(plan);
        return;
    }

    let real_path = canonicalize_target_path(&src_path);
    match read_and_plan_text_hunks(&real_path, item, true, conflicts) {
        Ok(planned) => plans.push(build_write_plan_from_hunks(
            real_path,
            item.rel_path.clone(),
            planned,
        )),
        Err(errs) => errors.extend(errs),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MoveStatus {
    Ready,
    PendingDep,
    Failed,
}

struct MoveRenameState<'a> {
    item: &'a MergedEditEntry,
    src_key: String,
    dst_key: String,
    effective_dest_path: PathBuf,
    source: Option<MoveSourceState>,
    dest_info: Option<RenameDestInfo>,
    dep_src_key: Option<String>,
    status: MoveStatus,
}

pub(crate) fn plan_rename_batch(
    rename_entries: &[&MergedEditEntry],
    plans: &mut Vec<PlannedWrite>,
    confirmed_vacated_keys: &mut HashSet<String>,
    errors: &mut Vec<String>,
    conflicts: &LockConflicts,
) {
    let mut move_states: Vec<MoveRenameState<'_>> = Vec::new();
    let mut idx_by_src_key: HashMap<String, usize> = HashMap::new();

    for &item in rename_entries {
        let Some(ref ren_target) = item.rename_target_path else {
            continue;
        };
        let src_key = normalize_path_key(&item.write_target_path);
        let dst_key = normalize_path_key(ren_target);
        if src_key == dst_key {
            plan_same_key_rename(item, plans, errors, conflicts);
            continue;
        }
        idx_by_src_key.insert(src_key.clone(), move_states.len());
        move_states.push(MoveRenameState {
            item,
            src_key,
            dst_key,
            effective_dest_path: ren_target.clone(),
            source: None,
            dest_info: None,
            dep_src_key: None,
            status: MoveStatus::PendingDep,
        });
    }

    for state in &mut move_states {
        let actual_src = resolve_actual_disk_path(&state.item.write_target_path)
            .unwrap_or_else(|| state.item.write_target_path.clone());
        match inspect_rename_source(state.item, actual_src, conflicts) {
            Ok(source) => state.source = Some(source),
            Err(errs) => {
                state.status = MoveStatus::Failed;
                errors.extend(errs);
                continue;
            }
        }

        if confirmed_vacated_keys.contains(&state.dst_key) {
            state.dest_info = Some(RenameDestInfo::vacated());
            state.status = MoveStatus::Ready;
        } else if idx_by_src_key.contains_key(&state.dst_key) {
            state.dep_src_key = Some(state.dst_key.clone());
            state.status = MoveStatus::PendingDep;
        } else {
            match inspect_rename_destination(state.item, &state.effective_dest_path, conflicts) {
                Ok(info) => {
                    state.dest_info = Some(info);
                    state.status = MoveStatus::Ready;
                }
                Err(err) => {
                    state.status = MoveStatus::Failed;
                    errors.push(err);
                }
            }
        }
    }

    loop {
        let mut changed = false;
        for i in 0..move_states.len() {
            if move_states[i].status != MoveStatus::PendingDep {
                continue;
            }
            let dep_failed = move_states[i]
                .dep_src_key
                .as_ref()
                .and_then(|k| idx_by_src_key.get(k))
                .is_none_or(|&dep_idx| move_states[dep_idx].status == MoveStatus::Failed);
            if dep_failed {
                match inspect_rename_destination(
                    move_states[i].item,
                    &move_states[i].effective_dest_path,
                    conflicts,
                ) {
                    Ok(info) => {
                        move_states[i].dest_info = Some(info);
                        move_states[i].status = MoveStatus::Ready;
                    }
                    Err(err) => {
                        move_states[i].status = MoveStatus::Failed;
                        errors.push(err);
                    }
                }
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    for mut state in move_states {
        if state.status == MoveStatus::PendingDep {
            state.dest_info = Some(RenameDestInfo::vacated());
            state.status = MoveStatus::Ready;
        }
        if state.status == MoveStatus::Ready
            && let (Some(source), Some(dest_info)) = (state.source, state.dest_info)
        {
            confirmed_vacated_keys.insert(state.src_key);
            plans.push(build_rename_plan(
                state.item,
                source,
                state.effective_dest_path,
                false,
                dest_info,
            ));
        }
    }
}
