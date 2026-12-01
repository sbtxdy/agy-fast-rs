//! Incremental dirty-path classification and atomic in-place state application.

use super::ast_cache::FileFingerprint;
use super::catalog::read_and_decode_for_index;
use super::repo::{
    IndexedDecodeKind, RepoHandle, abs_lookup_key, is_manifest_rel_path, normalize_event_path,
};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::Ordering;

impl RepoHandle {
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
