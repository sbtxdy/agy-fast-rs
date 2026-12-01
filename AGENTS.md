# agy-fast-rs — Project Constitution (`AGENTS.md`)

> Role: Cross-repository SDD **Constitution** (global invariants, hard architectural boundaries, and spec workflow).
> Per-module behavior contracts (WHAT, bounds, Non-Goals, and test anchors) live in [`specs/`](specs/). Read the owning spec before modifying a module's contract.

## 1. Star-Topology Architecture & Workspace Safety (Hard Constraints)

- **L0 `agy-core`**: Zero Tree-sitter dependencies and zero upper-layer tool names, schemas, or examples (`EXAMPLE_*` lives in each feature crate; tool target extractors live on `TOOL_SPECS` in `agy-mcp/src/tools.rs`). Owns `ToolRuntimeConfig`, `AstAnalyzer` trait, `WorkspaceEngine`, pure-data `lang`/`LOCKFILE_NAMES`, `lex`, `toml`, `rayon_bridge`, `paths`, `budget`, `limits`, `args`, `encoding`, `git`, and `process`.
- **C-Grammar Isolation**: `agy-search`, `agy-edits`, and `agy-analyze` MUST NOT add `agy-outline` to `[dependencies]`. Consume AST capabilities exclusively via `Arc<dyn agy_core::AstAnalyzer>` (only `[dev-dependencies]` and `agy-mcp` may link `agy-outline`).
- **L1 `agy-verify`**: Shared shell runner (`CI=1 NO_COLOR=1`, `8 MiB` capture) and failure-log compactor (`execute_and_prepare_verify`) used by both `agy-edits` (inline verify) and `agy-mcp` (`agy-fast verify`).
- **Workspace Safety & Style**: `unsafe_code = "forbid"`, zero production `#[allow(...)]`, `clippy::all` with `-D warnings`, UTF-8 (no BOM) + LF newlines, and ~800-line module readability discipline (avoiding artificial fragmentation of cohesive ~800–850-line modules).

## 2. Non-Negotiable Behavioral Invariants

- **Inline `verify` after commit**: In `apply_edits`, once edits commit atomically and `rollbackOnVerifyFail == false`, a failing inline `verify` MUST still return `ToolOutput.is_error == false` with `[effects: applied — ...]`. Only `rollbackOnVerifyFail == true` triggers rollback + `is_error == true`.
- **Immediate process exit**: `agy-mcp/src/main.rs` MUST flush stdio and call `std::process::exit(...)` so unclosed host stdin pipes or orphaned `verify` grandchildren never stall `Runtime::drop`.
- **Strict UTF-8 byte ceiling**: Every tool response MUST stay `<= inline_max_bytes` (default `9800 B`), slicing strictly on UTF-8 char boundaries (`agy_core::budget`).
- **Windows handle & lock safety**: `WorkspaceEngine` MUST skip OS directory watchers under `std::env::temp_dir()` (stat-diff fallback prevents `fs.rmSync` `EBUSY`); `gix_odb::Store` MUST drop immediately after reading to prevent Windows packfile mmap locks; `apply_edits` commits under `COMMIT_MUTEX` + 256-slot advisory locks with zero temp/backup residue on failure.
- **Typed Request, 4-Place Anti-Drift & Version Lockstep**: Each feature crate exposes a typed `*Request` + `run_*_request(...)` plus `parse_*_from_json(...)` preserving host serialization-corruption diagnostics. Any parameter or bound change MUST keep `tools.rs`, `cli/*.rs`, `cli/help.rs`, and `contract_tests.rs` (incl. MCP schema byte budgets) in sync. Keep workspace `Cargo.toml` version aligned with `plugin/plugin.json` (currently `0.4.0`).

## 3. Spec-Driven Development (SDD) Workflow

- **When to go Spec-First (Required)**: Any change that adds/modifies tool parameters, output formats, byte budgets, cross-crate traits (`AstAnalyzer`, `WorkspaceEngine`, `TOOL_SPECS`), error/effect semantics, caching/concurrency invariants, or Non-Goals.
  1. **Specify**: Update the owning `specs/<domain>.md` first (or draft a short delta spec in `specs/changes/<topic>.md` covering Problem, Success Metrics, Acceptance Criteria, Non-Goals, Constraints — WHAT only, never implementation pseudocode).
  2. **Plan**: Agree on architecture, affected modules, and independently verifiable tasks before coding.
  3. **Implement**: Edit code strictly within the spec and constitution boundaries.
  4. **Validate**: Run pinned tests + code review; fold completed delta specs back into `specs/<domain>.md` and delete the temporary delta file to prevent Spec Rot.
- **When to Edit Directly (No Bureaucracy)**: Single-crate internal refactors, contract-preserving performance optimizations, localized bug fixes within existing specs, or minor test/doc updates — edit directly without spec ceremony.
- **Spec-Anchored Rule**: Every core Acceptance Criterion in `specs/*.md` must map to real unit tests or `S1–S10` black-box checks. Spec documents never replace code review.

## 4. Domain → Spec & Crate Map

| Domain | Living Spec (WHAT) | Crates / Primary Paths |
| :--- | :--- | :--- |
| Workspace engine & L0 primitives | [`specs/workspace-engine.md`](specs/workspace-engine.md) | `crates/agy-core/src/{workspace/,limits,paths,encoding,git,budget,lib}.rs` |
| `batch_search` / `agy-fast search` | [`specs/batch-search.md`](specs/batch-search.md) | `crates/agy-search/src/{parse,scan,ast,render}/` |
| `quick_outline` & `AstAnalyzer` | [`specs/quick-outline.md`](specs/quick-outline.md) | `crates/agy-outline/src/{ts,lightweight,render}/`, `{lang,tool}.rs` |
| `apply_edits` / `agy-fast apply` | [`specs/apply-edits.md`](specs/apply-edits.md) | `crates/agy-edits/src/{parse,plan,commit,render}/`, `types.rs` |
| `diff_impact` & `dep_graph` | [`specs/analyze.md`](specs/analyze.md) | `crates/agy-analyze/src/{common,diff_impact,dep_graph}/` |
| MCP server, CLI, `verify` & `snapshot` | [`specs/cli-and-mcp.md`](specs/cli-and-mcp.md) | `crates/agy-mcp/src/`, `crates/agy-verify/src/`, `crates/agy-snapshot/src/` |
| Plugin, rules & companion skills | — | `plugin/`, `rules/AGENTS.md`, `skills/*/SKILL.md` |
| E2E black-box regression & stress | — | `tests/run-blackbox-stress.mjs`, `tests/s10-audit-2026-12-01.mjs` (S1–S10) |
| Archived v0.4.0 audit & handoff | — | `docs/archive/{audit-2026-12-01,handoff-2026-12-01}.md` |

## 5. Standard Verification & Local Plugin Sync

```bash
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release
node tests/run-blackbox-stress.mjs
```

Local Antigravity plugin sync (checks version alignment, builds release binary, swaps locked `.exe` safely on Windows, syncs `plugin.json`/`assets/`/`skills/`/`rules/`, and runs smoke checks):

```powershell
# Windows
pwsh -File scripts/sync-plugin.ps1
```

```bash
# macOS / Linux
bash scripts/install-plugin.sh
```
