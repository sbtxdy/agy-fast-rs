# Changelog

All notable changes to `agyrs` will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Changed
- **Core Workspace & Git Guard Hot Paths (`agyrs-core`, `agyrs-snapshot`)**: Sharded `FileAstCache` across 16 buckets with lexical-first zero-syscall warm lookups; switched `TrigramIndex` to two-phase `FxHash` (`TrigramDedupTable`) extraction with $O(1)$ incremental byte accounting and `batch_update_files`; moved incremental dirty-path stat/read/trigram computation outside `state.write()` locks; added zero-alloc ASCII extension `detect_file_lang`, open-handle + 2s safety-window `.git/config` cache, and parallelized snapshot git/tree probes.
- **Search, Outline & Analysis Pipelines (`agyrs-search`, `agyrs-outline`, `agyrs-analyze`)**: Added pre-sorted lexicographic/special-skip indices, lazy batch materialization for `<3B`/`All` scans, zero-alloc `probe_files_only` and `AstBatchFilter` primary-span fast path, plus shared cold `BatchWalkCache`; reused `WorkspaceEngine` file tables for `quick_outline` directory views and `source_may_have_imports` prefiltering; enabled incremental `Arc<Vec<ImportedModule>>` & `with_updated_known_files` updates in `dep_graph` and cached `ImportResolver` + constructor trigram pruning in `diff_impact`.
- **Atomic Edits, Verify & IPC Startup (`agyrs-edits`, `agyrs-verify`, `agyrs-mcp`, `agyrs-app`)**: Parallelized `apply_edits` validation/planning (`>= 4` files), Phase 2 CAS checks (with a 2s aged-file `len`/`mtime` fast window), and `sig_impact` (reusing warm `FileAstCache` pre-edit symbols); replaced multi-megabyte line vector materialization in `agyrs-verify` with single-pass `terminal_norm` + `StreamGreenFolder` + 3-byte ASCII prefiltering; added lazy Windows `ExecutionService` construction on CLI paths, synchronous IPC warmed-root syncing, and dual `2025`/`2026-07-28` `tools/list` pre-caching in `UnifiedSession`.
- **Windows Shell Execution & Streaming Logs (`agyrs-shell`)**: Added a direct `try { ... } finally { ... }` fast path (`can_use_direct_pwsh_wrapper`) for safe `pwsh` commands without `stdin` (preserving full AST fallback for declarations/control-flow/complex syntax); added `NotFound` TTL negative caching and `coalesce_in_flight` single-flight probe deduplication; split `OutputChannel` `spill` vs `inner` mutexes, added C1 CSI/OSC introducer byte detection, 1 MiB line-aligned block ANSI stripping, and `TailSelectionSnapshot` budget re-rendering.

### Fixed
- **Review & Concurrency Hardening (`agyrs-analyze`, `agyrs-core`, `agyrs-edits`, `agyrs-mcp`, `agyrs-shell`)**: Guarded `dep_graph` incremental cache rebuilds against stale generations, preserved warm `ast_cache` across passing `verify` runs while evicting on rollback, tightened `pwsh` direct-wrapper control-flow/quote guards and `has_ansi_start_bytes` boundary checks, and enforced IPC explicit-`cwd` root safety boundaries.

## [2.0.0] - 2026-12-03

Major Windows architectural consolidation merging the code engine and native shell & diagnostics engine into a single `agyrs.exe` binary and unified `mcpServers.agyrs` MCP service, plus cross-engine verification/lock sharing, dual-fingerprint install verification, dynamic screen budgets, and multi-round audit hardening.

