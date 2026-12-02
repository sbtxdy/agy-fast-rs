# agyrs

**English** | [简体中文](README.zh-CN.md)

[![CI](https://github.com/sbtxdy/agyrs/actions/workflows/ci.yml/badge.svg)](https://github.com/sbtxdy/agyrs/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/sbtxdy/agyrs)](https://github.com/sbtxdy/agyrs/releases)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-1.96%2B%20(Edition%202024)-orange.svg)](Cargo.toml)

A high-performance Rust **dual-engine (MCP + CLI)** AI coding workbench built in a single unified workspace with zero external `rg` / LSP / Node.js / script runtimes:

- **`agyrs`** (Windows / macOS / Linux): Cross-platform workspace code accelerator with a persistent RAM trigram/AST engine, 18 Tree-sitter + 12 lightweight symbol outlines, atomic multi-file CAS edits, AST diff impact, static dependency graphs, noise-compacted verification, and instant `SessionStart` snapshots.
- **`agyrs-shell`** (Windows): Native Windows shell & diagnostics engine for Git Bash (MSYS2), PowerShell 7, Python, and WSL 2 with FIFO queuing, batch execution, foreground-to-background handoff, 4 KiB compact screen retention, bounded log paging, credential-redacting audit logs, and Win32 `port_listeners` / `file_locks` diagnostics.

> **Origin**: The code engine originated as a ground-up Rust rewrite of [INK-Q/agy-fast](https://github.com/INK-Q/agy-fast) (Node.js, MIT License) and evolved into a full native workspace engine; in v1.0.0 it merged with the native Windows Rust shell & diagnostics engine into the unified **`agyrs`** project.

## Highlights

- **Persistent RAM Workspace Engine (`agyrs`)**: OS file watcher (`notify`) + 16-shard parallel `TrigramIndex` + 256 MiB LRU content store + 64 MiB `FileAstCache` + synchronous write-through invalidation on edits/rollbacks.
- **Zero-LSP Code Intelligence (`agyrs`)**: 18 bundled Tree-sitter grammars + 12 lightweight format scanners powering symbol outlines, API signature skeletons, comment/string AST noise filtering, `diff_impact` caller blast-radius analysis, and `dep_graph` static dependencies & cycle detection.
- **Atomic Multi-File Transactions (`agyrs`)**: 1–50 file two-phase CAS transactions, 256-slot cross-process write locks, pre-commit Tree-sitter net-new syntax gating, reverse rollback, lossless UTF-16 BOM / CRLF preservation, default workspace `cwd` write confinement (`AGYRS_ALLOW_OUTSIDE_CWD=1` opt-out), and `verify` with `rollbackOnVerifyFail`.
- **Native Windows Shell & Diagnostics (`agyrs-shell`)**: Direct cold-spawn execution across `bash`, `pwsh`, `python`, and `wsl` (zero idle warm-pool processes), `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` pipe-leak prevention, per-command + server-level Windows Job Objects, 64 MiB spill-backed paging with 4 KiB compact screen fit, automatic credential redaction, and sub-millisecond in-process `port_listeners` & `file_locks`.

## Tool Reference

### Code Engine (`agyrs` — `mcpServers.code`)

| Tool (MCP / CLI) | Capability | Key Features |
| :--- | :--- | :--- |
| `batch_search` / `agyrs search` | Parallel text, regex, glob & read-only Git search | In-process ripgrep crates, MCP RAM trigram pruning, CLI fused single-pass scans, AST `enclosing` (`def`/`ref` + comment/string exclusion), `kind: directory`, `maxDepth`, auto UTF-8/GB18030 fallback |
| `quick_outline` / `agyrs outline` | Symbol outlines, API skeletons & body extraction | 18 Tree-sitter + 12 lightweight formats, `Parent.member`/`Parent::member` filter, `--signatures` (compact field previews), `--body` |
| `apply_edits` / `agyrs apply` | Atomic 1–50 file edits, renames, creates & deletes | Rayon-parallel planning/CAS/staging, whole-line `endTarget` & `insert`, regex `$1`/`\1`, `syntaxCheck: off\|warn\|strict`, `verify` + `rollbackOnVerifyFail` |
| `diff_impact` / `agyrs diff-impact` | AST Git diff summary & cross-file caller impact | Pure-Rust `gix-odb` reads (`git cat-file --batch` fallback), `ref`/`a..b`/`a...b`/`main...WORKTREE`, untracked code files & constructor callers |
| `dep_graph` / `agyrs dep-graph` | Zero-LSP static dependency graph & cycle detection | MCP incremental graph cache, JS/TS workspaces + `tsconfig.json` `references`/`extends`, Rust/Py/Go/C/C++/Vue/Svelte, focus-scoped Tarjan SCC |
| `agyrs verify` | Noise-compacted build/test runner | 8 MiB capture (`CI=1 NO_COLOR=1`), verbatim short passes, multi-target Cargo test aggregation, failure root-cause extraction |
| `session-start` / `agyrs snapshot` | Instant workspace briefing (`<50 ms`, `2800 B` cap) | `gix-odb` recent commits + concurrent `git status` (`Modified`/`Untracked`) + single-pass manifests & 2-level tree + 24 KB rule-cap warning |

### Windows Shell & Diagnostics Engine (`agyrs-shell` — `mcpServers.shell`)

| Tool (MCP / CLI) | Capability | Key Features |
| :--- | :--- | :--- |
| `exec` / `agyrs-shell exec` | Foreground command execution | `bash`, `pwsh`, `python`, `wsl`; UTF-8/GB18030/UTF-16LE streaming decode; 1 MiB stdin; automatic foreground-to-background handoff; CLI supports named flags, positional JSON, or `--stdin-json` |
| `exec_batch` | 1–8 parallel or sequential commands | Up to 4 concurrent or sequential gates (`concurrency: 1`, `fail_fast: true`, `omit_passing_output: true`) |
| `log_read` | Snapshot, byte paging & RE2 regex filtering | 64 MiB spill-backed logs, 4 KiB compact screen fit, `read_hint` line-start jumps, bounded cross-page ANSI/GB18030 recovery |
| `job_start` / `job_wait` / `job_list` / `job_kill` | Managed background jobs | `ready.text` / `ready.port` (kernel TCP ownership check), `abort_on_text`, graceful `CTRL_BREAK_EVENT` & process-tree cleanup |
| `doctor` / `wsl_doctor` / `port_listeners` / `file_locks` | Native read-only Windows & WSL 2 diagnostics | Also exposed as direct CLI subcommands (`doctor`, `wsl-doctor`, `port-listeners`, `file-locks`, `audit`, `schema`) |

## Installation

### Option 1: Prebuilt Binaries (Recommended)

Download the archive for your platform from [GitHub Releases](https://github.com/sbtxdy/agyrs/releases) (`windows-x86_64.zip` includes both `agyrs.exe` and `agyrs-shell.exe`; Linux/macOS `.tar.gz` includes `agyrs`). Extract and run the bundled installer script or add the binaries to `PATH`.

### Option 2: Build from Source & Install as Antigravity Plugin

Requires **Rust 1.96+** (Edition 2024) and a C toolchain (for Tree-sitter grammars):

```bash
git clone https://github.com/sbtxdy/agyrs.git
cd agyrs
```

**Windows (PowerShell)** — verifies version alignment, builds & lock-safe hot-swaps both `agyrs.exe` and `agyrs-shell.exe`, renders `mcp_config.json` / `hooks.json`, and syncs `rules/` & 4 `skills/` into `~/.gemini/config/plugins/agyrs/`:

```powershell
pwsh -File scripts/sync-plugin.ps1
```

> Pass `-SkipShell` for a code-only Windows install, `-SkipChecks` to skip clippy/tests, or `-ShellBashPath <bash.exe>` to pin Git Bash.

**macOS / Linux**:

```bash
bash scripts/install-plugin.sh
```

## MCP Client Configuration

Windows dual-engine configuration (macOS/Linux uses only the `code` entry):

```json
{
  "mcpServers": {
    "code": {
      "command": "/abs/path/to/agyrs",
      "args": ["--tools", "batch_search,apply_edits,quick_outline,diff_impact,dep_graph"],
      "env": {
        "AGYRS_MAX_INLINE_BYTES": "9800"
      },
      "tools": {
        "batch_search": { "eager": true },
        "apply_edits": { "eager": true }
      }
    },
    "shell": {
      "command": "/abs/path/to/agyrs-shell.exe",
      "args": [
        "--tools",
        "exec,exec_batch,log_read,job_start,job_wait,job_list,job_kill",
        "--eager-tools",
        "exec"
      ],
      "env": {
        "AGYRS_SHELL_COMPACT_DEFAULT": "1",
        "AGYRS_SHELL_STRUCTURED_CONTENT": "0",
        "AGYRS_SHELL_REQUIRE_CWD": "1",
        "AGYRS_SHELL_DEFAULT_PREVIEW_BYTES": "4096"
      },
      "tools": {
        "exec": { "eager": true }
      }
    }
  }
}
```

Optional `SessionStart` hook template: [`plugin/hooks.template.json`](plugin/hooks.template.json).

## Dual-Shell CLI Quickstart

```bash
agyrs snapshot .                                                    # <50ms workspace briefing
agyrs outline crates/agyrs-mcp/src/cli/mod.rs --exported --signatures
agyrs search -w --role def --code-only "resolve_tool_cwd" -p crates
agyrs apply --json-file patch.json --dry-run --show-diff --syntax-check strict
agyrs diff-impact --base main...WORKTREE
agyrs dep-graph crates/agyrs-core/src/lib.rs --direction both
agyrs verify --timeout 120 cargo test --workspace

# Windows shell & diagnostics CLI
agyrs-shell doctor --json
agyrs-shell port-listeners 8080 --check-excluded --json
agyrs-shell file-locks "D:\path\to\file.lock" --json
printf '%s' '{"command":"echo ok"}' | agyrs-shell exec --stdin-json
```

## Workspace Architecture

9-crate Cargo workspace with strict safety boundaries (see [`AGENTS.md`](AGENTS.md) and [`specs/`](specs/)):

- **Code engine (`unsafe_code = "forbid"`, zero `#[allow(...)]`)**: `crates/agyrs-core` (L0), `crates/agyrs-verify` (L1), `crates/agyrs-search`, `crates/agyrs-outline`, `crates/agyrs-edits`, `crates/agyrs-analyze`, `crates/agyrs-snapshot`, `crates/agyrs-mcp` (binary `agyrs`).
- **Windows shell engine (`unsafe_code = "deny"`, `unsafe` quarantined to `src/win32/`, 7-tier DAG)**: `crates/agyrs-shell` (binary `agyrs-shell`, cleanly gated under `#[cfg(windows)]` so Linux/macOS workspace builds succeed with zero Windows deps).
- **Distribution & SDD**: `plugin/` (manifest, templates, OS routing rules), `skills/` (`agyrs-recon`, `agyrs-atomic-refactor`, `agyrs-cli`, `agyrs-shell`), `scripts/` (Windows/Unix installers), `specs/` (`code/`, `shell/`, `plugin-packaging.md`), `tests/` (code S1–S12 + shell 17-case black-box suites).

## Verification Commands

```bash
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p agyrs-shell --test architecture --test contract_snapshot
cargo test --workspace
cargo build --release
node tests/run-blackbox-stress.mjs
# Windows:
AGYRS_SHELL_BIN="./target/release/agyrs-shell.exe" node --test tests/shell-blackbox/run.mjs
```

## Security & Trust Boundary

See [`SECURITY.md`](SECURITY.md) for the workspace write confinement model (`AGYRS_ALLOW_OUTSIDE_CWD`), Windows shell privilege model (`AGYRS_SHELL_SCRUB_ENV`), audit redaction, and vulnerability reporting.

## Attribution & License

The code engine originated from a Rust rewrite and evolution of [**INK-Q/agy-fast**](https://github.com/INK-Q/agy-fast) (MIT License). Thanks to [INK-Q](https://github.com/INK-Q) for pioneering the Antigravity MCP acceleration workflow, batched tool design (`batch_search`, `apply_edits`, `quick_outline`, `SessionStart`), strict context budgets, and visual identity.

Licensed under the [MIT License](LICENSE).
