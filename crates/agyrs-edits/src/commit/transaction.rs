//! Phase 2 Windows-safe temp-file backup-swap commit (parallel CAS/staging/cleanup under COMMIT_MUTEX) and reverse-order disk rollback.

use crate::commit::fs_ops::{
    create_file_symlink, format_io_error, read_file_bytes_capped, remove_file_ignore_not_found,
    rename_with_retry, resolve_actual_disk_path,
};
use crate::types::{CasMetadata, PlanKind, PlannedWrite};
use rayon::prelude::*;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::Mutex;

static COMMIT_MUTEX: OnceLock<Mutex<()>> = OnceLock::new();
static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

pub(crate) fn commit_mutex() -> &'static Mutex<()> {
    COMMIT_MUTEX.get_or_init(|| Mutex::new(()))
}

#[derive(Debug, Clone)]
pub(crate) struct RollbackFailure {
    pub(crate) path: String,
    pub(crate) reason: String,
}

#[derive(Debug)]
pub(crate) struct CommitWriteError {
    pub(crate) primary_message: String,
    pub(crate) rollback_failures: Vec<RollbackFailure>,
    pub(crate) cleanup_warnings: Vec<String>,
}

impl fmt::Display for CommitWriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.rollback_failures.is_empty() {
            write!(f, "{}", self.primary_message)?;
        } else {
            let details = self
                .rollback_failures
                .iter()
                .map(|r| format!("{}: {}", r.path, r.reason))
                .collect::<Vec<_>>()
                .join("; ");
            write!(
                f,
                "Write failed (incomplete rollback; {} rollback failure(s); workspace may be partially modified) [effects: unknown — inspect disk state before retrying]: {} | Rollback failures: {details}",
                self.rollback_failures.len(),
                self.primary_message
            )?;
        }
        if !self.cleanup_warnings.is_empty() {
            write!(
                f,
                " | Cleanup warnings: {}",
                self.cleanup_warnings.join("; ")
            )?;
        }
        Ok(())
    }
}

fn make_sibling_temp_path(target: &Path, tag: &str) -> PathBuf {
    let dir = target.parent().unwrap_or_else(|| Path::new("."));
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or(std::borrow::Cow::Borrowed("file"));
    let pid = std::process::id();
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    dir.join(format!(".{name}.{tag}-{pid}-{seq}"))
}

#[derive(Default)]
struct TxState {
    committed: Vec<CommittedStep>,
    inline_rollback_failures: Vec<RollbackFailure>,
}

fn ensure_parent_dir_tracked(dir: &Path, tx: &mut TxState) -> io::Result<()> {
    let mut missing = Vec::new();
    let mut cur = dir.to_path_buf();
    loop {
        match fs::symlink_metadata(&cur) {
            Ok(_) => break,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                missing.push(cur.clone());
                match cur.parent() {
                    Some(p) if p != cur => cur = p.to_path_buf(),
                    _ => break,
                }
            }
            Err(_) => break,
        }
    }
    for d in missing.into_iter().rev() {
        match fs::create_dir(&d) {
            Ok(()) => tx.committed.push(CommittedStep::DirCreated { path: d }),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err),
        }
    }
    if fs::metadata(dir).is_ok_and(|m| m.is_dir()) {
        Ok(())
    } else {
        fs::create_dir_all(dir)
    }
}

