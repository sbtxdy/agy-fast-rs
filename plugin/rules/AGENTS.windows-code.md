# agyrs Tool Routing Rules (Windows Code-Only Profile)

Use the single `agyrs` MCP service (`mcpServers.agyrs`; Antigravity namespaces plugin servers as `<plugin>_<server>`, i.e., `agyrs_agyrs`) with 7 code tools (eager: `batch_search`, `apply_edits`; lazy: `read_slices`, `checkpoint`, `quick_outline`, `diff_impact`, `dep_graph`), built-in `read_file`/`edit_file`/`write_file` for direct small-file ops, and the host shell for builds, tests, and git writes.

| Task | Preferred Tool | Routing Rule |
| :--- | :--- | :--- |
| Read `<=800` lines or known ranges | Built-in `read_file` | Read in parallel in full; avoid 200-line slicing |
| Explore unknown dirs or `>800`-line files | Lazy `quick_outline` → `read_slices` | Use slice revs as `expectedRev` |
| Run `>=2` text/regex/glob/read-only `git` queries | `batch_search` | Pack into 1 call; start wide scans with `summary`/`count` |
| Edit 1 file (1 or multiple hunks) or create 1 file | Built-in `edit_file` / `write_file` | Fast path (supports `Edits[]`) when no rename/delete, CAS `expectedRev`, or strict syntax gate is needed |
| Edit `>=2` files, rename/delete, or CAS/syntax-gated edits | `apply_edits` | Atomic CAS + rollback (`bestEffort: false` default); prefer `syntaxCheck: "strict"` for source files; omit `verify`/`verifyCwd` in code-only mode |
| Git diff impact or module deps/cycles | Lazy `diff_impact` / `dep_graph` | Use `dep_graph` before refactors and `diff_impact` before review/handoff |
| Builds, tests, git writes | Host shell | Run directly in the host shell (shell tools and inline/CLI `verify` execution are disabled under `-SkipShell`) |

## Core Guardrails

1. **Snapshot & cwd**: Read the `SessionStart` snapshot before `ls`/`git status`. Pass explicit Windows absolute `cwd` to code tools (omittable when all targets are absolute). Never claim exhaustive coverage if `[incomplete scan: ...]` appears.
2. **`apply_edits` safety**: Never call `apply_edits` in read-only Plan Mode; writes stay inside `cwd` and authorized roots (`--writable-dir`, `AGYRS_WRITABLE_DIRS`, multi-root workspace siblings, or `AGYRS_ALLOW_OUTSIDE_CWD=1`). Prefer `syntaxCheck: "strict"` on structured source edits. Check `[effects: ...]` before retrying (never re-apply `[effects: applied]`; on CAS conflict, `read_file` first). On nested-arg serialization corruption, fall back to parallel `edit_file`/`write_file`.
3. **Code-only execution boundary**: This Windows `-SkipShell` profile intentionally disables inline `verify`/`verifyCwd` on `apply_edits` and the standalone CLI `verify` subcommand. Run all builds, tests, and git writes in the host shell, and never pipe builds/tests through `| head`/`| tail` (swallows non-zero exit codes).
4. **Failure handoff**: Fix `file:line` build/test errors via `read_file` + `apply_edits` (never patch code via `sed`/`perl`/`python`). On `EBUSY`/`EPERM`/`EACCES`, check holding processes before retrying.
5. **Detailed playbooks**: Load on-demand skills (`agyrs-recon`, `agyrs-atomic-refactor`, `agyrs-cli`) for advanced flags and multi-step workflows.
