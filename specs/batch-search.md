# Spec: Parallel Search (`batch_search` / `agy-fast search`)

> Status: Active Baseline (v0.4.0)
> Domain: `crates/agy-search/src/`

## 1. Problem Statement

AI agents routinely issue serial `grep`, `find`, and `git` shell calls that flood context windows with noise from comments, strings, lockfiles, and unpruned directories, or silently miss files due to mixed CJK encodings and mismatched path/glob bases. `batch_search` consolidates heterogeneous text, regex, glob, and read-only Git queries into one bounded, AST-aware, coverage-honest call.

## 2. Success Metrics

- **Batch parallelism**: Supports `1..=20` heterogeneous queries per call (`MAX_QUERIES_PER_CALL = 20`) with single-pass fused disk scanning in cold mode and RAM trigram/catalog execution in warm MCP mode.
- **Budget & safety caps**: Respects `maxChars` (`500..=inline_max_bytes`, default `inline_max_bytes - 500 = 9300`), `maxResults` (`1..=200`, default `40`), `maxLineChars` (`80..=2000`, default `240`), `contextLines` (`0..=10`, default `0`), and `maxDepth` (`1..=32`).
- **Coverage honesty**: Never misrepresents an incomplete scan as exhaustive, and never falsely flags ordinary `maxResults` truncation as an incomplete scan.

## 3. User Stories

- As an agent locating symbol definitions across a large repo, I want `wordBoundary` + `enclosing` + `enclosingRole: "def"` + `excludeComments`/`excludeStrings` to find the real definition even when hundreds of comment or call-site matches appear earlier.
- As an agent exploring an unfamiliar or external directory, I want `outputMode: "summary"|"count"|"files_with_matches"`, `kind: "directory"`, `maxDepth`, and clear `[Base: "<abs>"]` headers so every returned path is unambiguous and directly readable.
- As an agent querying mixed UTF-8 / UTF-16 BOM / legacy GB18030 repositories or running read-only `git diff`/`log`/`status`, I want accurate decoding and safe read-only execution in the same batch.

## 4. Acceptance Criteria (Spec-Anchored)

- **AST enclosing & noise filtering**: `enclosing`, `enclosingRole` (`all` | `def` | `ref`), `excludeComments`, and `excludeStrings` filter matches independently (including mixed comment+code lines), clean orphan context lines, expand candidate pools in-loop so definitions past many comment/ref files are still found, and accurately recount in `count` (per-symbol breakdown), `files_with_matches`, and `summary` modes.
  - Anchor: `agy-search::tests::ast_enclosing::{enclosing_uses_outline_provider_and_caches_per_file, enclosing_role_def_and_ref_filter_with_orphan_context_cleanup, exclude_comments_and_strings_independent_and_mixed_lines, regex_enclosing_role_def_handles_multiple_matches_on_decl_line}`, `ast_modes_and_caps::{ast_filters_recount_in_count_files_with_matches_and_summary_modes, ast_filter_in_loop_finds_definition_past_many_ref_files_across_batches, count_mode_with_enclosing_renders_per_symbol_breakdown}`, `S2`, `S9` (`B4`)
- **Mixed-encoding decoding & binary skip**: UTF-16 LE/BE BOM and UTF-8 BOM are always honored before encoding overrides; true NUL binaries are skipped. `auto` falls back strict UTF-8 → strict GB18030 → lossy UTF-8; explicit `gb18030`/`gbk` uses an ASCII fast-path and decodes non-ASCII BOM-less bytes directly as GB18030/GBK (preventing UTF-8-valid GBK byte sequences from misdecoding) while preserving BOM files; explicit `utf-16le`/`utf-16be` decodes BOM-less files directly.
  - Anchor: `agy-search::tests::audit_regressions::explicit_gb18030_and_gbk_decode_utf8_valid_gbk_words_while_preserving_boms`, `paths_encoding_and_omitted::mixed_encoding_repo_auto_and_explicit_gb18030_preserve_all_encodings`, `S10` (`#15`)