fn stage_temp_file(target: &Path, bytes: &[u8], meta: Option<&CasMetadata>) -> io::Result<PathBuf> {
    let tmp = make_sibling_temp_path(target, "agy-tmp");
    let write_res = (|| -> io::Result<()> {
        let mut f = File::create(&tmp)?;
        f.write_all(bytes)?;
        f.flush()?;
        if !cfg!(windows)
            && let Some(perms) = meta.and_then(|m| m.permissions.as_ref())
        {
            let _ = fs::set_permissions(&tmp, perms.clone());
        }
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = remove_file_ignore_not_found(&tmp);
        return Err(err);
    }
    Ok(tmp)
}

pub(crate) fn restore_regular_file_bytes(
    target: &Path,
    bytes: &[u8],
    meta: Option<&CasMetadata>,
) -> io::Result<()> {
    let target_exists = match fs::symlink_metadata(target) {
        Ok(disk_meta) => {
            if disk_meta.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::IsADirectory,
                    format!(
                        "cannot restore regular file over directory: {}",
                        target.display()
                    ),
                ));
            }
            true
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => false,
        Err(err) => return Err(err),
    };
    let tmp = match stage_temp_file(target, bytes, meta) {
        Ok(p) => p,
        Err(err) => {
            if target_exists
                && read_file_bytes_capped(target, bytes.len() as u64)
                    .is_ok_and(|(cur, _)| cur == bytes)
            {
                return Ok(());
            }
            return Err(err);
        }
    };

    if cfg!(windows) && target_exists {
        let old_bak = make_sibling_temp_path(target, "agy-rb-old");
        if let Err(err) = rename_with_retry(target, &old_bak) {
            let _ = remove_file_ignore_not_found(&tmp);
            if read_file_bytes_capped(target, bytes.len() as u64).is_ok_and(|(cur, _)| cur == bytes)
            {
                return Ok(());
            }
            return Err(err);
        }
        if let Err(err) = rename_with_retry(&tmp, target) {
            let _ = remove_file_ignore_not_found(&tmp);
            if let Err(undo_err) = rename_with_retry(&old_bak, target) {
                return Err(io::Error::new(
                    err.kind(),
                    format!(
                        "{err} (also failed to restore {} -> {}: {undo_err})",
                        old_bak.display(),
                        target.display()
                    ),
                ));
            }
            return Err(err);
        }
        let _ = remove_file_ignore_not_found(&old_bak);
        return Ok(());
    }

    if let Err(err) = rename_with_retry(&tmp, target) {
        let _ = remove_file_ignore_not_found(&tmp);
        if target_exists
            && read_file_bytes_capped(target, bytes.len() as u64).is_ok_and(|(cur, _)| cur == bytes)
        {
            return Ok(());
        }
        return Err(err);
    }
    Ok(())
}

fn restore_casing_on_windows(original_path: &Path) -> io::Result<()> {
    if !cfg!(windows) {
        return Ok(());
    }
    let Some(actual) = resolve_actual_disk_path(original_path) else {
        return Ok(());
    };
    if actual == original_path {
        return Ok(());
    }
    let hop = make_sibling_temp_path(original_path, "agy-rb");
    rename_with_retry(&actual, &hop)?;
    if let Err(err) = rename_with_retry(&hop, original_path) {
        if let Err(undo_err) = rename_with_retry(&hop, &actual) {
            return Err(io::Error::new(
                err.kind(),
                format!(
                    "{err} (also failed to restore {} -> {}: {undo_err})",
                    hop.display(),
                    actual.display()
                ),
            ));
        }
        return Err(err);
    }
    Ok(())
}

#[derive(Debug)]
enum CommittedStep {
    DirCreated {
        path: PathBuf,
    },
    Deleted {
        plan_idx: usize,
        backup_path: Option<PathBuf>,
    },
    CaseRenamed {
        plan_idx: usize,
        backup_path: Option<PathBuf>,
    },
    RenameVacated {
        plan_idx: usize,
        backup_path: Option<PathBuf>,
    },
    RenameWritten {
        plan_idx: usize,
        backup_path: Option<PathBuf>,
    },
    Written {
        plan_idx: usize,
        backup_path: Option<PathBuf>,
    },
}

#[derive(Debug)]
pub(crate) struct CommitReceipt {
    committed: Vec<CommittedStep>,
    pub(crate) cleanup_warnings: Vec<String>,
}

impl CommittedStep {
    fn clear_backup_path(&mut self) {
        match self {
            Self::DirCreated { .. } => {}
            Self::Deleted { backup_path, .. }
            | Self::CaseRenamed { backup_path, .. }
            | Self::RenameVacated { backup_path, .. }
            | Self::RenameWritten { backup_path, .. }
            | Self::Written { backup_path, .. } => *backup_path = None,
        }
    }

    fn backup_path(&self) -> Option<&Path> {
        match self {
            Self::DirCreated { .. } => None,
            Self::Deleted { backup_path, .. }
            | Self::CaseRenamed { backup_path, .. }
            | Self::RenameVacated { backup_path, .. }
            | Self::RenameWritten { backup_path, .. }
            | Self::Written { backup_path, .. } => backup_path.as_deref(),
        }
    }

