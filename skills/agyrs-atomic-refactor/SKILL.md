---
name: agyrs-atomic-refactor
description: Safe multi-file atomic refactoring and noise-compacted TDD verification loop using `agyrs` (MCP or CLI). Use when applying coordinated edits, renames, or deletions across 2–100 files, or running tight red-green refactor cycles with CAS protection and rollback.
---

# Atomic Multi-File Refactor & Compact Verify Loop (`agyrs`)

Use this workflow for coordinated multi-file changes, API/symbol refactors, or TDD red-green cycles. Works with **`agyrs` MCP** (`apply_edits`) or **`agyrs` CLI** (`agyrs apply` + `agyrs verify`).

## 4-Step Execution Protocol

### 1. Lock Scope & Read Exact Context
- Multi-root workspaces automatically authorize sibling roots reported by the host; for additional external directories, configure `AGYRS_WRITABLE_DIRS` (PATH-separator delimited) or pass repeatable `--writable-dir <DIR>` when starting the MCP host or running `agyrs apply`. Both file edits and `verifyCwd` honor these writable roots, while `--read-only-dir` / `AGYRS_READ_ONLY_DIRS` always take precedence.
- For ordinary single-file edits without rename/delete, CAS `expectedRev`, strict syntax gating, or inline `verify`, built-in `edit_file` (supporting `Edits[]`) is the faster path. Use `apply_edits` for coordinated `>=2`-file changes, renames/deletes, CAS guards, or strict syntax/verify gates.
- Use `read_slices` or `agyrs read src/lib.rs:20-40 src/api.rs::Client::send` to read target regions together. Copy each file’s `rev` into its edit as `expectedRev`. For a single-file unified diff, pass `{path, expectedRev, patch}`. Each hunk needs exact context or deleted lines.
- Prefer exact `target` + `startLine`/`endLine` bounds over broad `regex` / `replaceAll`. For single-hunk edits, you can use the flat shorthand `{ path, target, replacement, ... }` directly instead of `hunks[]` (mutually exclusive with `hunks`/`create`/`delete`). For anchored edits, note that `endTarget` replaces a **whole-line** range (pass `endLine` or a more specific `endTarget` if multiple matches exist after `target`) and `insert: "before"|"after"` performs **whole-line** insertion.
- Keep changes minimal: touch only the files locked in your plan/recon scope.

### 2. Dry-Run Diff Gate & Pre-Commit Syntax Check (Mandatory for High-Risk Batches)
- For **`>=3` files**, **file renames/deletes**, or **structural refactors**, validate the batch before touching disk:
  - **MCP**: `apply_edits({ edits, dryRun: true, showDiff: true, syntaxCheck: "strict" })`
  - **CLI**: `agyrs apply --dry-run --show-diff --syntax-check strict --json-file patch.json`
- Confirm: zero hunk match failures, zero newly introduced Tree-sitter syntax errors (`syntaxCheck` defaults to `"warn"` with delta filtering against preexisting file errors; use `"strict"` to block writes on broken syntax), and clean rename/collision checks.

### 3. Atomic CAS Commit (+ Narrow Fast Check & Optional Auto-Rollback)
- Before a large multi-step refactor in an MCP/IPC session, optionally call `checkpoint({ action: "mark", label: "before-refactor" })` so you can later inspect (`action: "diff"`, with optional `paths`) or selectively undo (`action: "rollback"`) only this session's edits without touching `git`. Checkpoint journal storage defaults to `128 MiB` and can be tuned via `AGYRS_CHECKPOINT_MAX_BYTES` (`16 MiB`–`1 GiB`).
- Commit all coordinated files in **one** transaction so two-phase CAS + reverse rollback prevents half-applied states:
  - Default (`bestEffort: false`): all-or-nothing atomicity for tightly coupled edits.
  - Set `bestEffort: true` only when editing `>=3` largely independent files where preserving valid progress outweighs all-or-nothing rollback.
