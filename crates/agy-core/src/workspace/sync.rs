//! Parallel workspace catalog walk, bounded file decoding, and full/incremental trigram sync.

use super::ast_cache::FileFingerprint;
use super::repo::{
    IndexedDecodeKind, IndexedDir, IndexedFile, MAX_INDEXED_FILE_BYTES, MAX_INDEXED_FILES,
    RepoHandle, cmp_dfs_posix, is_agy_transient_file, is_manifest_rel_path, normalize_event_path,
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

/// Maximum walk depth matching `agy-search` / `agy-analyze`.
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

impl RepoHandle {
    /// Walks the repository in parallel and diff-merges into `RepoState`, preserving unchanged
    /// `Arc<str>` texts and trigrams whenever `(len, mtime_ns)` is identical.
    pub(super) fn full_catalog_sync(&self, watcher_active: bool, load_content: bool) {
        let in_git_repo = find_git_root(&self.root).is_some();
        let walked = walk_workspace_catalog(&self.root, in_git_repo);

        // Snapshot existing file data so unchanged files keep their id, decoded text, and trigrams.
        let mut old_by_rel: HashMap<String, IndexedFile> = HashMap::new();
        let old_trigrams: Option<TrigramIndex>;
        let mut next_file_id: u32;
        let mut prev_catalog_sig: Vec<(String, FileFingerprint)> = Vec::new();
        let mut prev_manifest_changed = false;
        let mut prev_content_changed = false;
        let mut prev_catalog_changed = false;

        {
            let mut state = self.state.write();
            next_file_id = state.next_file_id;
            if state.initialized {
                prev_catalog_sig = state
                    .files
                    .iter()
                    .map(|f| (f.rel_posix.clone(), f.fingerprint))
                    .collect();
            } else {
                prev_catalog_changed = true;
                prev_content_changed = true;
                prev_manifest_changed = true;
            }
            for f in state.files.drain(..) {
                old_by_rel.insert(f.rel_posix.clone(), f);
            }
            old_trigrams = state.trigrams.take();
        }

        let mut new_files: Vec<IndexedFile> = Vec::with_capacity(walked.files.len());
        let mut reuse_count = 0usize;
        let mut to_load_indices: Vec<usize> = Vec::new();
        let mut removed_ids: Vec<u32> = Vec::new();
        let mut changed_ids_for_tri: Vec<u32> = Vec::new();
        let mut kept_content_bytes = 0usize;

        for wf in walked.files {
            if let Some(old) = old_by_rel.remove(&wf.rel_posix) {
                if old.fingerprint == wf.fingerprint {
                    reuse_count += 1;
                    if let Some(ref t) = old.text {
                        kept_content_bytes += t.len();
                    } else if load_content && old.decode_kind == IndexedDecodeKind::Unloaded {
                        to_load_indices.push(new_files.len());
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
        let mut total_content_bytes = kept_content_bytes;
        let mut final_trigrams: Option<TrigramIndex> = None;

        if load_content {
            let load_targets: Vec<(usize, PathBuf, String, u64)> = to_load_indices
                .iter()
                .map(|&idx| {
                    let f = &new_files[idx];
                    (idx, f.abs_path.clone(), f.rel_posix.clone(), f.fingerprint.len)
                })
                .collect();
            let loaded: Vec<(usize, LoadedFileContent)> = run_on_sync_pool(move || {
                load_targets
                    .par_iter()
                    .map(|(idx, abs, rel, len)| (*idx, read_and_decode_for_index(abs, rel, *len)))
                    .collect()
            });

            let mut fresh_tri_entries: Vec<(u32, Option<Vec<u32>>)> = Vec::new();
            for (idx, item) in loaded {
                let f = &mut new_files[idx];
                f.decode_kind = item.decode_kind;
                if let Some(text) = item.text {
                    if total_content_bytes.saturating_add(text.len()) <= self.max_content_bytes {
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

            if content_partial {
                final_trigrams = None;
            } else if reuse_count == 0 {
                // First-time content load: reuse `fresh_tri_entries` directly (zero duplicate extraction!).
                final_trigrams =
                    Some(run_on_sync_pool(move || TrigramIndex::build_from_files(fresh_tri_entries)));
            } else if let Some(mut tri) = old_trigrams
                && fresh_tri_entries.len() < new_files.len() / 2
            {
                for id in removed_ids.into_iter().chain(changed_ids_for_tri) {
                    tri.remove_file(id);
                }
                for (id, tris) in fresh_tri_entries {
                    tri.upsert_file(id, tris);
                }
                final_trigrams = Some(tri);
            } else {
                // Majority changed: rebuild from cached text in parallel on the isolated pool.
                let text_inputs: Vec<(u32, Arc<str>)> = new_files
                    .iter()
                    .filter_map(|f| Some((f.id, Arc::clone(f.text.as_ref()?))))
                    .collect();
                final_trigrams = Some(run_on_sync_pool(move || {
                    let all_entries: Vec<(u32, Option<Vec<u32>>)> = text_inputs
                        .par_iter()
                        .map(|(id, text)| (*id, extract_unique_trigrams(text.as_bytes())))
                        .collect();
                    TrigramIndex::build_from_files(all_entries)
                }));
            }
        }

        let mut state = self.state.write();
        let catalog_changed_by_len =
            !prev_catalog_sig.is_empty() && prev_catalog_sig.len() != new_files.len();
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
    pub(super) fn populate_content_and_trigrams(&self) {
        let targets: Vec<(usize, u32, PathBuf, String, u64)> = {
            let state = self.state.read();
            if state.content_loaded {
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
        let mut partial = false;
        let mut tri_entries: Vec<(u32, Option<Vec<u32>>)> = Vec::with_capacity(loaded.len());

        let mut state = self.state.write();
        for (idx, id, item) in loaded {
            let Some(file) = state.files.get_mut(idx) else {
                continue;
            };
            if file.id != id {
                continue;
            }
            file.decode_kind = item.decode_kind;
            if let Some(text) = item.text {
                if total_bytes.saturating_add(text.len()) <= self.max_content_bytes {
                    total_bytes += text.len();
                    file.text = Some(text);
                    tri_entries.push((id, item.trigrams));
                } else {
                    partial = true;
                    file.text = None;
                    file.decode_kind = IndexedDecodeKind::Unloaded;
                }
            }
        }
        state.content_bytes = total_bytes;
        state.content_partial = partial;
        state.content_loaded = !partial;
        drop(state);

        let built_trigrams = if partial {
            None
        } else {
            Some(run_on_sync_pool(move || TrigramIndex::build_from_files(tri_entries)))
        };
        self.state.write().trigrams = built_trigrams;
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

        // Pass 1: classify all dirty paths without mutating `state.files` fingerprints.
        for raw_path in dirty_paths {
            let norm = normalize_event_path(raw_path, &self.root);
            self.ast_cache.invalidate_path(&norm);

            let maybe_idx = state.abs_to_idx.get(&norm).copied();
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
                    if norm != self.root && !state.dirs.iter().any(|d| d.abs_path == norm) {
                        return true;
                    }
                }
                _ => {
                    if maybe_idx.is_some() {
                        actions.push(DirtyAction::RemoveFile { norm });
                    } else if state.dirs.iter().any(|d| d.abs_path == norm) {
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
                    let Some(idx) = state.abs_to_idx.get(&norm).copied() else {
                        continue;
                    };
                    let file_id = state.files[idx].id;
                    let rel_posix = state.files[idx].rel_posix.clone();
                    let old_bytes = state.files[idx].text.as_ref().map_or(0, |t| t.len());
                    state.files[idx].fingerprint = new_fp;
                    content_changed = true;
                    if is_manifest_rel_path(&rel_posix) {
                        manifest_changed = true;
                    }

                    if state.content_loaded {
                        let loaded = read_and_decode_for_index(&norm, &rel_posix, new_fp.len);
                        state.content_bytes = state.content_bytes.saturating_sub(old_bytes);
                        state.files[idx].decode_kind = loaded.decode_kind;
                        if let Some(text) = loaded.text {
                            if state.content_bytes.saturating_add(text.len())
                                <= self.max_content_bytes
                            {
                                state.content_bytes += text.len();
                                state.files[idx].text = Some(text);
                                if let Some(ref mut tri) = state.trigrams {
                                    tri.upsert_file(file_id, loaded.trigrams);
                                }
                            } else {
                                state.files[idx].text = None;
                                state.files[idx].decode_kind = IndexedDecodeKind::Unloaded;
                                state.content_partial = true;
                                state.content_loaded = false;
                                state.trigrams = None;
                            }
                        } else {
                            state.files[idx].text = None;
                            if let Some(ref mut tri) = state.trigrams {
                                tri.remove_file(file_id);
                            }
                        }
                    } else {
                        state.files[idx].text = None;
                        state.files[idx].decode_kind = IndexedDecodeKind::Unloaded;
                    }
                }
                DirtyAction::RemoveFile { norm } => {
                    if let Some(idx) = state.abs_to_idx.get(&norm).copied() {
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
        false
    }
}

struct LoadedFileContent {
    decode_kind: IndexedDecodeKind,
    text: Option<Arc<str>>,
    trigrams: Option<Vec<u32>>,
}

fn read_and_decode_for_index(abs_path: &Path, rel_posix: &str, size_hint: u64) -> LoadedFileContent {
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
    if file.read_to_end(&mut raw).is_err() {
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