### Changed (Breaking)
- **Unified Windows Single-Binary & Single MCP Host (`agyrs-app`, `agyrs-win32`, `plugin/`, `scripts/`)**: Consolidated the Windows code and shell binaries (`agyrs.exe` + `agyrs-shell.exe`) and dual MCP registrations (`mcpServers.code` + `mcpServers.shell`) into a single `agyrs.exe` serving `mcpServers.agyrs` (Antigravity namespace `agyrs_agyrs`, default 12 tools with 3 eager: `batch_search`, `apply_edits`, `exec`). Extracted all Win32 FFI into standalone `crates/agyrs-win32`, decoupled `agyrs-mcp` from Windows crates, and unified inline `apply_edits` verification/log paging and CAS file-lock attribution onto the shared session `ExecutionService`. `scripts/sync-plugin.ps1` automatically migrates legacy `code`/`shell` installs, removes old `agyrs-shell.exe` (with startup best-effort cleanup of unlocked `*.old.*` residuals), preserves `-SkipShell` code-only installs with dedicated `plugin/rules/AGENTS.windows-code.md`, and keeps Linux/macOS portable source builds (`agyrs-code` / `mcpServers.code`).
- **Flattened `apply_edits` Verify Schema & Dynamic Compact Screen Budgets (`agyrs-edits`, `agyrs-mcp`, `agyrs-shell`, `plugin/`)**: Flattened `apply_edits` `verify` + `verifyCwd` schema (zero `oneOf`/`anyOf`/`$ref`, keeping legacy object compatibility); expanded compact text-only screen fitting from fixed 4 KiB to dynamic `1,024..=9,800 B` (defaulting unified Windows plugin templates to `AGYRS_SHELL_DEFAULT_PREVIEW_BYTES=9216`, all 5 budget env vars, and `--ipc` enabled while emitting non-destructive `NOTICE` hints on existing user configs); and expanded inline MCP schema budgets with richer per-field guidance (including `verify_compact` mutual-exclusion hints).

### Added
- **Cross-Engine Ergonomics & Verification Improvements (`agyrs-edits`, `agyrs-outline`, `agyrs-verify`, `agyrs-shell`, `agyrs-app`)**: Added flat single-hunk shorthand `{path, target, replacement}` and post-edit `[api-impact: ...]` exported-signature hints in `apply_edits`; exact multi-symbol `symbols[]` (`-s`/`--symbol`) filtering in `quick_outline`; workspace-bounded first-error source context snippets in `agyrs-verify`; `options.verify_compact` build/test compaction in MCP `exec`/`exec_batch` and unified CLI `agyrs exec --verify-compact` via inverted-dependency injection (plus CLI `--tail-bytes`/`--stdout-encoding`/`--stderr-encoding`); and pure `ready.abort_on_error` early-abort waits in `job_start`/`job_wait`.
- **Build Provenance, Dual-Fingerprint Verification & Reachable Exit Routing (`agyrs-mcp`, `agyrs-shell`, `scripts/`)**: Embedded compile-time build provenance (`--build-info`), added `.install-manifest.json` dual-layer fingerprints with standalone `scripts/verify-install.mjs` reconciliation and source-drift checks, aligned failure hints and MCP instructions to reachable exits, and added hygiene doc-drift and crate-qualified spec-anchor guards.

### Fixed
- **Workspace, IPC, Analysis & Packaging Audit Hardening (`agyrs-core`, `agyrs-outline`, `agyrs-analyze`, `agyrs-edits`, `agyrs-mcp`, `agyrs-shell`, `agyrs-win32`, `agyrs-app`, `scripts/`)**:
  - Synced active tracked `WorkspaceEngine` roots into `--ipc` session discovery so default plugin configs hit warm in-memory indexes; fixed `apply_edits` omitting `verifyCwd` with absolute paths; lifted CLI `--json-stdin`/`--json-file` `maxChars` ceilings across `search`/`outline`/`diff-impact`/`dep-graph`; clarified `agyrs search -t git` option ordering; and guarded cold `dep_graph` directory scans with deterministic full-sort truncation plus stale-generation writeback checks.
  - Preserved `AGYRS_SHELL_REQUIRE_CWD` fallback under MCP `2026-07-28` without `roots/list`, scoped `UnifiedSession` prompts/resources to the active `--profile`, upgraded Win32 `graceful_stop` immediately when no console process received `CTRL_BREAK_EVENT`, refreshed Windows registry PATH (`5s` TTL, Safe Rust) with `PYTHONUTF8=1`, fixed `install-plugin.sh` `TARGET_INSTALL_MANIFEST` handling, hardened `apply_edits` rollback & integer `maxVerifyChars` validation, and fixed macOS Unix IPC socket path length and Windows 8.3 temp-path test stability.

## [1.1.0] - 2026-12-02

MCP `2026-07-28` dual-era protocol, security hardening, CLI/resources/IPC extensibility, and `-53%` always-loaded plugin context slimming release.

