//! Persistent MCP workspace engine: OS-watched repository snapshots, trigram index,
//! fingerprint-verified AST cache, and bounded verified-result cache (256 MiB ceiling).

pub mod ast_cache;
pub mod repo;
mod sync;
pub mod trigram;

pub use ast_cache::{CachedAstBundle, CachedOutlineEntry, FileAstCache, FileFingerprint};
pub use repo::{IndexedDecodeKind, IndexedDir, IndexedFile, RepoHandle, RepoState, cmp_dfs_posix};
pub use trigram::{TrigramIndex, TrigramQueryResult};

use crate::paths::{canonicalize_best_effort, find_git_root};
use parking_lot::{Mutex, RwLock};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

/// Default total memory cap across all tracked workspaces + AST cache (256 MiB).
pub const DEFAULT_MAX_ENGINE_BYTES: usize = 256 * 1024 * 1024;
/// Portion of total memory cap reserved for per-file AST/outline cache (64 MiB).
const AST_CACHE_BUDGET_BYTES: usize = 64 * 1024 * 1024;
/// Maximum cached verified `diff_impact` outputs.
const MAX_DIFF_CACHE_ENTRIES: usize = 32;

struct DiffCacheEntry {
    output: String,
    last_used: u64,
}

#[derive(Default)]
struct DiffImpactCache {
    entries: HashMap<String, DiffCacheEntry>,
    clock: u64,
}

/// Process-lifetime workspace acceleration engine injected into persistent MCP servers.
///
/// One-shot CLI subcommands leave `ToolRuntimeConfig::workspace_engine = None` so they
/// incur zero watcher or background initialization cost.
pub struct WorkspaceEngine {
    max_repo_bytes: usize,
    ast_cache: Arc<FileAstCache>,
    repos: RwLock<HashMap<PathBuf, Arc<RepoHandle>>>,
    diff_cache: Mutex<DiffImpactCache>,
    access_clock: AtomicU64,
}

