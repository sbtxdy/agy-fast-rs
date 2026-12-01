//! Parallel workspace catalog walk, bounded file decoding, and full/incremental trigram sync.

use super::ast_cache::FileFingerprint;
use super::repo::{
    IndexedDecodeKind, IndexedDir, IndexedFile, MAX_INDEXED_FILE_BYTES, MAX_INDEXED_FILES,
    RepoHandle, abs_lookup_key, cmp_dfs_posix, is_agy_transient_file, is_manifest_rel_path,
    normalize_event_path,
};
use super::trigram::{TrigramIndex, extract_unique_trigrams};
use crate::encoding::{
    RequestedEncoding, TextEncodingError, decode_text_buffer, detect_utf16_bom, has_utf8_bom,
    is_likely_binary,
};
use crate::paths::{DEFAULT_IGNORE_DIRS, find_git_root, to_posix_path};
use ignore::{WalkBuilder, WalkState};
use parking_lot::Mutex;
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

/// Maximum walk depth matching `agyrs-search` / `agyrs-analyze`.
const MAX_WALK_DEPTH: usize = 32;

/// Dedicated Rayon thread pool for workspace content/trigram sync.
fn workspace_sync_pool() -> &'static rayon::ThreadPool {
    static POOL: OnceLock<rayon::ThreadPool> = OnceLock::new();
    POOL.get_or_init(|| {
        let threads = std::thread::available_parallelism()
            .map(|n| n.get().clamp(2, 16))
            .unwrap_or(4);
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|i| format!("agy-ws-sync-{i}"))
            .build()
            .expect("build workspace sync rayon pool")
    })
}

/// Runs `f` on `workspace_sync_pool()` and blocks the caller via a channel instead of
/// `ThreadPool::install`. Using `install` from a global Rayon worker thread lets that worker
/// work-steal queued tasks from the global pool while holding `sync_lock`, causing a same-thread
/// mutex self-deadlock on low-core machines whenever queued global tasks also call `sync_if_needed`.
fn run_on_sync_pool<F, R>(f: F) -> R
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    workspace_sync_pool().spawn(move || {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        let _ = tx.send(outcome);
    });
    match rx.recv() {
        Ok(Ok(value)) => value,
        Ok(Err(payload)) => std::panic::resume_unwind(payload),
        Err(_) => panic!("workspace sync pool worker terminated before returning result"),
    }
}

/// Conservative memory estimate combining raw UTF-8 text and trigram posting/file-map entries.
fn estimate_file_index_bytes(text_len: usize, trigram_count: Option<usize>) -> usize {
    let tri_est = match trigram_count {
        Some(k) => k.saturating_mul(12),
        None => text_len,
    };
    text_len.saturating_add(tri_est)
}

enum TrigramPlan {
    None,
    Built(TrigramIndex),
    Incremental {
        remove_ids: Vec<u32>,
        upsert_entries: Vec<(u32, Option<Vec<u32>>)>,
    },
}