    fn label(&self, plans: &[PlannedWrite]) -> String {
        match self {
            Self::DirCreated { path } => path.display().to_string(),
            Self::Deleted { plan_idx, .. }
            | Self::RenameVacated { plan_idx, .. }
            | Self::Written { plan_idx, .. } => plans[*plan_idx].rel_path.clone(),
            Self::RenameWritten { plan_idx, .. } => plans[*plan_idx]
                .rename_rel_path
                .clone()
                .unwrap_or_else(|| plans[*plan_idx].rel_path.clone()),
            Self::CaseRenamed { plan_idx, .. } => {
                let p = &plans[*plan_idx];
                match p.rename_rel_path.as_deref() {
                    Some(ren) if ren != p.rel_path => format!("{} -> {ren}", p.rel_path),
                    _ => p.rel_path.clone(),
                }
            }
        }
    }
}

fn try_restore_backup(backup_path: Option<&Path>, dest: &Path) -> bool {
    backup_path.is_some_and(|bak| {
        fs::symlink_metadata(bak).is_ok() && rename_with_retry(bak, dest).is_ok()
    })
}

struct RollbackTarget<'a> {
    dest: &'a Path,
    restore_dest: &'a Path,
    backup_path: Option<&'a Path>,
    existed: bool,
    vacated_in_batch: bool,
    orig_symlink: Option<&'a Path>,
    orig_bytes: Option<&'a [u8]>,
    orig_meta: Option<&'a CasMetadata>,
}

fn rollback_written_target(t: RollbackTarget<'_>) -> io::Result<()> {
    let nothing_to_restore =
        t.vacated_in_batch || (t.orig_symlink.is_none() && (!t.existed || t.orig_bytes.is_none()));
    if t.backup_path.is_none() && nothing_to_restore {
        remove_file_ignore_not_found(t.dest)?;
        return Ok(());
    }
    if t.backup_path.is_some() {
        let _ = remove_file_ignore_not_found(t.dest);
        if try_restore_backup(t.backup_path, t.restore_dest) {
            return Ok(());
        }
    }
    if !t.vacated_in_batch {
        if let Some(sym) = t.orig_symlink {
            let _ = remove_file_ignore_not_found(t.dest);
            create_file_symlink(sym, t.restore_dest)?;
        } else if t.existed
            && let Some(bytes) = t.orig_bytes
        {
            // Keep existing target intact on disk until sibling temp staging and atomic swap succeed.
            restore_regular_file_bytes(t.restore_dest, bytes, t.orig_meta)?;
            restore_casing_on_windows(t.restore_dest)?;
        }
    }
    Ok(())
}

