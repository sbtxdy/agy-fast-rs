# 模块规格：并行搜索工具（`batch_search` / `agyrs search`）

> 负责目录：`crates/agyrs-search/src/`

## 1. 解决什么问题（Problem）

AI 反复串行执行 `grep`、`find`、`git` 会把大量注释、字符串、锁文件和无关目录的噪音灌进上下文，也常因中文旧编码混杂或路径/通配符基准错位而静默漏文件。本模块把文本、正则、文件名通配与只读 Git 查询合并为一次受预算约束、带语法语义过滤且如实汇报覆盖完整度的并行检索。

## 2. 可量化达标标准（Success Metrics）

- **批量并行与热/冷路径加速**：单次调用支持 `1..=20` 条异构查询（`MAX_QUERIES_PER_CALL = 20`）；冷态多查询共享 `BatchWalkCache`（按 `SharedWalkKey` 复用目录遍历）并走单趟融合扫盘，常驻 MCP 热态直走内存索引（基于预排字典序 `lex_order_indices`/`lex_rank` 与特殊文件跳表 `special_skip_indices`/`non_utf8_auto_indices`，对 `<3B`/`All` 退化走惰性批物化，`maxResults` 截断探测走零分配 `probe_files_only`，`AstBatchFilter` 主匹配未落噪音时跳过重复正则重扫）与三元组加速，且结果与冷盘一致。
- **严格输出与深度上限**：遵守 `maxChars`（`500..=inline_max_bytes`，默认 `inline_max_bytes - 500 = 9300`）、`maxResults`（`1..=200`，默认 `40`）、`maxLineChars`（`80..=2000`，默认 `240`）、`contextLines`（`0..=10`，默认 `0`）与 `maxDepth`（`1..=32`）。
- **覆盖度诚实承诺**：扫描因超限/超时/超大文件而不完整时必须明示 `[incomplete scan: ...]`；普通的 `maxResults` 截断绝不误报为不完整扫描。

## 3. 使用场景（User Stories）

- 在大型仓库定位真实定义时，通过 `wordBoundary` + `enclosing` + `enclosingRole: "def"` + `excludeComments`/`excludeStrings`，即使前面存在大量注释或调用处命中，也能跳过噪音直达定义。
- 摸底陌生仓库或外部目录时，用 `outputMode: "summary"|"count"|"files_with_matches"`、`kind: "directory"`、`maxDepth` 和统一 `[Base: "<abs>"]` 头部快速看清布局且每个返回路径都可直接读取。
- 在混有 UTF-8、UTF-16 BOM 与 GB18030/GBK 的老项目里检索代码，并顺带跑只读 `git status`/`diff`/`log`，一次返回全部结果。

## 4. 验收标准（Acceptance Criteria）

- **内存索引与冷盘一致性（含锁文件默认降噪）**：热态索引搜索在 glob 过滤、大小写、UTF-16、`2 MiB` 大文件跳过与 `[incomplete scan]` 提示、路径排序、`kind: "all"` 以及 `cwd` 落在仓库隐藏/默认忽略目录（如 `.github`/`dist`/`target`）自动回落冷盘扫描等维度与磁盘扫描结果一致；`text`/`regex` 目录搜索在 `!includeIgnored` 且 `path`/`glob` 未显式指向锁文件时，默认跳过常见锁文件（`agyrs_core::lang::is_lockfile_path`），而 `type: "glob"` 仍正常列出锁文件且未显式传 `caseSensitive` 时默认不区分大小写（显式 `caseSensitive: true` 严格区分）。
  - 挂钩测试：`agyrs-search::scan::indexed::tests::indexed_search_matches_disk_on_glob_case_utf16_path_sort_and_glob_all`、`agyrs-search::tests::indexed_lockfile_and_paths::indexed_hidden_default_ignored_and_gitignored_subdirs_fallback_cleanly`、`agyrs-search::tests::indexed_lockfile_and_paths::oversized_2mib_file_consistent_between_hot_index_and_cold_disk`、`agyrs-search::tests::indexed_lockfile_and_paths::lockfiles_skipped_by_default_in_text_regex_across_cold_fused_and_hot_index`、`agyrs-search::tests::indexed_lockfile_and_paths::glob_defaults_to_case_insensitive_and_respects_explicit_case_sensitive_true`、`agyrs-search::tests::indexed_lockfile_and_paths::checked_path_rejects_drive_relative_and_control_char_paths`
