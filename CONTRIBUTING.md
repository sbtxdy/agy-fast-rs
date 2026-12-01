# Contributing to `agy-fast-rs`

Thank you for your interest in contributing to `agy-fast-rs`!

## Prerequisites

- **Rust**: `1.96+` (Edition 2024)
- **C toolchain**: Required to compile the bundled Tree-sitter C grammars
- **Node.js**: `20+` (for the zero-dependency E2E black-box test suite in `tests/`)
- **Git**: Required for `diff_impact`, `snapshot`, and `batch_search` (`type: "git"`) tests

## Architecture & Code Discipline

Before making structural changes, please read [`AGENTS.md`](AGENTS.md). Key hard constraints enforced across the workspace:

1. **Star-Topology Isolation**:
   - `agy-core` must have zero Tree-sitter dependencies and zero upper-layer tool schemas.
   - `agy-search`, `agy-edits`, and `agy-analyze` must not depend on `agy-outline` in `[dependencies]`; consume AST capabilities exclusively via `Arc<dyn agy_core::AstAnalyzer>`.
2. **Safety & Lint Zero-Tolerance**:
   - `unsafe_code = "forbid"` workspace-wide.
   - Zero `#[allow(...)]` attributes in production code.
   - `cargo clippy --workspace --all-targets -- -D warnings` must pass cleanly.
3. **Anti-Drift Contracts**:
   - Whenever adding or modifying tool parameters, keep `crates/agy-mcp/src/tools.rs`, `crates/agy-mcp/src/cli/`, `crates/agy-mcp/src/cli/help.rs`, and `crates/agy-mcp/src/contract_tests.rs` in sync.
   - Keep `Cargo.toml` workspace version aligned with `plugin/plugin.json`.
4. **File Formatting**:
   - Use UTF-8 (no BOM) with LF line endings for source and Markdown files.

## Verification Checklist

Run all gates before opening a pull request:

```bash
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release
node tests/run-blackbox-stress.mjs
```

## License

By contributing, you agree that your contributions will be licensed under the [MIT License](LICENSE).
