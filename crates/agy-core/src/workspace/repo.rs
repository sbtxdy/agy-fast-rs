//! Per-repository live file catalog, in-memory content store, trigram index, and OS file watcher.

use super::ast_cache::{FileAstCache, FileFingerprint};
use super::trigram::TrigramIndex;
use crate::paths::{
    DEFAULT_IGNORE_DIRS, canonicalize_best_effort, find_git_root, strip_windows_verbatim,
    to_posix_path,
};
use notify::event::{CreateKind, ModifyKind, RemoveKind};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use parking_lot::{Mutex, RwLock};
use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Maximum single file size loaded into the in-memory content/trigram store (matches `agy-search`).
pub const MAX_INDEXED_FILE_BYTES: u64 = 5 * 1024 * 1024;
/// Maximum number of files tracked in a single workspace snapshot.
pub const MAX_INDEXED_FILES: usize = 50_000;
/// If dirty paths exceed this threshold between syncs, switch to an incremental catalog diff.
const DIRTY_PATH_PROMOTE_THRESHOLD: usize = 256;

/// How a tracked file decoded under `RequestedEncoding::Auto`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexedDecodeKind {
    /// Not yet loaded into RAM (catalog-only mode).
    Unloaded,
    /// Valid UTF-8 (with any UTF-8 BOM stripped).
    Utf8,
    /// Valid UTF-16 BOM text (decoded cleanly under both `Auto` and `Utf8`, matching `agy-search/decode.rs`).
    Utf16Bom,
    /// Valid GB18030 or lossy-decoded non-UTF-8 text (errors under strict `Utf8`).
    NonUtf8Auto,
    /// Genuine binary file (NUL bytes without UTF-16 BOM).
    Binary,
    /// File exceeds `MAX_INDEXED_FILE_BYTES`.
    TooLarge,
    /// Could not be opened or read.
    Unreadable,
}

/// Single file entry stored in `RepoState`.
#[derive(Debug, Clone)]
pub struct IndexedFile {
    pub id: u32,
    pub rel_posix: String,
    pub abs_path: PathBuf,
    pub fingerprint: FileFingerprint,
    pub decode_kind: IndexedDecodeKind,
    pub text: Option<Arc<str>>,
}

/// Single directory entry stored in `RepoState` (used by `glob` `kind: "directory"|"all"`).
#[derive(Debug, Clone)]
pub struct IndexedDir {
    pub rel_posix: String,
    pub abs_path: PathBuf,
    pub mtime_ns: i128,
}

/// Mutable state of a tracked repository protected by `RepoHandle::state`.
pub struct RepoState {
    pub root: PathBuf,
    pub in_git_repo: bool,
    pub initialized: bool,
    pub watcher_active: bool,
    pub has_symlinks: bool,
    pub catalog_truncated: bool,
    pub catalog_generation: u64,
    pub content_generation: u64,
    pub manifest_generation: u64,
    pub git_meta_generation: u64,
    /// Bumped on ANY non-`.git` filesystem event under `root` (including hidden, ignored, or
    /// `DEFAULT_IGNORE_DIRS` paths) so `diff_impact` never serves stale worktree diffs.
    pub worktree_event_generation: u64,
    pub next_file_id: u32,
    /// Sorted by `cmp_dfs_posix` for exact `batch_search` ordering parity.
    pub files: Vec<IndexedFile>,
    /// Sorted by `cmp_dfs_posix`.
    pub dirs: Vec<IndexedDir>,
    pub path_to_idx: HashMap<String, usize>,
    pub abs_to_idx: HashMap<PathBuf, usize>,
    pub id_to_idx: HashMap<u32, usize>,
    pub content_loaded: bool,
    /// True when the repo exceeded the engine's memory budget so RAM content is incomplete.
    pub content_partial: bool,
    pub content_bytes: usize,
    pub trigrams: Option<TrigramIndex>,
}

