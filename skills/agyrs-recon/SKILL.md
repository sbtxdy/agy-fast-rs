---
name: agyrs-recon
description: Token-budgeted codebase reconnaissance and blast-radius mapping using `agyrs` (MCP or CLI). Use when onboarding to an unfamiliar repository or module, tracing symbol definitions and references, or scoping affected files before planning a refactor or feature.
---

# Codebase Recon & Blast-Radius Mapping (`agyrs`)

Use this workflow before planning or editing unfamiliar code. It works identically with **`agyrs` MCP tools** (preferred when loaded) or **`agyrs` CLI** (fallback in no-MCP environments).

## 4-Step Recon Protocol

### 1. Orient Once (Zero Shell Churn)
- **MCP**: Read the injected `SessionStart` snapshot already in context.
- **CLI**: Run `agyrs snapshot [DIR]`.
- Extract: repo language/tooling, build/test scripts, top-level module layout, and current Git branch/dirty files. Do **not** run redundant `ls`, `find`, `git status`, or `cat package.json` calls.

### 2. Broad-to-Narrow File & Hit Discovery
- Pack 2–6 independent probes into **one** batched call instead of serial searches:
  - Use `type: "glob"` with `kind: "directory"` + `maxDepth` (`1..=32`, `--max-depth`) to discover module boundaries cleanly, and `withStats: true` to discover candidate files **and their line counts** before opening anything.
  - Use `outputMode: "summary"`, `"files_with_matches"`, or `"count"` (combine `count` with `enclosing: true` for per-file top symbol hit counts) for wide text/regex scans first.
  - Narrow noise immediately with `glob` exclusions (`"*.ts,!*.test.ts,!tests/"` including `!dir/` subtrees), `caseSensitive: false` (`-i`), `fileType`, or `maxDepth`.
  - Pass `includeIgnored: true` only when intentionally inspecting `dist/`, `build/`, or generated output.
- **Shared-prefix path folding**: When multi-file results share a deep common directory, output automatically folds the common prefix into `[Base: "<prefix>"]` followed by short relative paths to save tokens.

### 3. AST-Guided Navigation (`outline` + `enclosing` + `dep_graph` + `diff_impact`)
- **Files `<=800` lines**: Read directly in full (in parallel for related files).
- **Unfamiliar directories & large files (`>800` lines)**: Pass a directory directly to `quick_outline({ paths: ["src/module"] })` / `agyrs outline src/module` for a single-turn compact `names` map of its exported surface (up to 200 files; auto-falls back to all symbols if internal-only; pass `kinds: "struct,enum,fn"` to narrow by symbol type or `view: "standard"` for line ranges). For specific large files, run `quick_outline` / `agyrs outline <files...> --exported --signatures` for API skeletons (including compact field/variant previews), use `startLine`/`endLine` (`--start-line`/`--end-line`, files only) to slice or follow omitted-footer pagination on dense multi-thousand-line files, or pass `filter` (`Parent.member` / `Parent::member`, `/regex/`, or path literals like `/api/users`) or exact `symbols[]` (up to 40 names / `Parent::member`, CLI `-s`/`--symbol`, mutually exclusive with `filter`; folds zero-hit files in multi-file `includeBody` runs) + `includeBody: true` (`--body`) to pull merged symbol bodies in 1 turn.
- **Tracing a symbol across the repo**: Run `batch_search` / `agyrs search -w --enclosing <symbol>` with `enclosingRole: "def"|"ref"` (`--role`) and `excludeComments`/`excludeStrings` (`--code-only`) to isolate definitions vs real code callers without comment/string noise.
- **Mapping cross-file architecture & cycles**: Call `dep_graph` (lazy MCP or `agyrs dep-graph <paths>`) to inspect upstream dependencies (including JS/TS monorepo `package.json` `workspaces` / `pnpm-workspace.yaml` and `tsconfig.json` `references`/`extends`/`.d.ts`), downstream reverse imports, and focus-scoped circular dependencies (filtering Rust parent-child `mod`/`super::` pairs) without spinning up an LSP; use `direction: "deps"` to parse only the forward-reachable subgraph on demand.
- **Scoping active git changes / PRs**: Call `diff_impact` (lazy MCP or `agyrs diff-impact`; `base` accepts `ref`, `a..b`, `a...b`, or `main...WORKTREE` for merge-base to worktree) to see added/removed/modified AST symbols, `[SIG CHANGED]` alerts, and impacted cross-file callers in one call.

### 4. Produce a Blast-Radius Map Before Any Edit
Before writing code, summarize your verified findings concisely:
- **Entrypoints & definitions**: `file:Lstart-Lend`
- **Callers / consumers**: affected modules and tests
- **Locked edit scope**: exact list of files allowed to change (and explicitly excluded areas)
- **Fastest verification command**: narrowest unit/typecheck command (`<15s`) + full regression command

## Batched Recon Trajectory

Copy this single-call `batch_search` template to map module directories, candidate source files with line counts, and symbol hit distribution in one round-trip:

```json
{
  "cwd": "/abs/path/to/repo", // e.g. "D:/projects/repo" on Windows
  "queries": [
    { "type": "glob", "pattern": "*", "kind": "directory", "maxDepth": 2 },
    { "type": "glob", "pattern": "**/*.rs", "withStats": true },
    { "type": "text", "pattern": "targetSymbol", "wordBoundary": true, "outputMode": "summary" }
  ]
}
```

- Query 1 maps top-level/module directory structure without shell `ls`/`find`.
- Query 2 returns matching source files with line counts so you can decide between direct read (`<=800` lines) vs `quick_outline`.
- Query 3 reveals whole-word hit distribution per file before pulling content matches (shared deep prefixes auto-fold under `[Base: "<prefix>"]`).

## Coverage Honesty & Red Flags (Stop & Correct)

- **Never claim exhaustive coverage ("no other callers") when `[incomplete scan: ...; matches are a lower bound]` appears** at the top of output (triggered by skipping `>2 MiB` files, unreadable paths, non-UTF-8 encodings, or scan budgets). First narrow `path`/`glob`, pass an explicit `encoding`, or target an oversized file directly via `path: "<file>"` (single-file limit: `50 MiB`).
- **Never run unconstrained `outputMode: "content"` searches across a whole repo** before checking hit volume with `summary` or `count`.
- **Never page through a 2,000-line file in arbitrary 200-line chunks**: Run `outline` once, then read full symbol-bounded ranges.
- **Never claim a symbol has "no other callers"** without running a whole-word (`wordBoundary` / `-w`) search across the workspace (including tests and configs).
- **Never mutate files during recon**: Recon is strictly read-only until scope is locked.
