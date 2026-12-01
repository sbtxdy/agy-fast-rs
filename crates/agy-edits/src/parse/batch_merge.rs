//! Path safety guards, per-path edit merging, and batch destination collision checks.

use crate::commit::fs_ops::{
    canonicalize_link_path, canonicalize_target_path, is_git_internal_path, normalize_path_key,
};
use crate::types::{FileEditInput, MergedEditEntry};
use agy_core::paths::{
    is_windows_drive_relative_path, is_windows_reserved_device_path, normalize_lexical,
    normalize_msys_path, rel_posix_under, resolve_path, to_posix_path,
};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

fn components_eq(a: Component<'_>, b: Component<'_>) -> bool {
    match (a, b) {
        (Component::RootDir, Component::RootDir) => true,
        (Component::Prefix(pa), Component::Prefix(pb)) => pa
            .as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(&pb.as_os_str().to_string_lossy()),
        (Component::Normal(na), Component::Normal(nb)) => {
            if cfg!(any(windows, target_os = "macos")) {
                na.to_string_lossy()
                    .eq_ignore_ascii_case(&nb.to_string_lossy())
            } else {
                na == nb
            }
        }
        _ => false,
    }
}

fn relative_external_posix(base: &Path, target: &Path) -> Option<String> {
    let base_comps: Vec<Component<'_>> = base.components().collect();
    let target_comps: Vec<Component<'_>> = target.components().collect();
    let mut common = 0usize;
    while common < base_comps.len()
        && common < target_comps.len()
        && components_eq(base_comps[common], target_comps[common])
    {
        common += 1;
    }
    if common == 0 {
        return None;
    }
    if !base_comps[common..]
        .iter()
        .all(|c| matches!(c, Component::Normal(_)))
        || !target_comps[common..]
            .iter()
            .all(|c| matches!(c, Component::Normal(_)))
    {
        return None;
    }
    let up_count = base_comps.len() - common;
    if up_count == 0 && target_comps.len() == common {
        return None;
    }
    let mut parts = Vec::with_capacity(up_count + (target_comps.len() - common));
    parts.resize(up_count, "..".to_string());
    for comp in &target_comps[common..] {
        parts.push(comp.as_os_str().to_string_lossy().into_owned());
    }
    Some(parts.join("/"))
}

fn format_edit_display_path(base_cwd: &Path, abs_path: &Path) -> String {
    let norm_base = normalize_lexical(base_cwd);
    let norm_target = normalize_lexical(abs_path);
    if let Some(rel) = rel_posix_under(&norm_base, &norm_target).filter(|s| !s.is_empty()) {
        return rel;
    }
    if let Some(rel) = relative_external_posix(&norm_base, &norm_target) {
        return rel;
    }
    to_posix_path(&norm_target.to_string_lossy())
}

fn resolve_safe_paths(
    abs_path: &Path,
    rel_path: &str,
    operates_on_link: bool,
    is_rename: bool,
) -> Result<PathBuf, String> {
    if is_windows_reserved_device_path(&abs_path.to_string_lossy()) {
        let dev_verb = if is_rename { "rename into" } else { "access" };
        return Err(format!(
            "{rel_path}: refusing to {dev_verb} Windows reserved device name path"
        ));
    }
    let is_leaf_symlink =
        fs::symlink_metadata(abs_path).is_ok_and(|m| m.file_type().is_symlink());
    let (chosen, extra_check) = if is_leaf_symlink {
        let link_path = canonicalize_link_path(abs_path);
        let real_path = canonicalize_target_path(abs_path);
        if operates_on_link {
            (link_path, Some(real_path))
        } else {
            (real_path, Some(link_path))
        }
    } else if operates_on_link {
        (canonicalize_link_path(abs_path), None)
    } else {
        (canonicalize_target_path(abs_path), None)
    };
    let git_blocked = is_git_internal_path(&chosen)
        || extra_check
            .as_deref()
            .is_some_and(|other| other != chosen.as_path() && is_git_internal_path(other));
    if git_blocked {
        let git_verb = if is_rename { "rename into" } else { "modify" };
        return Err(format!(
            "{rel_path}: refusing to {git_verb} Git internal metadata path (.git)"
        ));
    }
    Ok(chosen)
}

