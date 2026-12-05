---
name: agyrs-cli
description: Use the standalone `agyrs` CLI (`snapshot`, `search`, `outline`, `read`, `apply`, `checkpoint`, `verify`, `diff-impact`, `dep-graph`, `affected-tests`) without MCP tools, in subagents, shell sandboxes, or Unix pipelines for search, AST outlines/slices, atomic CAS edits with checkpoints, diff impact, dependency graphs, and compact verification.
---

# `agyrs` CLI Playbook (No-MCP / Shell Fallback)

Use this skill when **`agyrs` MCP tools are unavailable** (standalone CLI agents, subagents without MCP access, shell sandboxes, CI scripts, or Unix pipes). If `agyrs` MCP tools (`batch_search`, `quick_outline`, `apply_edits`) are already loaded in your session, prefer MCP directly for lower Windows latency and schema-checked calls.

## Command Selection

| Goal | Command | Notes |
| :--- | :--- | :--- |
| Orient in a repo / worktree (<50 ms) | `agyrs snapshot [DIR] [--stable-prefix]` | Static-first manifests + docs + 2-level tree, then Git status/commits (`2800 B` cap; `--stable-prefix` omits Git) |
| Map symbols / dirs / signatures | `agyrs outline [FLAGS] <PATHS...>` | 18 Tree-sitter + 14 lightweight formats; accepts dirs (auto compact `--view names`, up to 200 files), `-k/--kinds struct,fn`, `--signatures` skeleton (+ compact type fields), `-f` filter or exact `-s/--symbol Parent::member` |
| Read exact slices / symbols + `rev` | `agyrs read <LOCATORS...>` | Read exact line ranges (`file:10-40`), single-line windows (`file:42` / `file:42~8`), or symbol bodies (`file::Sym`) with `rev` hashes for `apply` |
| Fast search / glob / read-only git | `agyrs search [FLAGS] <PATTERN>` | Single query via flags (`--max-depth 1..=32`, `--role def\|ref`, `--code-only`, `-m count --enclosing`); 1–20 parallel queries via JSON |
| Atomic multi-file edits (1–100 files) | `agyrs apply --json-stdin\|--json-file <FILE>` | Two-phase CAS + reverse rollback + flat single-hunk shorthand or `hunks[]` + whole-line `endTarget`/`insert` + `--syntax-check strict\|warn` + `--rollback-on-verify-fail` + `[api-impact]` hint |
| Session checkpoint / diff / rollback | `agyrs checkpoint <mark\|list\|diff\|rollback>` | Manage resident IPC session edit checkpoints (`diff TARGET [--path FILE]...` and selective `rollback TARGET --path FILE --dry-run`) |
| AST git diff & caller blast radius | `agyrs diff-impact [FLAGS] [PATHS...]` | Symbol-level `+`/`-`/`[SIG CHANGED]` diff summary + cross-file caller scan (`--base ref\|a..b\|a...b\|main...WORKTREE`, `--with-tests`) |
| Suggest affected test commands | `agyrs affected-tests [FLAGS] [PATHS...]` | Suggest narrow Cargo/JS/Python/Go test commands for git diff or explicit paths (`--base`, `--cwd`, `--max-bytes`, `--timeout`) |
| Static module dependency graph | `agyrs dep-graph [FLAGS] <PATHS...>` | Zero-LSP deps/rdeps & focus-scoped cycles (TS/JS workspaces + tsconfig refs/extends, Rust, Py, Go, C/C++, Vue/Svelte; `-d deps` parses reachable subgraph only) |
| Noise-compacted build/test check | `agyrs verify [FLAGS] [--] <COMMAND...>` | Captures up to 8 MiB, folds green noise, extracts failure lines (`CI=1 NO_COLOR=1`) |
| Inspect MCP tool JSON schemas | `agyrs schema [TOOL] [--pretty]` | Sync zero-Tokio single-source JSON schema dump (accepts MCP tool name or CLI alias like `search`) |

## Core Usage Patterns