### Added
- **MCP `2026-07-28` Dual-Era Protocol, 4-Hint `ToolAnnotations`, `--read-only` & `--workspace` (`agyrs-mcp`, `agyrs-shell`)**: Added `server/discover`, stateless per-request `_meta["io.modelcontextprotocol/protocolVersion"]` handling (`-32022` on unsupported versions), response cache metadata (`resultType`/`ttlMs`/`cacheScope`), full 4-hint `ToolAnnotations` across all 16 tools, `--read-only` server filtering, and `--workspace <DIR>` static workspace pinning without server-initiated `roots/list`.
- **CLI Schema Introspection, MCP Resources & Opt-in Session IPC Bridge (`agyrs-mcp`, `agyrs-shell`)**: Added zero-Tokio `agyrs schema` / `agyrs-shell schema` single-source JSON schema commands; read-only MCP `resources` protocol (`skill://` with SHA-256 metadata, dynamic `agyrs://snapshot`, and bounded `agyrs-shell://logs/{id}` templates); and opt-in local hot-index IPC reuse (`agyrs mcp --ipc` / `AGYRS_SESSION_IPC=1`) over Safe Rust Named Pipe / Unix Domain Socket with 128-bit constant-time auth and `<= 50 ms` local fallback.
- **Actionable Empty-Result Hints (`agyrs-search`)**: Emits targeted recovery hints when `batch_search` returns zero matches.

### Security
- **Repository `.git/config` & Git LFS Sink Neutralization (`agyrs-core`, `agyrs-search`, `agyrs-analyze`, `agyrs-snapshot`)**: Added zero-subprocess static scanning of `.git/config` (including worktree `commondir`/`config.worktree`, bare repos, and bounded `[include]`) paired with `GIT_CONFIG_COUNT` overrides to neutralize arbitrary execution sinks (`diff.*.textconv`, `filter.*.smudge/clean/process`, `merge.*.driver`, `lfs.extension.*`, etc.) in untrusted repositories.
- **Read-Only Directory Boundaries & Lock-Held TOCTOU Re-Verification (`agyrs-edits`, `agyrs-mcp`)**: Added repeatable `--read-only-dir <DIR>` / `AGYRS_READ_ONLY_DIRS` write restrictions and lock-held pre-commit path re-verification to block plan-to-commit symlink swap escapes.

### Changed
- **Plugin Context Slimming & Diagnostics-to-CLI Default Routing (`plugin/`, `scripts/`, `skills/`)**: Demoted `quick_outline`, `exec_batch`, and `log_read` to lazy in default plugin configs; moved the 4 stateless `agyrs-shell` diagnostics (`doctor`, `wsl_doctor`, `port_listeners`, `file_locks`) off the default MCP tool surface onto native CLI + `agyrs-shell` skill (still opt-in via `-ShellTools`); tightened `AGENTS.windows.md` (`6,698 B -> 3,127 B`) and `AGENTS.unix.md` (`5,696 B -> 2,587 B`), cutting always-loaded Windows plugin context from `18,723 B` to `8,772 B` (`-53.1%`) with zero backend capability removal.

### Fixed
- **Release Workflow Shellcheck Hygiene (`.github/workflows/release.yml`)**: Passed `--` before archive globs in `sha256sum` to satisfy `actionlint`/`shellcheck` (`SC2035`).

## [1.0.0] - 2026-12-02

Unified `agyrs` dual-engine release merging the cross-platform code accelerator and the native Windows shell & diagnostics engine into one Cargo workspace and SDD hierarchy.

### Changed (Breaking)
- **Unified Brand & Workspace Rename (`agy-fast` -> `agyrs`)**: Renamed all 8 code-engine crates (`crates/agyrs-*`), primary binary (`agyrs`), plugin ID (`agyrs`), MCP servers (`mcpServers.code` + Windows `mcpServers.shell`), snapshot banner (`[agyrs startup snapshot]`), lock directory (`agyrs-locks`), environment variables (`AGYRS_MAX_INLINE_BYTES`, `AGYRS_ALLOW_OUTSIDE_CWD`, `AGYRS_SHELL_*`), and skills (`agyrs-recon`, `agyrs-atomic-refactor`, `agyrs-cli`, `agyrs-shell`).
- **Consolidated Plugin Rules Layout**: Moved user-installable routing rules into `plugin/rules/AGENTS.unix.md` and `plugin/rules/AGENTS.windows.md` (removing top-level `rules/AGENTS.md` and `plugin/AGENTS.gitbash.md` so root `AGENTS.md` is unambiguously the repository SDD guide).