impl RepoHandle {
    /// Walks the repository in parallel and diff-merges into `RepoState`, preserving unchanged
    /// `Arc<str>` texts and trigrams whenever `(len, mtime_ns)` is identical.
    ///
    /// Phase 1 reads existing metadata/Arc handles under a shared read lock without mutating or
    /// draining the live `RepoState`; Phase 2 atomically commits the finished snapshot in a
    /// single write lock so concurrent readers never observe empty or half-built state.
    pub(super) fn full_catalog_sync(&self, watcher_active: bool, load_content: bool) {
        self.full_sync_count.fetch_add(1, Ordering::Relaxed);
        let in_git_repo = find_git_root(&self.root).is_some();
        let walked = walk_workspace_catalog(&self.root, in_git_repo);

        // Phase 1: read-only snapshot (cloning lightweight `Arc<str>` handles only).
        let (
            was_initialized,
            mut next_file_id,
            prev_file_count,
            has_old_trigrams,
            mut old_by_rel,
            old_tri_counts,
        ) = {
            let state = self.state.read();
            let mut map: HashMap<String, IndexedFile> = HashMap::with_capacity(state.files.len());
            let mut tri_counts: HashMap<u32, usize> = HashMap::new();
            if let Some(ref tri) = state.trigrams {
                tri_counts.reserve(state.files.len());
                for f in &state.files {
                    tri_counts.insert(f.id, tri.file_trigram_count(f.id));
                }
            }
            for f in &state.files {
                map.insert(f.rel_posix.clone(), f.clone());
            }
            (
                state.initialized,
                state.next_file_id,
                state.files.len(),
                state.trigrams.is_some(),
                map,
                tri_counts,
            )
        };

        let mut prev_manifest_changed = !was_initialized;
        let mut prev_content_changed = !was_initialized;
        let mut prev_catalog_changed = !was_initialized;
        let mut new_files: Vec<IndexedFile> = Vec::with_capacity(walked.files.len());
        let mut reused_with_text_count = 0usize;
        let mut to_load_indices: Vec<usize> = Vec::new();
        let mut removed_ids: Vec<u32> = Vec::new();
        let mut changed_ids_for_tri: Vec<u32> = Vec::new();
        let mut kept_content_bytes = 0usize;
        let mut kept_budget_bytes = 0usize;

        for wf in walked.files {
            if let Some(mut old) = old_by_rel.remove(&wf.rel_posix) {
                if old.fingerprint == wf.fingerprint {
                    if load_content {
                        if let Some(ref t) = old.text {
                            reused_with_text_count += 1;
                            let tri_count = old_tri_counts.get(&old.id).copied();
                            kept_content_bytes += t.len();
                            kept_budget_bytes = kept_budget_bytes
                                .saturating_add(estimate_file_index_bytes(t.len(), tri_count));
                        } else if matches!(
                            old.decode_kind,
                            IndexedDecodeKind::Unloaded | IndexedDecodeKind::Unreadable
                        ) {
                            to_load_indices.push(new_files.len());
                        }
                    } else {
                        old.text = None;
                        old.decode_kind = IndexedDecodeKind::Unloaded;
                    }
                    new_files.push(old);
                } else {
                    self.ast_cache.invalidate_path(&wf.abs_path);
                    prev_content_changed = true;
                    if is_manifest_rel_path(&wf.rel_posix) {
                        prev_manifest_changed = true;
                    }
                    changed_ids_for_tri.push(old.id);
                    let idx = new_files.len();
                    new_files.push(IndexedFile {
                        id: old.id,
                        rel_posix: wf.rel_posix,
                        abs_path: wf.abs_path,
                        fingerprint: wf.fingerprint,
                        decode_kind: IndexedDecodeKind::Unloaded,
                        text: None,
                    });
                    if load_content {
                        to_load_indices.push(idx);
                    }
                }
            } else {
                prev_catalog_changed = true;
                prev_content_changed = true;
                if is_manifest_rel_path(&wf.rel_posix) {
                    prev_manifest_changed = true;
                }
                let id = next_file_id;
                next_file_id = next_file_id.wrapping_add(1).max(1);
                let idx = new_files.len();
                new_files.push(IndexedFile {
                    id,
                    rel_posix: wf.rel_posix,
                    abs_path: wf.abs_path,
                    fingerprint: wf.fingerprint,
                    decode_kind: IndexedDecodeKind::Unloaded,
                    text: None,
                });
                if load_content {
                    to_load_indices.push(idx);
                }
            }
        }

        for (_, removed) in old_by_rel {
            prev_catalog_changed = true;
            prev_content_changed = true;
            if is_manifest_rel_path(&removed.rel_posix) {
                prev_manifest_changed = true;
            }
            self.ast_cache.invalidate_path(&removed.abs_path);
            removed_ids.push(removed.id);
        }

        // Load only newly added or modified files in parallel when content is requested.
        let mut content_partial = false;
        let mut total_content_bytes = if load_content { kept_content_bytes } else { 0 };
        let mut estimated_budget_bytes = if load_content { kept_budget_bytes } else { 0 };
        let mut trigram_plan = TrigramPlan::None;

        if load_content {
            if estimated_budget_bytes > self.max_content_bytes {
                content_partial = true;
            } else {
                let load_targets: Vec<(usize, PathBuf, String, u64)> = to_load_indices
                    .iter()
                    .map(|&idx| {
                        let f = &new_files[idx];
                        (
                            idx,
                            f.abs_path.clone(),
                            f.rel_posix.clone(),
                            f.fingerprint.len,
                        )
                    })
                    .collect();
                let loaded: Vec<(usize, LoadedFileContent)> = if load_targets.is_empty() {
                    Vec::new()
                } else {
                    run_on_sync_pool(move || {
                        load_targets
                            .par_iter()
                            .map(|(idx, abs, rel, len)| {
                                (*idx, read_and_decode_for_index(abs, rel, *len))
                            })
                            .collect()
                    })
                };

                let mut fresh_tri_entries: Vec<(u32, Option<Vec<u32>>)> = Vec::new();
                for (idx, item) in loaded {
                    let f = &mut new_files[idx];
                    if item.decode_kind == IndexedDecodeKind::Unreadable {
                        f.fingerprint = FileFingerprint::INVALID;
                        f.decode_kind = IndexedDecodeKind::Unreadable;
                        f.text = None;
                        continue;
                    }
                    f.decode_kind = item.decode_kind;
                    if let Some(text) = item.text {
                        if content_partial {
                            f.text = None;
                            f.decode_kind = IndexedDecodeKind::Unloaded;
                            continue;
                        }
                        let file_budget = estimate_file_index_bytes(
                            text.len(),
                            item.trigrams.as_ref().map(Vec::len),
                        );
                        if estimated_budget_bytes.saturating_add(file_budget)
                            <= self.max_content_bytes
                        {
                            estimated_budget_bytes += file_budget;
                            total_content_bytes += text.len();
                            f.text = Some(text);
                            fresh_tri_entries.push((f.id, item.trigrams));
                        } else {
                            content_partial = true;
                            f.text = None;
                            f.decode_kind = IndexedDecodeKind::Unloaded;
                        }
                    }
                }

                if !content_partial {
                    let mutated_count =
                        removed_ids.len() + changed_ids_for_tri.len() + fresh_tri_entries.len();
                    if !has_old_trigrams && reused_with_text_count == 0 {
                        // First-time content load: reuse `fresh_tri_entries` directly (zero duplicate extraction).
                        let tri = run_on_sync_pool(move || {
                            TrigramIndex::build_from_files(fresh_tri_entries)
                        });
                        if total_content_bytes.saturating_add(tri.approx_bytes())
                            > self.max_content_bytes
                        {
                            content_partial = true;
                        } else {
                            trigram_plan = TrigramPlan::Built(tri);
                        }
                    } else if has_old_trigrams
                        && (mutated_count == 0
                            || (mutated_count <= 64
                                && fresh_tri_entries.len() <= new_files.len() / 2))
                    {
                        let remove_ids: Vec<u32> =
                            removed_ids.into_iter().chain(changed_ids_for_tri).collect();
                        trigram_plan = TrigramPlan::Incremental {
                            remove_ids,
                            upsert_entries: fresh_tri_entries,
                        };
                    } else {
                        // Majority changed: rebuild from cached text in parallel on the isolated pool.
                        let text_inputs: Vec<(u32, Arc<str>)> = new_files
                            .iter()
                            .filter_map(|f| Some((f.id, Arc::clone(f.text.as_ref()?))))
                            .collect();
                        let tri = run_on_sync_pool(move || {
                            let all_entries: Vec<(u32, Option<Vec<u32>>)> = text_inputs
                                .par_iter()
                                .map(|(id, text)| (*id, extract_unique_trigrams(text.as_bytes())))
                                .collect();
                            TrigramIndex::build_from_files(all_entries)
                        });
                        if total_content_bytes.saturating_add(tri.approx_bytes())
                            > self.max_content_bytes
                        {
                            content_partial = true;
                        } else {
                            trigram_plan = TrigramPlan::Built(tri);
                        }
                    }
                }
            }
        }

        // Phase 2: single atomic write lock committing catalog, texts, lookups, and trigrams.
        let mut state = self.state.write();
        let final_trigrams = if content_partial {
            None
        } else {
            match trigram_plan {
                TrigramPlan::None => None,
                TrigramPlan::Built(tri) => Some(tri),
                TrigramPlan::Incremental {
                    remove_ids,
                    upsert_entries,
                } => {
                    let tri = if let Some(mut existing) = state.trigrams.take() {
                        for id in remove_ids {
                            existing.remove_file(id);
                        }
                        for (id, tris) in upsert_entries {
                            existing.upsert_file(id, tris);
                        }
                        existing
                    } else {
                        let all_entries: Vec<(u32, Option<Vec<u32>>)> = new_files
                            .iter()
                            .filter_map(|f| {
                                let text = f.text.as_ref()?;
                                Some((f.id, extract_unique_trigrams(text.as_bytes())))
                            })
                            .collect();
                        TrigramIndex::build_from_files(all_entries)
                    };
                    if total_content_bytes.saturating_add(tri.approx_bytes())
                        > self.max_content_bytes
                    {
                        content_partial = true;
                        None
                    } else {
                        Some(tri)
                    }
                }
            }
        };

        if content_partial {
            for f in &mut new_files {
                f.text = None;
                f.decode_kind = IndexedDecodeKind::Unloaded;
            }
            total_content_bytes = 0;
        }

        let catalog_changed_by_len = was_initialized && prev_file_count != new_files.len();
        state.in_git_repo = in_git_repo;
        state.initialized = true;
        state.watcher_active = watcher_active;
        state.has_symlinks = walked.has_symlinks;
        state.catalog_truncated = walked.truncated;
        state.next_file_id = next_file_id;
        state.files = new_files;
        state.dirs = walked.dirs;
        state.rebuild_lookups();
        state.content_loaded = load_content && !content_partial;
        state.content_partial = content_partial;
        state.content_bytes = total_content_bytes;
        state.trigrams = final_trigrams;
        if prev_catalog_changed || catalog_changed_by_len {
            state.catalog_generation += 1;
        }
        if prev_content_changed || prev_catalog_changed || catalog_changed_by_len {
            state.content_generation += 1;
        }
        if prev_manifest_changed {
            state.manifest_generation += 1;
        }
    }

