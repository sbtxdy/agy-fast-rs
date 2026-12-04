# Contributing to `agyrs`

Thank you for your interest in contributing to `agyrs`!

## Prerequisites

- **Rust**: `1.96+` (Edition 2024)
- **C toolchain**: Required to compile the bundled Tree-sitter C grammars
- **Node.js**: `20+` (for the zero-dependency E2E black-box test suites in `tests/`)
- **Git**: Required for `diff_impact`, `snapshot`, and `batch_search` (`type: "git"`) tests
- **Windows + Git for Windows** (for `agyrs-shell` tests; optional WSL 2 for full WSL E2E coverage, or set `AGYRS_SHELL_SKIP_WSL_TESTS=1`)

## Architecture & SDD Discipline

Before making structural changes, read [`AGENTS.md`](AGENTS.md) and the relevant module spec under [`specs/`](specs/). Hard structural boundaries (dependency isolation, `unsafe_code = "forbid"`, zero production `#[allow(...)]`, `FreeConsole`/`AttachConsole` isolation, 7-tier `agyrs-shell` DAG, file size caps, UTF-8/LF, version lockstep, and Schema budgets) are enforced automatically by `node scripts/check-hygiene.mjs`, `cargo test -p agyrs-shell --test architecture --test contract_snapshot`, and `node scripts/prefix-budget.mjs`.

## Verification Checklist

Run all gates before opening a pull request (or use `pwsh -File scripts/check.ps1 l3 -WithE2e` / `bash scripts/check.sh l3 --e2e`):

```bash
node scripts/check-hygiene.mjs
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p agyrs-shell --test architecture --test contract_snapshot
cargo test --workspace
cargo build --release   # Windows: target/release/agyrs.exe; Linux/macOS: target/release/agyrs-code
node scripts/prefix-budget.mjs
node tests/run-blackbox-stress.mjs
# On Windows:
node --test tests/unified-blackbox.mjs
AGYRS_SHELL_BIN="./target/release/agyrs.exe" node --test tests/shell-blackbox/run.mjs
```

## License

By contributing, you agree that your contributions will be licensed under the [MIT License](LICENSE).
