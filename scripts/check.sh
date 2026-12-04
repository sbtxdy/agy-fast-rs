#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

LEVEL="${1:-l1}"
shift || true

has_cmd() { command -v "$1" >/dev/null 2>&1; }

run_crate_tests() {
  local crate="$1"
  local lib_only="${2:-false}"
  local bin_only="false"
  [[ ! -f "crates/$crate/src/lib.rs" ]] && bin_only="true"

  if [[ "$lib_only" == "true" ]]; then
    if [[ "$bin_only" == "true" ]]; then
      if has_cmd cargo-nextest; then cargo nextest run -p "$crate" --bins --status-level fail
      else cargo test -p "$crate" --bins; fi
    else
      if has_cmd cargo-nextest; then cargo nextest run -p "$crate" --lib --status-level fail
      else cargo test -p "$crate" --lib; fi
    fi
  else
    if has_cmd cargo-nextest; then cargo nextest run -p "$crate" --status-level fail
    else cargo test -p "$crate"; fi
  fi
}

case "$LEVEL" in
  hygiene)
    node scripts/check-hygiene.mjs
    ;;
  l1)
    CRATE="${1:-}"
    if [[ -z "$CRATE" ]]; then
      echo "Usage: bash scripts/check.sh l1 <crate-name>" >&2
      exit 2
    fi
    cargo check -p "$CRATE"
    run_crate_tests "$CRATE" true
    ;;
  l2)
    CRATE="${1:-}"
    if [[ -z "$CRATE" ]]; then
      echo "Usage: bash scripts/check.sh l2 <crate-name>" >&2
      exit 2
    fi
    cargo clippy -p "$CRATE" --all-targets -- -D warnings
    run_crate_tests "$CRATE" false
    cargo fmt -p "$CRATE" -- --check
    node scripts/check-hygiene.mjs
    ;;
  l3)
    WITH_E2E="false"
    if [[ $# -gt 1 || ( $# -eq 1 && "${1:-}" != "--e2e" ) ]]; then
      echo "Usage: bash scripts/check.sh l3 [--e2e]" >&2
      exit 2
    fi
    [[ "${1:-}" == "--e2e" ]] && WITH_E2E="true"
    node scripts/check-hygiene.mjs
    cargo fmt --all -- --check
    cargo clippy --workspace --all-targets -- -D warnings
    cargo test -p agyrs-shell --test architecture --test contract_snapshot
    if has_cmd cargo-nextest; then
      cargo nextest run --workspace --status-level fail
    else
      cargo test --workspace
    fi
    if has_cmd cargo-machete; then
      cargo machete
    fi
    if [[ "$WITH_E2E" == "true" ]]; then
      cargo build --release
      if [[ -x "./target/release/agyrs.exe" ]]; then
        node scripts/prefix-budget.mjs --bin "./target/release/agyrs.exe"
      else
        node scripts/prefix-budget.mjs --bin "./target/release/agyrs-code"
      fi
      node tests/run-blackbox-stress.mjs
      if [[ "$(uname -s)" == MINGW* || "$(uname -s)" == MSYS* || "$(uname -s)" == CYGWIN* ]]; then
        node --test tests/unified-blackbox.mjs
        AGYRS_SHELL_BIN="./target/release/agyrs.exe" node --test tests/shell-blackbox/run.mjs
      fi
    fi
    ;;
  *)
    echo "Usage: bash scripts/check.sh <l1|l2|l3|hygiene> [crate|--e2e]" >&2
    exit 2
    ;;
esac
