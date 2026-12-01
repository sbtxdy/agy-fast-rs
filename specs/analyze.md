# Spec: Diff Impact & Static Dependency Graph (`diff_impact`, `dep_graph`)

> Status: Active Baseline (v0.4.0)
> Domain: `crates/agy-analyze/src/`

## 1. Problem Statement

Before refactoring a module or merging a branch, agents need to know two things without booting an LSP: (1) which symbols changed signatures and who calls them across the repo (`diff_impact`), and (2) what a file depends on, what depends on it, and whether it participates in a circular dependency (`dep_graph`). Ad-hoc `git diff` + regex greps miss constructors, Rust qualified paths, JS/TS monorepo workspaces, and untracked new files while drowning output in unrelated noise.

## 2. Success Metrics

- **Bounded inputs & output**:
  - `diff_impact`: `paths <= 40`, `maxCallersPerSymbol` `1..=30` (default `8`), `MAX_AST_FILES = 80`, `maxChars >= 1_000`.
  - `dep_graph`: `paths <= 20`, `depth` `1..=5` (default `1`), `MAX_FOCUS_FILES = 60`, `MAX_SCAN_FILES = 10_000`, `MAX_KNOWN_FILES = 20_000`, `maxChars >= 1_000`.
- **Warm MCP speed**: Repeated `diff_impact` hits verified Git-state fingerprint cache; `dep_graph` reuses incremental per-repo graph & generation-keyed rendered cache in `RepoHandle::dep_graph_extension`.
- **Zero Windows packfile lock leaks**: Pure-Rust `gix-odb` blob stores are dropped immediately after reading so subsequent `git gc`/temp cleanup never hits Windows mmap locks.

## 3. User Stories

- As an agent reviewing a branch or uncommitted worktree before handoff, I want `diff_impact --base main...WORKTREE` to summarize added/removed/`[SIG CHANGED]` symbols (including untracked new code files) and list real cross-file callers (including constructors) prioritized under tight budgets.
- As an agent planning a cross-module refactor, I want `dep_graph` to resolve Rust qualified paths, JS/TS workspaces and `tsconfig.json` `references`/`extends`, Python/Go/C/C++, and show `Focus Nodes` before focus-scoped `Cycles`.

## 4. Acceptance Criteria (Spec-Anchored)

### `diff_impact`
- **Base range validation & Git safety**: Supports `ref`, `a..b`, `a...b`, and `<ref>...WORKTREE`; blocks Git flag injection; rejects `staged: true` combined with range or `...WORKTREE` syntax; handles `diff.mnemonicPrefix=true`.
  - Anchor: `agy-analyze::tests::diff_impact::validates_git_base_refs_and_blocks_flag_injection`, `diff_impact_ext::{validates_three_dot_worktree_base_ref_and_lockfile_pathspecs, diff_impact_handles_mnemonic_prefix_large_lockfile_and_over_12_symbols_warning}`, `S9` (`B9`, `F2`)
- **ODB reads, fingerprint cache & untracked synthesis**: Loads diff blobs via `gix-odb` (dropping `Store` immediately) with transparent `git cat-file --batch` fallback; caches verified outputs by Git state fingerprint; synthesizes untracked non-binary, non-lockfile code files as `+` added symbols while skipping lockfiles and non-code docs/configs in caller scans.
  - Anchor: `agy-analyze::tests::diff_impact::{diff_impact_detects_sig_changes_add_remove_callers_staged_and_rejects_hostile_base, diff_impact_skips_lockfiles_and_filters_doc_config_from_caller_scans}`, `S5`, `S10` (`NF1`)
- **Accurate signature vs body classification & constructor callers**: Body-only edits (including Rust lifetime annotations and Python multi-line decorators) are NOT misclassified as `[SIG CHANGED]`. Tracks constructor callers (`Type::new`, Python `ClassName.__init__` via `ClassName(`, TS/JS `ClassName.constructor` via `new ClassName(`), excludes `kind == "path"` imports from import-line suppression, marks noise-skipped breaking symbols `[skipped: noise name]`, and prioritizes breaking changes + callers under tight budgets.
  - Anchor: `agy-analyze::tests::diff_impact::diff_impact_preserves_breaking_changes_and_callers_under_tight_budget`, `diff_impact_ext::diff_impact_rust_lifetime_body_edit_is_not_sig_changed_and_python_multiline_decorator_works`, `S9` (`B6-part2`), `S10` (`#1`)

### `dep_graph`
- **Multi-language & monorepo resolution**: Resolves JS/TS (`package.json` workspaces, `pnpm-workspace.yaml`, `tsconfig.json` `references`/`extends`, `.d.ts`), Rust (`mod`, `crate`, workspace crates, and `kind: "path"` qualified paths without polluting `External`), Python, Go, C/C++, Vue/Svelte.
  - Anchor: `agy-analyze::tests::dep_resolve::{resolves_tsconfig_references_extends_and_dts_files, dep_graph_resolves_js_ts_monorepo_workspaces_and_pnpm_workspace, resolves_rust_qualified_path_imports_without_polluting_externals}`, `S6`, `S9` (`B10`), `S10` (`#2`)
- **On-demand `deps` & focus-scoped cycles**: `direction: "deps"` parses only the forward-reachable subgraph. Tarjan SCC cycle detection retains cycles through focus nodes (and forward-reachable cycles within `depth` when `deps` is included, never unrelated cycles in `rdeps`); `## Focus Nodes` ALWAYS renders before `## Cycles`.
  - Anchor: `agy-analyze::tests::dep_graph::{tarjan_scc_identifies_cycles_and_singletons, dep_graph_handles_ts_cycles_paths_depth_and_external_deps}`, `dep_graph_ext::{dep_graph_deps_scans_only_reachable_subgraph_and_filters_unrelated_cycles, dep_graph_scopes_cycles_to_focus_and_renders_focus_before_cycles}`, `S9` (`U1`, `F5`), `S10` (`#16`)

### Shared Cross-Repo Guard
- **External absolute-path inference & multi-repo rejection**: When all target paths are absolute and outside `base_cwd`, both tools infer the target repo root via `infer_common_existing_dir`, refusing filesystem roots/HOME/Temp and rejecting cross-repo mixes with `Pass 'cwd' pointing to the target repository root.`.
  - Anchor: `agy-analyze::tests::dep_graph_ext::dep_graph_accepts_absolute_paths_outside_base_cwd_and_hints_on_cross_repo`, `diff_impact::diff_impact_request_enforces_constraints_and_runs_typed_request`, `S10` (`#17`)

## 5. Non-Goals

- **No compiler/LSP type-checked call graphs**: Caller and dependency edges are syntactic + AST-assisted; dynamic dispatch, reflection, and proc-macro-generated code are out of scope.
- **No suppression of legitimate cycles**: Genuine mutual module imports (such as mutually importing Rust sibling modules) MUST be reported when within focus/depth scope.

## 6. Constraints

- **C-grammar isolation**: `agy-analyze` MUST NOT add `agy-outline` to `[dependencies]`; all AST extraction uses `Arc<dyn agy_core::AstAnalyzer>`.
- **Typed request parity**: `DiffImpactRequest` and `DepGraphRequest` are the SSOT shared by MCP JSON parsing and CLI subcommands.
- **Windows handle safety**: Drop `gix_odb::Store` immediately after blob retrieval; never hold long-lived packfile mmaps across requests.
