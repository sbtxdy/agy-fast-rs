# Changelog

All notable changes to `agy-fast-rs` will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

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
