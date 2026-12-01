//! Cross-platform filesystem helpers, path safety guards, and Windows lock diagnostics.

use crate::types::MAX_EDIT_FILE_BYTES;
use agy_core::encoding::is_likely_binary_text_buffer;
use agy_core::paths::strip_windows_verbatim;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const WINDOWS_FILE_LOCK_HINT: &str =
    " (Windows file lock suspected; inspect holding processes before retrying)";

/// Returns true if any path segment targets Git internal metadata (`.git`),
/// without blocking `.gitignore`, `.github`, `.gitattributes`, `.gitmodules`, `.gitkeep`, etc.
pub(crate) fn is_git_internal_path(file_path: &Path) -> bool {
    file_path
        .to_string_lossy()
        .split(['\\', '/'])
        .any(|seg| seg.eq_ignore_ascii_case(".git"))
}

pub(crate) fn normalize_path_key(path: &Path) -> String {
    let s = path.to_string_lossy();
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s.into_owned()
    }
}

pub(crate) fn canonicalize_target_path(abs_path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(abs_path) {
        return strip_windows_verbatim(canon);
    }
    let mut trailing = Vec::new();
    let mut current = abs_path.to_path_buf();
    loop {
        let Some(parent) = current.parent() else {
            return abs_path.to_path_buf();
        };
        if parent == current {
            return abs_path.to_path_buf();
        }
        if let Some(name) = current.file_name() {
            trailing.push(name.to_os_string());
        }
        current = parent.to_path_buf();
        if let Ok(real_ancestor) = fs::canonicalize(&current) {
            let mut joined = strip_windows_verbatim(real_ancestor);
            for seg in trailing.into_iter().rev() {
                joined.push(seg);
            }
            return joined;
        }
    }
}

/// Canonicalizes ancestor directories without following a symlink at the final leaf name.
pub(crate) fn canonicalize_link_path(abs_path: &Path) -> PathBuf {
    let Some(parent) = abs_path.parent() else {
        return abs_path.to_path_buf();
    };
    if parent == abs_path {
        return abs_path.to_path_buf();
    }
    let real_parent = canonicalize_target_path(parent);
    match abs_path.file_name() {
        Some(name) => real_parent.join(name),
        None => real_parent,
    }
}

/// Resolves the exact on-disk path without following leaf symlinks, returning the true
/// directory-entry casing on Windows (or `None` if absent).
pub(crate) fn resolve_actual_disk_path(link_path: &Path) -> Option<PathBuf> {
    if !cfg!(windows) {
        return fs::symlink_metadata(link_path)
            .ok()
            .map(|_| link_path.to_path_buf());
    }
    let dir = link_path.parent()?;
    let base_lower = link_path.file_name()?.to_string_lossy().to_lowercase();
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.to_string_lossy().to_lowercase() == base_lower {
            return Some(dir.join(name));
        }
    }
    None
}

pub(crate) fn format_io_error(err: &io::Error) -> String {
    let base = err.to_string();
    let is_windows_lock = cfg!(windows)
        && (err.kind() == io::ErrorKind::PermissionDenied
            || matches!(err.raw_os_error(), Some(5 | 32 | 33)));
    if is_windows_lock && !base.contains(WINDOWS_FILE_LOCK_HINT) {
        format!("{base}{WINDOWS_FILE_LOCK_HINT}")
    } else {
        base
    }
}

pub(crate) fn create_file_symlink(original: &Path, link: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(original, link)
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_file(original, link)
    }
}

#[cfg(windows)]
fn clear_readonly_for_windows_remove(path: &Path, meta: &fs::Metadata) -> bool {
    let mut perms = meta.permissions();
    if perms.readonly() {
        #[expect(
            clippy::permissions_set_readonly_false,
            reason = "Windows-only: clears FILE_ATTRIBUTE_READONLY before unlink; never compiled on Unix"
        )]
        perms.set_readonly(false);
        let _ = fs::set_permissions(path, perms);
        return true;
    }
    false
}

#[cfg(not(windows))]
fn clear_readonly_for_windows_remove(_path: &Path, _meta: &fs::Metadata) -> bool {
    false
}

pub(crate) fn remove_file_ignore_not_found(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) if cfg!(windows) && err.kind() == io::ErrorKind::PermissionDenied => {
            if let Ok(meta) = fs::symlink_metadata(path) {
                if meta.is_dir() {
                    return Err(err);
                }
                if clear_readonly_for_windows_remove(path, &meta) {
                    return match fs::remove_file(path) {
                        Ok(()) => Ok(()),
                        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                        Err(e) => Err(e),
                    };
                }
            }
            Err(err)
        }
        Err(err) => Err(err),
    }
}

pub(crate) fn read_overwrite_original(
    write_target_path: &Path,
    size: u64,
    rel_path: &str,
) -> Result<Vec<u8>, String> {
    if size > MAX_EDIT_FILE_BYTES {
        return Err(format!(
            "{rel_path}: File exceeds maximum size ({size} bytes > {MAX_EDIT_FILE_BYTES} bytes)"
        ));
    }
    let buffer =
        fs::read(write_target_path).map_err(|e| format!("{rel_path}: {}", format_io_error(&e)))?;
    if is_likely_binary_text_buffer(&buffer, None, Some(buffer.len())) {
        return Err(format!(
            "{rel_path}: Cannot overwrite binary file with text content"
        ));
    }
    Ok(buffer)
}

pub(crate) fn has_windows_parent_dir_case_change(src_abs: &Path, dst_abs: &Path) -> bool {
    if !cfg!(windows) {
        return false;
    }
    let (Some(src_dir), Some(dst_dir)) = (src_abs.parent(), dst_abs.parent()) else {
        return false;
    };
    let s = src_dir.to_string_lossy().replace('/', "\\");
    let d = dst_dir.to_string_lossy().replace('/', "\\");
    if !s.eq_ignore_ascii_case(&d) {
        return false;
    }
    fn strip_drive(p: &str) -> &str {
        let b = p.as_bytes();
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            &p[2..]
        } else {
            p
        }
    }
    strip_drive(&s) != strip_drive(&d)
}
