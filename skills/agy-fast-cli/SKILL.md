---
name: agy-fast-cli
description: Use the standalone `agy-fast` CLI (`snapshot`, `search`, `outline`, `apply`, `verify`, `diff-impact`, `dep-graph`) in environments without `agy-fast` MCP tools, in subagents or shell sandboxes, or in Unix pipelines for fast codebase search, AST outlines/signatures/bodies, atomic multi-file CAS edits, git diff impact analysis, static dependency graphs, and noise-compacted verification.
---

# `agy-fast` CLI Playbook (No-MCP / Shell Fallback)

Use this skill when **`agy-fast` MCP tools are unavailable** (standalone CLI agents, subagents without MCP access, shell sandboxes, CI scripts, or Unix pipes). If `agy-fast` MCP tools (`batch_search`, `quick_outline`, `apply_edits`) are already loaded in your session, prefer MCP directly for lower Windows latency and schema-checked calls.

## Command Selection

| Goal | Command | Notes |
| :--- | :--- | :--- |
| Orient in a repo / worktree (<50 ms) | `agy-fast snapshot [DIR]` | Git branch/dirty/commits + manifests + docs + 2-level tree (`2800 B` cap) |
| Map symbols / signatures / bodies | `agy-fast outline [FLAGS] <PATHS...>` | 18 Tree-sitter + 12 lightweight formats; `--signatures` skeleton (+ compact type fields), `--body` symbol read, `-f Parent.member`/`Parent::member` |
| Fast search / glob / read-only git | `agy-fast search [FLAGS] <PATTERN>` | Single query via flags (`--max-depth 1..=32`, `--role def\|ref`, `--code-only`, `-m count --enclosing`); 1–20 parallel queries via JSON |
| Atomic multi-file edits (1–50 files) | `agy-fast apply --json-stdin\|--json-file <FILE>` | Two-phase CAS + reverse rollback + whole-line `endTarget`/`insert` + `--syntax-check strict\|warn` + `--rollback-on-verify-fail` |
| AST git diff & caller blast radius | `agy-fast diff-impact [FLAGS] [PATHS...]` | Symbol-level `+`/`-`/`[SIG CHANGED]` diff summary + cross-file caller scan (`--base ref\|a..b\|a...b\|main...WORKTREE`) |
| Static module dependency graph | `agy-fast dep-graph [FLAGS] <PATHS...>` | Zero-LSP deps/rdeps & focus-scoped cycles (TS/JS workspaces + tsconfig refs/extends, Rust, Py, Go, C/C++, Vue/Svelte; `-d deps` parses reachable subgraph only) |
| Noise-compacted build/test check | `agy-fast verify [FLAGS] [--] <COMMAND...>` | Captures up to 8 MiB, folds green noise, extracts failure lines (`CI=1 NO_COLOR=1`) |

## Core Usage Patterns

```bash
# 1. Instant workspace briefing
agy-fast snapshot . --max-bytes 2800

# 2. AST symbol outlines, API signatures (+ compact type fields), or targeted single-method body extraction
agy-fast outline crates/agy-mcp/src/cli/mod.rs --exported --signatures
agy-fast outline src/a.ts src/b.ts -f "Service.handle" --include-body    # also supports Parent::member & path literals like /api/users

# 3. Single search with whole-word, depth caps, glob filters, count+enclosing & read-only git
agy-fast search -w --role def --code-only "resolve_tool_cwd" -p crates/agy-core
agy-fast search -m count --enclosing -w "resolve_tool_cwd" -p crates
agy-fast search -t glob --kind directory --max-depth 2 "*"
agy-fast search -t glob -i --file-type ts "**/*,!tests/"
agy-fast search -t glob --with-stats "crates/**/*.rs"
agy-fast search -t git -- log --oneline -n 10

# 4. Parallel heterogeneous batch search (up to 20 queries)
agy-fast search --json-stdin <<'EOF'
[
  { "type": "glob", "pattern": "**/*.rs", "withStats": true },
  { "type": "text", "pattern": "run_apply_edits", "wordBoundary": true, "enclosing": true }
]
EOF

# 5. Atomic multi-file edit: dry-run diff first, then commit
#    Hunk modes: endTarget replaces a whole-line range (pass endLine if multiple hits); insert=before|after inserts whole lines.
agy-fast apply --dry-run --show-diff --json-stdin <<'EOF'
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

# 6. AST-level git diff impact & static module dependency graph
agy-fast diff-impact --base main...WORKTREE                              # fork-point merge-base to current worktree (also: ref, a..b, a...b)
agy-fast dep-graph crates/agy-core/src/lib.rs --direction both --depth 2 # use -d deps to parse only forward-reachable subgraph

# 7. Noise-compacted TDD / lint verification
agy-fast verify --timeout 120 cargo test -p agy-mcp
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
- **Always use `--` before patterns or git flags starting with `-`**: e.g. `agy-fast search -t git -- diff --stat` or `agy-fast search -- "--dry-run"`.
- **Keep `--max-bytes` bounded in agent turns**: Default `9800 B` protects context windows; only raise `--max-bytes` when redirecting output to a file or filtering via pipe.
- **Never use `sed`/`perl`/`python` regex one-liners to patch source files** when `agy-fast apply` is available.
