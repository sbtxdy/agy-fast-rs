//! Incremental per-repository dependency graph backed by `WorkspaceEngine`.
//!
//! Caches `ImportResolver` and per-file resolved edges across calls. Editing a single source
//! file re-parses and re-resolves ONLY that file (<0.5 ms), while manifest/catalog changes
//! rebuild `ImportResolver` and re-resolve from `FileAstCache` with zero Tree-sitter re-parsing.

use super::format::format_dep_graph_output;
use super::graph::{
    BuiltDependencyGraph, DepGraphView, collect_deps_within_depth, collect_relevant_nodes,
    detect_graph_cycles,
};
use super::resolve::{ImportResolver, ResolvedImport};
use super::{
    DepDirection, DepGraphOpts, MAX_FOCUS_FILES, MAX_SCAN_FILES, is_dep_graph_source_path,
};
use crate::workspace_io::read_bounded_text;
use agyrs_core::encoding::normalize_crlf_cow;
use agyrs_core::paths::{canonicalize_best_effort, rel_posix_under, resolve_checked_path};
use agyrs_core::workspace::{FileFingerprint, RepoHandle, WorkspaceEngine};
use agyrs_core::{AstAnalyzer, AstBundleRequest, ToolOutput};
use parking_lot::Mutex;
use rayon::prelude::*;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

const MAX_SOURCE_FILE_BYTES: u64 = 2 * 1024 * 1024;

struct CachedFileEntry {
    fingerprint: FileFingerprint,
    locals: BTreeSet<String>,
    cycle_locals: BTreeSet<String>,
    externals: BTreeSet<String>,
}

const MAX_RENDERED_GRAPH_CACHE: usize = 32;

#[derive(Default)]
struct DepGraphCacheState {
    catalog_generation: u64,
    manifest_generation: u64,
    synced_content_generation: u64,
    resolver: Option<Arc<ImportResolver>>,
    /// Per-file extracted & resolved edges keyed by repo-relative POSIX path.
    files: HashMap<String, CachedFileEntry>,
    /// True once all supported files (up to `MAX_SCAN_FILES`) are loaded into the maps below.
    full_graph_built: bool,
    supported_count: usize,
    supported_truncated: bool,
    forward_edges: BTreeMap<String, BTreeSet<String>>,
    cycle_forward_edges: BTreeMap<String, BTreeSet<String>>,
    reverse_edges: BTreeMap<String, BTreeSet<String>>,
    external_edges: BTreeMap<String, BTreeSet<String>>,
    /// Rendered response cache cleared immediately whenever `content_generation` changes.
    rendered_generation: u64,
    rendered_cache: HashMap<String, String>,
}

impl DepGraphCacheState {
    fn clear_edges(&mut self) {
        self.files.clear();
        self.full_graph_built = false;
        self.synced_content_generation = 0;
        self.supported_count = 0;
        self.supported_truncated = false;
        self.forward_edges.clear();
        self.cycle_forward_edges.clear();
        self.reverse_edges.clear();
        self.external_edges.clear();
        self.rendered_cache.clear();
    }

    fn remove_file_edges(&mut self, rel: &str) {
        if let Some(old) = self.files.remove(rel) {
            self.forward_edges.remove(rel);
            self.cycle_forward_edges.remove(rel);
            self.external_edges.remove(rel);
            for dst in &old.locals {
                if let Some(rev) = self.reverse_edges.get_mut(dst) {
                    rev.remove(rel);
                    if rev.is_empty() {
                        self.reverse_edges.remove(dst);
                    }
                }
            }
        }
    }

    fn insert_file_edges(&mut self, rel: String, entry: CachedFileEntry) {
        self.remove_file_edges(&rel);
        for dst in &entry.locals {
            self.reverse_edges
                .entry(dst.clone())
                .or_default()
                .insert(rel.clone());
        }
        if !entry.locals.is_empty() {
            self.forward_edges.insert(rel.clone(), entry.locals.clone());
        }
        if !entry.cycle_locals.is_empty() {
            self.cycle_forward_edges
                .insert(rel.clone(), entry.cycle_locals.clone());
        }
        if !entry.externals.is_empty() {
            self.external_edges
                .insert(rel.clone(), entry.externals.clone());
        }
        self.files.insert(rel, entry);
    }
}

