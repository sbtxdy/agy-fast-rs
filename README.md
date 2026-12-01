# agy-fast-rs

**English** | [简体中文](README.zh-CN.md)

[![CI](https://github.com/sbtxdy/agy-fast-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/sbtxdy/agy-fast-rs/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/sbtxdy/agy-fast-rs)](https://github.com/sbtxdy/agy-fast-rs/releases)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-1.96%2B%20(Edition%202024)-orange.svg)](Cargo.toml)

A high-performance, single-binary Rust **dual-shell (MCP server + CLI)** workspace accelerator for AI coding agents. Zero external `rg`, LSP, or runtime dependencies — one native `agy-fast` binary powers persistent MCP stdio tools, standalone CLI subcommands, `SessionStart` hooks, and companion Agent Skills.

> **Origin**: Started as a ground-up Rust rewrite of [INK-Q/agy-fast](https://github.com/INK-Q/agy-fast) (Node.js, MIT License), and further evolved through multiple iterations into an 8-crate native engine with a live RAM workspace index, 18 compiled Tree-sitter grammars, transactional multi-file CAS edits with auto-rollback, `diff_impact`, `dep_graph`, and a full dual-shell CLI.

## Why `agy-fast`?

AI coding agents burn most of their latency and token budget on serial shell calls, oversized raw file dumps, noisy build logs, and fragile line-by-line patches. `agy-fast` collapses those multi-turn loops into bounded, AST-aware native operations:

- **Persistent Live Workspace Engine (MCP mode)**: OS file watcher (`notify`) + 16-shard parallel Trigram inverted index + 256 MiB LRU content cache + 64 MiB `FileAstCache` + synchronous write-through invalidation on edits.
- **Zero-LSP Structural Intelligence**: 18 compiled Tree-sitter grammars + 12 lightweight format scanners power symbol outlines, API signature skeletons, AST comment/string noise filtering, `diff_impact` caller blast-radius analysis, and `dep_graph` static module/cycle analysis.
- **Transactional Multi-File Edits**: Two-phase atomic Compare-And-Swap (CAS) across 1–50 files with 256-slot cross-process write locks, Tree-sitter net-new syntax gates, reverse rollback, UTF-16 BOM / CRLF fidelity, and optional inline verification with auto-rollback.
- **Strict Context-Window Hygiene**: Every response enforces a UTF-8 char-boundary byte ceiling (default `9800 B`), shared-prefix `[Base: "..."]` path folding, coverage-honesty banners (`[incomplete scan: ...]`), and explicit `[effects: ...]` edit status headers.

## Capabilities

| Tool (MCP / CLI) | What It Does | Key Highlights |
| :--- | :--- | :--- |
| `batch_search` / `agy-fast search` | Parallel text, regex, glob, and read-only `git` search | In-process ripgrep crates (`ignore` + `grep-*`), live RAM trigram pruning in MCP, fused single-pass multi-query scan in CLI, `enclosing` AST def/ref & comment/string exclusion, `kind: directory`, `maxDepth`, mixed UTF-8/UTF-16/GB18030 decoding |
| `quick_outline` / `agy-fast outline` | Fast AST symbol outlines, API signatures, and targeted body reads | 18 Tree-sitter languages (TS/TSX/JS/Rust/Py/Go/C/C++/Java/C#/HTML/CSS/JSON/TOML/YAML/Bash/PHP/Ruby) + 12 lightweight formats (MD/Vue/Svelte/SQL/Kotlin/Swift/etc.), `Parent.member`/`Parent::member` filters, `--signatures`, `--body` |
| `apply_edits` / `agy-fast apply` | Atomic multi-file patching, renames, creates, and deletes | 1–50 files, Rayon-parallel planning/CAS/staging, whole-line `endTarget` & `insert: before\|after`, regex `$1`/`\1`, `syntaxCheck: off\|warn\|strict`, `verify` + `rollbackOnVerifyFail` |
| `diff_impact` / `agy-fast diff-impact` | AST-level git diff summary & cross-file caller blast radius | Pure-Rust `gix-odb` blob reads (transparent fallback to `git cat-file --batch`), `base` supports `ref`, `a..b`, `a...b`, `main...WORKTREE`, tracks untracked code files & constructor callers |
| `dep_graph` / `agy-fast dep-graph` | Zero-LSP static module dependency graph & cycle detection | Incremental per-repo graph in MCP, JS/TS workspaces (`package.json`/`pnpm-workspace.yaml`) & `tsconfig.json` `references`/`extends`, Rust/Py/Go/C/C++/Vue/Svelte, focus-scoped Tarjan SCC cycles |
| `agy-fast verify` | Noise-compacted build/test runner & failure extractor | Captures up to 8 MiB with `CI=1 NO_COLOR=1`, preserves short passes verbatim, aggregates Cargo multi-target summaries, extracts failure root-cause lines within budget |
| `session-start` / `agy-fast snapshot` | Instant workspace briefing (`<50 ms`, `2800 B` cap) | Pure-Rust `gix-odb` recent commits + concurrent `git status` (split Modified/Untracked) + unified single-pass manifest & 2-level tree |

## Performance Snapshot (v0.4.0)

Measured on a 520k-LOC real-world monorepo + this repository with **100% byte-exact SHA-256 parity** against baseline outputs:

| Operation | Cold / Baseline | Warm MCP (`WorkspaceEngine`) | Speedup |
| :--- | ---: | ---: | ---: |
| `diff_impact HEAD~3..HEAD` | 2,245 ms | **1.65 ms** | **1,360×** |
| `dep_graph --direction both` | 747 ms | **3.06 ms** | **244×** |
| `batch_search` (10 mixed queries) | 1,123 ms | **7.21 ms** | **155×** |
| 4-tool concurrent MCP burst | 2,744 ms | **15.57 ms** | **176×** |
| External disk edit detection (`notify`) | — | **1.28 ms median** (15/15 hit) | Live |

Cold CLI scans and multi-file edits also gained **2.2×–9.8×** via parallel directory walks, fused multi-query scanning, `gix-odb` object reads, and Rayon-parallel CAS staging.

## Installation

### Option 1: Prebuilt Binaries (Recommended)

Download the archive for your platform (`windows-x86_64`, `linux-x86_64`, `macos-aarch64`, `macos-x86_64`) from [GitHub Releases](https://github.com/sbtxdy/agy-fast-rs/releases), extract `agy-fast` (or `agy-fast.exe`), and put it on your `PATH`.

### Option 2: Install via Cargo

Requires **Rust 1.96+** (Edition 2024) and a C compiler for Tree-sitter grammars:

```bash
cargo install --git https://github.com/sbtxdy/agy-fast-rs agy-mcp
agy-fast --version
```

### Option 3: Build from Source & Install as Antigravity Plugin

```bash
git clone https://github.com/sbtxdy/agy-fast-rs.git
cd agy-fast-rs
```

**Windows (PowerShell)** — checks, builds release binary, safely swaps locked `.exe`, renders `mcp_config.json`/`hooks.json`, and syncs `rules/` & `skills/`:

```powershell
pwsh -File scripts/sync-plugin.ps1
```

**macOS / Linux**:

```bash
bash scripts/install-plugin.sh
```

> Pass `-SkipChecks` / `--skip-checks` to skip clippy/tests during quick reinstalls, or `-BinaryPath <path>` / `--binary <path>` to install a downloaded release binary directly without compiling.

## MCP Client Configuration

Running `agy-fast` with no subcommand (or with `--tools ...`) starts the MCP stdio server (supports both NDJSON and `Content-Length` framing).

### Generic MCP Config (Antigravity / Claude Code / Cursor / Codex)

```json
{
  "mcpServers": {
    "fast": {
      "command": "/absolute/path/to/agy-fast",
      "args": [
        "--tools",
        "batch_search,apply_edits,quick_outline,diff_impact,dep_graph"
      ],
      "env": {
        "AGY_FAST_MAX_INLINE_BYTES": "9800"
      }
    }
  }
}
```

### Optional `SessionStart` Hook (Antigravity)

See [`plugin/hooks.template.json`](plugin/hooks.template.json):

```json
{
  "agy-fast-snapshot": {
    "SessionStart": [
      {
        "type": "command",
        "command": "/absolute/path/to/agy-fast session-start",
        "timeout": 5
      }
    ]
  }
}
```

## Dual-Shell CLI Quickstart

Exit codes are strict: `0` = success (stdout), `1` = tool/business failure (stderr), `2` = CLI usage / JSON parse error (stderr).

```bash
# Instant workspace snapshot (<50ms)
agy-fast snapshot .

# AST exported API signatures with compact struct/interface field previews
agy-fast outline crates/agy-mcp/src/cli/mod.rs --exported --signatures

# Pull a single method body by qualified path
agy-fast outline crates/agy-core/src/lib.rs -f "AstAnalyzer::check_syntax" --body

# Code-only symbol definition search (ignores comments & strings)
agy-fast search -w --role def --code-only "resolve_tool_cwd" -p crates

# Directory layout discovery & read-only git queries
agy-fast search -t glob --kind directory --max-depth 2 "*"
agy-fast search -t git -- log --oneline -n 10

# Heterogeneous parallel batch search (up to 20 queries)
agy-fast search --json-stdin < queries.json

# Dry-run diff gate + strict AST syntax check + atomic edit with auto-rollback verify
agy-fast apply --json-file patch.json --dry-run --show-diff --syntax-check strict
agy-fast apply --json-file patch.json --verify "cargo test -p agy-core" --rollback-on-verify-fail

# AST git diff impact (merge-base to current worktree) & static module dependency graph
agy-fast diff-impact --base main...WORKTREE
agy-fast dep-graph crates/agy-core/src/lib.rs --direction both

# Noise-compacted build/test verification
agy-fast verify --timeout 120 cargo test --workspace
```

## Workspace Architecture

Star-topology Cargo workspace enforcing `unsafe_code = "forbid"`, zero production `#[allow(...)]`, and strict C-grammar isolation (`agy-search`, `agy-edits`, and `agy-analyze` depend only on `Arc<dyn agy_core::AstAnalyzer>`, never on `agy-outline`):

- `crates/agy-core` — L0 core: `WorkspaceEngine` (`notify`, 16-shard `TrigramIndex`, `FileAstCache`), `AstAnalyzer` trait, budget/UTF-8 truncation, zero-copy multi-encoding, path/MSYS guards, read-only git hardening, shared `lex`/`toml` helpers
- `crates/agy-verify` — L1 command runner (`CI=1 NO_COLOR=1`, 8 MiB capture) and failure-log compactor
- `crates/agy-search` — `batch_search`: RAM trigram-indexed scan, parallel walk, fused multi-query I/O, AST filter/enclosing
- `crates/agy-outline` — `quick_outline` & `TreeSitterAstAnalyzer` (18 Tree-sitter + 12 lightweight formats)
- `crates/agy-edits` — `apply_edits` two-phase atomic CAS engine, 256-slot write locks, syntax gate, rollback
- `crates/agy-analyze` — `diff_impact` (`gix-odb` + callers) & `dep_graph` (incremental graph + Tarjan SCC)
- `crates/agy-snapshot` — `session-start` hook & `snapshot` CLI (`gix-odb` commits + single-pass tree/manifest)
- `crates/agy-mcp` — Dual-shell binary (`agy-fast`), single `TOOL_SPECS` SSOT, MCP stdio server, CLI parser & contract tests
- `plugin/` — Antigravity plugin manifest (`plugin.json`), SVG logo, and path-independent config templates
- `rules/` & `skills/` — Portable tool-routing rules (`rules/AGENTS.md`) and 3 companion Agent Skills (`agy-fast-cli`, `agy-fast-recon`, `agy-fast-atomic-refactor`)
- `tests/` — Zero-dependency E2E black-box regression & stress suite (S1–S11)

See [`AGENTS.md`](AGENTS.md) for architecture invariants and [`CONTRIBUTING.md`](CONTRIBUTING.md) for contributor guidelines.

## Development & Verification

```bash
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release
node tests/run-blackbox-stress.mjs --json
```

## Acknowledgments

This project started as a Rust rewrite of [**INK-Q/agy-fast**](https://github.com/INK-Q/agy-fast) (MIT License) and grew through multiple rounds of architectural and feature iterations. Special thanks to [INK-Q](https://github.com/INK-Q) for pioneering the Antigravity MCP accelerator design, batched tool primitives (`batch_search`, `apply_edits`, `quick_outline`, `SessionStart` snapshot), inline byte-budget discipline, and visual identity.

## License

Licensed under the [MIT License](LICENSE).