- **AST 所属符号与注释/字符串去噪**：`enclosing`、`enclosingRole`（`all`/`def`/`ref`）、`excludeComments`、`excludeStrings` 独立生效（含同行混合注释与代码），自动清理孤立上下文行，循环扩容候选池确保越过大量引用文件找到真实定义，并在 `count`（按符号明细）、`files_with_matches` 与 `summary` 模式下重新准确计数。
  - 挂钩测试：`agyrs-search::tests::ast_enclosing::enclosing_uses_outline_provider_and_caches_per_file`、`agyrs-search::tests::ast_enclosing::enclosing_role_def_and_ref_filter_with_orphan_context_cleanup`、`agyrs-search::tests::ast_enclosing::exclude_comments_and_strings_independent_and_mixed_lines`、`agyrs-search::tests::ast_enclosing::regex_enclosing_role_def_handles_multiple_matches_on_decl_line`、`agyrs-search::tests::ast_modes_and_caps::ast_filters_recount_in_count_files_with_matches_and_summary_modes`、`agyrs-search::tests::ast_modes_and_caps::ast_filter_in_loop_finds_definition_past_many_ref_files_across_batches`、`agyrs-search::tests::ast_modes_and_caps::count_mode_with_enclosing_renders_per_symbol_breakdown`、`node tests/run-blackbox-stress.mjs`（`S2`、`S9`）
- **混合编码解码与二进制跳过**：UTF-16LE/BE BOM 与 UTF-8 BOM 永远优先识别，含 NUL 字节的真二进制直接跳过；`auto` 按严格 UTF-8 → 严格 GB18030 → 有损 UTF-8 回退；显式 `gb18030`/`gbk` 走 ASCII 快路径并直接按 GB 解码无 BOM 非 ASCII 内容（防止恰好符合 UTF-8 字节序列的 GBK 中文被误判），同时仍尊重文件自带 BOM。
  - 挂钩测试：`agyrs-search::tests::audit_regressions::explicit_gb18030_and_gbk_decode_utf8_valid_gbk_words_while_preserving_boms`、`agyrs-search::tests::paths_encoding_and_omitted::mixed_encoding_repo_auto_and_explicit_gb18030_preserve_all_encodings`、`node tests/run-blackbox-stress.mjs`（`S10`）
- **外部 `[Base]` 路径展示与双基准 glob 剪枝**：`path` 指向 `base_cwd` 外部目录时，所有模式均在单个 `[Base: "<abs POSIX>"]` 头下完整保留子目录路径（外部单文件显示完整 POSIX 路径）；`glob` 过滤与 `!dir/` 子树排除同时兼容 `search_root` 与 `base_cwd` 两种相对基准，扩展名匹配忽略大小写。
  - 挂钩测试：`agyrs-search::tests::paths_encoding_and_omitted::external_path_dir_preserves_subdirs_with_single_base_header_across_all_modes`、`agyrs-search::tests::paths_encoding_and_omitted::external_path_single_file_displays_full_posix_path`、`agyrs-search::tests::paths_encoding_and_omitted::path_and_glob_match_both_cwd_and_search_root_bases_with_dir_pruning`、`agyrs-search::tests::audit_regressions::glob_negated_dir_preserves_regular_files_all_kind_trailing_slash_and_wildcard_pruning`、`agyrs-search::tests::audit_regressions::file_type_and_text_glob_match_uppercase_extensions_case_insensitively`、`agyrs-search::tests::glob_filters_depth_and_omitted::glob_trailing_slash_negation_excludes_dirs_and_subtrees`、`agyrs-search::tests::glob_filters_depth_and_omitted::max_depth_limits_walk_without_false_truncation_and_validates`、`node tests/run-blackbox-stress.mjs`（`S9`、`S10`）
- **覆盖度诚实、空结果可行动提示与截断目录分布提示**：超大文件、超时或目录上限触发 `[incomplete scan: ...; matches are a lower bound]`；命中 `maxResults` 不触发该横幅，而是执行有界分布探测并给出总命中文件数与对齐 `[Base]`/`cwd` 的 `omitted dirs`，且不污染跳过计数；无预算截断的空结果根据活动过滤条件附带紧凑可行动 `Hint:` 纠偏提示（如 `caseSensitive: false`、`includeIgnored: true`、放宽 `glob`/`fileType`/`path` 等）。
  - 挂钩测试：`agyrs-search::tests::coverage_and_glob_kind::oversized_file_reports_incomplete_scan_banner_and_skip_note`、`agyrs-search::tests::coverage_and_glob_kind::summary_mode_marks_incomplete_scan_only_when_coverage_gap_exists`、`agyrs-search::tests::coverage_and_glob_kind::max_results_truncation_does_not_report_incomplete_scan`、`agyrs-search::tests::coverage_and_glob_kind::glob_kind_directory_all_and_validation`、`agyrs-search::tests::coverage_and_glob_kind::empty_search_results_emit_actionable_hints`、`agyrs-search::tests::audit_regressions::content_truncation_and_omitted_probe_preserve_skip_counts`、`agyrs-search::tests::glob_filters_depth_and_omitted::omitted_dirs_uses_base_cwd_relative_paths_with_path_prefix`、`node tests/run-blackbox-stress.mjs`（`S10`）
