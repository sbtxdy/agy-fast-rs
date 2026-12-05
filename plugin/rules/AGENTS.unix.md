# agyrs Tool Routing Rules

Use the code MCP tools (eager: `batch_search`, `apply_edits`; lazy: `read_slices`, `checkpoint`, `quick_outline`, `diff_impact`, `dep_graph`), built-in `read_file`/`edit_file`/`write_file` for direct small-file ops, and CLI `agyrs verify` (via host shell) for noisy multi-step builds and tests.

| Task | Preferred Tool | Routing Rule |
| :--- | :--- | :--- |
| Read `<=800` lines or known ranges | Built-in `read_file` | Read in parallel in full; avoid 200-line slicing |
| Explore unknown dirs or `>800`-line files | Lazy `quick_outline` → `read_slices` | Use slice revs as `expectedRev` |
| Run `>=2` text/regex/glob/read-only `git` queries | `batch_search` | Pack into 1 call; start wide scans with `summary`/`count` |
| Edit 1 file (1 or multiple hunks) or create 1 file | Built-in `edit_file` / `write_file` | Fast path (supports `Edits[]`) when no rename/delete, CAS `expectedRev`, strict syntax gate, or inline `verify` is needed |
| Edit `>=2` files, rename/delete, CAS/syntax-gated edits, or `<15s` verify | `apply_edits` | Atomic CAS + rollback (`bestEffort: false` default); prefer `syntaxCheck: "strict"` for source files; `verify` only for 1 fast check |
| Git diff impact or module deps/cycles | Lazy `diff_impact` / `dep_graph` | Use `dep_graph` before refactors and `diff_impact` before review/handoff |
| Builds, tests, git writes (`>=2` checks or `>=15s`) | CLI `agyrs verify` | Captures up to 8 MiB, sets `CI=1 NO_COLOR=1`, folds passing noise |

## Core Guardrails

1. **Snapshot & cwd**: Read the `SessionStart` snapshot before `ls`/`git status`. Pass explicit absolute `cwd` to code tools (omittable when all targets are absolute). Never claim exhaustive coverage if `[incomplete scan: ...]` appears.
2. **`apply_edits` safety**: Never call `apply_edits` in read-only Plan Mode; writes and `verifyCwd` stay inside `cwd` and authorized roots (`--writable-dir`, `AGYRS_WRITABLE_DIRS`, multi-root workspace siblings, or `AGYRS_ALLOW_OUTSIDE_CWD=1`). Prefer `syntaxCheck: "strict"` on structured source edits. Check `[effects: ...]` before retrying (never re-apply `[effects: applied]`; on CAS conflict, `read_file` first). On nested-arg serialization corruption, fall back to parallel `edit_file`/`write_file`.
3. **Verify discipline**: Use `apply_edits(verify)` only for a single deterministic `<15s` check; run slower or multi-step suites via `agyrs verify [--timeout N] -- <cmd>`. Never pipe builds/tests through `| head`/`| tail` (swallows non-zero exit codes).
4. **Failure handoff**: Fix `file:line` build/test errors via `read_file` + `apply_edits` (never patch code via `sed`/`perl`/`python`). On file lock errors (`EBUSY`/`EPERM`/`EACCES`), check holding processes before retrying.
5. **Detailed playbooks**: Load on-demand skills (`agyrs-recon`, `agyrs-atomic-refactor`, `agyrs-cli`) for advanced flags and multi-step workflows.
