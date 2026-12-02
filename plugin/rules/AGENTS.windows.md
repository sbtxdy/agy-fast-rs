# agyrs Tool Routing Rules (Windows Unified Bundle)

Use `agyrs_code` MCP (eager: `batch_search`, `apply_edits`; lazy: `quick_outline`, `diff_impact`, `dep_graph`) and `agyrs_shell` MCP (eager: `exec`; lazy: `exec_batch`, `log_read`, `job_start`, `job_wait`, `job_list`, `job_kill`). Use built-in `read_file`/`edit_file`/`write_file` for direct small-file ops, and CLI `agyrs verify` / `agyrs-shell <diag>` for noisy builds/tests and host diagnostics.

| Task | Preferred Tool | Routing Rule |
| :--- | :--- | :--- |
| Read `<=800` lines or known ranges | Built-in `read_file` | Read in parallel in full; avoid 200-line slicing |
| Explore unknown dirs or `>800`-line files | Lazy `quick_outline` → `read_file` | Map symbols/dirs first, then read symbol-bounded ranges |
| Run `>=2` text/regex/glob/read-only `git` queries | `batch_search` | Pack into 1 call; start wide scans with `summary`/`count` |
| Edit 1 contiguous block or create 1 file | Built-in `edit_file` / `write_file` | Fast path when no rename/delete, syntax gate, or verify is needed |
| Edit `>=2` blocks/files, rename/delete, or `<15s` verify | `apply_edits` | Atomic CAS + rollback (`bestEffort: false` default); `verify` only for 1 fast check |
| Git diff impact or module deps/cycles | Lazy `diff_impact` / `dep_graph` | Use `dep_graph` before refactors and `diff_impact` before review/handoff |
| Compact single read-only `git` check (no `&&`/`;`/`\|`/`>`) | Built-in `run_command` | Plain `git status --short`, `git diff --stat`, `git log --max-count=N --oneline` (avoids MCP review); keep large diffs in `diff_impact`/`agyrs_shell` |
| Multi-step shell, git writes, builds/tests, bg jobs | `agyrs_shell` + `agyrs verify` | Chain with `&&` in `exec` or batch 2–8 checks in lazy `exec_batch`; wrap noisy checks in `agyrs verify` (bin dir: `~/.gemini/config/plugins/agyrs/bin/`) |
| Host, WSL 2, port, or file-lock diagnostics | CLI `agyrs-shell <cmd> --json` | `doctor`, `wsl-doctor`, `port-listeners <port>`, `file-locks <path>` (same bin dir if not on `PATH`) |

## Core Guardrails

1. **Snapshot & cwd**: Read the `SessionStart` snapshot before `ls`/`git status`. Pass explicit Windows absolute `cwd` to `agyrs_code` (omittable when all targets are absolute) and `agyrs_shell`. Never claim exhaustive coverage if `[incomplete scan: ...]` appears.
2. **`apply_edits` safety**: Never call `apply_edits` in read-only Plan Mode; writes stay inside `cwd` (`AGYRS_ALLOW_OUTSIDE_CWD=1` opt-out). Check `[effects: ...]` before retrying (never re-apply `[effects: applied]`; on CAS conflict, `read_file` first). On nested-arg serialization corruption, fall back to parallel `edit_file`/`write_file`.
3. **Verify & shell discipline**: Keep `timeout_ms > N*1000` when running `agyrs verify [--timeout N] -- <cmd>`. Never pipe builds/tests through `| head`/`| tail` (swallows non-zero exit codes); on foreground handoff pass `wait_ms: 50000` to `job_wait` (or use host `run_command` async notification for `>45s` suites) to avoid polling overhead. Batch confirmed `git commit`/`tag`/`push` into one call (or compact first) instead of splitting across turns.
4. **Failure handoff**: Fix `file:line` build/test errors via `read_file` + `apply_edits` (never patch code via `sed`/`perl`/`python`). On `EBUSY`/`EPERM`/`EACCES` run `agyrs-shell file-locks <path> --json`; on `EADDRINUSE` run `agyrs-shell port-listeners <port> --json`.
5. **Detailed playbooks**: Load on-demand skills (`agyrs-recon`, `agyrs-atomic-refactor`, `agyrs-shell`, `agyrs-cli`) for advanced flags and multi-step workflows.