fn collect_entries_and_check_collisions(
    merged_order: &[String],
    mut merged_by_path: HashMap<String, MergedEditEntry>,
    create_order: &[String],
    mut creates_by_path: HashMap<String, MergedEditEntry>,
    errors: &mut Vec<String>,
) -> Vec<MergedEditEntry> {
    let mut vacated_keys = HashSet::new();
    for (src_key, item) in &merged_by_path {
        if item.delete {
            vacated_keys.insert(src_key.clone());
        } else if let Some(ref ren_target) = item.rename_target_path
            && normalize_path_key(ren_target) != *src_key
        {
            vacated_keys.insert(src_key.clone());
        }
    }

    for create_key in create_order {
        if let Some(create_item) = creates_by_path.get(create_key)
            && merged_by_path.contains_key(create_key)
            && !vacated_keys.contains(create_key)
        {
            errors.push(format!(
                "{}: duplicate entries cannot mix 'create' with other edits",
                create_item.rel_path
            ));
        }
    }

    let (mut deletes, mut renames, mut hunks_only, mut creates) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for key in merged_order {
        if let Some(entry) = merged_by_path.remove(key) {
            if entry.delete {
                deletes.push(entry);
            } else if entry.rename_target_path.is_some() {
                renames.push(entry);
            } else {
                hunks_only.push(entry);
            }
        }
    }
    for key in create_order {
        if let Some(entry) = creates_by_path.remove(key) {
            creates.push(entry);
        }
    }

    let mut all_entries =
        Vec::with_capacity(deletes.len() + renames.len() + hunks_only.len() + creates.len());
    all_entries.extend(deletes);
    all_entries.extend(renames);
    all_entries.extend(hunks_only);
    all_entries.extend(creates);

    let mut claimed_dest_owners: HashMap<String, String> = HashMap::new();
    for item in &all_entries {
        if item.delete {
            continue;
        }
        let final_dest = item
            .rename_target_path
            .as_deref()
            .unwrap_or(&item.write_target_path);
        let dest_key = normalize_path_key(final_dest);
        if let Some(prev_owner) = claimed_dest_owners.get(&dest_key) {
            let dest_label = item.rename_rel_path.as_deref().unwrap_or(&item.rel_path);
            errors.push(format!(
                "{}: destination '{dest_label}' conflicts with another edit ({prev_owner}) in the same batch",
                item.rel_path
            ));
        } else {
            claimed_dest_owners.insert(dest_key, item.rel_path.clone());
        }
    }

    all_entries
}