impl WorkspaceEngine {
    /// Returns the shared process-lifetime `WorkspaceEngine` instance (256 MiB ceiling),
    /// initialized lazily on first access by persistent MCP tool handlers.
    pub fn global() -> &'static Self {
        static ENGINE: OnceLock<WorkspaceEngine> = OnceLock::new();
        ENGINE.get_or_init(Self::new_default)
    }

    /// Creates a `WorkspaceEngine` with the default 256 MiB total memory budget.
    pub fn new_default() -> Self {
        Self::with_max_memory_bytes(DEFAULT_MAX_ENGINE_BYTES)
    }

    /// Creates a `WorkspaceEngine` with a custom total memory budget in bytes.
    pub fn with_max_memory_bytes(total_max_bytes: usize) -> Self {
        let ast_budget = (total_max_bytes / 4).min(AST_CACHE_BUDGET_BYTES);
        let repo_budget = total_max_bytes.saturating_sub(ast_budget).max(8 * 1024 * 1024);
        Self {
            max_repo_bytes: repo_budget,
            ast_cache: Arc::new(FileAstCache::new(ast_budget)),
            repos: RwLock::new(HashMap::new()),
            diff_cache: Mutex::new(DiffImpactCache::default()),
            access_clock: AtomicU64::new(1),
        }
    }

    /// Shared per-file AST & outline cache verified by `(len, mtime_ns)`.
    pub fn ast_cache(&self) -> &FileAstCache {
        &self.ast_cache
    }

    /// Resolves the canonical workspace root to track for `target_dir`: prefers an already-tracked
    /// ancestor repo or the enclosing git root so subdirectory queries share one live index.
    pub fn resolve_tracked_root(&self, target_dir: &Path) -> PathBuf {
        let canon = canonicalize_best_effort(target_dir);
        if let Some(existing) = self.find_tracked_ancestor_root(&canon) {
            return existing;
        }
        if let Some(git_root) = find_git_root(&canon) {
            return canonicalize_best_effort(&git_root);
        }
        canon
    }

    /// Gets or creates the live `RepoHandle` for `dir` (reusing an enclosing tracked repo if any).
    pub fn get_or_create_repo(&self, dir: &Path) -> Arc<RepoHandle> {
        let root = self.resolve_tracked_root(dir);
        let tick = self.access_clock.fetch_add(1, Ordering::Relaxed);

        {
            let repos = self.repos.read();
            if let Some(existing) = repos.get(&root)
                && !existing.is_root_removed()
            {
                existing.touch(tick);
                return Arc::clone(existing);
            }
        }

        let handle = {
            let mut repos = self.repos.write();
            if let Some(existing) = repos.get(&root) {
                if !existing.is_root_removed() {
                    existing.touch(tick);
                    return Arc::clone(existing);
                }
                existing.stop_watcher();
                repos.remove(&root);
            }
            let created = Arc::new(RepoHandle::new(
                root.clone(),
                self.max_repo_bytes,
                Arc::clone(&self.ast_cache),
                tick,
            ));
            repos.insert(root.clone(), Arc::clone(&created));
            created
        };

        self.enforce_memory_budget(&root);
        handle
    }

    /// Synchronously notifies all matching tracked repositories and the AST cache that `paths`
    /// were committed by `apply_edits`.
    pub fn notify_paths_mutated(&self, paths: &[PathBuf]) {
        if paths.is_empty() {
            return;
        }
        let canon_paths: Vec<PathBuf> = paths.iter().map(|p| canonicalize_best_effort(p)).collect();
        for p in &canon_paths {
            self.ast_cache.invalidate_path(p);
        }

        let matching_repos: Vec<(Arc<RepoHandle>, Vec<PathBuf>)> = {
            let repos = self.repos.read();
            repos
                .iter()
                .filter_map(|(root, handle)| {
                    let hits: Vec<PathBuf> = canon_paths
                        .iter()
                        .filter(|p| path_is_under_root(p, root))
                        .cloned()
                        .collect();
                    if hits.is_empty() {
                        None
                    } else {
                        Some((Arc::clone(handle), hits))
                    }
                })
                .collect()
        };

        for (handle, hits) in matching_repos {
            handle.apply_write_through(&hits);
        }
    }

    /// Looks up a verified cached `diff_impact` response by composite freshness key.
    pub fn get_diff_cache(&self, key: &str) -> Option<String> {
        let mut cache = self.diff_cache.lock();
        cache.clock = cache.clock.wrapping_add(1);
        let now = cache.clock;
        let entry = cache.entries.get_mut(key)?;
        entry.last_used = now;
        Some(entry.output.clone())
    }

    /// Stores a verified `diff_impact` response under `key`.
    pub fn put_diff_cache(&self, key: String, output: String) {
        let mut cache = self.diff_cache.lock();
        cache.clock = cache.clock.wrapping_add(1);
        let now = cache.clock;
        cache.entries.insert(
            key,
            DiffCacheEntry {
                output,
                last_used: now,
            },
        );
        if cache.entries.len() > MAX_DIFF_CACHE_ENTRIES
            && let Some(oldest_key) = cache
                .entries
                .iter()
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone())
        {
            cache.entries.remove(&oldest_key);
        }
    }

    fn find_tracked_ancestor_root(&self, canon: &Path) -> Option<PathBuf> {
        let repos = self.repos.read();
        let mut best: Option<&PathBuf> = None;
        for (root, handle) in repos.iter() {
            if handle.is_root_removed() {
                continue;
            }
            if path_is_under_root(canon, root)
                && best.is_none_or(|b| root.as_os_str().len() > b.as_os_str().len())
            {
                best = Some(root);
            }
        }
        best.cloned()
    }

    /// Evicts cached content from least-recently-used repos if total tracked memory exceeds budget.
    fn enforce_memory_budget(&self, keep_root: &Path) {
        let snapshot: Vec<(PathBuf, Arc<RepoHandle>, usize, u64)> = {
            let repos = self.repos.read();
            repos
                .iter()
                .map(|(k, v)| (k.clone(), Arc::clone(v), v.approx_memory_bytes(), v.last_access_tick()))
                .collect()
        };
        let mut total: usize = snapshot.iter().map(|(_, _, b, _)| *b).sum();
        if total <= self.max_repo_bytes {
            return;
        }
        let mut victims: Vec<_> = snapshot
            .into_iter()
            .filter(|(root, _, bytes, _)| root != keep_root && *bytes > 0)
            .collect();
        victims.sort_unstable_by_key(|(_, _, _, tick)| *tick);
        for (_, handle, bytes, _) in victims {
            if total <= self.max_repo_bytes {
                break;
            }
            handle.evict_content();
            total = total.saturating_sub(bytes);
        }
    }
}

