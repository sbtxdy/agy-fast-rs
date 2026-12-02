//! Bounded, gitignore-aware directory expansion for `quick_outline`.

use agyrs_core::AstAnalyzer;
use agyrs_core::lang::is_lockfile_path;
use agyrs_core::paths::{
    DEFAULT_IGNORE_DIRS, canonicalize_best_effort, find_git_root, is_windows_reserved_device_path,
    rel_posix_under, resolve_checked_path, to_display_rel_path, to_posix_path,
};
use agyrs_core::workspace::{cmp_dfs_posix, is_agy_transient_file};
use ignore::{WalkBuilder, WalkState};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Maximum number of supported source files expanded from directory paths in one call.
pub const MAX_DIR_OUTLINE_FILES: usize = 200;
const MAX_DIR_OUTLINE_DEPTH: usize = 32;
const DEFAULT_DIR_WALK_MAX_DIRS: usize = 20_000;
const DEFAULT_DIR_WALK_TIMEOUT_MS: u64 = 12_000;
const MAX_DIR_SCAN_CANDIDATES: usize = 4_000;

#[derive(Debug, Clone)]
pub(crate) enum OutlineTarget {
    File {
        abs_path: PathBuf,
        rel_display: String,
        from_dir: bool,
    },
    EmptyDir {
        display_path: String,
    },
    Invalid {
        header_label: String,
        error: String,
    },
}

#[derive(Debug, Default)]
pub(crate) struct ExpandedOutlineTargets {
    pub targets: Vec<OutlineTarget>,
    pub has_dir: bool,
    pub incomplete_reasons: Vec<String>,
}

type WalkedFileBatch = Vec<(String, PathBuf)>;
type SharedWalkedBatches = Arc<Mutex<Vec<WalkedFileBatch>>>;

struct DirWalkOutcome {
    files: Vec<(String, PathBuf)>,
    candidate_cap_hit: bool,
    dirs_cap_hit: bool,
    timed_out: bool,
    skipped_errors: usize,
}

fn canon_dedup_key(path: &Path) -> String {
    let canon = canonicalize_best_effort(path);
    let raw = canon.to_string_lossy();
    #[cfg(windows)]
    {
        raw.to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        raw.into_owned()
    }
}

fn display_path_for_walked_file(base_cwd: &Path, path: &Path) -> String {
    rel_posix_under(base_cwd, path).unwrap_or_else(|| to_posix_path(&path.to_string_lossy()))
}