impl RepoState {
    fn new(root: PathBuf, in_git_repo: bool) -> Self {
        Self {
            root,
            in_git_repo,
            initialized: false,
            watcher_active: false,
            has_symlinks: false,
            catalog_truncated: false,
            catalog_generation: 0,
            content_generation: 0,
            manifest_generation: 0,
            git_meta_generation: 0,
            worktree_event_generation: 0,
            next_file_id: 1,
            files: Vec::new(),
            dirs: Vec::new(),
            path_to_idx: HashMap::new(),
            abs_to_idx: HashMap::new(),
            id_to_idx: HashMap::new(),
            content_loaded: false,
            content_partial: false,
            content_bytes: 0,
            trigrams: None,
        }
    }

    pub fn approx_memory_bytes(&self) -> usize {
        let tri_bytes = self.trigrams.as_ref().map_or(0, TrigramIndex::approx_bytes);
        let meta_bytes = self.files.len() * 192 + self.dirs.len() * 128;
        self.content_bytes + tri_bytes + meta_bytes
    }

    pub(super) fn rebuild_lookups(&mut self) {
        self.files
            .sort_unstable_by(|a, b| cmp_dfs_posix(&a.rel_posix, &b.rel_posix));
        self.dirs
            .sort_unstable_by(|a, b| cmp_dfs_posix(&a.rel_posix, &b.rel_posix));
        self.path_to_idx.clear();
        self.abs_to_idx.clear();
        self.id_to_idx.clear();
        self.path_to_idx.reserve(self.files.len());
        self.abs_to_idx.reserve(self.files.len());
        self.id_to_idx.reserve(self.files.len());
        for (idx, f) in self.files.iter().enumerate() {
            self.path_to_idx.insert(f.rel_posix.clone(), idx);
            self.abs_to_idx.insert(f.abs_path.clone(), idx);
            self.id_to_idx.insert(f.id, idx);
        }
    }
}

#[derive(Default)]
struct DirtyState {
    full_rescan: bool,
    dirty_paths: HashSet<PathBuf>,
    git_meta_dirty: bool,
    worktree_event_dirty: bool,
    root_removed: bool,
}

/// Live handle to one tracked repository inside `WorkspaceEngine`.
pub struct RepoHandle {
    pub(super) root: PathBuf,
    ephemeral_temp: bool,
    pub(super) max_content_bytes: usize,
    pub(super) ast_cache: Arc<FileAstCache>,
    /// Singleflight lock serializing initial builds & sync mutations so concurrent
    /// cold tools share one scan instead of racing on disk.
    sync_lock: Mutex<()>,
    pub(super) state: RwLock<RepoState>,
    dirty: Arc<Mutex<DirtyState>>,
    watcher: Mutex<Option<RecommendedWatcher>>,
    dep_graph_ext: Mutex<Option<Arc<dyn Any + Send + Sync>>>,
    last_access_tick: AtomicU64,
}

impl RepoHandle {
    pub(super) fn new(
        root: PathBuf,
        max_content_bytes: usize,
        ast_cache: Arc<FileAstCache>,
        access_tick: u64,
    ) -> Self {
        let in_git_repo = find_git_root(&root).is_some();
        let ephemeral_temp = is_ephemeral_temp_dir(&root);
        Self {
            root: root.clone(),
            ephemeral_temp,
            max_content_bytes,
            ast_cache,
            sync_lock: Mutex::new(()),
            state: RwLock::new(RepoState::new(root, in_git_repo)),
            dirty: Arc::new(Mutex::new(DirtyState::default())),
            watcher: Mutex::new(None),
            dep_graph_ext: Mutex::new(None),
            last_access_tick: AtomicU64::new(access_tick),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn touch(&self, tick: u64) {
        self.last_access_tick.store(tick, Ordering::Relaxed);
    }

    pub fn last_access_tick(&self) -> u64 {
        self.last_access_tick.load(Ordering::Relaxed)
    }

    pub fn approx_memory_bytes(&self) -> usize {
        self.state.read().approx_memory_bytes()
    }

    /// Acquires a shared read guard to the synchronized repository state.
    pub fn read_state(&self) -> parking_lot::RwLockReadGuard<'_, RepoState> {
        self.state.read()
    }

    /// Accesses or initializes an opaque per-repo extension (e.g. `agy-analyze`'s incremental dep_graph).
    pub fn dep_graph_extension<T: Any + Send + Sync + 'static, F: FnOnce() -> T>(
        &self,
        init: F,
    ) -> Arc<T> {
        let mut guard = self.dep_graph_ext.lock();
        if let Some(ref existing) = *guard
            && let Ok(typed) = Arc::clone(existing).downcast::<T>()
        {
            return typed;
        }
        let created = Arc::new(init());
        *guard = Some(Arc::clone(&created) as Arc<dyn Any + Send + Sync>);
        created
    }

