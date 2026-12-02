//! Phase 1 in-memory batch planning (delete, hunk writes, create/overwrite) and CAS snapshots.

use crate::commit::fs_ops::{
    CappedReadError, normalize_path_key, read_file_bytes_capped, read_overwrite_original,
    resolve_actual_disk_path,
};
use crate::lock_diagnostics::LockConflicts;
use crate::plan::hunk_plan::{
    apply_spans_preserving_mixed_eol, count_lines, plan_hunks_for_content,
};
use crate::plan::rename_plan::plan_rename_batch;
use crate::types::{CasMetadata, MAX_EDIT_FILE_BYTES, MergedEditEntry, PlanKind, PlannedWrite};
use agyrs_core::encoding::{
    DetectedEncoding, RequestedEncoding, Utf16BomKind, decode_text_buffer, detect_eol_info,
    detect_utf16_bom, encode_text_buffer, has_utf8_bom, is_likely_binary,
};
use rayon::prelude::*;
use std::collections::HashSet;
use std::fs::{self, Metadata};
use std::io;
use std::path::{Path, PathBuf};

pub(crate) fn cas_meta_from_fs(meta: &Metadata) -> CasMetadata {
    CasMetadata {
        len: meta.len(),
        modified: meta.modified().ok(),
        permissions: Some(meta.permissions()),
    }
}

pub(crate) fn check_max_edit_file_size(rel_path: &str, len: u64) -> Result<(), String> {
    if len > MAX_EDIT_FILE_BYTES {
        Err(format!(
            "{rel_path}: File exceeds maximum size ({len} bytes > {MAX_EDIT_FILE_BYTES} bytes)"
        ))
    } else {
        Ok(())
    }
}

pub(crate) struct PlannedTextHunks {
    pub(crate) raw_bytes: Vec<u8>,
    pub(crate) meta: CasMetadata,
    pub(crate) new_bytes: Vec<u8>,
    pub(crate) is_no_op: bool,
    pub(crate) applied_matches: usize,
    pub(crate) line_delta: isize,
    pub(crate) match_notes: Vec<String>,
    pub(crate) normalized_original: String,
    pub(crate) new_normalized: String,
}

pub(crate) fn read_and_plan_text_hunks(
    src_path: &Path,
    item: &MergedEditEntry,
    is_rename: bool,
    conflicts: &LockConflicts,
) -> Result<PlannedTextHunks, Vec<String>> {
    let (raw_bytes, meta) = match read_file_bytes_capped(src_path, MAX_EDIT_FILE_BYTES) {
        Ok(pair) => pair,
        Err(CappedReadError::IsDir) => {
            return Err(vec![format!(
                "{}: target path is a directory",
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
                conflicts.format(src_path, &e)
            )]);
        }
    };

    let decoded = match decode_text_buffer(
        &raw_bytes,
        &item.rel_path,
        RequestedEncoding::Auto,
        true,
    ) {
        Ok(d) => d,
        Err(err) => {
            let msg = err.to_string();
            if msg.contains("not valid UTF-8") {
                let detail = if is_rename {
                    "hunk edits would corrupt non-UTF-8 bytes"
                } else {
                    "hunk edits would corrupt non-UTF-8 bytes; convert to UTF-8 first or rewrite the whole file with create + overwrite: true"
                };
                return Err(vec![format!(
                    "{}: file is not valid UTF-8 ({detail})",
                    item.rel_path
                )]);
            }
            return Err(vec![format!("{}: {msg}", item.rel_path)]);
        }
    };

    let eol_info = detect_eol_info(&decoded.raw_content);
    let normalized_original = decoded.raw_content.replace("\r\n", "\n");
    let planned = plan_hunks_for_content(&normalized_original, &item.hunks, &item.rel_path);
    if !planned.errors.is_empty() {
        return Err(planned.errors);
    }

    let normalized_unchanged = planned.new_normalized == normalized_original;
    let (new_bytes, is_no_op) = if !normalized_unchanged {
        let final_text = if eol_info.mixed_eol {
            apply_spans_preserving_mixed_eol(
                &decoded.raw_content,
                normalized_original.len(),
                &planned.spans,
                eol_info.eol,
            )
        } else if eol_info.eol == "\r\n" {
            planned.new_normalized.replace('\n', "\r\n")
        } else {
            planned.new_normalized.clone()
        };
        let encoded = encode_text_buffer(&final_text, decoded.encoding, decoded.has_bom);
        let unchanged = encoded == raw_bytes;
        (encoded, unchanged)
    } else {
        (raw_bytes.clone(), true)
    };

    let line_delta = if normalized_unchanged {
        0
    } else {
        count_lines(&planned.new_normalized) as isize - count_lines(&normalized_original) as isize
    };

    Ok(PlannedTextHunks {
        raw_bytes,
        meta: cas_meta_from_fs(&meta),
        new_bytes,
        is_no_op,
        applied_matches: planned.applied_matches,
        line_delta,
        match_notes: if is_no_op {
            Vec::new()
        } else {
            planned.match_notes
        },
        normalized_original,
        new_normalized: planned.new_normalized,
    })
}