fn rollback_single_step(step: &CommittedStep, plans: &[PlannedWrite]) -> io::Result<()> {
    match step {
        CommittedStep::DirCreated { path } => {
            let _ = fs::remove_dir(path);
            Ok(())
        }
        CommittedStep::Deleted {
            plan_idx,
            backup_path,
        }
        | CommittedStep::RenameVacated {
            plan_idx,
            backup_path,
        } => {
            let plan = &plans[*plan_idx];
            let target = &plan.write_target_path;
            if backup_path.is_some() {
                let _ = remove_file_ignore_not_found(target);
                if try_restore_backup(backup_path.as_deref(), target) {
                    return Ok(());
                }
            }
            if let Some(ref sym) = plan.original_symlink_target {
                let _ = remove_file_ignore_not_found(target);
                create_file_symlink(sym, target)?;
            } else if let Some(ref orig_bytes) = plan.original_bytes {
                restore_regular_file_bytes(target, orig_bytes, plan.original_meta.as_ref())?;
                restore_casing_on_windows(target)?;
            }
            Ok(())
        }
        CommittedStep::CaseRenamed {
            plan_idx,
            backup_path,
        } => {
            let plan = &plans[*plan_idx];
            let src = &plan.write_target_path;
            let dest = plan.rename_target_path.as_deref().unwrap_or(src);
            if let Some(bak) = backup_path.as_deref() {
                let _ = remove_file_ignore_not_found(dest);
                if try_restore_backup(Some(bak), src) {
                    return Ok(());
                }
                if fs::symlink_metadata(bak).is_ok() {
                    return Err(io::Error::other(format!(
                        "failed to restore backup {} -> {} (target {} could not be cleared)",
                        bak.display(),
                        src.display(),
                        dest.display()
                    )));
                }
            }
            let hop = make_sibling_temp_path(src, "agy-rb");
            let moved_to_hop = match rename_with_retry(dest, &hop) {
                Ok(()) => true,
                Err(err) if err.kind() == io::ErrorKind::NotFound => false,
                Err(err) => return Err(err),
            };
            if moved_to_hop && plan.hunk_count == 0 && rename_with_retry(&hop, src).is_ok() {
                return Ok(());
            }
            if let Some(ref sym) = plan.original_symlink_target {
                if moved_to_hop {
                    let _ = remove_file_ignore_not_found(&hop);
                }
                let _ = remove_file_ignore_not_found(dest);
                create_file_symlink(sym, src)?;
            } else if let Some(ref orig_bytes) = plan.original_bytes {
                if let Err(err) =
                    restore_regular_file_bytes(src, orig_bytes, plan.original_meta.as_ref())
                {
                    if moved_to_hop && let Err(undo_err) = rename_with_retry(&hop, dest) {
                        return Err(io::Error::new(
                            err.kind(),
                            format!(
                                "{err} (also failed to restore {} -> {}: {undo_err})",
                                hop.display(),
                                dest.display()
                            ),
                        ));
                    }
                    return Err(err);
                }
                if moved_to_hop {
                    let _ = remove_file_ignore_not_found(&hop);
                }
            } else if moved_to_hop {
                rename_with_retry(&hop, src)?;
            }
            Ok(())
        }
        CommittedStep::RenameWritten {
            plan_idx,
            backup_path,
        } => {
            let p = &plans[*plan_idx];
            let dest = p
                .rename_target_path
                .as_deref()
                .unwrap_or(&p.write_target_path);
            rollback_written_target(RollbackTarget {
                dest,
                restore_dest: p.dest_original_path.as_deref().unwrap_or(dest),
                backup_path: backup_path.as_deref(),
                existed: p.dest_existed,
                vacated_in_batch: p.dest_was_vacated_in_batch,
                orig_symlink: p.dest_original_symlink_target.as_deref(),
                orig_bytes: p.dest_original_bytes.as_deref(),
                orig_meta: p.dest_original_meta.as_ref(),
            })
        }
        CommittedStep::Written {
            plan_idx,
            backup_path,
        } => {
            let p = &plans[*plan_idx];
            rollback_written_target(RollbackTarget {
                dest: &p.write_target_path,
                restore_dest: &p.write_target_path,
                backup_path: backup_path.as_deref(),
                existed: p.existed,
                vacated_in_batch: p.dest_was_vacated_in_batch,
                orig_symlink: p.original_symlink_target.as_deref(),
                orig_bytes: p.original_bytes.as_deref(),
                orig_meta: p.original_meta.as_ref(),
            })
        }
    }
}

pub(crate) fn clean_backup_files_collect_warnings(backups: &[PathBuf]) -> Vec<String> {
    let format_warn = |bak: &Path, err: io::Error| {
        format!(
            "leftover backup {}: {}",
            bak.display(),
            format_io_error(&err)
        )
    };
    if backups.len() >= 2 {
        backups
            .par_iter()
            .filter_map(|bak| {
                remove_file_ignore_not_found(bak)
                    .err()
                    .map(|e| format_warn(bak, e))
            })
            .collect()
    } else {
        backups
            .iter()
            .filter_map(|bak| {
                remove_file_ignore_not_found(bak)
                    .err()
                    .map(|e| format_warn(bak, e))
            })
            .collect()
    }
}

fn rollback_committed_steps(
    committed: &[CommittedStep],
    plans: &[PlannedWrite],
    backups_to_clean: &[PathBuf],
    mut failures: Vec<RollbackFailure>,
) -> (Vec<RollbackFailure>, Vec<String>) {
    for step in committed.iter().rev() {
        if let Err(err) = rollback_single_step(step, plans) {
            let reason = match step.backup_path() {
                Some(bak) if fs::symlink_metadata(bak).is_ok() => format!(
                    "{} (backup preserved at {})",
                    format_io_error(&err),
                    bak.display()
                ),
                _ => format_io_error(&err),
            };
            failures.push(RollbackFailure {
                path: step.label(plans),
                reason,
            });
        }
    }
    let cleanup_warnings = if failures.is_empty() {
        clean_backup_files_collect_warnings(backups_to_clean)
    } else {
        Vec::new()
    };
    (failures, cleanup_warnings)
}

fn reject_if_readonly_file(path: &Path) -> io::Result<()> {
    // Respect OS read-only attribute: Windows MoveFileEx allows renaming a read-only
    // file into a backup path, bypassing read-only protection and leaving undeletable `.agy-bak`.
    if let Ok(disk_meta) = fs::symlink_metadata(path)
        && !disk_meta.file_type().is_symlink()
        && disk_meta.permissions().readonly()
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("Target file is read-only: {}", path.display()),
        ));
    }
    Ok(())
}

