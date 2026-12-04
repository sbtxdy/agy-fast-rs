//! Parallel workspace catalog walking and bounded file decoding for the trigram index.

use super::ast_cache::FileFingerprint;
use super::repo::{
    IndexedDecodeKind, IndexedDir, MAX_INDEXED_FILE_BYTES, MAX_INDEXED_FILES, cmp_dfs_posix,
    is_agy_transient_file,
};
use super::trigram::extract_unique_trigrams;
use crate::encoding::{
    BoundedBytesRead, DetectedEncoding, RequestedEncoding, TextEncodingError, decode_text_vec_core,
    read_file_bytes_bounded,
};
use crate::paths::{DEFAULT_IGNORE_DIRS, to_posix_path};
use ignore::{WalkBuilder, WalkState};
use parking_lot::Mutex;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Maximum walk depth matching `agyrs-search` / `agyrs-analyze`.
const MAX_WALK_DEPTH: usize = 32;

pub(super) struct LoadedFileContent {
    pub(super) decode_kind: IndexedDecodeKind,
    pub(super) text: Option<Arc<str>>,
    pub(super) trigrams: Option<Vec<u32>>,
}

impl LoadedFileContent {
    fn empty(decode_kind: IndexedDecodeKind) -> Self {
        Self {
            decode_kind,
            text: None,
            trigrams: None,
        }
    }
}

pub(super) fn read_and_decode_for_index(
    abs_path: &Path,
    rel_posix: &str,
    size_hint: u64,
) -> LoadedFileContent {
    if size_hint > MAX_INDEXED_FILE_BYTES {
        return LoadedFileContent::empty(IndexedDecodeKind::TooLarge);
    }
    let raw = match read_file_bytes_bounded(abs_path, MAX_INDEXED_FILE_BYTES) {
        Ok(BoundedBytesRead::Ok(buf)) => buf,
        Ok(BoundedBytesRead::TooLarge(_)) => {
            return LoadedFileContent::empty(IndexedDecodeKind::TooLarge);
        }
        Ok(BoundedBytesRead::NotRegularFile) | Err(_) => {
            return LoadedFileContent::empty(IndexedDecodeKind::Unreadable);
        }
    };
    match decode_text_vec_core(raw, rel_posix, RequestedEncoding::Auto, true, false) {
        Ok((decoded, used_non_utf8_auto)) => {
            let decode_kind = match decoded.encoding {
                DetectedEncoding::Utf16Le | DetectedEncoding::Utf16Be => {
                    IndexedDecodeKind::Utf16Bom
                }
                DetectedEncoding::Gb18030 => IndexedDecodeKind::NonUtf8Auto,
                DetectedEncoding::Utf8 if used_non_utf8_auto => IndexedDecodeKind::NonUtf8Auto,
                DetectedEncoding::Utf8 => IndexedDecodeKind::Utf8,
            };
            let trigrams = extract_unique_trigrams(decoded.raw_content.as_bytes());
            LoadedFileContent {
                decode_kind,
                text: Some(Arc::from(decoded.raw_content)),
                trigrams,
            }
        }
        Err(TextEncodingError::BinaryFile(_)) => {
            LoadedFileContent::empty(IndexedDecodeKind::Binary)
        }
        Err(_) => LoadedFileContent::empty(IndexedDecodeKind::Unreadable),
    }
}

pub(super) struct WalkedCatalogFile {
    pub(super) rel_posix: String,
    pub(super) abs_path: PathBuf,
    pub(super) fingerprint: FileFingerprint,
}

pub(super) struct WalkedCatalog {
    pub(super) files: Vec<WalkedCatalogFile>,
    pub(super) dirs: Vec<IndexedDir>,
    pub(super) has_symlinks: bool,
    pub(super) truncated: bool,
}

pub(super) fn walk_workspace_catalog(root: &Path, in_git_repo: bool) -> WalkedCatalog {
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
        .add_custom_ignore_filename(crate::ignore_rules::ANTIGRAVITY_IGNORE_FILENAME)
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