/// Thread-safe incremental dependency graph stored inside `RepoHandle::dep_graph_extension`.
pub(super) struct CachedRepoDepGraph {
    inner: Mutex<DepGraphCacheState>,
}

impl CachedRepoDepGraph {
    fn new() -> Self {
        Self {
            inner: Mutex::new(DepGraphCacheState::default()),
        }
    }
}

struct ExtractTask {
    rel_path: String,
    abs_path: PathBuf,
    fingerprint: FileFingerprint,
    ram_text: Option<Arc<str>>,
}

fn extract_one_cached(
    task: &ExtractTask,
    ast_analyzer: &dyn AstAnalyzer,
    resolver: &ImportResolver,
    engine: &WorkspaceEngine,
) -> (String, CachedFileEntry) {
    let mut locals = BTreeSet::new();
    let mut cycle_locals = BTreeSet::new();
    let mut externals = BTreeSet::new();

    // Try fast AST cache hit before even touching disk if `ram_text` isn't loaded yet.
    let imports_opt = if let Some(ref text) = task.ram_text {
        let norm = normalize_crlf_cow(text);
        engine
            .ast_cache()
            .get_or_compute_bundle(
                &task.abs_path,
                task.fingerprint,
                &norm,
                ast_analyzer,
                AstBundleRequest {
                    symbols: false,
                    noise_spans: false,
                    imports: true,
                },
            )
            .imports
    } else if task.fingerprint.len <= MAX_SOURCE_FILE_BYTES {
        read_bounded_text(&task.abs_path, MAX_SOURCE_FILE_BYTES).and_then(|raw| {
            let norm = normalize_crlf_cow(&raw);
            engine
                .ast_cache()
                .get_or_compute_bundle(
                    &task.abs_path,
                    task.fingerprint,
                    &norm,
                    ast_analyzer,
                    AstBundleRequest {
                        symbols: false,
                        noise_spans: false,
                        imports: true,
                    },
                )
                .imports
        })
    } else {
        None
    };

    if let Some(imports) = imports_opt {
        for imp in imports.iter() {
            let counts_for_cycle = imp.kind != "mod";
            match resolver.resolve(&task.rel_path, imp) {
                ResolvedImport::Local(targets) => {
                    for t in targets {
                        if counts_for_cycle {
                            cycle_locals.insert(t.clone());
                        }
                        locals.insert(t);
                    }
                }
                ResolvedImport::External(ext) if !ext.is_empty() => {
                    externals.insert(ext);
                }
                ResolvedImport::External(_) => {}
            }
        }
    }

    (
        task.rel_path.clone(),
        CachedFileEntry {
            fingerprint: task.fingerprint,
            locals,
            cycle_locals,
            externals,
        },
    )
}