    /// Evicts cached file contents and trigram index to reclaim memory while keeping the lightweight catalog.
    pub fn evict_content(&self) {
        let _sync = self.sync_lock.lock();
        let mut state = self.state.write();
        if !state.content_loaded {
            return;
        }
        for f in &mut state.files {
            f.text = None;
            f.decode_kind = IndexedDecodeKind::Unloaded;
        }
        state.trigrams = None;
        state.content_bytes = 0;
        state.content_loaded = false;
        state.content_partial = false;
    }

    /// Drops the OS watcher handle (used on eviction or when root disappears).
    pub fn stop_watcher(&self) {
        let mut w = self.watcher.lock();
        *w = None;
        self.state.write().watcher_active = false;
    }

    /// Returns true if the watched root directory was removed on disk.
    pub fn is_root_removed(&self) -> bool {
        self.dirty.lock().root_removed
    }

    /// Synchronizes the repository catalog (and optionally RAM content + trigram index) with disk.
    ///
    /// - Warm path with active OS watcher and no pending events: lock-free dirty check (~20ns), zero syscalls.
    /// - Incremental dirty-file path: updates ONLY mutated files + trigrams + AST cache (<0.5ms per file).
    /// - Ephemeral temp dirs (no OS handle held so Windows `fs.rmSync` never hits `EBUSY`): fast parallel
    ///   catalog diff preserving unchanged `Arc<str>` + trigrams.
    pub fn sync_if_needed(&self, want_content: bool) {
        // Ultra-fast warm path: single shared read lock + single mutex peek.
        {
            let state = self.state.read();
            let content_ready = state.content_loaded || state.content_partial;
            if state.initialized && state.watcher_active && (!want_content || content_ready) {
                let dirty = self.dirty.lock();
                if !dirty.full_rescan
                    && dirty.dirty_paths.is_empty()
                    && !dirty.git_meta_dirty
                    && !dirty.worktree_event_dirty
                {
                    return;
                }
            }
        }

        let _sync = self.sync_lock.lock();

        // Double-check after acquiring singleflight sync lock.
        let (initialized, watcher_active, content_loaded, content_partial) = {
            let state = self.state.read();
            (
                state.initialized,
                state.watcher_active,
                state.content_loaded,
                state.content_partial,
            )
        };

        if !initialized {
            // Classic watch-before-scan: start OS watcher BEFORE walking disk so zero mutations
            // occurring during the initial scan can be missed.
            let watcher_ok = if self.ephemeral_temp {
                false
            } else {
                self.start_watcher()
            };
            self.full_catalog_sync(watcher_ok, want_content);
            return;
        }

        let (full_rescan, dirty_paths, git_meta_dirty, worktree_event_dirty) = {
            let mut d = self.dirty.lock();
            let fr = d.full_rescan;
            let dp = std::mem::take(&mut d.dirty_paths);
            let gm = d.git_meta_dirty;
            let we = d.worktree_event_dirty;
            d.full_rescan = false;
            d.git_meta_dirty = false;
            d.worktree_event_dirty = false;
            (fr, dp, gm, we)
        };

        if git_meta_dirty || worktree_event_dirty {
            let mut state = self.state.write();
            if git_meta_dirty {
                state.git_meta_generation += 1;
            }
            if worktree_event_dirty {
                state.worktree_event_generation += 1;
            }
        }

        if !watcher_active {
            // Ephemeral temp directory: fast parallel diff walk (reuses unchanged text & trigrams).
            self.full_catalog_sync(false, want_content || content_loaded);
            return;
        }

        if full_rescan {
            self.full_catalog_sync(true, want_content || content_loaded);
            return;
        }

        if !dirty_paths.is_empty() {
            let need_full = self.apply_incremental_dirty_paths(&dirty_paths);
            if need_full {
                self.full_catalog_sync(true, want_content || content_loaded);
                return;
            }
        }

        if want_content && !content_loaded && !content_partial {
            let (loaded_now, partial_now) = {
                let s = self.state.read();
                (s.content_loaded, s.content_partial)
            };
            if !loaded_now && !partial_now {
                self.populate_content_and_trigrams();
            }
        }
    }

