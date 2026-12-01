# Spec: Workspace Engine & L0 Core Primitives (`agy-core`)

> Status: Active Baseline (v0.4.0)
> Domain: `crates/agy-core/src/workspace/`, `crates/agy-core/src/{limits,paths,encoding,git,budget,lib}.rs`

## 1. Problem Statement

Cold disk walks, repeated file decoding, and full-repo AST reparsing dominate latency in large repositories (100k+ LOC). At the same time, every upper-layer tool depends on shared path safety, UTF-8 byte budgeting, read-only Git hardening, and cross-platform Windows lock safety. Without a single coherent L0 contract, performance optimizations risk stale reads, deadlocks, Windows `EBUSY` handle leaks, or inconsistent path handling across tools.

## 2. Success Metrics

- **Warm-path latency**: Persistent MCP reads against a clean watched repo incur zero filesystem syscalls on state check; write-through edit notifications invalidate affected files synchronously without waiting for OS watcher debounce.
- **Bounded memory**: Total engine memory stays capped at `256 MiB` (`DEFAULT_MAX_ENGINE_BYTES`), reserving up to `64 MiB` (`AST_CACHE_BUDGET_BYTES`, `(total / 4).min(64 MiB)`) for `FileAstCache` and the remainder (`>= 8 MiB`) for repository content/indexes; verified `diff_impact` cache is capped at `32` LRU entries (`MAX_DIFF_CACHE_ENTRIES`).
- **Response ceiling**: Every tool response across the workspace respects `inline_max_bytes` (default `9_800 B`, clamped `1_024..=65_536 B` via `AGY_FAST_MAX_INLINE_BYTES`), slicing strictly on valid UTF-8 char boundaries.
- **Exact parity**: Indexed RAM searches and cached AST bundles produce results semantically identical (zero false negatives) to cold disk scans.

## 3. User Stories

- As a persistent MCP server handling bursty multi-tool requests (`batch_search`, `quick_outline`, `diff_impact`, `dep_graph`), I want a live in-memory repo index and AST cache that stays consistent across both in-process `apply_edits` and external editor/git writes.
- As a one-shot CLI invocation (`agy-fast search|outline|apply|diff-impact|dep-graph|snapshot`), I want zero watcher startup overhead while reusing the exact same L0 path, encoding, budget, and git-hardening rules.
- As a Windows developer or test runner creating and deleting temporary repositories, I want zero lingering OS directory handles that cause `EBUSY` on cleanup.

## 4. Acceptance Criteria (Spec-Anchored)

- **Watch-before-scan & zero-syscall clean check**: Non-temp repositories start OS file watching before the initial catalog scan so mid-scan writes are never lost; clean watched repos return without disk stat calls.
  - Anchor: `S1`, `agy-core::workspace::mod::tests::incremental_dirty_paths_with_unknown_new_file_preserves_generations`
- **Ephemeral `temp_dir` Windows handle safety**: Paths under `std::env::temp_dir()` skip OS directory watchers (`ephemeral_temp = true`) and sync via parallel `(len, mtime_ns)` stat-diff so `fs.rmSync` never hits `EBUSY`.
  - Anchor: `S1`–`S10` (all temp-dir black-box scenarios on Windows)
- **Synchronous write-through invalidation**: `WorkspaceEngine::notify_paths_mutated` synchronously invalidates `FileAstCache` entries and marks matching `RepoHandle`s dirty (promoting to `full_rescan` when dirty paths exceed `256`), including deletions and manifest/tsconfig changes.
  - Anchor: `agy-core::workspace::mod::tests::workspace_engine_tracks_incremental_write_through_and_deletions`, `tsconfig_extended_manifest_and_dir_dirty_events_invalidate_cleanly`
- **Deadlock-free concurrent sync**: Sync work runs on an isolated pool so concurrent `sync_if_needed` calls invoked from inside the global Rayon pool never self-deadlock.
  - Anchor: `agy-core::workspace::mod::tests::concurrent_sync_if_needed_inside_global_rayon_pool_never_deadlocks`
- **Sound trigram pruning**: 16-shard `TrigramIndex` prunes literal, case-insensitive, and regex queries (including quantifiers, alternations, multi-char escapes, and nested POSIX classes) with zero false negatives, and stays consistent across incremental upsert/remove.
  - Anchor: `agy-core::workspace::trigram::tests::literal_and_case_insensitive_queries_prune_accurately`, `regex_soundness_handles_quantifiers_and_alternation`, `incremental_upsert_and_remove_keep_postings_consistent`, `regex_multi_char_escapes_and_nested_posix_classes_never_false_negative`
- **Graceful memory cap degradation**: When repository content exceeds budget (`content_partial = true`), trigram indexing disables cleanly and warm syncs do not repeatedly re-trigger full content population; diff cache enforces LRU cap.
  - Anchor: `agy-core::workspace::mod::tests::partial_content_cap_does_not_retrigger_populate_on_warm_sync`, `diff_cache_enforces_lru_cap`
- **Shared path, limit & read-only git hardening**:
  - Windows Git Bash MSYS `/<drive>/...` paths normalize to `<DRIVE>:\...` while preserving POSIX `/foo/bar` and UNC `//server/share` paths; cross-cwd absolute paths infer common existing roots safely.
  - Read-only Git execution injects `--no-ext-diff` on diff-family subcommands (`diff`, `show`, `log`, `diff-tree`, `stash show`) without empty `diff.external=`, blocks `--ext-diff`, and clamps inline limits cleanly.
  - Anchor: `agy-core::limits::tests::clamps_inline_limits`, `S10` (`#10`, `#14`, `#17`)

## 5. Non-Goals

- **No watcher in CLI mode**: One-shot CLI subcommands MUST leave `ToolRuntimeConfig::workspace_engine = None` and MUST NOT spawn background file watchers or daemon processes.
- **No disk persistence of caches**: In-memory repo catalogs, trigrams, and AST caches are ephemeral process state; do not write `.agy-fast` cache files into user repositories.
- **No Tree-sitter or upper-layer tool coupling in L0**: `agy-core` never parses source code directly and never embeds tool schemas, tool names, or usage examples.

## 6. Constraints

- **Hard operational bounds**: `MAX_INDEXED_FILE_BYTES = 5 MiB`, `MAX_INDEXED_FILES = 50_000`, `DIRTY_PATH_PROMOTE_THRESHOLD = 256`, `MAX_WALK_DEPTH = 32`, `POSTING_SHARDS = 16`, `DEFAULT_INLINE_MAX_BYTES = 9_800`, `MIN_VERIFY_MAX_CHARS = 300`, `DEFAULT_VERIFY_MAX_CHARS = 4_000`, `DEFAULT_SEARCH_MIN_MAX_CHARS = 500`, `DEFAULT_OUTLINE_MIN_MAX_CHARS = 1_000`, `DEFAULT_ANALYZE_MIN_MAX_CHARS = 1_000`.
- **Single-open bounded file read**: `read_text_file_bounded` verifies file type and size from the opened handle rather than issuing a separate pre-open `stat` round-trip.
- **Dependency hygiene**: Zero Tree-sitter dependencies, `unsafe_code = "forbid"`, zero production `#[allow(...)]`.
