# Spec: Transactional Multi-File Edits (`apply_edits` / `agy-fast apply`)

> Status: Active Baseline (v0.4.0)
> Domain: `crates/agy-edits/src/`

## 1. Problem Statement

Multi-file refactors performed via serial single-file edits leave repositories half-migrated on partial failure, silently corrupt UTF-16/CRLF encodings, race against concurrent writers, or hide syntax/test regressions behind ambiguous failure signals. `apply_edits` provides atomic, CAS-protected multi-file edits with net-new syntax gating, strict input diagnostics, and safe inline verification.

## 2. Success Metrics

- **Batch scale & bounds**: Atomically plans and commits `1..=50` files per call (`MAX_EDITS_PER_CALL = 50`), up to `10 MiB` per file (`MAX_EDIT_FILE_BYTES`), with parallel Rayon planning/CAS/staging.
- **Zero-corruption guarantees**: Zero silent partial writes on atomic failure (unless `bestEffort: true` is requested), zero leftover temp/backup files on failure or Windows lock rejection, and lossless UTF-16 BOM / CRLF preservation.
- **Deterministic effect signaling**: Every aborted, rolled-back, or post-commit verify-failed outcome carries an explicit `[effects: ...]` header so callers never blindly re-apply committed edits.

## 3. User Stories

- As an agent executing a coordinated rename/refactor across multiple files, I want atomic CAS verification, sharded cross-process locking, and net-new Tree-sitter `syntaxCheck` so a broken edit or concurrent disk modification aborts cleanly with zero side effects.
- As an agent writing JSON patches via CLI (`--json-file`/`--json-stdin`), I want typos like `dry_run` or `end_target` rejected immediately with `did you mean` hints instead of silently writing to disk.
- As an agent running a fast `<15s` inline `verify` check after edits, I want a clear distinction between "edits committed, fix test forward" (`rollbackOnVerifyFail: false`) and "edits rolled back" (`rollbackOnVerifyFail: true`).

## 4. Acceptance Criteria (Spec-Anchored)

- **Strict unknown-key & corrupted-arg rejection**: Unknown keys at top level, `verify`, `edits[i]`, or `hunks[j]` fail with `[effects: none]` and `did you mean` suggestions (allowing host `toolSummary` and legacy hunk aliases `oldText`/`old_string`/`newText`/`new_string`); host serialization collapses (`bool`/`null` corruption) produce clear diagnostics; `null` `hunks`/`renameTo` are treated as omitted.
  - Anchor: `agy-edits::tests::validation::{unknown_parameters_are_rejected_with_suggestions_and_zero_side_effects, corrupted_arguments_conflicts_and_mismatch_diagnostics}`, `audit_regressions::{strict_validation_rejects_invalid_timeout_regex_flags_and_whitespace_verify, real_tree_sitter_syntax_check_and_exported_schema_key_constants}`, `regressions::null_hunks_with_other_ops_and_null_rename_to_are_treated_as_omitted`, `S10` (`#6`)
- **Workspace `cwd` write boundary (default-on)**: By default, `apply_edits` rejects file writes/renames/deletes and `verify.cwd` targets that escape workspace `cwd` (including `../`, out-of-workspace absolute paths, and symlink/directory-symlink escapes) at Phase 0 with `[effects: none]` (0 files modified), while preserving in-workspace symlinks and `..hidden` filenames. Cross-workspace writes require explicit opt-out via `AGY_FAST_ALLOW_OUTSIDE_CWD=1` (`true`/`yes`/`on`, 0 B MCP schema cost).
  - Anchor: `agy-edits::tests::audit_regressions::{workspace_cwd_write_boundary_rejects_escapes_by_default, sibling_external_paths_keep_unique_display_identities_across_diff_best_effort_and_cas}`, `agy-mcp::tests::cli_integration::apply_cwd_boundary_blocks_by_default_and_allows_env_opt_out`
- **File lifecycle & encoding fidelity**: Supports `hunks`, `create`, `overwrite`, `delete`, and `renameTo` (including Windows case-only renames and sibling external path display identities when outside-cwd writes are allowed) while preserving UTF-16LE/BE BOM and CRLF line endings losslessly.
  - Anchor: `agy-edits::tests::planning::{create_overwrite_delete_and_rename_to_lifecycle, preserves_utf16le_bom_and_crlf_endings}`, `audit_regressions::{sibling_external_paths_keep_unique_display_identities_across_diff_best_effort_and_cas, windows_case_only_rename_without_hunks_rejects_readonly_file}`, `S4`