pub(crate) fn build_write_plan_from_hunks(
    write_target_path: PathBuf,
    rel_path: String,
    planned: PlannedTextHunks,
) -> PlannedWrite {
    let mut plan = PlannedWrite::new(PlanKind::Write, write_target_path, rel_path);
    plan.original_bytes = Some(planned.raw_bytes);
    plan.original_meta = Some(planned.meta);
    plan.new_bytes = planned.new_bytes;
    plan.hunk_count = planned.applied_matches;
    plan.line_delta = planned.line_delta;
    plan.is_no_op = planned.is_no_op;
    plan.match_notes = planned.match_notes;
    plan.diff_old_text = Some(planned.normalized_original);
    plan.diff_new_text = Some(planned.new_normalized);
    plan
}

fn decode_optional_diff_text(raw: &[u8], path_label: &str) -> Option<String> {
    if detect_utf16_bom(raw).is_some() {
        decode_text_buffer(raw, path_label, RequestedEncoding::Auto, true)
            .ok()
            .map(|d| d.raw_content)
    } else if !is_likely_binary(raw) {
        let slice = if has_utf8_bom(raw) { &raw[3..] } else { raw };
        std::str::from_utf8(slice).ok().map(ToString::to_string)
    } else {
        None
    }
}

pub(crate) fn plan_delete_entry(
    item: &MergedEditEntry,
    plans: &mut Vec<PlannedWrite>,
    confirmed_vacated_keys: &mut HashSet<String>,
    errors: &mut Vec<String>,
    conflicts: &LockConflicts,
) {
    let actual_path = resolve_actual_disk_path(&item.write_target_path)
        .unwrap_or_else(|| item.write_target_path.clone());
    let lst = match fs::symlink_metadata(&actual_path) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            errors.push(format!(
                "{}: file does not exist (cannot delete)",
                item.rel_path
            ));
            return;
        }
        Err(err) => {
            errors.push(format!(
                "{}: {}",
                item.rel_path,
                conflicts.format(&actual_path, &err)
            ));
            return;
        }
    };
    if lst.is_dir() {
        errors.push(format!("{}: refusing to delete a directory", item.rel_path));
        return;
    }

    if lst.file_type().is_symlink() {
        let link_target = match fs::read_link(&actual_path) {
            Ok(t) => t,
            Err(err) => {
                errors.push(format!(
                    "{}: {}",
                    item.rel_path,
                    conflicts.format(&actual_path, &err)
                ));
                return;
            }
        };
        confirmed_vacated_keys.insert(normalize_path_key(&actual_path));
        let mut plan = PlannedWrite::new(PlanKind::Delete, actual_path, item.rel_path.clone());
        plan.original_symlink_target = Some(link_target);
        plans.push(plan);
        return;
    }

    if let Err(err) = check_max_edit_file_size(&item.rel_path, lst.len()) {
        errors.push(err);
        return;
    }
    let (orig_buf, read_meta) = match read_file_bytes_capped(&actual_path, MAX_EDIT_FILE_BYTES) {
        Ok(pair) => pair,
        Err(CappedReadError::IsDir) => {
            errors.push(format!("{}: refusing to delete a directory", item.rel_path));
            return;
        }
        Err(CappedReadError::TooLarge { actual, limit }) => {
            errors.push(format!(
                "{}: File exceeds maximum size ({actual} bytes > {limit} bytes)",
                item.rel_path
            ));
            return;
        }
        Err(CappedReadError::Io(err)) => {
            errors.push(format!(
                "{}: {}",
                item.rel_path,
                conflicts.format(&actual_path, &err)
            ));
            return;
        }
    };
    let orig_text = decode_optional_diff_text(&orig_buf, &item.rel_path);
    let old_lines = orig_text.as_deref().map_or(0, count_lines) as isize;
    confirmed_vacated_keys.insert(normalize_path_key(&actual_path));

    let mut plan = PlannedWrite::new(PlanKind::Delete, actual_path, item.rel_path.clone());
    plan.original_bytes = Some(orig_buf);
    plan.original_meta = Some(cas_meta_from_fs(&read_meta));
    plan.line_delta = -old_lines;
    plan.diff_old_text = orig_text;
    plans.push(plan);
}

