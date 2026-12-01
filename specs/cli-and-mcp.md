# Spec: Dual-Shell MCP/CLI, Standalone Verify & Workspace Snapshot

> Status: Active Baseline (v0.4.0)
> Domain: `crates/agy-mcp/src/`, `crates/agy-verify/src/`, `crates/agy-snapshot/src/`

## 1. Problem Statement

One native `agy-fast` binary must serve three distinct runtime profiles cleanly: (1) a long-lived concurrent MCP stdio server with strict tool-schema token budgets, (2) a fast one-shot CLI for subagents/scripts with predictable exit codes, and (3) a `<50 ms` fail-open `SessionStart` workspace snapshot hook plus a noise-compacted `verify` runner. Any drift between MCP schemas, CLI flags, help docs, or plugin manifests breaks agent routing and wastes context.

## 2. Success Metrics

- **MCP schema byte budgets** (enforced in `contract_tests.rs`):
  - Eager tools: `batch_search <= 1570 B`, `apply_edits <= 1490 B`, `quick_outline <= 880 B` (eager total `<= 3860 B`).
  - Lazy tools: `diff_impact <= 640 B`, `dep_graph <= 725 B` (lazy total `<= 1340 B`).
- **Startup & exit guarantees**: `--version`, `--help`, and usage errors skip Tokio entirely; CLI and `session-start` exit immediately after flushing stdio without hanging on unclosed pipes; `session-start` stays `<= 2_800 B` UTF-8 (`MAX_SNAPSHOT_BYTES`) with `800 ms` Git timeout (`DEFAULT_SNAPSHOT_GIT_TIMEOUT_MS`).
- **Verify capture & retention**: Captures up to `8 MiB` (`VERIFY_MAX_CAPTURE_BYTES`) with `CI=1 NO_COLOR=1`; preserves passing outputs verbatim up to `20` lines and `2_000` chars (`PASS_VERBATIM_MAX_LINES`, `PASS_VERBATIM_MAX_CHARS`).

## 3. User Stories

- As an MCP host loading `agy-fast`, I want compact schemas within strict byte budgets, NDJSON + `Content-Length` framing recovery, concurrent tool execution, and clear diagnostics if my host corrupts nested JSON arguments.
- As an agent or script running `agy-fast` via CLI, I want strict `0`/`1`/`2` exit codes, MSYS `/d/...` path acceptance, and identical behavior to MCP tools via shared typed `*Request` structs.
- As an agent starting a fresh session or verifying builds/tests, I want an instant sanitized project snapshot (`Modified` vs `Untracked` split) and a `verify` runner that preserves short outputs verbatim and summarizes Cargo multi-target counts accurately.

## 4. Acceptance Criteria (Spec-Anchored)

### Dual-Shell MCP & CLI (`agy-mcp`)
- **Four-place anti-drift contract**: `TOOL_SPECS` (`tools.rs`), CLI parsers (`cli/*.rs`), CLI help (`cli/help.rs`), and `contract_tests.rs` stay strictly aligned on tool names, field names, domain SSOT bounds, and `apply_edits` unknown-key whitelists.
  - Anchor: `agy-mcp::contract_tests::{registry_tools_filter_and_cli_help_stay_aligned, mcp_schema_bounds_match_domain_ssot_constants, mcp_schema_fields_are_covered_by_cli_help, mcp_schema_byte_budgets_stay_bounded, apply_edits_schema_keys_match_validator_whitelists_exactly}`
- **Runtime profile & immediate process exit (NON-NEGOTIABLE)**: Sync `fn main()` skips Tokio for `--version`/`--help`/usage errors, uses `current_thread` + `workspace_engine: None` for `session-start` and CLI subcommands, and uses bounded `multi_thread` (`2..=8` workers) + `WorkspaceEngine::global()` for `mcp`. Before exit, stdio is flushed and `std::process::exit(...)` is invoked so unclosed host stdin or orphaned `verify` grandchild pipes never hang `Runtime::drop`.
  - Anchor: `agy-mcp::tests::cli_integration::{help_version_and_unknown_subcommand_exit_codes, verify_pass_and_fail_exit_codes}`, `S1`, `S8`