- **External `[Base]` & dual-basis glob pruning**: When `path` targets a directory outside `base_cwd`, all modes preserve subdirectory paths beneath a single `[Base: "<abs POSIX>"]` header (single external files show full POSIX paths). `glob` filters and `!dir/` subtree exclusions match against both `search_root`-relative and `base_cwd`-relative paths, with case-insensitive extension matching and 0-hit hints.
  - Anchor: `agy-search::tests::paths_encoding_and_omitted::{external_path_dir_preserves_subdirs_with_single_base_header_across_all_modes, external_path_single_file_displays_full_posix_path, path_and_glob_match_both_cwd_and_search_root_bases_with_dir_pruning}`, `audit_regressions::{glob_negated_dir_preserves_regular_files_all_kind_trailing_slash_and_wildcard_pruning, file_type_and_text_glob_match_uppercase_extensions_case_insensitively}`, `glob_filters_depth_and_omitted::{glob_trailing_slash_negation_excludes_dirs_and_subtrees, max_depth_limits_walk_without_false_truncation_and_validates}`, `S9` (`B8`, `F1`), `S10` (`#4`, `#5`)
- **Coverage honesty & content truncation distribution**: Oversized files, timeouts, or walk limits emit `[incomplete scan: ...; matches are a lower bound]`. Reaching `maxResults` MUST NOT emit `[incomplete scan: ...]`; instead, `content` truncation runs a bounded distribution probe and reports total matched files plus adaptive `omitted dirs` aligned to `[Base]` or `cwd` without polluting skip counts.
  - Anchor: `agy-search::tests::coverage_and_glob_kind::{oversized_file_reports_incomplete_scan_banner_and_skip_note, summary_mode_marks_incomplete_scan_only_when_coverage_gap_exists, max_results_truncation_does_not_report_incomplete_scan, glob_kind_directory_all_and_validation}`, `audit_regressions::content_truncation_and_omitted_probe_preserve_skip_counts`, `glob_filters_depth_and_omitted::omitted_dirs_uses_base_cwd_relative_paths_with_path_prefix`, `S10` (`#18`, `NF2`)
- **Read-only Git safety & transient isolation**: `type: "git"` blocks mutating/hostile flags and `--ext-diff`, runs dirty-worktree `diff` cleanly via `--no-ext-diff`, and treats exit code `1` on `check-ignore`/`grep` as clean empty output. Directory walks always exclude transient `apply_edits` temp/backup files even when `includeIgnored: true`.
  - Anchor: `agy-search::tests::glob_git_budget::{git_security_blocks_hostile_payloads, git_readonly_check_ignore_and_grep_exit_1, enforces_hard_byte_ceiling_and_broad_scan_tip}`, `coverage_and_glob_kind::walk_always_ignores_agy_edits_transient_files_even_with_include_ignored`, `S10` (`#10`)

## 5. Non-Goals

- **No custom non-word boundary rules for `wordBoundary` (`-w`)**: Leading/trailing non-word characters (such as `foo(`) keep standard ripgrep `\b` boundary semantics.
- **No mutating Git commands**: `type: "git"` is strictly read-only; write operations belong in a shell tool.
- **No full-repo unbounded scans on huge files**: Directory search skips files above `2 MiB` (`DIR_SEARCH_MAX_FILE_BYTES`) and caps per-file matches at `50` (`DIR_PER_FILE_CAP`) rather than risking OOM or latency spikes.

## 6. Constraints

- **Operational ceilings**: `DIR_SEARCH_MAX_FILE_BYTES = 2 MiB`, `SINGLE_FILE_SEARCH_MAX_BYTES = 50 MiB`, `DIR_PER_FILE_CAP = 50`, `DEFAULT_WITH_STATS_MAX_SCAN_BYTES = 16 MiB`, `DEFAULT_WALK_TIMEOUT_MS = 12_000`, `DEFAULT_WALK_MAX_DIRS = 20_000`.
- **Indexed activation scope**: RAM `WorkspaceEngine` path activates for directory targets with `!include_ignored` (and `auto`/`utf-8` on `text`/`regex`); other modes fall back transparently to parallel/fused disk walks with identical output contracts.
- **C-grammar isolation**: `agy-search` MUST consume AST capabilities solely via `Arc<dyn agy_core::AstAnalyzer>` (never depend on `agy-outline` in `[dependencies]`).