    /// Populates RAM text and `TrigramIndex` for an already-initialized catalog-only `RepoState`.
    ///
    /// Performs all disk reads and `TrigramIndex::build_from_files` outside `state.write()`,
    /// then commits texts, `content_bytes`, flags, and `trigrams` atomically in one write lock.
    pub(super) fn populate_content_and_trigrams(&self) {
        let targets: Vec<(usize, u32, PathBuf, String, u64)> = {
            let state = self.state.read();
            if state.content_loaded || state.content_partial {
                return;
            }
            state
                .files
                .iter()
                .enumerate()
                .map(|(idx, f)| {
                    (
                        idx,
                        f.id,
                        f.abs_path.clone(),
                        f.rel_posix.clone(),
                        f.fingerprint.len,
                    )
                })
                .collect()
        };

        let loaded: Vec<(usize, u32, LoadedFileContent)> = run_on_sync_pool(move || {
            targets
                .par_iter()
                .map(|(idx, id, abs, rel, len)| {
                    (*idx, *id, read_and_decode_for_index(abs, rel, *len))
                })
                .collect()
        });

        let mut total_bytes = 0usize;
        let mut estimated_budget_bytes = 0usize;
        let mut partial = false;
        let mut loaded_updates: Vec<(usize, u32, IndexedDecodeKind, Option<Arc<str>>)> =
            Vec::with_capacity(loaded.len());
        let mut tri_entries: Vec<(u32, Option<Vec<u32>>)> = Vec::with_capacity(loaded.len());

        for (idx, id, item) in loaded {
            if item.decode_kind == IndexedDecodeKind::Unreadable {
                if !partial {
                    loaded_updates.push((idx, id, IndexedDecodeKind::Unreadable, None));
                }
                continue;
            }
            if let Some(text) = item.text {
                if partial {
                    continue;
                }
                let file_budget =
                    estimate_file_index_bytes(text.len(), item.trigrams.as_ref().map(Vec::len));
                if estimated_budget_bytes.saturating_add(file_budget) <= self.max_content_bytes {
                    estimated_budget_bytes += file_budget;
                    total_bytes += text.len();
                    loaded_updates.push((idx, id, item.decode_kind, Some(text)));
                    tri_entries.push((id, item.trigrams));
                } else {
                    partial = true;
                    loaded_updates.clear();
                    tri_entries.clear();
                    total_bytes = 0;
                }
            } else if !partial {
                loaded_updates.push((idx, id, item.decode_kind, None));
            }
        }

        let built_trigrams = if partial {
            None
        } else {
            let tri = run_on_sync_pool(move || TrigramIndex::build_from_files(tri_entries));
            if total_bytes.saturating_add(tri.approx_bytes()) > self.max_content_bytes {
                partial = true;
                loaded_updates.clear();
                None
            } else {
                Some(tri)
            }
        };

        let mut state = self.state.write();
        if partial {
            state.clear_content_for_partial();
            return;
        }
        let mut applied_bytes = 0usize;
        for (idx, id, decode_kind, text) in loaded_updates {
            let Some(file) = state.files.get_mut(idx) else {
                continue;
            };
            if file.id != id {
                continue;
            }
            if decode_kind == IndexedDecodeKind::Unreadable {
                file.fingerprint = FileFingerprint::INVALID;
            }
            file.decode_kind = decode_kind;
            if let Some(ref t) = text {
                applied_bytes += t.len();
            }
            file.text = text;
        }
        state.content_bytes = applied_bytes;
        state.content_partial = false;
        state.content_loaded = true;
        state.trigrams = built_trigrams;
    }