fn path_is_under_root(path: &Path, root: &Path) -> bool {
    #[cfg(windows)]
    {
        let p = path.to_string_lossy().to_ascii_lowercase();
        let r = root.to_string_lossy().to_ascii_lowercase();
        p == r || p.starts_with(&format!("{r}\\")) || p.starts_with(&format!("{r}/"))
    }
    #[cfg(not(windows))]
    {
        path.starts_with(root)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn make_local_test_dir(tag: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!(
            "agy-fast-ws-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&base).expect("create temp test dir");
        base
    }

    #[test]
    fn workspace_engine_tracks_incremental_write_through_and_deletions() {
        let root = make_local_test_dir("inc");
        let file_a = root.join("alpha.rs");
        let file_b = root.join("beta.rs");
        fs::write(&file_a, "pub fn alpha_unique_sym() -> usize { 1 }\n").unwrap();
        fs::write(&file_b, "pub fn beta_unique_sym() -> usize { 2 }\n").unwrap();

        let engine = WorkspaceEngine::new_default();
        let repo = engine.get_or_create_repo(&root);
        repo.sync_if_needed(true);
        {
            let st = repo.read_state();
            assert_eq!(st.files.len(), 2);
            let tri = st.trigrams.as_ref().expect("trigrams built");
            assert!(matches!(
                tri.query_literal("alpha_unique_sym", true),
                TrigramQueryResult::Candidates(ref v) if v.len() == 1
            ));
        }

        // Mutate alpha.rs and notify write-through synchronously.
        std::thread::sleep(std::time::Duration::from_millis(15));
        fs::write(&file_a, "pub fn gamma_replaced_sym() -> usize { 42 }\n").unwrap();
        engine.notify_paths_mutated(std::slice::from_ref(&file_a));
        repo.sync_if_needed(true);
        {
            let st = repo.read_state();
            let tri = st.trigrams.as_ref().expect("trigrams updated");
            assert_eq!(
                tri.query_literal("alpha_unique_sym", true),
                TrigramQueryResult::Candidates(vec![])
            );
            assert!(matches!(
                tri.query_literal("gamma_replaced_sym", true),
                TrigramQueryResult::Candidates(ref v) if v.len() == 1
            ));
        }

        // Delete beta.rs and verify removal.
        fs::remove_file(&file_b).unwrap();
        engine.notify_paths_mutated(std::slice::from_ref(&file_b));
        repo.sync_if_needed(true);
        {
            let st = repo.read_state();
            assert_eq!(st.files.len(), 1);
            let tri = st.trigrams.as_ref().expect("trigrams still present");
            assert_eq!(
                tri.query_literal("beta_unique_sym", true),
                TrigramQueryResult::Candidates(vec![])
            );
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn diff_cache_enforces_lru_cap() {
        let engine = WorkspaceEngine::new_default();
        for i in 0..40 {
            engine.put_diff_cache(format!("k{i}"), format!("v{i}"));
        }
        assert_eq!(engine.get_diff_cache("k39").as_deref(), Some("v39"));
        assert!(engine.get_diff_cache("k0").is_none());
    }

    #[test]
    fn incremental_dirty_paths_with_unknown_new_file_preserves_generations() {
        let root = make_local_test_dir("dirty-gen");
        let manifest = root.join("Cargo.toml");
        let gitignore = root.join(".gitignore");
        let ignored_new = root.join("ignored.log");
        fs::write(&gitignore, "*.log\n").unwrap();
        fs::write(&manifest, "[package]\nname = \"a\"\n").unwrap();

        let repo = RepoHandle::new(
            canonicalize_best_effort(&root),
            8 * 1024 * 1024,
            Arc::new(FileAstCache::new(1024 * 1024)),
            1,
        );
        repo.full_catalog_sync(true, true);
        let (cgen0, mgen0) = {
            let st = repo.read_state();
            (st.content_generation, st.manifest_generation)
        };

        // Mutate Cargo.toml AND create a brand-new gitignored file in the SAME dirty batch.
        std::thread::sleep(std::time::Duration::from_millis(15));
        fs::write(&manifest, "[package]\nname = \"b\"\nversion = \"0.2.0\"\n").unwrap();
        fs::write(&ignored_new, "transient log\n").unwrap();

        let mut dirty = std::collections::HashSet::new();
        dirty.insert(canonicalize_best_effort(&manifest));
        dirty.insert(canonicalize_best_effort(&ignored_new));

        // Pass 1 must return `true` WITHOUT overwriting Cargo.toml's fingerprint in place.
        assert!(repo.apply_incremental_dirty_paths(&dirty));
        repo.full_catalog_sync(true, true);

        let st = repo.read_state();
        assert!(
            st.content_generation > cgen0,
            "content_generation must advance after sibling manifest edit + ignored new file"
        );
        assert!(
            st.manifest_generation > mgen0,
            "manifest_generation must advance after sibling Cargo.toml edit + ignored new file"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn tsconfig_extended_manifest_and_dir_dirty_events_invalidate_cleanly() {
        assert!(repo::is_manifest_rel_path("tsconfig.base.json"));
        assert!(repo::is_manifest_rel_path("packages/app/tsconfig.app.json"));
        assert!(repo::is_manifest_rel_path("jsconfig.shared.json"));
        assert!(!repo::is_manifest_rel_path("src/tsconfig_helper.ts"));

        let root = make_local_test_dir("dir-any");
        let sub = root.join("sub");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("a.ts"), "export const x = 1;\n").unwrap();

        let repo = RepoHandle::new(
            canonicalize_best_effort(&root),
            8 * 1024 * 1024,
            Arc::new(FileAstCache::new(1024 * 1024)),
            1,
        );
        repo.full_catalog_sync(true, true);
        assert!(repo.read_state().dirs.iter().any(|d| d.rel_posix == "sub"));

        // Creating a new directory delivered via `dirty_paths` (e.g. `CreateKind::Any`) must trigger full sync.
        let new_dir = root.join("fresh_dir");
        fs::create_dir_all(&new_dir).unwrap();
        let mut add_dirty = std::collections::HashSet::new();
        add_dirty.insert(canonicalize_best_effort(&new_dir));
        assert!(repo.apply_incremental_dirty_paths(&add_dirty));
        repo.full_catalog_sync(true, true);
        assert!(
            repo.read_state()
                .dirs
                .iter()
                .any(|d| d.rel_posix == "fresh_dir")
        );

        // Removing a directory delivered via `dirty_paths` (e.g. `RemoveKind::Any`) must trigger full sync.
        let removed_norm = canonicalize_best_effort(&new_dir);
        fs::remove_dir_all(&new_dir).unwrap();
        let mut del_dirty = std::collections::HashSet::new();
        del_dirty.insert(removed_norm);
        assert!(repo.apply_incremental_dirty_paths(&del_dirty));
        repo.full_catalog_sync(true, true);
        assert!(
            !repo
                .read_state()
                .dirs
                .iter()
                .any(|d| d.rel_posix == "fresh_dir")
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn partial_content_cap_does_not_retrigger_populate_on_warm_sync() {
        let root = make_local_test_dir("partial-cap");
        fs::write(root.join("big.rs"), "a".repeat(256)).unwrap();

        let repo = RepoHandle::new(
            canonicalize_best_effort(&root),
            32, // Tiny content cap forces `content_partial = true`.
            Arc::new(FileAstCache::new(1024)),
            1,
        );
        repo.full_catalog_sync(true, true);
        {
            let st = repo.read_state();
            assert!(st.content_partial);
            assert!(!st.content_loaded);
            assert!(st.trigrams.is_none());
        }
        // Repeated warm `sync_if_needed(true)` must take fast path without mutating state or thrashing disk.
        let cgen_before = repo.read_state().content_generation;
        for _ in 0..5 {
            repo.sync_if_needed(true);
        }
        let st = repo.read_state();
        assert!(st.content_partial);
        assert!(!st.content_loaded);
        assert_eq!(st.content_generation, cgen_before);

        // Write-through on a hidden/vendor path must still bump `worktree_event_generation`.
        let wgen_before = st.worktree_event_generation;
        drop(st);
        repo.apply_write_through(&[root.join("vendor/lib.go")]);
        repo.sync_if_needed(false);
        assert!(repo.read_state().worktree_event_generation > wgen_before);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn concurrent_sync_if_needed_inside_global_rayon_pool_never_deadlocks() {
        use rayon::prelude::*;
        let root = make_local_test_dir("rayon-sync");
        for i in 0..24 {
            fs::write(
                root.join(format!("mod_{i}.rs")),
                format!("pub fn func_{i}() -> usize {{ {i} }}\n"),
            )
            .unwrap();
        }
        let engine = Arc::new(WorkspaceEngine::new_default());
        let repo = engine.get_or_create_repo(&root);
        // Launch 8 concurrent `sync_if_needed(true)` tasks directly inside global Rayon pool.
        (0..8).into_par_iter().for_each(|_| {
            repo.sync_if_needed(true);
        });
        assert_eq!(repo.read_state().files.len(), 24);

        // Also stress a narrow 2-thread Rayon pool with 16 queued tasks so even high-core dev
        // machines reliably catch cross-pool work-stealing self-deadlocks (e.g. 2-4 core CI).
        let narrow_pool = rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .expect("build narrow test rayon pool");
        let engine2 = Arc::new(WorkspaceEngine::new_default());
        let repo2 = engine2.get_or_create_repo(&root);
        narrow_pool.install(|| {
            (0..16).into_par_iter().for_each(|_| {
                repo2.sync_if_needed(true);
            });
        });
        assert_eq!(repo2.read_state().files.len(), 24);

        let _ = fs::remove_dir_all(&root);
    }
}