- Attach inline `verify` (string command, with optional `verifyCwd` / `--verify-cwd` and `verifyTimeoutSec`, defaulting to `6000` compacted chars) **only** for a single deterministic `<15s` check (e.g. `cargo test -p <crate>`, `tsc --noEmit`, or one test file). Add `rollbackOnVerifyFail: true` (`--rollback-on-verify-fail`) on speculative/high-risk edits to automatically restore pre-edit disk state if `verify` fails. Use the returned `log_id` with `log_read` to read an abbreviated verify. On Windows, run a slower pipeline directly with `exec` or `job_start`. The standalone CLI also supports `agyrs verify`.

### 4. Noise-Compacted Red-Green Verification & Semantic Self-Check
- Run the narrowest failing test first, fix exact `file:line`, and re-run until green:
  ```bash
  agyrs verify --timeout 120 cargo test -p <crate> <test_name>
  ```
- Watch for the post-edit `[api-impact: ... — run diff_impact to check callers]` hint emitted automatically when a non-dry-run edit changes or removes exported API signatures (zero noise on body-only edits). Before final handoff on multi-file refactors, run `diff_impact` (lazy MCP or `agyrs diff-impact`, e.g. `base: "main...WORKTREE"` on feature branches) to confirm no unintended signature breaks or un-updated callers remain, then run **one** full regression pass and stop.

## End-to-End Refactor Trajectory

Chain blast-radius checks, dry-run validation, atomic commit + fast verify, and post-edit verification in one tight loop:

```js
// 1. Pre-edit baseline: inspect current symbol diff & caller blast radius (use Windows abs path e.g. "D:/repo" on Windows)
diff_impact({ cwd: "/abs/path/to/repo", base: "HEAD" })

// 2. Dry-run gate: preview unified diff & block net-new AST syntax errors (zero writes)
apply_edits({
  cwd: "/abs/path/to/repo",
  edits: [/* coordinated file hunks / renames */],
  dryRun: true,
  showDiff: true,
  syntaxCheck: "strict"
})

// 3. Atomic CAS commit + deterministic <15s verify (+ optional auto-rollback)
apply_edits({
  cwd: "/abs/path/to/repo",
  edits: [/* same validated edits */],
  syntaxCheck: "strict",
  verify: "cargo test -p <crate> <narrow_test>",
  rollbackOnVerifyFail: true // omit to keep committed edits and fix forward on test failure
})

// 4. Post-edit blast radius: confirm only intended [SIG CHANGED] & zero orphaned callers
//    (use base: "main...WORKTREE" on feature branches to cover merge-base through current worktree)
diff_impact({ cwd: "/abs/path/to/repo", base: "HEAD" })
```

## Failure Recovery & Red Flags

Always read the `[effects: ...]` header returned by `apply_edits` / `agyrs apply` before deciding whether to retry:

| Output Header | Disk State & Status | Recovery Action |
| :--- | :--- | :--- |
| `[effects: none]` | No files modified (validation/CAS abort or complete rollback; `is_error = true`) | Fix hunk, conflict, or test cause, then safely re-send the batch |
| `[effects: applied — edits committed; do NOT re-apply, fix forward]` | Edits committed atomically, inline `verify` failed (`is_error = false`, CLI exit `0`) | **Do NOT replay the old patch**; read `Verify [FAIL]` output and fix forward |
| `[effects: unknown — inspect disk state before retrying]` | Rollback incomplete or mid-commit I/O error (`is_error = true`) | Stop retrying; inspect disk files and `git status` / `git diff` before acting |

- **CAS conflict (`changed on disk since planning`)**: Another process modified a target file. Re-read the affected file from disk and inspect external changes before retrying.
- **`bestEffort` partial failure**: **Never re-send files already reported as written**—retry only the failed entries.
- **No ad-hoc shell patching**: Never use `sed`, `perl`, or inline Python scripts to mutate code files when atomic CAS `apply` is available.
- **Windows encoding & quoting**: `apply` preserves UTF-16 BOM and CRLF automatically; in CLI mode always pass JSON via `--json-file` or single-quoted `<<'EOF'` heredoc to prevent shell escaping corruption.