/// Attempts to serve `dep_graph` via `WorkspaceEngine`'s incremental graph cache.
/// Returns `None` if any edge condition requires falling back to a direct disk walk
/// (e.g. symlinked repo, truncated catalog, explicit focus file outside default catalog,
/// or `opts.root` differing from the tracked repo root).
pub(super) fn try_execute_dep_graph_cached(
    opts: &DepGraphOpts,
    ast_analyzer: &dyn AstAnalyzer,
    engine: &WorkspaceEngine,
) -> Option<ToolOutput> {
    let repo: Arc<RepoHandle> = engine.get_or_create_repo(&opts.root);
    if canonicalize_best_effort(&opts.root) != repo.root() {
        return None;
    }
    repo.sync_if_needed(false);

    let state = repo.read_state();
    if !state.initialized || state.has_symlinks || state.catalog_truncated {
        return None;
    }

    // Step 1: Resolve & validate focus paths strictly against disk + live catalog.
    let mut focus_files: Vec<String> = Vec::new();
    let mut focus_seen: HashSet<String> = HashSet::new();
    let mut focus_truncated = false;

    for raw in &opts.raw_paths {
        let abs = match resolve_checked_path(raw, &opts.input_cwd) {
            Ok(p) => p,
            Err(err) => return Some(ToolOutput::err(err)),
        };
        let meta = match std::fs::metadata(&abs) {
            Ok(m) => m,
            Err(_) => {
                return Some(ToolOutput::err(format!(
                    "Error: path does not exist: {raw}"
                )));
            }
        };
        let canon = canonicalize_best_effort(&abs);
        if meta.is_file() {
            let Some(rel) = rel_posix_under(&opts.root, &canon) else {
                return Some(ToolOutput::err(format!(
                    "Error: path '{raw}' is outside workspace root ({}). Pass 'cwd' pointing to the target repository root.",
                    opts.root.display()
                )));
            };
            if rel.is_empty() || !is_dep_graph_source_path(&canon, ast_analyzer) {
                continue;
            }
            // If an explicit focus file is hidden/gitignored (not in catalog), fall back to disk walk.
            if !state.path_to_idx.contains_key(&rel) {
                return None;
            }
            if focus_seen.insert(rel.clone()) {
                if focus_files.len() >= MAX_FOCUS_FILES {
                    focus_truncated = true;
                } else {
                    focus_files.push(rel);
                }
            }
        } else if meta.is_dir() {
            let Some(dir_rel) = rel_posix_under(&opts.root, &canon) else {
                return Some(ToolOutput::err(format!(
                    "Error: directory '{raw}' is outside workspace root ({}). Pass 'cwd' pointing to the target repository root.",
                    opts.root.display()
                )));
            };
            // Gather matching supported files under `dir_rel` from live catalog (sorted by rel_posix).
            let mut dir_matches: Vec<&str> = state
                .files
                .iter()
                .filter_map(|f| {
                    let under = if dir_rel.is_empty() {
                        true
                    } else {
                        f.rel_posix
                            .strip_prefix(&dir_rel)
                            .is_some_and(|rest| rest.starts_with('/'))
                    };
                    (under && is_dep_graph_source_path(&f.abs_path, ast_analyzer))
                        .then_some(f.rel_posix.as_str())
                })
                .collect();
            dir_matches.sort_unstable();
            if dir_matches.len() > MAX_FOCUS_FILES {
                focus_truncated = true;
            }
            for rel in dir_matches {
                if focus_seen.insert(rel.to_string()) {
                    if focus_files.len() >= MAX_FOCUS_FILES {
                        focus_truncated = true;
                        break;
                    }
                    focus_files.push(rel.to_string());
                }
            }
        } else {
            return Some(ToolOutput::err(format!(
                "Error: path is not a regular file or directory: {raw}"
            )));
        }
    }

    if focus_files.is_empty() {
        return Some(ToolOutput::ok(
            "No supported source files found under the provided path(s).",
        ));
    }

    let focus_set: HashSet<String> = focus_files.iter().cloned().collect();
    let cache_ext = repo.dep_graph_extension(CachedRepoDepGraph::new);
    let mut cache = cache_ext.inner.lock();

    // Fast path: if nothing in the repository changed since the last identical query, return
    // the verified rendered output directly (skipping Tarjan SCC and string formatting).
    let render_key = format!(
        "{:?}|{}|{}|{}|{}|{}|{}|{:?}",
        opts.direction,
        opts.depth,
        opts.detect_cycles,
        opts.include_external,
        opts.max_chars,
        opts.max_bytes,
        focus_truncated,
        focus_files,
    );
    if cache.rendered_generation == state.content_generation
        && cache.catalog_generation == state.catalog_generation
        && cache.manifest_generation == state.manifest_generation
        && let Some(cached_out) = cache.rendered_cache.get(&render_key)
    {
        return Some(ToolOutput::ok(cached_out.clone()));
    }
    if cache.rendered_generation != state.content_generation {
        cache.rendered_cache.clear();
        cache.rendered_generation = state.content_generation;
    }

    // Step 2: Rebuild ImportResolver ONLY when catalog or manifests changed.
    let need_resolver_rebuild = cache.resolver.is_none()
        || cache.catalog_generation != state.catalog_generation
        || cache.manifest_generation != state.manifest_generation;
    if need_resolver_rebuild {
        let known_files: HashSet<String> =
            state.files.iter().map(|f| f.rel_posix.clone()).collect();
        cache.resolver = Some(Arc::new(ImportResolver::build(&opts.root, known_files)));
        cache.catalog_generation = state.catalog_generation;
        cache.manifest_generation = state.manifest_generation;
        // Resolution targets may have changed; re-resolve lazily/incrementally from FileAstCache!
        cache.clear_edges();
    }

    // Step 3: Incrementally update ONLY dirty or unextracted files required by `opts.direction`.
    // Strict invariant: NEVER hold `state` or `cache` across `rayon::par_iter()`, preventing
    // global-pool work-stealing self-deadlocks when concurrent requests hit the same repository.
    let snap_content_gen = state.content_generation;
    let snap_catalog_gen = state.catalog_generation;
    let snap_manifest_gen = state.manifest_generation;
    let resolver = Arc::clone(cache.resolver.as_ref()?);
    let mut scan_truncated = false;

    if opts.direction == DepDirection::Deps {
        drop(cache);
        drop(state);

        let max_hops = if opts.detect_cycles {
            usize::MAX
        } else {
            opts.depth
        };
        let mut parsed: HashSet<String> = HashSet::new();
        let mut frontier: Vec<String> = focus_files.clone();
        let mut scanned_files = 0usize;

        let mut sub_forward: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut sub_cycle_forward: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut sub_external: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let empty_reverse: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

        for _ in 0..max_hops {
            if frontier.is_empty() {
                break;
            }
            if Instant::now() >= opts.deadline || scanned_files >= MAX_SCAN_FILES {
                scan_truncated = true;
                break;
            }
            let remaining_cap = MAX_SCAN_FILES.saturating_sub(scanned_files);
            let mut batch_rels: Vec<String> = Vec::new();
            let mut dirty_tasks: Vec<ExtractTask> = Vec::new();

            {
                let state = repo.read_state();
                let cache = cache_ext.inner.lock();
                if state.catalog_generation != snap_catalog_gen
                    || state.manifest_generation != snap_manifest_gen
                    || state.content_generation != snap_content_gen
                    || cache.catalog_generation != snap_catalog_gen
                    || cache.manifest_generation != snap_manifest_gen
                {
                    return None;
                }
                for rel in &frontier {
                    if !parsed.insert(rel.clone()) {
                        continue;
                    }
                    let Some(&idx) = state.path_to_idx.get(rel) else {
                        continue;
                    };
                    let f = &state.files[idx];
                    if !is_dep_graph_source_path(&f.abs_path, ast_analyzer) {
                        continue;
                    }
                    if batch_rels.len() >= remaining_cap {
                        scan_truncated = true;
                        break;
                    }
                    batch_rels.push(rel.clone());
                    let up_to_date = cache
                        .files
                        .get(rel)
                        .is_some_and(|e| e.fingerprint == f.fingerprint);
                    if !up_to_date {
                        dirty_tasks.push(ExtractTask {
                            rel_path: f.rel_posix.clone(),
                            abs_path: f.abs_path.clone(),
                            fingerprint: f.fingerprint,
                            ram_text: f.text.clone(),
                        });
                    }
                }
            }
            if batch_rels.is_empty() {
                break;
            }

            // Parallel extraction runs with ZERO locks held.
            let fresh: Vec<(String, CachedFileEntry)> = if dirty_tasks.is_empty() {
                Vec::new()
            } else if dirty_tasks.len() >= 4 {
                dirty_tasks
                    .par_iter()
                    .map(|t| extract_one_cached(t, ast_analyzer, resolver.as_ref(), engine))
                    .collect()
            } else {
                dirty_tasks
                    .iter()
                    .map(|t| extract_one_cached(t, ast_analyzer, resolver.as_ref(), engine))
                    .collect()
            };

            scanned_files += batch_rels.len();
            let mut next_frontier = Vec::new();
            {
                let mut cache = cache_ext.inner.lock();
                if cache.catalog_generation != snap_catalog_gen
                    || cache.manifest_generation != snap_manifest_gen
                    || cache.synced_content_generation > snap_content_gen
                    || cache.rendered_generation > snap_content_gen
                {
                    return None;
                }
                for (rel, entry) in fresh {
                    cache.insert_file_edges(rel, entry);
                }
                for rel in batch_rels {
                    if let Some(entry) = cache.files.get(&rel) {
                        for dst in &entry.locals {
                            if !parsed.contains(dst) {
                                next_frontier.push(dst.clone());
                            }
                        }
                        if opts.include_external
                            && focus_set.contains(&rel)
                            && !entry.externals.is_empty()
                        {
                            sub_external.insert(rel.clone(), entry.externals.clone());
                        }
                        if opts.detect_cycles && !entry.cycle_locals.is_empty() {
                            sub_cycle_forward.insert(rel.clone(), entry.cycle_locals.clone());
                        }
                        if !entry.locals.is_empty() {
                            sub_forward.insert(rel, entry.locals.clone());
                        }
                    }
                }
            }
            frontier = next_frontier;
        }

        let built = BuiltDependencyGraph {
            forward_edges: sub_forward,
            cycle_forward_edges: sub_cycle_forward,
            reverse_edges: empty_reverse,
            external_edges: sub_external,
            scanned_files,
            scan_truncated,
        };
        let view = built.as_view();
        let cycles = if opts.detect_cycles {
            let relevant_nodes = collect_relevant_nodes(&focus_files, opts.direction, view);
            let deps_within_depth =
                collect_deps_within_depth(&focus_files, opts.direction, opts.depth, view);
            detect_graph_cycles(
                view.cycle_forward_edges,
                &focus_set,
                &relevant_nodes,
                &deps_within_depth,
            )
        } else {
            Vec::new()
        };
        let output = format_dep_graph_output(
            opts,
            &focus_files,
            focus_truncated,
            scan_truncated,
            view,
            &cycles,
        );
        if !scan_truncated {
            let mut cache = cache_ext.inner.lock();
            if cache.rendered_generation == snap_content_gen
                && cache.catalog_generation == snap_catalog_gen
                && cache.manifest_generation == snap_manifest_gen
            {
                if cache.rendered_cache.len() >= MAX_RENDERED_GRAPH_CACHE {
                    cache.rendered_cache.clear();
                }
                cache.rendered_cache.insert(render_key, output.clone());
            }
        }
        return Some(ToolOutput::ok(output));
    }

    // Direction::Rdeps | Direction::Both — keep whole-repo graph incrementally synced!
    let need_full_sync =
        !cache.full_graph_built || cache.synced_content_generation != snap_content_gen;
    let mut pending_sync: Option<(Vec<ExtractTask>, usize, bool)> = None;
    if need_full_sync {
        let mut dirty_tasks: Vec<ExtractTask> = Vec::new();
        let mut supported_count = 0usize;
        let mut supported_truncated = false;

        for f in &state.files {
            if !is_dep_graph_source_path(&f.abs_path, ast_analyzer) {
                continue;
            }
            if supported_count >= MAX_SCAN_FILES {
                supported_truncated = true;
                break;
            }
            supported_count += 1;
            let up_to_date = cache
                .files
                .get(&f.rel_posix)
                .is_some_and(|e| e.fingerprint == f.fingerprint);
            if !up_to_date {
                dirty_tasks.push(ExtractTask {
                    rel_path: f.rel_posix.clone(),
                    abs_path: f.abs_path.clone(),
                    fingerprint: f.fingerprint,
                    ram_text: f.text.clone(),
                });
            }
        }
        pending_sync = Some((dirty_tasks, supported_count, supported_truncated));
    }
    // Release `state` before parallel extraction or graph formatting.
    drop(state);

    let mut cache = if let Some((dirty_tasks, supported_count, supported_truncated)) = pending_sync
    {
        if !dirty_tasks.is_empty() {
            // Release `cache` BEFORE `par_iter()` so concurrent requests cannot self-deadlock.
            drop(cache);
            let fresh: Vec<(String, CachedFileEntry)> = if dirty_tasks.len() >= 4 {
                dirty_tasks
                    .par_iter()
                    .map(|t| extract_one_cached(t, ast_analyzer, resolver.as_ref(), engine))
                    .collect()
            } else {
                dirty_tasks
                    .iter()
                    .map(|t| extract_one_cached(t, ast_analyzer, resolver.as_ref(), engine))
                    .collect()
            };
            let mut reacquired = cache_ext.inner.lock();
            if reacquired.catalog_generation != snap_catalog_gen
                || reacquired.manifest_generation != snap_manifest_gen
                || reacquired.synced_content_generation > snap_content_gen
                || reacquired.rendered_generation > snap_content_gen
            {
                return None;
            }
            for (rel, entry) in fresh {
                reacquired.insert_file_edges(rel, entry);
            }
            reacquired.full_graph_built = true;
            reacquired.synced_content_generation = snap_content_gen;
            reacquired.supported_count = supported_count;
            reacquired.supported_truncated = supported_truncated;
            reacquired
        } else {
            cache.full_graph_built = true;
            cache.synced_content_generation = snap_content_gen;
            cache.supported_count = supported_count;
            cache.supported_truncated = supported_truncated;
            cache
        }
    } else {
        cache
    };
    scan_truncated |= cache.supported_truncated;

    // Zero-clone borrow straight out of `CachedDepGraphState` (pure single-threaded graph ops).
    let view = DepGraphView {
        forward_edges: &cache.forward_edges,
        cycle_forward_edges: &cache.cycle_forward_edges,
        reverse_edges: &cache.reverse_edges,
        external_edges: &cache.external_edges,
        scanned_files: cache.supported_count,
    };

    let cycles = if opts.detect_cycles {
        let relevant_nodes = collect_relevant_nodes(&focus_files, opts.direction, view);
        let deps_within_depth =
            collect_deps_within_depth(&focus_files, opts.direction, opts.depth, view);
        detect_graph_cycles(
            view.cycle_forward_edges,
            &focus_set,
            &relevant_nodes,
            &deps_within_depth,
        )
    } else {
        Vec::new()
    };

    let output = format_dep_graph_output(
        opts,
        &focus_files,
        focus_truncated,
        scan_truncated,
        view,
        &cycles,
    );
    if !scan_truncated && cache.rendered_generation == snap_content_gen {
        if cache.rendered_cache.len() >= MAX_RENDERED_GRAPH_CACHE {
            cache.rendered_cache.clear();
        }
        cache.rendered_cache.insert(render_key, output.clone());
    }
    Some(ToolOutput::ok(output))
}