### Added
- **First-Class Windows Shell & Diagnostics Crate (`crates/agyrs-shell`)**: Merged the native Rust Windows shell engine (Git Bash / PowerShell 7 / Python / WSL 2, `exec`, `exec_batch`, `log_read`, `job_*`, `doctor`, `wsl_doctor`, `port_listeners`, `file_locks`, 7-tier DAG architecture guard, 11-tool contract snapshot, and 15-case black-box suite `tests/shell-blackbox/run.mjs`) with clean `#[cfg(windows)]` cross-platform isolation so Linux/macOS CI builds remain zero-extra-dependency.
- **Unified SDD Hierarchy & Engineering Guide**: Reorganized module specifications into `specs/code/` (6 specs), `specs/shell/` (6 specs), `specs/plugin-packaging.md`, and `specs/changes/`, retired stale `docs/archive/` handoffs, and updated root `AGENTS.md` and `SECURITY.md`.
- **Native Dual-Binary Windows Plugin Sync (`scripts/sync-plugin.ps1`)**: Compiles, lock-safe hot-swaps, renders, and smoke-tests both `agyrs.exe` and `agyrs-shell.exe` out of the box (with `-SkipShell` opt-out for code-only installs).

### Fixed
- **Deterministic `package.json` Script Sorting (`agyrs-snapshot`)**: Explicitly sorted parsed `scripts` keys in `manifest_parsers.rs` so snapshot summaries stay deterministic when workspace-unified `serde_json/preserve_order` is active.

## [0.4.1] - 2026-12-02

Stability, monorepo, multi-language outline, MCP/CLI ergonomics, and plugin sync release.

### Added
- **Default Lockfile Filtering (`agy-search`)**: `text`/`regex` directory scans skip common lockfiles (`is_lockfile_path`) by default when `!includeIgnored` across cold, fused, and indexed paths, while preserving explicit lockfile `glob`/`path`, `includeIgnored: true`, and `type: "glob"` lookups.
- **Re-export Outlines & Vue/Svelte AST Support (`agy-outline`)**: Added `[reexport]` extraction for TS/JS barrel re-exports (`export { ... } from`, `export type { ... } from`, `export * [as ns] from`) and Rust `pub use`; added Vue/Svelte `<script>` `check_syntax` with accurate line/column offsets and `<template>`/`<style>` comment noise spans.
- **Release Auto-Detection & Custom Rule Protection (`scripts/`)**: `sync-plugin.ps1` and `install-plugin.sh` auto-detect prebuilt sibling binaries when `Cargo.toml` is absent, preserve customized `rules/` files via `.rules-sha256` unless `-ForceRules`/`--force-rules` is passed, and normalize relative `--plugin-dir` / `-PluginDir` paths.
- **Object-Form `verify` MCP Schema & CLI `--verify-cwd` (`agy-mcp`, `agy-edits`)**: Exposed `{ command, cwd?, timeoutSec? }` in `apply_edits` MCP schema (locked in `contract_tests` against `VERIFY_SPEC_KEYS`) and added `--verify-cwd <DIR>` to `agy-fast apply`.

### Fixed
- **Workspace Engine Concurrency, Memory Cap & Hot Refresh (`agy-core`)**: Eliminated split-lock empty/half-built states during `full_catalog_sync` and `populate_content_and_trigrams`; enforced the 256 MiB cross-repo LRU budget (releasing `content_partial` texts, counting trigram memory, and adding `shrink_to_fit()` after trigram deduplication); aligned `MAX_INDEXED_FILE_BYTES` to 2 MiB; routed atomic rename overwrites through incremental dirty paths instead of full rescans; unified `FileAstCache` path-key normalization and Windows case-insensitive delete/event handling; fixed `collapse_compact_ws` potential underflow.
- **Indexed Search Parity & `glob` Case Default (`agy-search`, `agy-mcp`)**: Fixed MCP index returning false empties when `cwd`/`path` enters hidden, `DEFAULT_IGNORE_DIRS`, or `.gitignore`-excluded subdirectories; aligned `type: "glob"` default `caseSensitive` to `false` across MCP and CLI.
- **GB18030 Auto Fallback & Multi-Language Outlines (`agy-outline`)**: Enabled UTF-8 -> GB18030 auto fallback in `quick_outline` (eliminating garbled Chinese & `FileAstCache` poisoning); fixed Vue/Svelte/HTML/JSON `signatures: true` truncation, C++/Java/C# container nesting depth (`MAX_CONTAINER_DEPTH = 8`), Kotlin/Swift inline `@Annotation` and indentation handling, `filter` miscompiling code literals (`#[test]`, `operator()`, `(s *Server)`) as regex, and BOM stripping across all `AstAnalyzer` entry points.
- **Monorepo Dependency Resolution & Cache Safety (`agy-analyze`)**: Discovered subpackage `tsconfig.json`/`jsconfig.json` (with TypeScript 5.5+ `${configDir}`) and subdirectory `go.mod` via `known_files`; promoted JS/TS subpackage `cwd` to enclosing `pnpm-workspace.yaml`/`workspaces` roots; guarded `DepDirection::Deps` cache writebacks against stale content generations; fixed `diff_impact` non-AST untracked file hint.
- **MCP Timeout Enforcement, Rollback Headroom & Framing (`agy-mcp`, `agy-edits`)**: Enforced `MCP_CALL_BUDGET_SEC` (150s) timeout in `McpServer` with 5s cleanup/rollback headroom for `apply_edits` inline verify so `rollbackOnVerifyFail` is never dropped mid-flight; skipped NDJSON whitespace-only lines without stalling buffered frames; stopped non-TTY CLI commands from implicitly reading stdin without `--json-stdin`; rejected conflicting `regex + ignoreIndentation` and blank `verify.cwd`; aligned `rules/AGENTS.md` `bestEffort` guidance with atomic defaults.