```bash
# 1. Instant workspace briefing
agyrs snapshot . --max-bytes 2800

# 2. AST directory maps, symbol outlines, API signatures and source excerpts
agyrs outline crates/agyrs-outline/src --kinds struct,enum,fn         # dir auto-uses compact names view
agyrs outline crates/agyrs-mcp/src/cli/mod.rs --exported --signatures
agyrs read src/huge.rs:1500-3000           # slice/page dense large files (files only)
agyrs outline src/a.ts src/b.ts -f "Service.handle"    # also supports Parent::member & path literals like /api/users
agyrs read src/a.ts::Service::handle src/b.ts::parseConfig           # read exact symbol bodies with revision IDs

# 3. Single search with whole-word, depth caps, glob filters, count+enclosing & read-only git
agyrs search -w --role def --code-only "resolve_tool_cwd" -p crates/agyrs-core
agyrs search -m count --enclosing -w "resolve_tool_cwd" -p crates
agyrs search -t glob --kind directory --max-depth 2 "*"
agyrs search -t glob -i --file-type ts "**/*,!tests/"
agyrs search -t glob --with-stats "crates/**/*.rs"
agyrs search -t git -- log --oneline -n 10

# 4. Parallel heterogeneous batch search (up to 20 queries)
agyrs search --json-stdin <<'EOF'
[
  { "type": "glob", "pattern": "**/*.rs", "withStats": true },
  { "type": "text", "pattern": "run_apply_edits", "wordBoundary": true, "enclosing": true }
]
EOF

# 5. Atomic multi-file edit: dry-run diff first, then commit
#    Hunk modes: endTarget replaces a whole-line range (pass endLine if multiple hits); insert=before|after inserts whole lines.
agyrs apply --dry-run --show-diff --json-stdin <<'EOF'
{
  "edits": [
    {
      "path": "src/config.rs",
      "hunks": [
        { "target": "const TIMEOUT: u64 = 30;", "replacement": "const TIMEOUT: u64 = 60;" }
      ]
    }
  ]
}
EOF

# Read exact symbols or hit windows; attach the returned rev to your next edit.
agyrs read src/config.rs::Config::new src/lib.rs:42~8
# Inspect or restore only this resident IPC session's changes after a named checkpoint.
agyrs checkpoint mark before-refactor
agyrs checkpoint diff before-refactor
agyrs checkpoint rollback before-refactor --path src/config.rs --dry-run
# Request test commands for a diff, or ask about a path before editing.
agyrs diff-impact --with-tests
agyrs affected-tests crates/agyrs-core/src/lib.rs

# 6. AST-level git diff impact & static module dependency graph
agyrs diff-impact --base main...WORKTREE                              # fork-point merge-base to current worktree (also: ref, a..b, a...b)
agyrs dep-graph crates/agyrs-core/src/lib.rs --direction both --depth 2 # use -d deps to parse only forward-reachable subgraph

# 7. Noise-compacted TDD / lint verification & schema introspection
agyrs verify --timeout 120 cargo test -p agyrs-mcp
agyrs schema batch_search --pretty                                     # inspect exact JSON schema without MCP
# Optional warm-index reuse: when host runs `agyrs mcp --ipc`, code CLI subcommands auto-reuse it (pass `--no-ipc` or `AGYRS_NO_IPC=1` to bypass).
```

## Exit Code & Stream Contract

- **`0` (stdout)**: Operation succeeded.
  - **Important for `apply --verify`**: Once edits commit atomically to disk, `apply` exits `0` even if inline `verify` reports `[FAIL]`—**unless `--rollback-on-verify-fail` is passed**, in which case edits are rolled back atomically and `apply` exits `1`.
- **`1` (stderr)**: Tool/business failure (search failed, file unreadable, CAS stale-file conflict, `apply` aborted or `bestEffort` partial failure, `verify` command failed/timed out).
- **`2` (stderr)**: CLI usage error, invalid flag, missing `--json-file`, or malformed JSON input.
- **`apply` effect headers (check before retrying)**:
  - `[effects: none]` — no files modified (abort or full rollback); fix inputs and safely retry.
  - `[effects: applied — edits committed; do NOT re-apply, fix forward]` — edits are on disk (exit `0` even if inline `verify` fails); never replay the old patch, fix forward.
  - `[effects: unknown — inspect disk state before retrying]` — incomplete rollback or I/O error; inspect disk and `git status` before retrying.

## Red Flags (Do Not Violate)

- **Never pass multiline source code through shell flags**: Always feed `apply` via `--json-file` or a **single-quoted** heredoc (`<<'EOF'`) so the shell never expands `$vars`, backticks, or backslashes.
- **Always use `--` before patterns or git flags starting with `-`**: e.g. `agyrs search -t git -- diff --stat` or `agyrs search -- "--dry-run"`.
- **Keep `--max-bytes` bounded in agent turns**: Default `16384 B` protects context windows; only raise `--max-bytes` when redirecting output to a file or filtering via pipe.
- **Never use `sed`/`perl`/`python` regex one-liners to patch source files** when `agyrs apply` is available.
