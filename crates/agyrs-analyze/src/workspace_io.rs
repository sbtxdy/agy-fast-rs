//! Shared bounded workspace walker, file reader, budget helpers, and path validation for `agyrs-analyze`.

use agyrs_core::ToolOutput;
use agyrs_core::args::with_validation_example;
use agyrs_core::encoding::{BoundedTextRead, RequestedEncoding, read_text_file_bounded};
use agyrs_core::paths::{
    DEFAULT_IGNORE_DIRS, canonicalize_best_effort, find_git_root, is_windows_drive_relative_path,
    is_windows_reserved_device_path, join_posix, parent_posix, rel_posix_under,
    resolve_checked_path, validate_existing_dir,
};
use ignore::{WalkBuilder, WalkState};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

const MAX_WALK_DEPTH: usize = 32;

#[derive(Debug, Clone)]
pub(crate) struct WalkedFile {
    pub abs_path: PathBuf,
    pub rel_path: String,
}

#[derive(Debug, Default)]
pub(crate) struct RepoWalkResult {
    pub files: Vec<WalkedFile>,
    pub truncated: bool,
}

/// Simultaneous character + UTF-8 byte ceiling used by `diff_impact` and `dep_graph` renderers.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DualBudget {
    pub chars: usize,
    pub bytes: usize,
}

impl DualBudget {
    pub(crate) fn new(chars: usize, bytes: usize) -> Self {
        Self { chars, bytes }
    }

    pub(crate) fn fits(self, s: &str) -> bool {
        s.chars().count() <= self.chars && s.len() <= self.bytes
    }

    pub(crate) fn fits_joined(self, a: &str, b: &str, c: &str) -> bool {
        a.chars().count() + b.chars().count() + c.chars().count() <= self.chars
            && a.len() + b.len() + c.len() <= self.bytes
    }

    pub(crate) fn sub(self, s: &str) -> Self {
        Self {
            chars: self.chars.saturating_sub(s.chars().count()),
            bytes: self.bytes.saturating_sub(s.len()),
        }
    }

    pub(crate) fn secondary_slice(
        self,
        pct: usize,
        floor: usize,
        primary_full: &str,
        sep_len: usize,
    ) -> Self {
        Self {
            chars: ((self.chars * pct) / 100)
                .max(floor)
                .max(
                    self.chars
                        .saturating_sub(primary_full.chars().count() + sep_len),
                )
                .min(self.chars),
            bytes: ((self.bytes * pct) / 100)
                .max(floor)
                .max(self.bytes.saturating_sub(primary_full.len() + sep_len))
                .min(self.bytes),
        }
    }
}

/// Reads a regular text file bounded by `max_bytes` using auto encoding detection.
pub(crate) fn read_bounded_text(path: &Path, max_bytes: u64) -> Option<String> {
    match read_text_file_bounded(path, max_bytes, RequestedEncoding::Auto, false) {
        Ok(BoundedTextRead::Ok(d)) => Some(d.raw_content),
        _ => None,
    }
}

/// Formats up to `limit` items joined by `", "` with an optional ` (+N more)` suffix.
pub(crate) fn format_preview_list<S: AsRef<str>>(items: &[S], limit: usize) -> String {
    let preview: Vec<&str> = items.iter().take(limit).map(AsRef::as_ref).collect();
    if items.len() > limit {
        format!("{} (+{} more)", preview.join(", "), items.len() - limit)
    } else {
        preview.join(", ")
    }
}

/// Appends formatted lines into `out` while reserving room for an omission footer when truncated.
pub(crate) fn pack_lines_with_footer<T>(
    out: &mut String,
    items: &[T],
    total_count: usize,
    budget: DualBudget,
    mut render_item: impl FnMut(&T) -> String,
    mut render_footer: impl FnMut(usize) -> String,
) -> usize {
    let mut shown = 0usize;
    for item in items {
        let line = render_item(item);
        let rem_after = total_count.saturating_sub(shown + 1);
        let reserve = if rem_after > 0 {
            render_footer(rem_after)
        } else {
            String::new()
        };
        if budget.fits_joined(out, &line, &reserve) {
            out.push_str(&line);
            shown += 1;
        } else {
            break;
        }
    }
    let omitted = total_count.saturating_sub(shown);
    if omitted > 0 {
        let footer = render_footer(omitted);
        if budget.sub(out).fits(&footer) {
            out.push_str(&footer);
        }
    }
    shown
}

pub(crate) fn rust_file_name_and_stem(rel: &str) -> (&str, &str) {
    let path = Path::new(rel);
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    (name, stem)
}

/// Returns the directory holding direct Rust 2018+ child submodules of `source_rel`.
pub(crate) fn rust_child_module_dir(source_rel: &str) -> Option<String> {
    let parent = parent_posix(source_rel);
    let (file_name, stem) = rust_file_name_and_stem(source_rel);
    if matches!(file_name, "lib.rs" | "main.rs" | "mod.rs") {
        Some(parent.to_string())
    } else if !stem.is_empty() {
        Some(join_posix(parent, stem))
    } else {
        None
    }
}