    /// Synchronously records write-through dirty paths right after `apply_edits` commits on disk.
    ///
    /// Invalidating AST cache and enqueueing dirty paths synchronously takes ~0.01 ms (zero disk
    /// re-read or trigram churn inside `apply_edits`) while guaranteeing zero race window for the
    /// immediately following read/search/graph call, which drains these paths before serving.
    pub fn apply_write_through(&self, committed_paths: &[PathBuf]) {
        if committed_paths.is_empty() {
            return;
        }
        if !self.state.read().initialized {
            return;
        }
        let mut d = self.dirty.lock();
        d.worktree_event_dirty = true;
        if d.full_rescan {
            return;
        }
        for p in committed_paths {
            let norm = normalize_event_path(p, &self.root);
            self.ast_cache.invalidate_path(&norm);
            d.dirty_paths.insert(norm);
        }
        if d.dirty_paths.len() > DIRTY_PATH_PROMOTE_THRESHOLD {
            d.full_rescan = true;
            d.dirty_paths.clear();
        }
    }

    fn start_watcher(&self) -> bool {
        let dirty = Arc::clone(&self.dirty);
        let root_for_cb = self.root.clone();
        let watcher_res = notify::recommended_watcher(move |res: notify::Result<Event>| {
            handle_notify_event(res, &root_for_cb, &dirty);
        });
        let Ok(mut watcher) = watcher_res else {
            return false;
        };
        if watcher.watch(&self.root, RecursiveMode::Recursive).is_err() {
            return false;
        }
        *self.watcher.lock() = Some(watcher);
        true
    }
}