fn undo_rename_or_record(
    bak: &Path,
    restore_dest: &Path,
    label: &str,
    rollback_failures: &mut Vec<RollbackFailure>,
) {
    if let Err(restore_err) = rename_with_retry(bak, restore_dest) {
        rollback_failures.push(RollbackFailure {
            path: label.to_string(),
            reason: format!(
                "failed to restore backup {} -> {}: {}",
                bak.display(),
                restore_dest.display(),
                format_io_error(&restore_err)
            ),
        });
    }
}

fn write_atomic_with_backup(
    target: &Path,
    restore_target: &Path,
    label: &str,
    bytes: &[u8],
    meta: Option<&CasMetadata>,
    target_existed_on_disk: bool,
    tx: &mut TxState,
) -> io::Result<Option<PathBuf>> {
    if target_existed_on_disk {
        reject_if_readonly_file(target)?;
    }
    if let Some(parent) = target.parent() {
        ensure_parent_dir_tracked(parent, tx)?;
    }
    let tmp = stage_temp_file(target, bytes, meta)?;

    if target_existed_on_disk {
        let bak = make_sibling_temp_path(target, "agy-bak");
        if let Err(err) = rename_with_retry(target, &bak) {
            let _ = remove_file_ignore_not_found(&tmp);
            return Err(err);
        }
        if let Err(err) = rename_with_retry(&tmp, target) {
            let _ = remove_file_ignore_not_found(&tmp);
            undo_rename_or_record(
                &bak,
                restore_target,
                label,
                &mut tx.inline_rollback_failures,
            );
            return Err(err);
        }
        return Ok(Some(bak));
    }

    if let Err(err) = rename_with_retry(&tmp, target) {
        let _ = remove_file_ignore_not_found(&tmp);
        return Err(err);
    }
    Ok(None)
}