pub(crate) fn merge_and_validate_entries(
    edits: Vec<FileEditInput>,
    base_cwd: &Path,
) -> (Vec<MergedEditEntry>, Vec<String>) {
    let mut merged_by_path: HashMap<String, MergedEditEntry> = HashMap::new();
    let mut merged_order: Vec<String> = Vec::new();
    let mut creates_by_path: HashMap<String, MergedEditEntry> = HashMap::new();
    let mut create_order: Vec<String> = Vec::new();
    let mut errors = Vec::new();

    for (i, entry) in edits.into_iter().enumerate() {
        if entry.path.trim().is_empty() || entry.path.contains('\0') {
            errors.push(format!("edits[{i}]: 'path' must be a non-empty string"));
            continue;
        }
        let raw_path = entry.path;
        let trimmed_path = raw_path.trim();
        let norm_raw_path = normalize_msys_path(trimmed_path);
        if is_windows_drive_relative_path(&norm_raw_path) {
            errors.push(format!(
                "{trimmed_path}: Windows drive-relative path is not allowed (pass a workspace-relative path or full drive/UNC absolute path)"
            ));
            continue;
        }

        let abs_path = resolve_path(&raw_path, base_cwd);
        let rel_path = format_edit_display_path(base_cwd, &abs_path);

        if let Some(ref raw_ren) = entry.rename_to {
            let trimmed_ren = raw_ren.trim();
            if trimmed_ren.is_empty() || raw_ren.contains('\0') {
                errors.push(format!(
                    "{rel_path}: 'renameTo' must be a non-empty string path"
                ));
                continue;
            }
            let norm_raw_ren = normalize_msys_path(trimmed_ren);
            if is_windows_drive_relative_path(&norm_raw_ren) {
                errors.push(format!(
                    "{rel_path}: 'renameTo' cannot be a Windows drive-relative path ({trimmed_ren:?})"
                ));
                continue;
            }
        }

        let has_create = entry.create.is_some();
        let has_hunks = !entry.hunks.is_empty();
        let has_delete = entry.delete;
        let has_rename = entry.rename_to.is_some();

        if !has_create && !has_hunks && !has_delete && !has_rename {
            errors.push(format!(
                "{rel_path}: must specify 'hunks', 'create', 'delete: true', or 'renameTo'"
            ));
            continue;
        }
        if has_delete && (has_create || has_hunks || has_rename) {
            errors.push(format!(
                "{rel_path}: 'delete: true' cannot be combined with 'create', 'hunks', or 'renameTo'"
            ));
            continue;
        }
        if has_create && (has_hunks || has_rename) {
            errors.push(format!(
                "{rel_path}: cannot specify 'create' together with 'hunks' or 'renameTo'"
            ));
            continue;
        }

        let operates_on_link = has_create || has_delete || has_rename;
        let write_target_path =
            match resolve_safe_paths(&abs_path, &rel_path, operates_on_link, false) {
                Ok(path) => path,
                Err(err) => {
                    errors.push(err);
                    continue;
                }
            };
        let path_key = normalize_path_key(&write_target_path);

        if has_create {
            if creates_by_path.contains_key(&path_key) {
                errors.push(format!(
                    "{rel_path}: duplicate entries cannot mix 'create' with other edits"
                ));
                continue;
            }
            create_order.push(path_key.clone());
            creates_by_path.insert(
                path_key,
                MergedEditEntry {
                    abs_path,
                    write_target_path,
                    rel_path,
                    create: entry.create,
                    overwrite: entry.overwrite,
                    delete: false,
                    rename_to_abs: None,
                    rename_target_path: None,
                    rename_rel_path: None,
                    hunks: Vec::new(),
                },
            );
            continue;
        }

        let mut rename_to_abs = None;
        let mut rename_target_path = None;
        let mut rename_rel_path = None;
        if let Some(raw_rename) = entry.rename_to {
            let ren_abs = resolve_path(&raw_rename, base_cwd);
            match resolve_safe_paths(&ren_abs, &rel_path, true, true) {
                Ok(ren_link) => {
                    rename_rel_path = Some(format_edit_display_path(base_cwd, &ren_abs));
                    rename_target_path = Some(ren_link);
                    rename_to_abs = Some(ren_abs);
                }
                Err(err) => {
                    errors.push(err);
                    continue;
                }
            }
        }

        if let Some(existing) = merged_by_path.get_mut(&path_key) {
            if has_delete || existing.delete {
                errors.push(format!(
                    "{rel_path}: duplicate entries cannot mix 'delete' with other edits"
                ));
                continue;
            }
            if has_rename {
                if let Some(ref prev_ren) = existing.rename_target_path
                    && rename_target_path.as_deref() != Some(prev_ren.as_path())
                {
                    errors.push(format!(
                        "{rel_path}: conflicting 'renameTo' destinations across duplicate entries"
                    ));
                    continue;
                }
                existing.rename_to_abs = rename_to_abs;
                existing.rename_target_path = rename_target_path;
                existing.rename_rel_path = rename_rel_path;
                existing.overwrite |= entry.overwrite;
            }
            if !entry.hunks.is_empty() {
                existing.hunks.extend(entry.hunks);
            }
        } else {
            merged_order.push(path_key.clone());
            merged_by_path.insert(
                path_key,
                MergedEditEntry {
                    abs_path,
                    write_target_path,
                    rel_path,
                    create: None,
                    overwrite: entry.overwrite,
                    delete: has_delete,
                    rename_to_abs,
                    rename_target_path,
                    rename_rel_path,
                    hunks: entry.hunks,
                },
            );
        }
    }

    let all_entries = collect_entries_and_check_collisions(
        &merged_order,
        merged_by_path,
        &create_order,
        creates_by_path,
        &mut errors,
    );
    (all_entries, errors)
}