- **MCP framing & strict CLI exit codes**: MCP supports NDJSON and `Content-Length` framing with malformed-input recovery and 40-way concurrency. CLI exits `0` (success on stdout), `1` (tool/business failure on stderr), `2` (usage error, invalid enum/range, JSON parse error, or mixing query/path flags with `--json-file`/`--json-stdin`), and emits actionable CLI-flag hints when callers mistakenly pass MCP camelCase option names (e.g. `--outputMode`, `--maxResults`, `--dryRun`).
  - Anchor: `agy-mcp::tests::cli_integration::{snapshot_and_outline_subcommands, search_single_flags_and_bom_json_stdin_batch, apply_dry_run_commit_and_failure_rollback, cli_usage_errors_return_exit_code_2_consistently, cli_mcp_flag_misuse_emits_actionable_hints}`, `S1`, `S8`, `S9` (`B11`)

### Standalone & Shared Verify (`agy-verify`)
- **Pass retention, Cargo aggregation & root-cause compaction**: Sets `CI=1` and `NO_COLOR=1` if unset. Short passing outputs (`<= 20` lines, `<= 2_000` chars within `maxChars`) are preserved verbatim (`PassVerbatim`). Long Cargo workspace passes aggregate all `test result:` lines while excluding `Doc-tests` headers. Non-Cargo passing summaries expand up to `maxChars.min(1_200)`. Failure compaction prioritizes panic/root-cause lines and folds noisy green phases (including pytest verbose nested-bracket `PASSED` lines and pure-dot `.py .... [N%]` passing progress lines without folding `F`/`E`/`x`/`s` markers) within UTF-8 byte limits.
  - Anchor: `agy-verify::compactor::tests::{short_multiline_passing_output_is_preserved_verbatim, cargo_workspace_test_output_aggregates_targets_and_ignores_doc_test_headers, non_cargo_long_test_outputs_keep_full_summaries_beyond_320_chars, root_cause_panic_takes_priority_over_earlier_test_failed_progress_tick, pass_verbatim_boundaries_and_node_test_summary_are_accurate}`, `agy-verify::log_rules::tests::folds_pytest_dot_and_nested_verbose_passes_while_preserving_failures`, `runner::tests::standalone_verify_reports_pass_fail_and_validation_errors`, `S10` (`#11`)

### Workspace Snapshot (`agy-snapshot`)
- **Fail-open, safe boundaries & sanitized output**: `session-start` fails open on empty/malformed stdin; rejects filesystem roots, HOME, and installed plugin directories; normalizes MSYS `/<drive>/...` paths; reads recent commits via `gix-odb` (with `git log` fallback) concurrently with `git status`; splits `Modified` vs `Untracked` status groups; shares one `read_dir` pass across tree and manifest parsers; runs `<1 ms` pure-`stat` detection against Antigravity's `24,000 B` workspace rule-file truncation cap (`AGENTS.md`/`GEMINI.md`/`CLAUDE.md` and `.agent/rules`, `.agents/rules`, `.gemini/rules/*.md`, emitting `0 B` when under limit); strips ANSI escapes, control chars, and Unicode bidi overrides; stays `<= 2_800 B` UTF-8 even under CJK/emoji paths.
  - Anchor: `agy-snapshot::lib::tests::{fails_open_on_empty_malformed_and_non_object_stdin, rejects_filesystem_root_home_and_installed_plugin_dirs, builds_project_snapshot_with_manifests_tree_and_ignores_noisy_dirs, enforces_utf8_byte_budget_under_heavy_cjk_and_emoji_filenames, warns_only_when_workspace_rule_files_exceed_24kb_cap}`, `git_summary::tests::formats_modified_and_untracked_status_separately`, `workspace::tests::resolves_msys_git_bash_drive_paths_for_workspace_and_plugin_roots`, `sanitize::tests::strips_ansi_controls_and_bidi_overrides`, `S7`, `S10` (`#14`, `#19`)

## 5. Non-Goals

- **No timestamp-interleaved stdout/stderr in `verify`**: On verification failure, stderr is appended after stdout; root-cause lines remain intact.
- **No background daemonization for CLI**: CLI invocations must remain stateless, short-lived processes.

## 6. Constraints

- **Version lockstep**: Workspace `Cargo.toml` version MUST stay aligned with `plugin/plugin.json` (and local installed plugin manifest when synced via `scripts/sync-plugin.ps1` / `scripts/install-plugin.sh`).
- **Call ceiling**: MCP individual tool call budget is bounded by `MCP_CALL_BUDGET_SEC = 150`.
- **Single SSOT binary**: All MCP tools, CLI subcommands, `session-start`, and `verify` ship in one static binary with zero external runtime dependencies.