fn handle_notify_event(res: notify::Result<Event>, root: &Path, dirty: &Arc<Mutex<DirtyState>>) {
    let Ok(event) = res else {
        let mut d = dirty.lock();
        d.full_rescan = true;
        d.git_meta_dirty = true;
        return;
    };

    if event.need_rescan() {
        let mut d = dirty.lock();
        d.full_rescan = true;
        d.git_meta_dirty = true;
        d.worktree_event_dirty = true;
        return;
    }

    let is_structural = matches!(
        event.kind,
        EventKind::Create(CreateKind::Folder)
            | EventKind::Remove(RemoveKind::Folder)
            | EventKind::Modify(ModifyKind::Name(_))
    );

    let mut d = dirty.lock();
    for raw_path in event.paths {
        let path = strip_windows_verbatim(raw_path);
        if path == root && matches!(event.kind, EventKind::Remove(_)) {
            d.root_removed = true;
            d.full_rescan = true;
            continue;
        }
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };

        let mut comps = rel.components();
        if let Some(Component::Normal(first)) = comps.next() {
            let first_str = first.to_string_lossy();
            if first_str == ".git" {
                let rel_posix = to_posix_path(&rel.to_string_lossy());
                if rel_posix.starts_with(".git/objects") || rel_posix.starts_with(".git/logs") {
                    continue;
                }
                if rel_posix == ".git/info/exclude" {
                    d.full_rescan = true;
                }
                d.git_meta_dirty = true;
                continue;
            }
        }

        if let Some(fname) = path.file_name().and_then(|n| n.to_str())
            && is_agy_transient_file(fname)
        {
            continue;
        }

        // Any non-`.git` non-transient path change (including tracked files inside `vendor/`,
        // `dist/`, `.github/`, or force-added gitignored files) invalidates worktree diff caches
        // without triggering unnecessary catalog rescans.
        d.worktree_event_dirty = true;

        // Ignore catalog churn under DEFAULT_IGNORE_DIRS (node_modules, target, dist, etc.).
        let ignored_dir_hit = rel.components().any(|c| {
            if let Component::Normal(seg) = c {
                let s = seg.to_string_lossy();
                DEFAULT_IGNORE_DIRS.contains(&s.as_ref())
            } else {
                false
            }
        });
        if ignored_dir_hit {
            continue;
        }

        if let Some(fname) = path.file_name().and_then(|n| n.to_str())
            && (fname == ".gitignore" || fname == ".ignore")
        {
            d.full_rescan = true;
            continue;
        }

        if is_structural {
            d.full_rescan = true;
            continue;
        }

        if !d.full_rescan {
            d.dirty_paths.insert(path);
            if d.dirty_paths.len() > DIRTY_PATH_PROMOTE_THRESHOLD {
                d.full_rescan = true;
                d.dirty_paths.clear();
            }
        }
    }
}

pub(super) fn normalize_event_path(path: &Path, root: &Path) -> PathBuf {
    let stripped = strip_windows_verbatim(path.to_path_buf());
    if stripped.starts_with(root) {
        return stripped;
    }
    canonicalize_best_effort(&stripped)
}

/// Checks whether `root` resides inside the OS temporary directory.
/// On Windows, holding an OS `ReadDirectoryChangesW` handle on short-lived temp dirs
/// can cause `fs.rmSync` in test harnesses to hit `EBUSY`; those directories use fast
/// stat-diff sync instead of an open watcher handle.
fn is_ephemeral_temp_dir(root: &Path) -> bool {
    let temp_root = canonicalize_best_effort(&std::env::temp_dir());
    let norm_root = canonicalize_best_effort(root);
    #[cfg(windows)]
    {
        let r = norm_root.to_string_lossy().to_ascii_lowercase();
        let t = temp_root.to_string_lossy().to_ascii_lowercase();
        r == t || r.starts_with(&format!("{t}\\")) || r.starts_with(&format!("{t}/"))
    }
    #[cfg(not(windows))]
    {
        norm_root.starts_with(&temp_root)
    }
}

pub(super) fn is_agy_transient_file(name: &str) -> bool {
    name.starts_with(".agy-lock-")
        || (name.starts_with('.')
            && (name.contains(".agy-tmp-")
                || name.contains(".agy-bak-")
                || name.contains(".agy-rb-")))
}

pub(super) fn is_manifest_rel_path(rel_posix: &str) -> bool {
    let file_name = rel_posix.rsplit('/').next().unwrap_or(rel_posix);
    matches!(
        file_name,
        "Cargo.toml" | "package.json" | "pnpm-workspace.yaml" | "go.mod"
    ) || (file_name.ends_with(".json")
        && (file_name.starts_with("tsconfig") || file_name.starts_with("jsconfig")))
}

/// DFS segment-order comparator matching `agy-search/src/scan/walk.rs`.
pub fn cmp_dfs_posix(a: &str, b: &str) -> std::cmp::Ordering {
    let a_trim = a.trim_end_matches('/');
    let b_trim = b.trim_end_matches('/');
    a_trim
        .split('/')
        .cmp(b_trim.split('/'))
        .then_with(|| a.cmp(b))
}