- **Matching, anchored ranges, regex & diagnostics**:
  - All hunks match against original file content; overlapping or forward-dependent hunks fail atomically with explicit original-content and merge-hunk advice.
  - Self-overlapping literal targets (e.g. `"aa"` in `"aaa"`) are consistently rejected as ambiguous across both primary matching and trailing-whitespace fallback paths (including `startLine`-only single-bound mode when `replaceAll` is `false`).
  - Whole-line `endTarget` (disambiguated by `endLine`), whole-line `insert: before|after`, `ignoreIndentation` block re-indentation, and `startLine`-only single-bound disambiguation (without weakening bounded `startLine..endLine` checks) work accurately.
  - `regex: true` expands `$1`/`${name}` and `\1`..`\9` when capture groups exist while preserving non-backref Windows paths and UNC backslashes; literal mode never interprets `$` sequences.
  - EOF missing trailing newline emits an explicit diff and hint rather than silently mutating EOF; indentation / tab-vs-space mismatches emit an explicit whitespace mismatch diagnostic (with visible `→` tab markers and `ignoreIndentation: true` advice) within bounded scan budgets.
  - Anchor: `agy-edits::tests::planning::{literal_replacement_never_interprets_dollar_sequences, overlap_guard_rejects_overlapping_hunks_atomically, ignore_indentation_realigns_replacement_and_trailing_ws_tolerates_unique_match, end_target_and_insert_before_after_and_regex_work_accurately}`, `diagnostics_and_regex::{regex_backslash_backreferences_expand_safely_and_preserve_paths, eof_missing_trailing_newline_reports_clear_diff_and_hint, start_line_only_disambiguates_multiple_matches_without_weakening_bounded_ranges, multi_hunk_diagnostics_explain_original_content_matching_and_merge_advice, tab_vs_space_and_indentation_mismatch_emits_actionable_diagnostic, self_overlapping_targets_rejected_consistently_with_start_line_and_trailing_ws}`, `audit_regressions::regex_replacement_preserves_windows_paths_and_unc_ips`, `S9` (`B1`, `B2`, `B3`, `U2`), `S10` (`#7`, `#12`)
- **Net-new syntax gate, CAS locks & Windows lock hygiene**:
  - `syntaxCheck` (`off` | `warn` [default] | `strict`) checks net-new Tree-sitter errors only (preexisting file syntax errors do not trigger false positives); `strict` aborts with `[effects: none]` (or skips only failing files in `bestEffort: true`).
  - Commit acquires `COMMIT_MUTEX` + 256-slot sharded cross-process advisory locks, re-verifies CAS disk metadata, swaps atomically, notifies `WorkspaceEngine::notify_paths_mutated`, and leaves zero temp/backup residue on Windows readonly or exclusive handle failures.
  - Anchor: `agy-edits::tests::validation::atomic_50_file_batch_write_and_limit_guard`, `verify_and_syntax::{syntax_check_strict_blocks_writes_and_best_effort_skips_only_bad_files, syntax_check_warn_and_off_modes_preserve_output_budget, syntax_check_delta_avoids_false_positives_on_preexisting_errors}`, `transactions::{best_effort_commits_valid_files_and_reports_failed_ones, delete_and_rename_respect_readonly_files_without_leaking_backups}`, `windows_locking::{windows_readonly_file_rejected_with_zero_temp_residue, windows_exclusive_handle_lock_rejected_cleanly, windows_read_share_without_delete_fails_rename_and_cleans_up}`, `S4`
- **Inline `verify` & `rollbackOnVerifyFail` `is_error` invariant (NON-NEGOTIABLE)**:
  - Once edits have committed and `rollbackOnVerifyFail` is `false`, a failing inline `verify` MUST return `ToolOutput.is_error == false` with a prominent line-1 `[VERIFY <status> — fix before proceeding]` badge on the summary header AND `[effects: applied — edits committed; do NOT re-apply, fix forward]` on the `Verify` section, strictly within `inline_max_bytes`.
  - When `rollbackOnVerifyFail` is `true` and `verify` fails, rollback restores all operations in reverse order (removing created directories LIFO before restoring deleted files), re-notifies `WorkspaceEngine::notify_paths_mutated`, and returns `is_error == true` (emitting `[effects: unknown — inspect disk state before retrying]` if rollback itself fails).
  - Anchor: `agy-edits::tests::transactions::rollback_on_verify_fail_restores_all_operations_and_keeps_changes_on_pass`, `audit_regressions::rollback_removes_created_dirs_in_lifo_order_before_restoring_deleted_file`, `verify_and_syntax::two_mb_noisy_verify_log_is_compacted_preserving_errors_and_exit_code`, `S4`

## 5. Non-Goals

- **No `sequential` chained-hunk mode**: Hunks always target original file content; chained edits should be merged into one hunk (guided by diagnostics).
- **No pure line-number replacement mode**: Range edits require text anchors (`target` + optional `endTarget`) so line drift never silently corrupts code.
- **No inline `verify` execution under `dryRun: true`**: `dryRun` skips `verify` cleanly since disk state is unchanged.
- **No localization rewrite of OS file-not-found errors**: Underlying OS errors on missing files are surfaced directly.

## 6. Constraints

- **Bounds**: `MAX_EDITS_PER_CALL = 50`, `MAX_EDIT_FILE_BYTES = 10 MiB`, `LOCK_SLOTS = 256`, `verify` timeout default `60s`, `maxVerifyChars` floor `300` (default `4_000`).
- **Schema whitelist lockstep**: `crates/agy-edits/src/parse/diagnostics.rs` key whitelists MUST exactly match `apply_edits` MCP schema properties (verified by `contract_tests::apply_edits_schema_keys_match_validator_whitelists_exactly`).
- **C-grammar isolation**: Consumes Tree-sitter syntax verification solely via `Arc<dyn agy_core::AstAnalyzer>` and shell verification via L1 `agy-verify`.