    /// Attempts to incrementally apply `dirty_paths`. Returns `true` if a full catalog diff is
    /// required (e.g. a brand-new file or directory appeared/disappeared that must be filtered
    /// through `.gitignore` rules or reflected in `state.dirs`).
    ///
    /// Performs a read-only classification pass FIRST before mutating any `fingerprint` in
    /// `state.files` so falling back to `full_catalog_sync` never loses `content_generation`
    /// or `manifest_generation` increments for already-modified sibling files in the same batch.
    pub(super) fn apply_incremental_dirty_paths(&self, dirty_paths: &HashSet<PathBuf>) -> bool {
        enum DirtyAction {
            UpdateFile {
                norm: PathBuf,
                new_fp: FileFingerprint,
            },
            RemoveFile {
                norm: PathBuf,
            },
        }

        let mut state = self.state.write();
        let mut actions: Vec<DirtyAction> = Vec::with_capacity(dirty_paths.len());
        let mut seen_keys: HashSet<PathBuf> = HashSet::with_capacity(dirty_paths.len());
        let root_key = abs_lookup_key(&self.root);

        // Pass 1: classify all dirty paths without mutating `state.files` fingerprints.
        for raw_path in dirty_paths {
            let norm = normalize_event_path(raw_path, &self.root);
            self.ast_cache.invalidate_path(&norm);
            let norm_key = abs_lookup_key(&norm);
            if !seen_keys.insert(norm_key.clone()) {
                continue;
            }

            let maybe_idx = state.lookup_abs_idx(&norm);
            match std::fs::metadata(&norm) {
                Ok(meta) if meta.is_file() => {
                    if maybe_idx.is_none() {
                        // Unknown new file -> full catalog diff honors `.gitignore` 100%.
                        return true;
                    }
                    actions.push(DirtyAction::UpdateFile {
                        norm,
                        new_fp: FileFingerprint::from_metadata(&meta),
                    });
                }
                Ok(meta) if meta.is_dir() => {
                    // New directory (e.g. from `CreateKind::Any`) must enter `state.dirs` + walk subtree.
                    if norm_key != root_key
                        && !state
                            .dirs
                            .iter()
                            .any(|d| abs_lookup_key(&d.abs_path) == norm_key)
                    {
                        return true;
                    }
                }
                _ => {
                    if maybe_idx.is_some() {
                        actions.push(DirtyAction::RemoveFile { norm });
                    } else if state
                        .dirs
                        .iter()
                        .any(|d| abs_lookup_key(&d.abs_path) == norm_key)
                    {
                        // Deleted directory (e.g. from `RemoveKind::Any`) must purge `state.dirs` + subtree.
                        return true;
                    }
                }
            }
        }

        // Pass 2: every dirty path is a known tracked file update/removal — apply atomically.
        let mut removed_any = false;
        let mut content_changed = false;
        let mut manifest_changed = false;

        for action in actions {
            match action {
                DirtyAction::UpdateFile { norm, new_fp } => {
                    let Some(idx) = state.lookup_abs_idx(&norm) else {
                        continue;
                    };
                    let file_id = state.files[idx].id;
                    let rel_posix = state.files[idx].rel_posix.clone();
                    let abs_path = state.files[idx].abs_path.clone();
                    let old_bytes = state.files[idx].text.as_ref().map_or(0, |t| t.len());
                    content_changed = true;
                    if is_manifest_rel_path(&rel_posix) {
                        manifest_changed = true;
                    }

                    if state.content_loaded {
                        let loaded = read_and_decode_for_index(&abs_path, &rel_posix, new_fp.len);
                        state.content_bytes = state.content_bytes.saturating_sub(old_bytes);
                        if loaded.decode_kind == IndexedDecodeKind::Unreadable {
                            // Never commit `new_fp` on a transient read/lock failure so the next
                            // sync retries reading the file once the lock clears.
                            state.files[idx].fingerprint = FileFingerprint::INVALID;
                            state.files[idx].decode_kind = IndexedDecodeKind::Unreadable;
                            state.files[idx].text = None;
                            if let Some(ref mut tri) = state.trigrams {
                                tri.remove_file(file_id);
                            }
                            continue;
                        }
                        state.files[idx].fingerprint = new_fp;
                        state.files[idx].decode_kind = loaded.decode_kind;
                        if let Some(text) = loaded.text {
                            let file_tri_est = loaded
                                .trigrams
                                .as_ref()
                                .map_or(0, |v| v.len().saturating_mul(12));
                            if state
                                .content_bytes
                                .saturating_add(text.len())
                                .saturating_add(file_tri_est)
                                <= self.max_content_bytes
                            {
                                let next_content_bytes = state.content_bytes + text.len();
                                let over_after_tri = if let Some(ref mut tri) = state.trigrams {
                                    tri.upsert_file(file_id, loaded.trigrams);
                                    next_content_bytes.saturating_add(tri.approx_bytes())
                                        > self.max_content_bytes
                                } else {
                                    false
                                };
                                if over_after_tri {
                                    state.clear_content_for_partial();
                                } else {
                                    state.content_bytes = next_content_bytes;
                                    state.files[idx].text = Some(text);
                                }
                            } else {
                                state.clear_content_for_partial();
                            }
                        } else {
                            state.files[idx].text = None;
                            if let Some(ref mut tri) = state.trigrams {
                                tri.remove_file(file_id);
                            }
                        }
                    } else {
                        state.files[idx].fingerprint = new_fp;
                        state.files[idx].text = None;
                        state.files[idx].decode_kind = IndexedDecodeKind::Unloaded;
                    }
                }
                DirtyAction::RemoveFile { norm } => {
                    if let Some(idx) = state.lookup_abs_idx(&norm) {
                        let removed = state.files.swap_remove(idx);
                        if let Some(ref t) = removed.text {
                            state.content_bytes = state.content_bytes.saturating_sub(t.len());
                        }
                        if let Some(ref mut tri) = state.trigrams {
                            tri.remove_file(removed.id);
                        }
                        if is_manifest_rel_path(&removed.rel_posix) {
                            manifest_changed = true;
                        }
                        removed_any = true;
                        content_changed = true;
                        state.rebuild_lookups();
                    }
                }
            }
        }

        if removed_any {
            state.catalog_generation += 1;
        }
        if content_changed {
            state.content_generation += 1;
        }
        if manifest_changed {
            state.manifest_generation += 1;
        }
        if content_changed || removed_any {
            self.incremental_sync_count.fetch_add(1, Ordering::Relaxed);
        }
        false
    }
}