/// Walks files under `walk_root`, returning paths relative to `rel_base` (POSIX-normalized),
/// respecting `.gitignore` and `DEFAULT_IGNORE_DIRS`, bounded by `max_files` and `deadline`.
pub(crate) fn walk_repo_files<F>(
    walk_root: &Path,
    rel_base: &Path,
    max_files: usize,
    deadline: Instant,
    predicate: F,
) -> RepoWalkResult
where
    F: Fn(&Path, &str) -> bool + Sync,
{
    let mut result = RepoWalkResult::default();
    if Instant::now() >= deadline {
        result.truncated = true;
        return result;
    }

    let canon_walk_root = canonicalize_best_effort(walk_root);
    let canon_rel_base = canonicalize_best_effort(rel_base);
    let in_git_repo = find_git_root(&canon_walk_root).is_some();
    let walk_threads = std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 8))
        .unwrap_or(4);

    let mut builder = WalkBuilder::new(&canon_walk_root);
    builder
        .threads(walk_threads)
        .max_depth(Some(MAX_WALK_DEPTH))
        .follow_links(false)
        .hidden(true)
        .ignore(true)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(in_git_repo)
        .parents(in_git_repo)
        .require_git(in_git_repo);

    builder.filter_entry(move |entry| {
        if entry.depth() == 0 {
            return true;
        }
        if entry.file_type().is_some_and(|ft| ft.is_dir()) {
            let name = entry.file_name().to_string_lossy();
            if DEFAULT_IGNORE_DIRS.contains(&name.as_ref()) {
                return false;
            }
        }
        true
    });

    let collected_batches: Arc<Mutex<Vec<Vec<WalkedFile>>>> = Arc::new(Mutex::new(Vec::new()));
    let truncated = Arc::new(AtomicBool::new(false));
    let count = Arc::new(AtomicUsize::new(0));
    let pred_ref = &predicate;
    let base_ref = &canon_rel_base;

    builder.build_parallel().run(|| {
        let batches = Arc::clone(&collected_batches);
        let trunc = Arc::clone(&truncated);
        let cnt = Arc::clone(&count);
        let local: Vec<WalkedFile> = Vec::new();
        let mut ticks: usize = 0;

        struct LocalFlush {
            local: Vec<WalkedFile>,
            batches: Arc<Mutex<Vec<Vec<WalkedFile>>>>,
        }
        impl Drop for LocalFlush {
            fn drop(&mut self) {
                if !self.local.is_empty() {
                    let mut guard = self
                        .batches
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.push(std::mem::take(&mut self.local));
                }
            }
        }
        let mut flusher = LocalFlush { local, batches };

        Box::new(move |entry_res| {
            ticks = ticks.wrapping_add(1);
            if (ticks & 63) == 0 && Instant::now() >= deadline {
                trunc.store(true, Ordering::Relaxed);
                return WalkState::Quit;
            }
            if trunc.load(Ordering::Relaxed) {
                return WalkState::Quit;
            }
            let Ok(entry) = entry_res else {
                return WalkState::Continue;
            };
            if entry.depth() == 0 || !entry.file_type().is_some_and(|ft| ft.is_file()) {
                return WalkState::Continue;
            }
            let abs_path = entry.into_path();
            let Some(rel_path) = rel_posix_under(base_ref, &abs_path) else {
                return WalkState::Continue;
            };
            if rel_path.is_empty() || !pred_ref(&abs_path, &rel_path) {
                return WalkState::Continue;
            }
            let prev = cnt.fetch_add(1, Ordering::Relaxed);
            if prev >= max_files {
                trunc.store(true, Ordering::Relaxed);
                return WalkState::Quit;
            }
            flusher.local.push(WalkedFile { abs_path, rel_path });
            WalkState::Continue
        })
    });

    let batches = collected_batches
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let total_len: usize = batches.iter().map(Vec::len).sum();
    result.files.reserve(total_len);
    for batch in batches.iter() {
        result.files.extend(batch.iter().cloned());
    }
    drop(batches);

    result.truncated = truncated.load(Ordering::Relaxed);
    result.files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    if result.files.len() > max_files {
        result.files.truncate(max_files);
        result.truncated = true;
    }
    result
}

/// Validates `base_cwd` via `resolve_checked_path` (blocking Windows drive-relative paths and
/// embedded control characters) and verifies it points to an existing directory.
pub(crate) fn validate_checked_cwd(base_cwd: &Path) -> Result<PathBuf, ToolOutput> {
    let resolved = if let Some(raw) = base_cwd.to_str() {
        let anchor = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let path = resolve_checked_path(raw, &anchor).map_err(ToolOutput::err)?;
        if path.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            path
        }
    } else {
        base_cwd.to_path_buf()
    };
    validate_existing_dir(&resolved, "cwd")
        .map(|dir| canonicalize_best_effort(&dir))
        .map_err(ToolOutput::err)
}

/// Validates request `paths` shared by `dep_graph` and `diff_impact`.
pub(crate) fn validate_request_paths(
    paths: &[String],
    max_items: usize,
    example_json: &str,
    require_non_empty: bool,
) -> Result<Vec<String>, ToolOutput> {
    if require_non_empty && paths.is_empty() {
        return Err(ToolOutput::err(with_validation_example(
            "Error: provide at least one file or directory path in 'paths'.",
            example_json,
        )));
    }
    if paths.len() > max_items {
        return Err(ToolOutput::err(format!(
            "Error: limit exceeded (max {max_items} paths per call)."
        )));
    }
    let mut validated = Vec::with_capacity(paths.len());
    for (i, raw) in paths.iter().enumerate() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(ToolOutput::err(with_validation_example(
                &format!("Error: paths[{i}] must be a non-empty path string."),
                example_json,
            )));
        }
        if is_windows_drive_relative_path(trimmed) {
            return Err(ToolOutput::err(format!(
                "Error: Windows drive-relative path is not allowed in paths[{i}]: {trimmed:?} (use a full drive-letter path like D:/path/to/repo)"
            )));
        }
        if is_windows_reserved_device_path(trimmed) {
            return Err(ToolOutput::err(format!(
                "Error: Windows reserved device path is not allowed in paths[{i}]: {trimmed:?}"
            )));
        }
        validated.push(trimmed.to_string());
    }
    Ok(validated)
}