#[derive(Default)]
struct ExistingCreateInspection {
    exists: bool,
    original_bytes: Option<Vec<u8>>,
    original_meta: Option<CasMetadata>,
    original_symlink_target: Option<PathBuf>,
}

fn has_vacated_ancestor(path: &Path, confirmed_vacated_keys: &HashSet<String>) -> bool {
    let mut cur = path.parent();
    while let Some(dir) = cur {
        if confirmed_vacated_keys.contains(&normalize_path_key(dir)) {
            return true;
        }
        cur = dir.parent();
    }
    false
}

fn inspect_existing_create_target(
    item: &MergedEditEntry,
    confirmed_vacated_keys: &HashSet<String>,
    conflicts: &LockConflicts,
) -> Result<ExistingCreateInspection, String> {
    let lst = match fs::symlink_metadata(&item.write_target_path) {
        Ok(m) => m,
        Err(err)
            if err.kind() == io::ErrorKind::NotFound
                || (err.kind() == io::ErrorKind::NotADirectory
                    && has_vacated_ancestor(&item.write_target_path, confirmed_vacated_keys)) =>
        {
            return Ok(ExistingCreateInspection::default());
        }
        Err(err) => {
            return Err(format!(
                "{}: {}",
                item.rel_path,
                conflicts.format(&item.write_target_path, &err)
            ));
        }
    };

    if lst.file_type().is_symlink() {
        let mut is_dangling = false;
        match fs::metadata(&item.write_target_path) {
            Ok(st) if st.is_dir() => {
                return Err(format!("{}: target path is a directory", item.rel_path));
            }
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => is_dangling = true,
            Err(err) => {
                return Err(format!(
                    "{}: {}",
                    item.rel_path,
                    conflicts.format(&item.write_target_path, &err)
                ));
            }
        }
        if !item.overwrite {
            let kind = if is_dangling {
                "dangling symlink"
            } else {
                "symlink"
            };
            return Err(format!(
                "{}: {kind} already exists (set overwrite: true to replace it)",
                item.rel_path
            ));
        }
        let target = fs::read_link(&item.write_target_path).map_err(|e| {
            format!(
                "{}: {}",
                item.rel_path,
                conflicts.format(&item.write_target_path, &e)
            )
        })?;
        return Ok(ExistingCreateInspection {
            exists: true,
            original_symlink_target: Some(target),
            ..Default::default()
        });
    }

    if lst.is_dir() {
        return Err(format!("{}: target path is a directory", item.rel_path));
    }
    if !item.overwrite {
        return Err(format!(
            "{}: file already exists (set overwrite: true to replace it)",
            item.rel_path
        ));
    }
    let (orig_bytes, read_meta) = read_overwrite_original(
        &item.write_target_path,
        lst.len(),
        &item.rel_path,
        conflicts,
    )?;
    Ok(ExistingCreateInspection {
        exists: true,
        original_bytes: Some(orig_bytes),
        original_meta: Some(cas_meta_from_fs(&read_meta)),
        original_symlink_target: None,
    })
}