struct LoadedFileContent {
    decode_kind: IndexedDecodeKind,
    text: Option<Arc<str>>,
    trigrams: Option<Vec<u32>>,
}

fn read_and_decode_for_index(
    abs_path: &Path,
    rel_posix: &str,
    size_hint: u64,
) -> LoadedFileContent {
    if size_hint > MAX_INDEXED_FILE_BYTES {
        return LoadedFileContent {
            decode_kind: IndexedDecodeKind::TooLarge,
            text: None,
            trigrams: None,
        };
    }
    let Ok(mut file) = File::open(abs_path) else {
        return LoadedFileContent {
            decode_kind: IndexedDecodeKind::Unreadable,
            text: None,
            trigrams: None,
        };
    };
    let mut raw = Vec::with_capacity((size_hint as usize).min(256 * 1024));
    if file
        .by_ref()
        .take(MAX_INDEXED_FILE_BYTES.saturating_add(1))
        .read_to_end(&mut raw)
        .is_err()
    {
        return LoadedFileContent {
            decode_kind: IndexedDecodeKind::Unreadable,
            text: None,
            trigrams: None,
        };
    }
    if raw.len() as u64 > MAX_INDEXED_FILE_BYTES {
        return LoadedFileContent {
            decode_kind: IndexedDecodeKind::TooLarge,
            text: None,
            trigrams: None,
        };
    }

    if detect_utf16_bom(&raw).is_some() {
        return match decode_text_buffer(&raw, rel_posix, RequestedEncoding::Auto, true) {
            Ok(decoded) => {
                let tris = extract_unique_trigrams(decoded.raw_content.as_bytes());
                LoadedFileContent {
                    decode_kind: IndexedDecodeKind::Utf16Bom,
                    text: Some(Arc::from(decoded.raw_content)),
                    trigrams: tris,
                }
            }
            Err(TextEncodingError::BinaryFile(_)) => LoadedFileContent {
                decode_kind: IndexedDecodeKind::Binary,
                text: None,
                trigrams: None,
            },
            Err(_) => LoadedFileContent {
                decode_kind: IndexedDecodeKind::Unreadable,
                text: None,
                trigrams: None,
            },
        };
    }

    if has_utf8_bom(&raw) {
        if is_likely_binary(&raw) {
            return LoadedFileContent {
                decode_kind: IndexedDecodeKind::Binary,
                text: None,
                trigrams: None,
            };
        }
        if let Ok(s) = std::str::from_utf8(&raw[3..]) {
            let tris = extract_unique_trigrams(s.as_bytes());
            return LoadedFileContent {
                decode_kind: IndexedDecodeKind::Utf8,
                text: Some(Arc::from(s)),
                trigrams: tris,
            };
        }
    }

    if is_likely_binary(&raw) {
        return LoadedFileContent {
            decode_kind: IndexedDecodeKind::Binary,
            text: None,
            trigrams: None,
        };
    }

    match String::from_utf8(raw) {
        Ok(s) => {
            let tris = extract_unique_trigrams(s.as_bytes());
            LoadedFileContent {
                decode_kind: IndexedDecodeKind::Utf8,
                text: Some(Arc::from(s)),
                trigrams: tris,
            }
        }
        Err(utf8_err) => {
            let raw = utf8_err.into_bytes();
            let text_str =
                match decode_text_buffer(&raw, rel_posix, RequestedEncoding::Gb18030, true) {
                    Ok(decoded) => decoded.raw_content,
                    Err(TextEncodingError::BinaryFile(_)) => {
                        return LoadedFileContent {
                            decode_kind: IndexedDecodeKind::Binary,
                            text: None,
                            trigrams: None,
                        };
                    }
                    Err(_) => {
                        let slice = if has_utf8_bom(&raw) {
                            &raw[3..]
                        } else {
                            &raw[..]
                        };
                        String::from_utf8_lossy(slice).into_owned()
                    }
                };
            let tris = extract_unique_trigrams(text_str.as_bytes());
            LoadedFileContent {
                decode_kind: IndexedDecodeKind::NonUtf8Auto,
                text: Some(Arc::from(text_str)),
                trigrams: tris,
            }
        }
    }
}