- **只读 Git 安全、`.antigravityignore` 与临时文件隔离**：`type: "git"` 拦截写操作/危险参数与 `--ext-diff`，将 `check-ignore`/`grep` 的退出码 `1` 正常视为空结果；目录遍历在 Git 与非 Git 仓库下均遵守 `.gitignore`/`.ignore`/`.antigravityignore`（`includeIgnored: true` 可穿透，但始终排除 `apply_edits` 的临时/备份文件）。
  - 挂钩测试：`agyrs-search::tests::glob_git_budget::git_security_blocks_hostile_payloads`、`agyrs-search::tests::glob_git_budget::git_readonly_check_ignore_and_grep_exit_1`、`agyrs-search::tests::glob_git_budget::enforces_hard_byte_ceiling_and_broad_scan_tip`、`agyrs-search::tests::coverage_and_glob_kind::walk_always_ignores_agyrs_edits_transient_files_even_with_include_ignored`、`agyrs-search::tests::glob_filters_depth_and_omitted::antigravityignore_filters_search_and_glob_with_include_ignored_override`、`node tests/run-blackbox-stress.mjs`（`S10`）
- **强类型入参校验、未知字段拦截、多行匹配与按修改时间排序**：强类型 `BatchSearchRequest` 统一校验上下界与错误提示；顶层与 `queries[i]` 拒绝未知参数键（带拼写建议，放行 `toolSummary`）与错误标量类型；兼容宿主字符串化参数并诊断损坏输入；支持 `multiline`、`wordBoundary` 与 `sortBy: "mtime"`（跟随符号链接目标时间，按最新修改优先排序）。
  - 挂钩测试：`agyrs-search::tests::search_and_parse::typed_batch_search_request_executes_normalizes_and_clamps`、`agyrs-search::tests::search_and_parse::typed_batch_search_request_validates_limits_and_errors`、`agyrs-search::tests::search_and_parse::corrupted_args_and_stringified_queries`、`agyrs-search::parse::json::strict_arg_tests::batch_search_query_rejects_unknown_keys_with_suggestion_and_invalid_numeric_types`、`agyrs-search::tests::search_and_parse::multiline_and_word_boundary_semantics`、`agyrs-search::tests::glob_git_budget::glob_sort_by_mtime_orders_newest_first`、`agyrs-search::tests::audit_regressions::sort_by_mtime_follows_symlink_target_mtime`
- **非 ASCII Windows 路径安全**：计算相对路径前缀在 Windows 含中文或非 ASCII 路径下绝不 panic。
  - 挂钩测试：`agyrs-search::parse::types::types_tests::relative_prefix_never_panics_on_windows_non_ascii_paths`

## 5. 明确不做什么（Non-Goals）

- **不为 `wordBoundary`（`-w`）发明非标准跨符号词边界**：保持基于 ASCII 词字符集（`[A-Za-z0-9_$]`）的整词边界判定，对含标点的词首/词尾（如 `foo(`）不额外放宽。
- **不执行任何写操作的 Git 命令**：`type: "git"` 严格只读，提交/变基等写操作一律由外部终端承担。
- **不做无上限的大文件全盘暴力扫**：目录扫描跳过大于 `2 MiB` 的文件（`DIR_SEARCH_MAX_FILE_BYTES`），单文件命中封顶 `50` 条（`DIR_PER_FILE_CAP`），避免 OOM 与延迟飙升。

## 6. 技术约束（Constraints）

- **运行硬上限**：`DIR_SEARCH_MAX_FILE_BYTES = 2 MiB`、`SINGLE_FILE_SEARCH_MAX_BYTES = 50 MiB`、`DIR_PER_FILE_CAP = 50`、`DEFAULT_WITH_STATS_MAX_SCAN_BYTES = 16 MiB`、`DEFAULT_WALK_TIMEOUT_MS = 12,000`、`DEFAULT_WALK_MAX_DIRS = 20,000`。
- **索引路径激活范围**：仅在目标是目录、`!include_ignored`、`search_root` 相对 `repo.root()` 未穿透隐藏或默认忽略目录，且为 `type: "glob"` 或 `text`/`regex`（编码为 `auto`/`utf-8`）时走内存 `WorkspaceEngine`，其余条件透明降级为并行/融合扫盘且保持输出契约一致（双重校验 `2 MiB` 上限）。
- **C 语法库隔离**：`agyrs-search` 仅通过 `Arc<dyn agyrs_core::AstAnalyzer>` 使用 AST 过滤，严禁在 `[dependencies]` 中依赖 `agyrs-outline`。
