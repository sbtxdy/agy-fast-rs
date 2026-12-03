# Contributing to `agyrs`

Thank you for your interest in contributing to `agyrs`!

## Prerequisites

- **Rust**: `1.96+` (Edition 2024)
- **C toolchain**: Required to compile the bundled Tree-sitter C grammars
- **Node.js**: `20+` (for the zero-dependency E2E black-box test suites in `tests/`)
- **Git**: Required for `diff_impact`, `snapshot`, and `batch_search` (`type: "git"`) tests
- **Windows + Git for Windows** (for `agyrs-shell` tests; optional WSL 2 for full WSL E2E coverage, or set `AGYRS_SHELL_SKIP_WSL_TESTS=1`)

## Architecture & SDD Discipline

Before making structural changes, read [`AGENTS.md`](AGENTS.md) and the relevant module spec under [`specs/`](specs/). Key hard constraints enforced across the workspace:

1. **Code Engine (`crates/agyrs-{core,verify,search,outline,edits,snapshot,analyze,mcp}`)**:
   - `unsafe_code = "forbid"` and zero `#[allow(...)]` attributes in production code.
   - `agyrs-core` must have zero Tree-sitter dependencies and zero upper-layer tool schemas.
   - `agyrs-search`, `agyrs-edits`, and `agyrs-analyze` must not depend on `agyrs-outline` in `[dependencies]`; consume AST exclusively via `Arc<dyn agyrs_core::AstAnalyzer>`.
   - Keep `crates/agyrs-mcp/src/tools.rs`, `cli/`, `cli/help.rs`, and `contract_tests.rs` in strict sync.
2. **Windows Shell & Unified Host (`crates/agyrs-shell`, `crates/agyrs-win32`, `crates/agyrs-app`)**:
   - Strict 7-tier acyclic DAG, `unsafe` quarantined strictly inside `crates/agyrs-win32/src/win32/`, zero `#[allow(clippy::...)]`, `MAX_PROD_LINES = 700` across `agyrs-shell`/`agyrs-win32`/`agyrs-app`, 1:1 `crates/agyrs-shell/docs/REPO_MAP.md` sync, and workspace reverse-dependency boundaries (enforced by `cargo test -p agyrs-shell --test architecture`).
   - Hand-authored inline MCP schemas within byte budgets (`cargo test -p agyrs-shell --test contract_snapshot` and `agyrs-app` unified registry tests).
   - Keep `#[cfg(windows)]` module gating clean so Linux/macOS workspace builds pass with zero Windows dependencies.
3. **Version Alignment & Formatting**:
   - Keep `Cargo.toml` `[workspace.package].version` aligned with `plugin/plugin.json`.
   - Use UTF-8 (no BOM) with LF line endings for source and Markdown files.
   - Keep `AGENTS.md`, `plugin/rules/AGENTS.*.md`, and all `skills/*/SKILL.md` under Antigravity's `24,000 B` cap.

## Verification Checklist

Run all gates before opening a pull request:

```bash
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p agyrs-shell --test architecture --test contract_snapshot
cargo test --workspace
cargo build --release   # Windows: target/release/agyrs.exe; Linux/macOS: target/release/agyrs-code
node tests/run-blackbox-stress.mjs
# On Windows:
node --test tests/unified-blackbox.mjs
AGYRS_SHELL_BIN="./target/release/agyrs.exe" node --test tests/shell-blackbox/run.mjs
```

## License

By contributing, you agree that your contributions will be licensed under the [MIT License](LICENSE).