struct WalkedCatalogFile {
    rel_posix: String,
    abs_path: PathBuf,
    fingerprint: FileFingerprint,
}

struct WalkedCatalog {
    files: Vec<WalkedCatalogFile>,
    dirs: Vec<IndexedDir>,
    has_symlinks: bool,
    truncated: bool,
}

fn walk_workspace_catalog(root: &Path, in_git_repo: bool) -> WalkedCatalog {
    let walk_threads = std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 8))
        .unwrap_or(4);

    let mut builder = WalkBuilder::new(root);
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

    let file_batches: Arc<Mutex<Vec<Vec<WalkedCatalogFile>>>> = Arc::new(Mutex::new(Vec::new()));
    let dir_batches: Arc<Mutex<Vec<Vec<IndexedDir>>>> = Arc::new(Mutex::new(Vec::new()));
    let has_symlinks = Arc::new(AtomicBool::new(false));
    let truncated = Arc::new(AtomicBool::new(false));
    let file_count = Arc::new(AtomicU64::new(0));
    let root_owned = root.to_path_buf();

    builder.build_parallel().run(|| {
        let f_batches = Arc::clone(&file_batches);
        let d_batches = Arc::clone(&dir_batches);
        let syms = Arc::clone(&has_symlinks);
        let trunc = Arc::clone(&truncated);
        let cnt = Arc::clone(&file_count);
        let root_ref = root_owned.clone();

        struct LocalFlusher {
            files: Vec<WalkedCatalogFile>,
            dirs: Vec<IndexedDir>,
            f_batches: Arc<Mutex<Vec<Vec<WalkedCatalogFile>>>>,
            d_batches: Arc<Mutex<Vec<Vec<IndexedDir>>>>,
        }
        impl Drop for LocalFlusher {
            fn drop(&mut self) {
                if !self.files.is_empty() {
                    self.f_batches.lock().push(std::mem::take(&mut self.files));
                }
                if !self.dirs.is_empty() {
                    self.d_batches.lock().push(std::mem::take(&mut self.dirs));
                }
            }
        }

        let mut flusher = LocalFlusher {
            files: Vec::new(),
            dirs: Vec::new(),
            f_batches,
            d_batches,
        };

        Box::new(move |entry_res| {
            let Ok(entry) = entry_res else {
                return WalkState::Continue;
            };
            if entry.depth() == 0 {
                return WalkState::Continue;
            }
            if entry.path_is_symlink() {
                syms.store(true, Ordering::Relaxed);
                return WalkState::Continue;
            }
            let Some(ft) = entry.file_type() else {
                return WalkState::Continue;
            };
            let path = entry.path();
            let Ok(rel) = path.strip_prefix(&root_ref) else {
                return WalkState::Continue;
            };
            let rel_posix = to_posix_path(&rel.to_string_lossy());
            if rel_posix.is_empty() {
                return WalkState::Continue;
            }

            if ft.is_dir() {
                let mtime_ns = entry
                    .metadata()
                    .ok()
                    .map(|m| FileFingerprint::from_metadata(&m).mtime_ns)
                    .unwrap_or(0);
                flusher.dirs.push(IndexedDir {
                    rel_posix,
                    abs_path: path.to_path_buf(),
                    mtime_ns,
                });
                return WalkState::Continue;
            }

            if !ft.is_file() {
                return WalkState::Continue;
            }
            let name = entry.file_name().to_string_lossy();
            if is_agy_transient_file(&name) {
                return WalkState::Continue;
            }

            let cur = cnt.fetch_add(1, Ordering::Relaxed) + 1;
            if cur as usize > MAX_INDEXED_FILES {
                trunc.store(true, Ordering::Relaxed);
                return WalkState::Quit;
            }
            let Ok(meta) = entry.metadata() else {
                return WalkState::Continue;
            };
            flusher.files.push(WalkedCatalogFile {
                rel_posix,
                abs_path: path.to_path_buf(),
                fingerprint: FileFingerprint::from_metadata(&meta),
            });
            WalkState::Continue
        })
    });

    let mut files: Vec<WalkedCatalogFile> = file_batches.lock().drain(..).flatten().collect();
    files.sort_unstable_by(|a, b| cmp_dfs_posix(&a.rel_posix, &b.rel_posix));

    let mut dirs: Vec<IndexedDir> = dir_batches.lock().drain(..).flatten().collect();
    dirs.sort_unstable_by(|a, b| cmp_dfs_posix(&a.rel_posix, &b.rel_posix));

    WalkedCatalog {
        files,
        dirs,
        has_symlinks: has_symlinks.load(Ordering::Relaxed),
        truncated: truncated.load(Ordering::Relaxed),
    }
}
