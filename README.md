# agyrs

**English** | [简体中文](README.zh-CN.md)

[![CI](https://github.com/sbtxdy/agyrs/actions/workflows/ci.yml/badge.svg)](https://github.com/sbtxdy/agyrs/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/sbtxdy/agyrs)](https://github.com/sbtxdy/agyrs/releases)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-1.96%2B%20(Edition%202024)-orange.svg)](Cargo.toml)

A native Rust **dual-engine (MCP + CLI)** AI coding workbench built in one Cargo workspace with zero external `rg`, LSP, Node.js, or script runtime dependencies:

- **Code Engine (`agyrs` — Windows / macOS / Linux)**: Persistent in-memory workspace trigram/AST indexing, multi-language symbol outlines, atomic multi-file CAS edits, AST diff impact, static dependency graphs, noise-compacted verification, and instant `SessionStart` snapshots.
- **Windows Shell & Diagnostics Engine (`agyrs-shell` — Windows)**: Native execution across Git Bash (MSYS2), PowerShell 7, Python, and WSL 2 with FIFO queuing, batch gates, foreground-to-background handoff, spill-backed paging with dynamic compact screen fit, credential-redacting audit logs, and in-process `port_listeners` / `file_locks` diagnostics.

> **Origin**: The code engine originated as a Rust rewrite of [INK-Q/agy-fast](https://github.com/INK-Q/agy-fast) (Node.js, MIT License), merged with the native Windows shell & diagnostics engine in v1.0.0, and unified into a single Windows binary/MCP host in v2.0.0. Exact limits, budgets, and invariants live in [`specs/`](specs/) and `agyrs schema`.

## Highlights

- **Persistent RAM Workspace Engine**: OS file watcher (`notify`) + sharded trigram index + LRU content & AST caches with synchronous write-through invalidation on edits and rollbacks.
- **Zero-LSP Code Intelligence**: Bundled Tree-sitter grammars + lightweight scanners for symbol outlines, API signature skeletons, comment/string AST filtering, `diff_impact` caller blast radius, and `dep_graph` cycle detection.
- **Atomic Multi-File Transactions**: Two-phase CAS edits, cross-process write locks, pre-commit net-new Tree-sitter syntax gating, reverse rollback, lossless UTF-16 BOM / CRLF preservation, workspace `cwd` write confinement (`AGYRS_ALLOW_OUTSIDE_CWD=1` opt-out), and inline `verify` with optional rollback.
- **Native Windows Process & Handle Isolation**: Clean cold-spawn execution (zero idle warm-pool processes), `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` handle allowlisting, per-command + server-level Windows Job Objects, automatic audit redaction, and sub-millisecond Win32 port/file-lock diagnostics.

## Tool Reference

Exact parameters, limits, and schemas are introspectable via `agyrs schema [TOOL] --pretty` and specified under [`specs/`](specs/).

### Code Engine (`mcpServers.agyrs` on Windows / `mcpServers.code` on Unix)

| Tool (MCP / CLI) | Capability | Key Features |
| :--- | :--- | :--- |
| `batch_search` / `agyrs search` | Parallel text, regex, glob & read-only Git search | In-process ripgrep, RAM trigram pruning (MCP) / fused scans (CLI), AST `enclosing` (`def`/`ref` + comment/string exclusion), directory globs, auto UTF-8/GB18030 fallback |
| `quick_outline` / `agyrs outline` | Symbol outlines, API skeletons & body extraction | Tree-sitter + lightweight formats, directory `names` maps, `filter` & exact `symbols[]`, `--signatures`, `--body`, line-range paging |
| `apply_edits` / `agyrs apply` | Atomic multi-file edits, renames, creates & deletes | Flat single-hunk shorthand or `hunks[]`, whole-line `endTarget` & `insert`, regex `$1`/`\1`, `syntaxCheck`, `verify` + `rollbackOnVerifyFail`, post-edit `[api-impact]` hint |
| `diff_impact` / `agyrs diff-impact` | AST Git diff summary & caller blast radius | Pure-Rust `gix-odb` reads (`git cat-file --batch` fallback), `ref`/`a..b`/`a...b`/`main...WORKTREE`, untracked code files & constructor callers |
| `dep_graph` / `agyrs dep-graph` | Static module dependency graph & cycle detection | Incremental graph cache, JS/TS workspaces + `tsconfig.json` `references`/`extends`, Rust/Py/Go/C/C++/Vue/Svelte, focus-scoped Tarjan SCC |
| `agyrs verify` | Noise-compacted build/test runner | Controlled `CI=1 NO_COLOR=1` capture, verbatim short passes, Cargo multi-target aggregation, root-cause & first-error source context extraction |
| `session-start` / `agyrs snapshot` | Fast workspace briefing (`SessionStart` hook) | `gix-odb` recent commits + concurrent `git status` (`Modified`/`Untracked`) + manifests & top-level tree + rule-cap warning |

### Windows Shell & Diagnostics Engine (`mcpServers.agyrs`)

| Tool (MCP / CLI) | Capability | Key Features |
| :--- | :--- | :--- |
| `exec` / `agyrs exec` | Foreground command execution | `bash`, `pwsh`, `python`, `wsl`; UTF-8/GB18030/UTF-16LE streaming decode; `options.verify_compact` compaction; automatic foreground-to-background handoff; named/JSON/stdin CLI modes |
| `exec_batch` | Parallel or sequential command gates | Concurrent runs or sequential gates (`concurrency: 1`, `fail_fast`, `omit_passing_output`, `options.verify_compact`) |
| `log_read` | Snapshot, byte paging & RE2 regex filtering | Spill-backed logs, dynamic compact screen fit, `read_hint` line-start jumps, bounded cross-page ANSI/GB18030 recovery |
| `job_start` / `job_wait` / `job_list` / `job_kill` | Managed background jobs | `ready.text` / `ready.port` (kernel TCP ownership check), `abort_on_text` / `abort_on_error`, graceful `CTRL_BREAK_EVENT` & process-tree cleanup |
| `doctor` / `wsl_doctor` / `port_listeners` / `file_locks` | Read-only Windows & WSL 2 diagnostics | Native CLI subcommands by default (`doctor`, `wsl-doctor`, `port-listeners`, `file-locks`, `audit`, `schema`), opt-in on MCP via `--tools` |

## Installation

### Option 1: Prebuilt Binaries (Recommended)

The Windows x86_64 release ZIP ships `agyrs.exe` and the plugin installer ([GitHub Releases](https://github.com/sbtxdy/agyrs/releases)). Linux and macOS users can build the portable code engine from source below.

### Option 2: Build from Source & Install as Antigravity Plugin

Requires **Rust 1.96+** (Edition 2024) and a C toolchain (for bundled Tree-sitter grammars):

```bash
git clone https://github.com/sbtxdy/agyrs.git
cd agyrs
```

**Windows (PowerShell)** — verifies version alignment, builds & lock-safe hot-swaps `agyrs.exe`, renders configs, and syncs `rules/` & `skills/` into `~/.gemini/config/plugins/agyrs/` (see [`plugin/README.md`](plugin/README.md) for optional flags such as `-SkipShell`, `-SkipChecks`, `-ShellBashPath`, `-Verify`):

```powershell
pwsh -File scripts/sync-plugin.ps1
```

**macOS / Linux**:

```bash
bash scripts/install-plugin.sh
```

## MCP Client Configuration

Minimal Windows unified MCP configuration (plugin templates under [`plugin/`](plugin/) also configure `--tools`, `--eager-tools`, `--ipc`, and default budgets):

```json
{
  "mcpServers": {
    "agyrs": {
      "command": "C:/path/to/agyrs.exe",
      "args": ["mcp", "--ipc"],
      "tools": {
        "batch_search": { "eager": true },
        "apply_edits": { "eager": true },
        "exec": { "eager": true }
      }
    }
  }
}
```

Optional `SessionStart` hook template: [`plugin/hooks.template.json`](plugin/hooks.template.json).

## Dual-Shell CLI Quickstart

```bash
agyrs snapshot .
agyrs outline crates/agyrs-mcp/src/cli/mod.rs --exported --signatures
agyrs search -w --role def --code-only "resolve_tool_cwd" -p crates
agyrs apply --json-file patch.json --dry-run --show-diff --syntax-check strict
agyrs diff-impact --base main...WORKTREE
agyrs dep-graph crates/agyrs-core/src/lib.rs --direction both
agyrs verify --timeout 120 cargo test --workspace
agyrs schema batch_search --pretty

# Windows shell & diagnostics CLI
agyrs doctor --json
agyrs port-listeners 8080 --check-excluded --json
agyrs file-locks "D:\path\to\file.lock" --json
printf '%s' '{"command":"echo ok"}' | agyrs exec --stdin-json
```

## Workspace Architecture & Verification

Full architecture rules, crate navigation, and module specifications live in [`AGENTS.md`](AGENTS.md) and [`specs/`](specs/):

- **Portable code engine (`unsafe_code = "forbid"`)**: `crates/agyrs-{core,verify,search,outline,edits,snapshot,analyze,mcp}` (portable binary `agyrs-code` on Unix/macOS).
- **Windows host & Win32 isolation**: `crates/agyrs-app` builds `agyrs.exe` combining the code engine with `crates/agyrs-shell`; all Win32 FFI is quarantined in `crates/agyrs-win32/src/win32/`.
- **Plugin & black-box suites**: `plugin/`, `skills/`, `scripts/`, `specs/`, and `tests/` (code, shell, and unified cross-engine black-box suites).

```bash
# Quick full-gate check (Windows: pwsh -File scripts/check.ps1 l3 -WithE2e / Unix: bash scripts/check.sh l3 --e2e)
node scripts/check-hygiene.mjs
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p agyrs-shell --test architecture --test contract_snapshot
cargo test --workspace
cargo build --release
node tests/run-blackbox-stress.mjs
# Windows:
node --test tests/unified-blackbox.mjs
AGYRS_SHELL_BIN="./target/release/agyrs.exe" node --test tests/shell-blackbox/run.mjs
```

See [`SECURITY.md`](SECURITY.md) for trust boundaries & audit redaction, and [`CONTRIBUTING.md`](CONTRIBUTING.md) for contribution gates.

## Attribution & License

Originated from a Rust rewrite and evolution of [**INK-Q/agy-fast**](https://github.com/INK-Q/agy-fast) (MIT License). Thanks to [INK-Q](https://github.com/INK-Q) for pioneering the Antigravity MCP acceleration workflow, batched tool design, strict context budgets, and visual identity.

Licensed under the [MIT License](LICENSE).