## [0.4.0] - 2026-12-01

Initial public open-source release.

### Added
- **Persistent MCP Workspace Engine (`agy-core/src/workspace`)**: OS-watched live repository catalog (`notify`), 256 MiB LRU content store, 64 MiB `FileAstCache`, 16-shard parallel `TrigramIndex`, and synchronous write-through invalidation from `apply_edits`.
- **Dual-Shell Single Binary (`agy-fast`)**: Serves both persistent MCP stdio (`batch_search`, `quick_outline`, `apply_edits`, `diff_impact`, `dep_graph`) and standalone CLI subcommands (`snapshot`, `search`, `outline`, `apply`, `diff-impact`, `dep-graph`, `verify`, `session-start`) with strict `0`/`1`/`2` exit codes.
- **Parallel & Indexed Code Search (`agy-search`)**: In-process ripgrep crates, RAM trigram pruning in MCP, fused single-pass multi-query scans in CLI, AST `enclosing` (`def`/`ref`) and comment/string filtering, directory globbing (`kind: directory`, `maxDepth`), dual-base glob/exclude matching, mixed UTF-8/UTF-16/GB18030 decoding, and truncation distribution summaries.
- **Multi-Language Symbol Outlines (`agy-outline`)**: 18 Tree-sitter languages + 12 lightweight formats, `thread_local!` parser pooling, single-parse `analyze_bundle`, `Parent.member`/`Parent::member` filtering, `--signatures` with compact field previews and Rust attributes / TS decorators, `--body` skip-packing, TS/JS/CJS export tracking, and Go/Python top-level vars & constants.
- **Atomic Multi-File Edits (`agy-edits`)**: 1–50 file two-phase CAS transactions, Rayon-parallel planning/syntax-check/staging, 256-slot cross-process advisory write locks, reverse rollback, whole-line `endTarget`/`insert`, regex `$1`/`\1` backreferences, strict unknown-key diagnostics, Tree-sitter net-new syntax gating (`off`/`warn`/`strict`), and inline `verify` with optional `rollbackOnVerifyFail`.
- **AST Diff Impact & Static Dependency Graph (`agy-analyze`)**: Pure-Rust `gix-odb` blob reads with `git cat-file --batch` fallback, `main...WORKTREE` diff base, untracked code file synthesis, constructor caller tracking (`Type::new`, `__init__`, `constructor`), incremental per-repo dependency graphs, JS/TS workspaces + `tsconfig.json` `references`/`extends`, Rust qualified path resolution, and focus-scoped Tarjan SCC cycle detection.
- **Instant Snapshots & Compact Verifier (`agy-snapshot`, `agy-verify`)**: Pure-Rust `gix-odb` recent commit log + concurrent `git status` split by Modified/Untracked, single-pass directory/manifest scan, and 8 MiB noise-compacted verification logs.
- **Open-Source Distribution Assets**: MIT `LICENSE`, cross-platform plugin templates (`plugin/`), Windows/macOS/Linux plugin installers (`scripts/`), portable routing rules (`rules/AGENTS.md`), 3 companion Agent Skills (`skills/`), zero-dependency E2E suite (S1–S10), and GitHub Actions CI/Release workflows.
