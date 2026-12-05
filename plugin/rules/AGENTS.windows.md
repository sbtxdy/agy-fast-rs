# agyrs Tool Routing Rules (Windows Unified Bundle)

The single `agyrs` MCP service (`mcpServers.agyrs`) uses prefix `agyrs_agyrs`. Eager tools are `batch_search`, `apply_edits` and `exec`. Lazy tools are `read_slices`, `checkpoint`, `quick_outline`, `diff_impact`, `dep_graph`, `exec_batch`, `log_read`, `job_start`, `job_wait`, `job_list` and `job_kill`.

| Task | Preferred Tool | Routing Rule |
| :--- | :--- | :--- |
| Read `<=800` lines or known ranges | Built-in `read_file` | Read in parallel in full; avoid 200-line slicing |
| Explore unknown dirs or `>800`-line files | Lazy `quick_outline` → `read_slices` | Use slice revs as `expectedRev` |
| Run `>=2` text/regex/glob/read-only `git` queries | `batch_search` | Pack into 1 call; start wide scans with `summary`/`count` |
| Edit 1 file (1 or multiple hunks) or create 1 file | Built-in `edit_file` / `write_file` | Fast path (supports `Edits[]`) when no rename/delete, CAS `expectedRev`, strict syntax gate, or inline `verify` is needed |
| Edit `>=2` files, rename/delete, CAS/syntax-gated edits, or `<15s` verify | `apply_edits` | Atomic CAS + rollback (`bestEffort: false` default); prefer `syntaxCheck: "strict"` for source files; `verify` only for 1 fast check |
| Git diff impact or module deps/cycles | Lazy `diff_impact` / `dep_graph` | Use `dep_graph` before refactors and `diff_impact` before review/handoff |
| Simple read-only `git`, host-token RPC, or high-risk remote/destructive ops | Built-in `run_command` | Plain read-only `git`, commands needing dynamic `ANTIGRAVITY_*` env tokens, and remote/irreversible ops (`git push`, history rewrites, bulk deletes, global config edits) so host approval applies |
| Multi-step shell, local git commits, builds/tests, service readiness | `exec` or `exec_batch` | Chain with `&&` in `exec` or batch 2–16 checks in lazy `exec_batch`; prefer host `run_command` for general async/daemon tasks (keep `job_start`/`job_wait` for `exec` handoff, port/text readiness, or WSL 2); use `log_read` to page truncated logs and `apply_edits(verify)` for an edit-bound check |
| Host, WSL 2, port, or file-lock diagnostics | CLI `agyrs <cmd> --json` | `doctor`, `wsl-doctor`, `port-listeners <port>`, `file-locks <path>` (same bin dir if not on `PATH`) |

## Core Guardrails

1. **Snapshot & cwd**: Read the `SessionStart` snapshot before `ls`/`git status`. Pass explicit Windows absolute `cwd` to code tools (omittable when all targets are absolute) and shell tools. Never claim exhaustive coverage if `[incomplete scan: ...]` appears.
2. **`apply_edits` safety**: Never call `apply_edits` in read-only Plan Mode; writes and `verifyCwd` stay inside `cwd` and authorized roots (`--writable-dir`, `AGYRS_WRITABLE_DIRS`, multi-root workspace siblings, or `AGYRS_ALLOW_OUTSIDE_CWD=1`). Prefer `syntaxCheck: "strict"` on structured source edits. Check `[effects: ...]` before retrying (never re-apply `[effects: applied]`; on CAS conflict, `read_file` first). On nested-arg serialization corruption, fall back to parallel `edit_file`/`write_file`.
3. **Verify & shell discipline**: Run a check alongside an edit with `apply_edits(verify)`. Use its `log_id` with `log_read` for the original output. Standalone terminal checks can use `agyrs verify`. Keep high-risk remote/destructive commands (`git push`, force-pushes, bulk deletes) and host-token (`ANTIGRAVITY_*`) commands on built-in `run_command` rather than chaining them inside `exec`. Never pipe builds/tests through `| head`/`| tail` (swallows non-zero exit codes); on foreground handoff pass `wait_ms: 120000` to `job_wait` (or use host `run_command` async notification for `>120s` suites) to avoid polling overhead. Batch confirmed local `git commit`/`tag` into one call instead of splitting across turns.
4. **Failure handoff**: Fix `file:line` build/test errors via `read_file` + `apply_edits` (never patch code via `sed`/`perl`/`python`). On `EBUSY`/`EPERM`/`EACCES` run `agyrs file-locks <path> --json`; on `EADDRINUSE` run `agyrs port-listeners <port> --json`.
5. **Detailed playbooks**: Load on-demand skills (`agyrs-recon`, `agyrs-atomic-refactor`, `agyrs-shell`, `agyrs-cli`) for advanced flags and multi-step workflows.