fn vacate_to_backup(
    target: &Path,
    backups_to_clean: &mut Vec<PathBuf>,
) -> io::Result<Option<PathBuf>> {
    reject_if_readonly_file(target)?;
    let bak = make_sibling_temp_path(target, "agy-bak");
    match rename_with_retry(target, &bak) {
        Ok(()) => {
            backups_to_clean.push(bak.clone());
            Ok(Some(bak))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

fn swap_staged_temp_into_target(
    target: &Path,
    label: &str,
    tmp: &Path,
    target_existed_on_disk: bool,
) -> Result<Option<PathBuf>, (io::Error, Vec<RollbackFailure>)> {
    if target_existed_on_disk {
        let bak = make_sibling_temp_path(target, "agy-bak");
        if let Err(err) = rename_with_retry(target, &bak) {
            let _ = remove_file_ignore_not_found(tmp);
            return Err((err, Vec::new()));
        }
        if let Err(err) = rename_with_retry(tmp, target) {
            let _ = remove_file_ignore_not_found(tmp);
            let mut inline_failures = Vec::new();
            undo_rename_or_record(&bak, target, label, &mut inline_failures);
            return Err((err, inline_failures));
        }
        return Ok(Some(bak));
    }

    if let Err(err) = rename_with_retry(tmp, target) {
        let _ = remove_file_ignore_not_found(tmp);
        return Err((err, Vec::new()));
    }
    Ok(None)
}

fn commit_parallel_writes(
    plans: &[PlannedWrite],
    writes: &[usize],
    backups_to_clean: &mut Vec<PathBuf>,
    tx: &mut TxState,
) -> io::Result<()> {
    for &idx in writes {
        if let Some(parent) = plans[idx].write_target_path.parent() {
            ensure_parent_dir_tracked(parent, tx)?;
        }
    }

    let staged: Vec<io::Result<PathBuf>> = writes
        .par_iter()
        .map(|&idx| {
            let plan = &plans[idx];
            let target_occupied = plan.existed && !plan.dest_was_vacated_in_batch;
            if target_occupied {
                reject_if_readonly_file(&plan.write_target_path)?;
            }
            stage_temp_file(
                &plan.write_target_path,
                &plan.new_bytes,
                plan.original_meta.as_ref(),
            )
        })
        .collect();

    if staged.iter().any(Result::is_err) {
        let mut first_err: Option<io::Error> = None;
        let to_remove: Vec<PathBuf> = staged
            .into_iter()
            .filter_map(|res| match res {
                Ok(tmp) => Some(tmp),
                Err(err) => {
                    if first_err.is_none() {
                        first_err = Some(err);
                    }
                    None
                }
            })
            .collect();
        to_remove.par_iter().for_each(|tmp| {
            let _ = remove_file_ignore_not_found(tmp);
        });
        return Err(first_err.unwrap_or_else(|| io::Error::other("write staging failed")));
    }

    let staged_paths: Vec<(usize, PathBuf)> = writes
        .iter()
        .copied()
        .zip(staged.into_iter().filter_map(Result::ok))
        .collect();

    type SwapOutcome = Result<Option<PathBuf>, (io::Error, Vec<RollbackFailure>)>;
    let swap_results: Vec<(usize, SwapOutcome)> = staged_paths
        .par_iter()
        .map(|(idx, tmp)| {
            let plan = &plans[*idx];
            let target_occupied = plan.existed && !plan.dest_was_vacated_in_batch;
            let res = swap_staged_temp_into_target(
                &plan.write_target_path,
                &plan.rel_path,
                tmp,
                target_occupied,
            );
            (*idx, res)
        })
        .collect();

    let mut first_err: Option<io::Error> = None;
    for (idx, res) in swap_results {
        match res {
            Ok(bak) => {
                if let Some(ref b) = bak {
                    backups_to_clean.push(b.clone());
                }
                tx.committed.push(CommittedStep::Written {
                    plan_idx: idx,
                    backup_path: bak,
                });
            }
            Err((err, inline_failures)) => {
                tx.inline_rollback_failures.extend(inline_failures);
                if first_err.is_none() {
                    first_err = Some(err);
                }
            }
        }
    }

    if let Some(err) = first_err {
        return Err(err);
    }
    Ok(())
}

fn commit_planned_writes_inner<F>(
    plans: &[PlannedWrite],
    mut before_step: F,
    parallel_writes: bool,
) -> Result<CommitReceipt, CommitWriteError>
where
    F: FnMut(&Path) -> io::Result<()>,
{
    let mut backups_to_clean: Vec<PathBuf> = Vec::new();
    let mut tx = TxState::default();

    let (mut deletes, mut case_renames, mut move_renames, mut writes) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for (i, plan) in plans.iter().enumerate() {
        if plan.is_no_op {
            continue;
        }
        match plan.kind {
            PlanKind::Delete => deletes.push(i),
            PlanKind::Rename if plan.is_case_only_rename => case_renames.push(i),
            PlanKind::Rename => move_renames.push(i),
            PlanKind::Write => writes.push(i),
        }
    }

    let exec_result: io::Result<()> = (|| {
        for &idx in &deletes {
            let plan = &plans[idx];
            before_step(&plan.write_target_path)?;
            let backup_path = vacate_to_backup(&plan.write_target_path, &mut backups_to_clean)?;
            tx.committed.push(CommittedStep::Deleted {
                plan_idx: idx,
                backup_path,
            });
        }

        for &idx in &case_renames {
            let plan = &plans[idx];
            let src = &plan.write_target_path;
            let dest = plan.rename_target_path.as_deref().unwrap_or(src);
            before_step(dest)?;
            reject_if_readonly_file(src)?;
            let hop = make_sibling_temp_path(src, "agy-bak");
            rename_with_retry(src, &hop)?;
            if plan.hunk_count > 0 {
                if let Err(err) = write_atomic_with_backup(
                    dest,
                    dest,
                    &plan.rel_path,
                    &plan.new_bytes,
                    plan.original_meta.as_ref(),
                    false,
                    &mut tx,
                ) {
                    let _ = remove_file_ignore_not_found(dest);
                    undo_rename_or_record(
                        &hop,
                        src,
                        &plan.rel_path,
                        &mut tx.inline_rollback_failures,
                    );
                    return Err(err);
                }
                backups_to_clean.push(hop.clone());
                tx.committed.push(CommittedStep::CaseRenamed {
                    plan_idx: idx,
                    backup_path: Some(hop),
                });
            } else {
                if let Err(err) = rename_with_retry(&hop, dest) {
                    undo_rename_or_record(
                        &hop,
                        src,
                        &plan.rel_path,
                        &mut tx.inline_rollback_failures,
                    );
                    return Err(err);
                }
                tx.committed.push(CommittedStep::CaseRenamed {
                    plan_idx: idx,
                    backup_path: None,
                });
            }
        }

        for &idx in &move_renames {
            let plan = &plans[idx];
            before_step(&plan.write_target_path)?;
            let backup_path = vacate_to_backup(&plan.write_target_path, &mut backups_to_clean)?;
            tx.committed.push(CommittedStep::RenameVacated {
                plan_idx: idx,
                backup_path,
            });
        }

        for &idx in &move_renames {
            let plan = &plans[idx];
            let dest = plan
                .rename_target_path
                .as_deref()
                .unwrap_or(&plan.write_target_path);
            before_step(dest)?;
            let dest_occupied = plan.dest_existed && !plan.dest_was_vacated_in_batch;
            let dest_label = plan.rename_rel_path.as_deref().unwrap_or(&plan.rel_path);
            let restore_dest = plan.dest_original_path.as_deref().unwrap_or(dest);
            let dest_bak = if let Some(ref sym) = plan.original_symlink_target {
                if let Some(parent) = dest.parent() {
                    ensure_parent_dir_tracked(parent, &mut tx)?;
                }
                let bak = if dest_occupied {
                    reject_if_readonly_file(dest)?;
                    let b = make_sibling_temp_path(dest, "agy-bak");
                    rename_with_retry(dest, &b)?;
                    Some(b)
                } else {
                    None
                };
                if let Err(err) = create_file_symlink(sym, dest) {
                    if let Some(ref b) = bak {
                        undo_rename_or_record(
                            b,
                            restore_dest,
                            dest_label,
                            &mut tx.inline_rollback_failures,
                        );
                    }
                    return Err(err);
                }
                bak
            } else {
                write_atomic_with_backup(
                    dest,
                    restore_dest,
                    dest_label,
                    &plan.new_bytes,
                    plan.original_meta.as_ref(),
                    dest_occupied,
                    &mut tx,
                )?
            };
            if let Some(ref bak) = dest_bak {
                backups_to_clean.push(bak.clone());
            }
            tx.committed.push(CommittedStep::RenameWritten {
                plan_idx: idx,
                backup_path: dest_bak,
            });
        }

        if parallel_writes && writes.len() >= 2 {
            commit_parallel_writes(plans, &writes, &mut backups_to_clean, &mut tx)?;
        } else {
            for &idx in &writes {
                let plan = &plans[idx];
                before_step(&plan.write_target_path)?;
                let target_occupied = plan.existed && !plan.dest_was_vacated_in_batch;
                let bak = write_atomic_with_backup(
                    &plan.write_target_path,
                    &plan.write_target_path,
                    &plan.rel_path,
                    &plan.new_bytes,
                    plan.original_meta.as_ref(),
                    target_occupied,
                    &mut tx,
                )?;
                if let Some(ref b) = bak {
                    backups_to_clean.push(b.clone());
                }
                tx.committed.push(CommittedStep::Written {
                    plan_idx: idx,
                    backup_path: bak,
                });
            }
        }

        Ok(())
    })();

    if let Err(err) = exec_result {
        let (rollback_failures, cleanup_warnings) = rollback_committed_steps(
            &tx.committed,
            plans,
            &backups_to_clean,
            tx.inline_rollback_failures,
        );
        return Err(CommitWriteError {
            primary_message: format_io_error(&err),
            rollback_failures,
            cleanup_warnings,
        });
    }

    let cleanup_warnings = clean_backup_files_collect_warnings(&backups_to_clean);
    for step in &mut tx.committed {
        step.clear_backup_path();
    }
    Ok(CommitReceipt {
        committed: tx.committed,
        cleanup_warnings,
    })
}

pub(crate) fn commit_planned_writes(
    plans: &[PlannedWrite],
) -> Result<CommitReceipt, CommitWriteError> {
    commit_planned_writes_inner(plans, |_| Ok(()), true)
}

pub(crate) fn rollback_committed_receipt(
    receipt: &CommitReceipt,
    plans: &[PlannedWrite],
) -> Vec<RollbackFailure> {
    rollback_committed_steps(&receipt.committed, plans, &[], Vec::new()).0
}

#[cfg(test)]
pub(crate) fn commit_planned_writes_with_hook<F>(
    plans: &[PlannedWrite],
    before_step: F,
) -> Result<CommitReceipt, CommitWriteError>
where
    F: FnMut(&Path) -> io::Result<()>,
{
    commit_planned_writes_inner(plans, before_step, false)
}