#[cfg(test)]
mod tests {
    use super::*;
    use agyrs_core::{ImportedModule, OutlineSymbol};
    use std::fs;
    use std::path::Path;
    use std::time::Duration;

    struct DummyImportAnalyzer;

    impl AstAnalyzer for DummyImportAnalyzer {
        fn is_supported_path(&self, path: &Path) -> bool {
            path.extension().and_then(|e| e.to_str()) == Some("ts")
        }
        fn extract_symbols(&self, _path: &Path, _lines: &[&str]) -> Vec<OutlineSymbol> {
            Vec::new()
        }
        fn extract_imports(&self, _path: &Path, source: &str) -> Vec<ImportedModule> {
            source
                .lines()
                .enumerate()
                .filter_map(|(i, line)| {
                    let rest = line.strip_prefix("import '")?.strip_suffix("';")?;
                    Some(ImportedModule {
                        specifier: rest.to_string(),
                        line: i + 1,
                        end_line: i + 1,
                        kind: "import".to_string(),
                        is_reexport: false,
                    })
                })
                .collect()
        }
    }

    #[test]
    fn concurrent_dep_graph_cached_on_global_rayon_pool_never_deadlocks() {
        let root = std::env::temp_dir().join(format!(
            "agy-depgraph-rayon-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&root).unwrap();
        for i in 0..12 {
            let next = (i + 1) % 12;
            fs::write(
                root.join(format!("m{i}.ts")),
                format!("import './m{next}';\nexport const v{i} = {i};\n"),
            )
            .unwrap();
        }
        let canon_root = canonicalize_best_effort(&root);
        let engine = WorkspaceEngine::new_default();
        let analyzer = DummyImportAnalyzer;

        // Hammer the same RepoHandle concurrently from inside the global Rayon pool
        // with mixed `Deps` and `Both` requests to verify zero lock/work-stealing deadlock.
        let results: Vec<ToolOutput> = (0..12)
            .into_par_iter()
            .map(|i| {
                let opts = DepGraphOpts {
                    root: canon_root.clone(),
                    input_cwd: canon_root.clone(),
                    raw_paths: vec![format!("m{}.ts", i % 4)],
                    direction: if i % 2 == 0 {
                        DepDirection::Deps
                    } else {
                        DepDirection::Both
                    },
                    depth: 2,
                    detect_cycles: true,
                    include_external: false,
                    max_chars: 9000,
                    max_bytes: 9800,
                    deadline: Instant::now() + Duration::from_secs(10),
                };
                try_execute_dep_graph_cached(&opts, &analyzer, &engine)
                    .expect("cached dep_graph should succeed")
            })
            .collect();

        assert_eq!(results.len(), 12);
        for out in results {
            assert!(!out.is_error, "unexpected error: {}", out.text);
            assert!(out.text.contains("Focus Nodes"));
        }
        let _ = fs::remove_dir_all(&root);
    }

    struct StagedImportAnalyzer {
        pause_on_marker: String,
        paused_once: std::sync::atomic::AtomicBool,
        entered_tx: Mutex<Option<std::sync::mpsc::Sender<()>>>,
        resume_rx: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    }

    impl StagedImportAnalyzer {
        fn new(
            pause_on_marker: &str,
            entered_tx: std::sync::mpsc::Sender<()>,
            resume_rx: std::sync::mpsc::Receiver<()>,
        ) -> Self {
            Self {
                pause_on_marker: pause_on_marker.to_string(),
                paused_once: std::sync::atomic::AtomicBool::new(false),
                entered_tx: Mutex::new(Some(entered_tx)),
                resume_rx: Mutex::new(Some(resume_rx)),
            }
        }
    }

    impl AstAnalyzer for StagedImportAnalyzer {
        fn is_supported_path(&self, path: &Path) -> bool {
            path.extension().and_then(|e| e.to_str()) == Some("ts")
        }
        fn extract_symbols(&self, _path: &Path, _lines: &[&str]) -> Vec<OutlineSymbol> {
            Vec::new()
        }
        fn extract_imports(&self, _path: &Path, source: &str) -> Vec<ImportedModule> {
            if source.contains(&self.pause_on_marker)
                && !self
                    .paused_once
                    .swap(true, std::sync::atomic::Ordering::SeqCst)
            {
                if let Some(tx) = self.entered_tx.lock().take() {
                    let _ = tx.send(());
                }
                if let Some(rx) = self.resume_rx.lock().take() {
                    let _ = rx.recv_timeout(Duration::from_secs(5));
                }
            }
            DummyImportAnalyzer.extract_imports(_path, source)
        }
    }

    fn make_dep_opts(canon_root: &Path, raw_path: &str, direction: DepDirection) -> DepGraphOpts {
        DepGraphOpts {
            root: canon_root.to_path_buf(),
            input_cwd: canon_root.to_path_buf(),
            raw_paths: vec![raw_path.to_string()],
            direction,
            depth: 2,
            detect_cycles: true,
            include_external: false,
            max_chars: 9000,
            max_bytes: 9800,
            deadline: Instant::now() + Duration::from_secs(10),
        }
    }

    fn make_staged_fixture(tag: &str) -> (PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "agy-depgraph-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("a.ts"), "import './b';\n").unwrap();
        fs::write(root.join("b.ts"), "export const b = 1;\n").unwrap();
        fs::write(root.join("c.ts"), "export const c = 2;\n").unwrap();
        let canon = canonicalize_best_effort(&root);
        (root, canon)
    }

    #[test]
    fn both_and_rdeps_stale_writeback_aborts_when_content_or_rendered_generation_advances() {
        // Case 1 (`Both`): newer `Both` commits `c.ts` and bumps `synced_content_generation`.
        let (root_both, canon_both) = make_staged_fixture("stale-both");
        let engine_both = Arc::new(WorkspaceEngine::new_default());
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (resume_tx, resume_rx) = std::sync::mpsc::channel();
        let analyzer_both = Arc::new(StagedImportAnalyzer::new("./b", entered_tx, resume_rx));

        let stale_both = {
            let (root, engine, analyzer) = (
                canon_both.clone(),
                Arc::clone(&engine_both),
                Arc::clone(&analyzer_both),
            );
            std::thread::spawn(move || {
                try_execute_dep_graph_cached(
                    &make_dep_opts(&root, "a.ts", DepDirection::Both),
                    analyzer.as_ref(),
                    engine.as_ref(),
                )
            })
        };
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("stale Both should pause during extraction");

        fs::write(root_both.join("a.ts"), "import './c';\n// gen-2\n").unwrap();
        let fresh = try_execute_dep_graph_cached(
            &make_dep_opts(&canon_both, "a.ts", DepDirection::Both),
            analyzer_both.as_ref(),
            engine_both.as_ref(),
        )
        .expect("fresh Both should populate cache");
        assert!(
            !fresh.is_error && fresh.text.contains("c.ts") && !fresh.text.contains("b.ts"),
            "{}",
            fresh.text
        );

        let repo_both = engine_both.get_or_create_repo(&canon_both);
        let expected_gen = repo_both.read_state().content_generation;
        let cache_ext_both = repo_both.dep_graph_extension(CachedRepoDepGraph::new);
        assert_eq!(
            cache_ext_both.inner.lock().synced_content_generation,
            expected_gen
        );

        resume_tx.send(()).expect("resume stale Both");
        assert!(
            stale_both.join().expect("join stale Both").is_none(),
            "stale Both must abort when synced_content_generation advanced"
        );
        {
            let st = cache_ext_both.inner.lock();
            assert_eq!(st.synced_content_generation, expected_gen);
            assert!(
                st.forward_edges
                    .get("a.ts")
                    .is_some_and(|s| s.contains("c.ts") && !s.contains("b.ts"))
            );
            assert!(
                st.reverse_edges
                    .get("c.ts")
                    .is_some_and(|r| r.contains("a.ts"))
            );
            assert!(!st.reverse_edges.contains_key("b.ts"));
        }
        let _ = fs::remove_dir_all(&root_both);

        // Case 2 (`Rdeps`): newer `Deps` advances `rendered_generation` while `synced_content_generation == 0`.
        let (root_rdeps, canon_rdeps) = make_staged_fixture("stale-rdeps");
        let engine_rdeps = Arc::new(WorkspaceEngine::new_default());
        let (entered_tx2, entered_rx2) = std::sync::mpsc::channel();
        let (resume_tx2, resume_rx2) = std::sync::mpsc::channel();
        let analyzer_rdeps = Arc::new(StagedImportAnalyzer::new("./b", entered_tx2, resume_rx2));

        let stale_rdeps = {
            let (root, engine, analyzer) = (
                canon_rdeps.clone(),
                Arc::clone(&engine_rdeps),
                Arc::clone(&analyzer_rdeps),
            );
            std::thread::spawn(move || {
                try_execute_dep_graph_cached(
                    &make_dep_opts(&root, "b.ts", DepDirection::Rdeps),
                    analyzer.as_ref(),
                    engine.as_ref(),
                )
            })
        };
        entered_rx2
            .recv_timeout(Duration::from_secs(5))
            .expect("stale Rdeps should pause during extraction");

        fs::write(root_rdeps.join("a.ts"), "import './c';\n// gen-2 deps\n").unwrap();
        let fresh_deps = try_execute_dep_graph_cached(
            &make_dep_opts(&canon_rdeps, "a.ts", DepDirection::Deps),
            analyzer_rdeps.as_ref(),
            engine_rdeps.as_ref(),
        )
        .expect("fresh Deps should advance rendered_generation");
        assert!(
            !fresh_deps.is_error && fresh_deps.text.contains("c.ts"),
            "{}",
            fresh_deps.text
        );

        let repo_rdeps = engine_rdeps.get_or_create_repo(&canon_rdeps);
        let expected_rendered = repo_rdeps.read_state().content_generation;
        let cache_ext_rdeps = repo_rdeps.dep_graph_extension(CachedRepoDepGraph::new);
        {
            let st = cache_ext_rdeps.inner.lock();
            assert_eq!(st.rendered_generation, expected_rendered);
            assert_eq!(st.synced_content_generation, 0);
        }

        resume_tx2.send(()).expect("resume stale Rdeps");
        assert!(
            stale_rdeps.join().expect("join stale Rdeps").is_none(),
            "stale Rdeps must abort when rendered_generation advanced"
        );
        {
            let st = cache_ext_rdeps.inner.lock();
            assert!(!st.full_graph_built);
            assert_eq!(st.synced_content_generation, 0);
            assert!(
                st.forward_edges
                    .get("a.ts")
                    .is_some_and(|s| s.contains("c.ts") && !s.contains("b.ts"))
            );
        }
        let _ = fs::remove_dir_all(&root_rdeps);
    }
}