pub(crate) fn plan_create_entry(
    item: &MergedEditEntry,
    plans: &mut Vec<PlannedWrite>,
    confirmed_vacated_keys: &HashSet<String>,
    errors: &mut Vec<String>,
    conflicts: &LockConflicts,
) {
    let Some(create_text) = item.create.as_deref() else {
        return;
    };
    let vacated_in_batch =
        confirmed_vacated_keys.contains(&normalize_path_key(&item.write_target_path));
    let mut write_target_path = item.write_target_path.clone();
    let info = if vacated_in_batch {
        ExistingCreateInspection::default()
    } else {
        match inspect_existing_create_target(item, confirmed_vacated_keys, conflicts) {
            Ok(info) => {
                if info.exists
                    && let Some(actual) = resolve_actual_disk_path(&item.write_target_path)
                {
                    write_target_path = actual;
                }
                info
            }
            Err(err) => {
                errors.push(err);
                return;
            }
        }
    };

    let orig_utf16_bom = info.original_bytes.as_deref().and_then(detect_utf16_bom);
    let orig_utf8_bom =
        orig_utf16_bom.is_none() && info.original_bytes.as_deref().is_some_and(has_utf8_bom);
    let old_text = info
        .original_bytes
        .as_deref()
        .and_then(|buf| decode_optional_diff_text(buf, &item.rel_path));
    let old_lines = old_text.as_deref().map_or(0, count_lines) as isize;

    let create_body = create_text.strip_prefix('\u{FEFF}').unwrap_or(create_text);
    let new_bytes = match orig_utf16_bom {
        Some(Utf16BomKind::Le) => encode_text_buffer(create_body, DetectedEncoding::Utf16Le, true),
        Some(Utf16BomKind::Be) => encode_text_buffer(create_body, DetectedEncoding::Utf16Be, true),
        None => encode_text_buffer(create_body, DetectedEncoding::Utf8, orig_utf8_bom),
    };

    let mut plan = PlannedWrite::new(PlanKind::Write, write_target_path, item.rel_path.clone());
    plan.existed = info.exists;
    plan.original_bytes = info.original_bytes;
    plan.original_meta = info.original_meta;
    plan.original_symlink_target = info.original_symlink_target;
    plan.dest_was_vacated_in_batch = vacated_in_batch;
    plan.new_bytes = new_bytes;
    plan.hunk_count = 1;
    plan.line_delta = count_lines(create_body) as isize - old_lines;
    plan.created = !info.exists;
    plan.replace_symlink_entry = true;
    plan.diff_old_text = info.exists.then_some(old_text).flatten();
    plan.diff_new_text = Some(create_body.to_string());
    plans.push(plan);
}

pub(crate) fn plan_batch_entries(
    all_entries: &[MergedEditEntry],
    conflicts: &LockConflicts,
) -> (Vec<PlannedWrite>, Vec<String>) {
    let mut plans = Vec::new();
    let mut errors = Vec::new();
    let mut confirmed_vacated_keys = HashSet::new();

    let (mut deletes, mut renames, mut hunks, mut creates) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for item in all_entries {
        if item.delete {
            deletes.push(item);
        } else if item.create.is_some() {
            creates.push(item);
        } else if item.rename_target_path.is_some() && item.rename_to_abs.is_some() {
            renames.push(item);
        } else {
            hunks.push(item);
        }
    }

    for item in deletes {
        plan_delete_entry(
            item,
            &mut plans,
            &mut confirmed_vacated_keys,
            &mut errors,
            conflicts,
        );
    }
    if !renames.is_empty() {
        plan_rename_batch(
            &renames,
            &mut plans,
            &mut confirmed_vacated_keys,
            &mut errors,
            conflicts,
        );
    }
    if hunks.len() >= 2 {
        let planned_hunks: Vec<Result<PlannedWrite, Vec<String>>> = hunks
            .par_iter()
            .map(|item| {
                read_and_plan_text_hunks(&item.write_target_path, item, false, conflicts).map(
                    |planned| {
                        build_write_plan_from_hunks(
                            item.write_target_path.clone(),
                            item.rel_path.clone(),
                            planned,
                        )
                    },
                )
            })
            .collect();
        for outcome in planned_hunks {
            match outcome {
                Ok(plan) => plans.push(plan),
                Err(errs) => errors.extend(errs),
            }
        }
    } else {
        for item in hunks {
            match read_and_plan_text_hunks(&item.write_target_path, item, false, conflicts) {
                Ok(planned) => plans.push(build_write_plan_from_hunks(
                    item.write_target_path.clone(),
                    item.rel_path.clone(),
                    planned,
                )),
                Err(errs) => errors.extend(errs),
            }
        }
    }
    if creates.len() >= 2 {
        let planned_creates: Vec<(Vec<PlannedWrite>, Vec<String>)> = creates
            .par_iter()
            .map(|item| {
                let mut p = Vec::with_capacity(1);
                let mut e = Vec::new();
                plan_create_entry(item, &mut p, &confirmed_vacated_keys, &mut e, conflicts);
                (p, e)
            })
            .collect();
        for (p, e) in planned_creates {
            plans.extend(p);
            errors.extend(e);
        }
    } else {
        for item in creates {
            plan_create_entry(
                item,
                &mut plans,
                &confirmed_vacated_keys,
                &mut errors,
                conflicts,
            );
        }
    }

    (plans, errors)
}