fn walk_supported_dir(
    dir_abs: &Path,
    base_cwd: &Path,
    analyzer: &dyn AstAnalyzer,
) -> DirWalkOutcome {
    let in_git_repo = find_git_root(dir_abs).is_some();
    let walk_threads = std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 8))
        .unwrap_or(4);

    let mut builder = WalkBuilder::new(dir_abs);
    builder
        .threads(walk_threads)
        .max_depth(Some(MAX_DIR_OUTLINE_DEPTH))
        .follow_links(false)
        .hidden(true)
        .ignore(true)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(in_git_repo)
        .parents(in_git_repo)
        .require_git(false);

    if !in_git_repo && rel_posix_under(base_cwd, dir_abs).is_some_and(|r| !r.is_empty()) {
        let mut ancestor_ignores = Vec::new();
        let mut cur = dir_abs.parent();
        while let Some(dir) = cur {
            for ignore_name in [".gitignore", ".ignore"] {
                let candidate = dir.join(ignore_name);
                if candidate.is_file() {
                    ancestor_ignores.push(candidate);
                }
            }
            if dir == base_cwd || rel_posix_under(base_cwd, dir).is_none_or(|r| r.is_empty()) {
                break;
            }
            cur = dir.parent();
        }
        for ignore_file in ancestor_ignores.into_iter().rev() {
            let _ = builder.add_ignore(ignore_file);
        }
    }

    builder.filter_entry(|entry| {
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

    let batches: SharedWalkedBatches = Arc::new(Mutex::new(Vec::new()));
    let dir_count = Arc::new(AtomicUsize::new(0));
    let file_count = Arc::new(AtomicUsize::new(0));
    let skipped_errors = Arc::new(AtomicUsize::new(0));
    let candidate_cap_hit = Arc::new(AtomicBool::new(false));
    let dirs_cap_hit = Arc::new(AtomicBool::new(false));
    let timed_out = Arc::new(AtomicBool::new(false));
    let deadline = Instant::now() + Duration::from_millis(DEFAULT_DIR_WALK_TIMEOUT_MS);
    let base_owned = base_cwd.to_path_buf();

    builder.build_parallel().run(|| {
        let batches = Arc::clone(&batches);
        let dir_count = Arc::clone(&dir_count);
        let file_count = Arc::clone(&file_count);
        let skipped_errors = Arc::clone(&skipped_errors);
        let candidate_cap_hit = Arc::clone(&candidate_cap_hit);
        let dirs_cap_hit = Arc::clone(&dirs_cap_hit);
        let timed_out = Arc::clone(&timed_out);
        let base_ref = base_owned.clone();

        struct LocalFlusher {
            files: WalkedFileBatch,
            batches: SharedWalkedBatches,
        }
        impl Drop for LocalFlusher {
            fn drop(&mut self) {
                if !self.files.is_empty()
                    && let Ok(mut guard) = self.batches.lock()
                {
                    guard.push(std::mem::take(&mut self.files));
                }
            }
        }

        let mut flusher = LocalFlusher {
            files: Vec::new(),
            batches,
        };
        let mut step_counter = 0usize;

        Box::new(move |entry_res| {
            step_counter += 1;
            if step_counter.is_multiple_of(64) && Instant::now() >= deadline {
                timed_out.store(true, Ordering::Relaxed);
                return WalkState::Quit;
            }

            let entry = match entry_res {
                Ok(e) => e,
                Err(_) => {
                    skipped_errors.fetch_add(1, Ordering::Relaxed);
                    return WalkState::Continue;
                }
            };
            if entry.depth() == 0 {
                return WalkState::Continue;
            }
            if entry.path_is_symlink() {
                return WalkState::Continue;
            }
            let Some(ft) = entry.file_type() else {
                return WalkState::Continue;
            };
            if ft.is_dir() {
                let seen_dirs = dir_count.fetch_add(1, Ordering::Relaxed) + 1;
                if seen_dirs > DEFAULT_DIR_WALK_MAX_DIRS {
                    dirs_cap_hit.store(true, Ordering::Relaxed);
                    return WalkState::Quit;
                }
                return WalkState::Continue;
            }
            if !ft.is_file() {
                return WalkState::Continue;
            }

            let file_name = entry.file_name().to_string_lossy();
            if is_agy_transient_file(&file_name) {
                return WalkState::Continue;
            }

            let path = entry.path();
            if is_lockfile_path(path) || !analyzer.is_supported_path(path) {
                return WalkState::Continue;
            }

            let cur = file_count.fetch_add(1, Ordering::Relaxed) + 1;
            if cur > MAX_DIR_SCAN_CANDIDATES {
                candidate_cap_hit.store(true, Ordering::Relaxed);
                return WalkState::Quit;
            }

            let display_rel = display_path_for_walked_file(&base_ref, path);
            flusher.files.push((display_rel, path.to_path_buf()));
            WalkState::Continue
        })
    });

    let mut files: Vec<(String, PathBuf)> = match batches.lock() {
        Ok(mut guard) => guard.drain(..).flatten().collect(),
        Err(poisoned) => poisoned.into_inner().drain(..).flatten().collect(),
    };
    files.sort_unstable_by(|a, b| cmp_dfs_posix(&a.0, &b.0));

    DirWalkOutcome {
        files,
        candidate_cap_hit: candidate_cap_hit.load(Ordering::Relaxed),
        dirs_cap_hit: dirs_cap_hit.load(Ordering::Relaxed),
        timed_out: timed_out.load(Ordering::Relaxed),
        skipped_errors: skipped_errors.load(Ordering::Relaxed),
    }
}

pub(crate) fn expand_outline_paths(
    raw_paths: &[String],
    base_cwd: &Path,
    analyzer: &dyn AstAnalyzer,
) -> ExpandedOutlineTargets {
    expand_outline_paths_with_cap(raw_paths, base_cwd, analyzer, MAX_DIR_OUTLINE_FILES)
}

pub(crate) fn expand_outline_paths_with_cap(
    raw_paths: &[String],
    base_cwd: &Path,
    analyzer: &dyn AstAnalyzer,
    dir_file_cap: usize,
) -> ExpandedOutlineTargets {
    let mut out = ExpandedOutlineTargets::default();
    let mut seen_canon: HashSet<String> = HashSet::new();
    let mut omitted_canon: HashSet<String> = HashSet::new();
    let mut dir_files_added = 0usize;
    let mut omitted_by_cap = 0usize;
    let mut hit_candidate_cap = false;
    let mut hit_dirs_cap = false;
    let mut hit_timeout = false;
    let mut walk_errors = 0usize;

    for raw_path in raw_paths {
        if raw_path.contains(['\0', '\r', '\n']) {
            out.targets.push(OutlineTarget::Invalid {
                header_label: format!("{raw_path:?}"),
                error: format!("Path contains invalid control characters: {raw_path:?}"),
            });
            continue;
        }
        let abs_path = match resolve_checked_path(raw_path, base_cwd) {
            Ok(p) => p,
            Err(err) => {
                let msg = err.strip_prefix("Error: ").unwrap_or(&err).to_string();
                out.targets.push(OutlineTarget::Invalid {
                    header_label: raw_path.clone(),
                    error: msg,
                });
                continue;
            }
        };
        let display_path = to_display_rel_path(base_cwd, &abs_path);
        if is_windows_reserved_device_path(&abs_path.to_string_lossy()) {
            out.targets.push(OutlineTarget::Invalid {
                header_label: display_path.clone(),
                error: format!("Refusing to read Windows reserved device path: {display_path}"),
            });
            continue;
        }

        let meta = match std::fs::metadata(&abs_path) {
            Ok(m) => m,
            Err(e) => {
                out.targets.push(OutlineTarget::Invalid {
                    header_label: display_path,
                    error: e.to_string(),
                });
                continue;
            }
        };

        if meta.is_dir() {
            out.has_dir = true;
            let walk = walk_supported_dir(&abs_path, base_cwd, analyzer);
            hit_candidate_cap |= walk.candidate_cap_hit;
            hit_dirs_cap |= walk.dirs_cap_hit;
            hit_timeout |= walk.timed_out;
            walk_errors += walk.skipped_errors;

            let mut added_for_this_dir = 0usize;
            let mut omitted_for_this_dir = 0usize;
            let mut deduped_for_this_dir = 0usize;
            for (rel_display, file_abs) in walk.files {
                let key = canon_dedup_key(&file_abs);
                if seen_canon.contains(&key) {
                    deduped_for_this_dir += 1;
                    continue;
                }
                if dir_files_added >= dir_file_cap {
                    if omitted_canon.insert(key) {
                        omitted_by_cap += 1;
                    }
                    omitted_for_this_dir += 1;
                    continue;
                }
                seen_canon.insert(key);
                dir_files_added += 1;
                added_for_this_dir += 1;
                out.targets.push(OutlineTarget::File {
                    abs_path: file_abs,
                    rel_display,
                    from_dir: true,
                });
            }

            if added_for_this_dir == 0
                && omitted_for_this_dir == 0
                && deduped_for_this_dir == 0
                && !walk.dirs_cap_hit
                && !walk.timed_out
                && walk.skipped_errors == 0
            {
                out.targets.push(OutlineTarget::EmptyDir { display_path });
            }
        } else {
            let key = canon_dedup_key(&abs_path);
            if seen_canon.insert(key.clone()) {
                if omitted_canon.remove(&key) {
                    omitted_by_cap = omitted_by_cap.saturating_sub(1);
                }
                out.targets.push(OutlineTarget::File {
                    abs_path,
                    rel_display: display_path,
                    from_dir: false,
                });
            }
        }
    }

    if omitted_by_cap > 0 || hit_candidate_cap {
        let more_label = if hit_candidate_cap {
            format!("{omitted_by_cap}+ more omitted")
        } else {
            format!("{omitted_by_cap} more omitted")
        };
        out.incomplete_reasons.push(format!(
            "capped at {dir_file_cap} supported files ({more_label})"
        ));
    }
    if hit_dirs_cap {
        out.incomplete_reasons.push(format!(
            "directory limit {DEFAULT_DIR_WALK_MAX_DIRS} reached"
        ));
    }
    if hit_timeout {
        out.incomplete_reasons.push(format!(
            "walk timed out after {}s",
            DEFAULT_DIR_WALK_TIMEOUT_MS / 1000
        ));
    }
    if walk_errors > 0 {
        out.incomplete_reasons
            .push(format!("{walk_errors} unreadable entries skipped"));
    }

    out
}
