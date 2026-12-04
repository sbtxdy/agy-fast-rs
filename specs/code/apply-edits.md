# 模块规格：批量原子改文件（`apply_edits` / `agyrs apply`）

> 负责目录：`crates/agyrs-edits/src/`

## 1. 解决什么问题（Problem）

串行逐个改文件做跨文件重构时，中途失败会让仓库处于改一半的脏状态，还容易悄悄破坏 UTF-16/CRLF 编码、与外部进程撞写，或者在报错后说不清文件到底改没改导致重复套用补丁。本模块提供原子事务级、带 CAS 并发校验、净新增语法门禁、严格入参诊断与安全内联验证的多文件改写能力。

## 2. 可量化达标标准（Success Metrics）

- **批量规模上限**：单次原子规划并提交 `1..=50` 个文件（`MAX_EDITS_PER_CALL = 50`），单文件上限 `10 MiB`（`MAX_EDIT_FILE_BYTES`），采用 Rayon 并行校验/规划、并行 CAS 校验与暂存。
- **零损坏与零残留保证**：默认原子失败零部分落盘（除非显式开启 `bestEffort: true`），常规同路径替换与回滚走单步原子改名消除 Windows 并发读 `ENOENT` 瞬时消失窗口，失败或遭遇 Windows 文件锁拒绝时零临时/备份文件残留，无损保留 UTF-16LE/BE BOM、GB18030 与 CRLF 换行（遇不可映射字符拒绝落盘）。
- **确定性副作用标记**：每次中止、回滚或提交后校验失败都必须返回明确的 `[effects: ...]` 头部，防止调用方误判后重复修改已落盘文件。

## 3. 使用场景（User Stories）

- 做跨多文件协调改名或重构时，靠原子 CAS 校验、分片跨进程锁和净新增语法门禁确保任何一处出错或外部同时改盘都能零副作用中止。
- 通过 CLI（`--json-file`/`--json-stdin`）传 JSON 补丁时，拼错字段（如 `dry_run`、`end_target`）立即被拒并给出 `did you mean` 纠偏提示，绝不静默误写磁盘。
- 改完顺手跑一条 `<15s` 的快速内联 `verify` 时，能清晰区分“文件已提交、请直接顺着修测试”（`rollbackOnVerifyFail: false`）与“校验失败已全部回滚”（`rollbackOnVerifyFail: true`）。

## 4. 验收标准（Acceptance Criteria）

- **严格未知字段与损坏参数拦截**：顶层（含扁平 `verify` 字符串 + `verifyCwd` + `verifyTimeoutSec` + 严格正整数 `maxVerifyChars`，同时向后兼容历史 `verify` 对象 `{ command, cwd?, timeoutSec? }`，CLI 配套 `--verify-cwd`）、`edits[i]`、`hunks[j]` 出现未知键名时以 `[effects: none]` 拒绝并给出拼写建议（放行宿主 `toolSummary` 与兼容旧别名 `oldText`/`old_string`/`newText`/`new_string`）；拒绝 `regex: true` 与 `ignoreIndentation: true` 冲突组合、无 `verify` 传 `verifyCwd`、空白 `verifyCwd`/`verify.cwd` 以及非整数/非正整数 `maxVerifyChars`；宿主序列化坍塌（`bool`/`null`）给出明确诊断；`null` 的 `hunks`/`renameTo` 视作省略。
  - 挂钩测试：`agyrs-edits::tests::validation::unknown_parameters_are_rejected_with_suggestions_and_zero_side_effects`、`agyrs-edits::tests::validation::corrupted_arguments_conflicts_and_mismatch_diagnostics`、`agyrs-edits::tests::validation::top_level_verify_cwd_validation_and_legacy_object_compatibility`、`agyrs-edits::tests::validation::max_verify_chars_rejects_invalid_types_and_non_positive_values`、`agyrs-edits::tests::audit_regressions::strict_validation_rejects_invalid_timeout_regex_flags_and_whitespace_verify`、`agyrs-edits::tests::audit_regressions::strict_validation_rejects_regex_with_ignore_indentation_and_blank_verify_cwd`、`agyrs-edits::tests::audit_regressions::real_tree_sitter_syntax_check_and_exported_schema_key_constants`、`agyrs-edits::tests::regressions::null_hunks_with_other_ops_and_null_rename_to_are_treated_as_omitted`、`agyrs-mcp::apply_verify_cwd_flag_and_validation`（`crates/agyrs-mcp/tests/cli_integration.rs`）、`node tests/run-blackbox-stress.mjs`（`S10`）
- **默认工作区 `cwd` 写入安全边界、只读目录保护与锁内 TOCTOU 复核**：默认在第 0 阶段以 `[effects: none]` 拒绝任何逃逸 `cwd` 的写/改名/删操作及 `verify.cwd`（含 `../`、越界绝对路径、符号链接及目录符号链接逃逸，且对外部 UNC 路径纯词法先行拦截、零 SMB `stat` 阻塞），同时保留工作区内合法符号链接与 `..hidden` 文件名；仅 `AGYRS_ALLOW_OUTSIDE_CWD=1`（`true`/`yes`/`on`）显式放行跨工作区写入；支持可重复 `--read-only-dir <DIR>` 与 `AGYRS_READ_ONLY_DIRS` 将子目录标记为只读（拦截编辑、删除、创建、重命名源与重命名目标及软链落点）；在 Phase 2 持有 `COMMIT_MUTEX` 与文件锁、落盘提交前再次复核全部计划路径的 `.git`、`cwd` 与只读目录边界，阻断规划到提交窗口的 TOCTOU 符号链接替换攻击。
  - 挂钩测试：`agyrs-edits::tests::audit_regressions::workspace_cwd_write_boundary_rejects_escapes_by_default`、`agyrs-edits::tests::audit_regressions::external_unc_paths_rejected_lexically_without_smb_stat`、`agyrs-edits::tests::audit_regressions::sibling_external_paths_keep_unique_display_identities_across_diff_best_effort_and_cas`、`agyrs-edits::tests::audit_regressions::read_only_dir_blocks_writes_deletes_creates_renames_and_lock_toctou_guard_holds`、`agyrs-mcp::apply_cwd_boundary_blocks_by_default_and_allows_env_opt_out`（`crates/agyrs-mcp/tests/cli_integration.rs`）
- **完整文件生命周期、扁平单 hunk 简写与编码保真**：支持 `hunks`、`create`、`overwrite`、`delete`、`renameTo`（含 Windows 仅大小写重命名及跨目录同名外部路径唯一标识）；单 hunk 修改可直接平铺 `{path, target, replacement, endTarget?, insert?, startLine?, endLine?, replaceAll?, ignoreIndentation?, regex?, regexFlags?}` 并可与 `renameTo` 组合，禁止与 `hunks`/`create`/`delete` 混用以 `[effects: none]` 拒绝；无损保持 UTF-16LE/BE BOM、GB18030（含 `hunks`、`create + overwrite`、`delete` 差异与 `syntaxCheck` 预检，且严格拒绝不可映射字符如 `U+E5E5`）与 CRLF。
  - 挂钩测试：`agyrs-edits::tests::planning::create_overwrite_delete_and_rename_to_lifecycle`、`agyrs-edits::tests::validation::flat_single_hunk_shorthand_and_conflict_guards`、`agyrs-edits::tests::planning::preserves_utf16le_bom_and_crlf_endings`、`agyrs-edits::tests::hardening::gb18030_hunk_edit_preserves_encoding_and_crlf_and_rejects_unmappable_atomically`、`agyrs-edits::tests::hardening::gb18030_create_overwrite_preserves_encoding_while_corrupt_bytes_allow_utf8_recovery`、`agyrs-edits::tests::hardening::gb18030_delete_and_strict_syntax_check_work_end_to_end`、`agyrs-core::encoding::tests::property_encoding_roundtrip_and_strict_unmappable_invariants`、`agyrs-edits::tests::audit_regressions::windows_case_only_rename_without_hunks_rejects_readonly_file`、`node tests/run-blackbox-stress.mjs`（`S4`）
- **锚点匹配、正则与精准排错诊断**：
  - 同文件多 hunk 统一基于原始文本匹配，重叠或前向依赖 hunk 原子报错并提示合并；自重叠字面量（如在 `"aaa"` 中找 `"aa"`）在主匹配与尾空白回退路径下统一判为歧义。
  - 支持整行 `endTarget`（可用 `endLine` 消歧）、整行 `insert: before|after`、`ignoreIndentation` 智能重缩进与仅 `startLine` 单边消歧。
  - `regex: true` 安全展开 `$1`/`${name}` 与 `\1`..`\9` 且不破坏 Windows 路径与 UNC 反斜杠；字面量模式绝不解释 `$` 序列。
  - 文件末尾缺换行符给出明确差异与提示；缩进或 Tab/空格不匹配给出可视化 `→` 诊断与 `ignoreIndentation: true` 建议；多处歧义匹配附带最多 6 行精简代码片段（`L<n>: ...`，Tab 显示为 `→`）；缺文件读取失败时低成本提示同目录残留 `.agy-bak-*` 恢复文件。
  - 挂钩测试：`agyrs-edits::tests::planning::literal_replacement_never_interprets_dollar_sequences`、`agyrs-edits::tests::planning::overlap_guard_rejects_overlapping_hunks_atomically`、`agyrs-edits::tests::planning::ignore_indentation_realigns_replacement_and_trailing_ws_tolerates_unique_match`、`agyrs-edits::tests::planning::end_target_and_insert_before_after_and_regex_work_accurately`、`agyrs-edits::tests::diagnostics_and_regex::regex_backslash_backreferences_expand_safely_and_preserve_paths`、`agyrs-edits::tests::diagnostics_and_regex::eof_missing_trailing_newline_reports_clear_diff_and_hint`、`agyrs-edits::tests::diagnostics_and_regex::start_line_only_disambiguates_multiple_matches_without_weakening_bounded_ranges`、`agyrs-edits::tests::diagnostics_and_regex::multi_hunk_diagnostics_explain_original_content_matching_and_merge_advice`、`agyrs-edits::tests::diagnostics_and_regex::tab_vs_space_and_indentation_mismatch_emits_actionable_diagnostic`、`agyrs-edits::tests::diagnostics_and_regex::self_overlapping_targets_rejected_consistently_with_start_line_and_trailing_ws`、`agyrs-edits::tests::hardening::orphan_backup_hint_surfaces_on_missing_target_and_ambiguous_errors_show_snippets`、`agyrs-edits::tests::audit_regressions::regex_replacement_preserves_windows_paths_and_unc_ips`、`node tests/run-blackbox-stress.mjs`（`S9`、`S10`）
- **净新增语法门禁、CAS 锁、瞬时抢锁重试、单步原子落盘与回滚、封顶读取与 Windows 零残留**：`syntaxCheck`（`off`/`warn`/`strict`）仅针对净新增 Tree-sitter 语法错误报警或拦停（不误报旧错误）；`edits.len() >= 4` 时并行执行入口规范化、边界校验与规划；提交受 `COMMIT_MUTEX` + 256 槽跨进程锁保护，Phase 2 并行执行 CAS 校验与锁内边界复核（2 秒安全窗口快检：文件修改距今 `>= 2s` 且 `len`/`mtime` 一致免重读，2s 窗口内或未来/异常时间戳回退全字节校验）并通知 `WorkspaceEngine::notify_paths_mutated`；临时文件独占创建（`create_new(true)`），常规同路径替换与回滚直走单步原子 `rename`（仅软链或 Windows 大小写差异目标使用两步备份），消除并发读 `ENOENT` 瞬时窗口，且在回滚失败时按需落盘 `.agy-bak-*` 恢复副本；Windows 改名与删备份内置短促有界瞬时抢锁重试且不再静默吞掉残留删除错误（透出 `cleanup_warnings`）；所有文件读取路径统一走硬字节封顶读取（`MAX_EDIT_FILE_BYTES = 10 MiB`）；遭遇只读或持续独占句柄锁时零临时/备份残留并提示用可达 CLI `agyrs file-locks <path> --json` 排查。
  - 挂钩测试：`agyrs-edits::tests::validation::atomic_50_file_batch_write_and_limit_guard`、`agyrs-edits::tests::verify_and_syntax::syntax_check_strict_blocks_writes_and_best_effort_skips_only_bad_files`、`agyrs-edits::tests::verify_and_syntax::syntax_check_warn_and_off_modes_preserve_output_budget`、`agyrs-edits::tests::verify_and_syntax::syntax_check_delta_avoids_false_positives_on_preexisting_errors`、`agyrs-edits::tests::transactions::best_effort_commits_valid_files_and_reports_failed_ones`、`agyrs-edits::tests::transactions::cas_conflict_detection_blocks_stale_disk_writes`、`agyrs-edits::tests::transactions::cas_fast_window_skips_reread_for_aged_files_and_catches_same_size_tampering_within_window`、`agyrs-edits::tests::transactions::delete_and_rename_respect_readonly_files_without_leaking_backups`、`agyrs-edits::tests::hardening::concurrent_reader_observes_zero_enoent_and_no_torn_reads_across_atomic_commits`、`agyrs-edits::tests::windows_locking::windows_readonly_file_rejected_with_zero_temp_residue`、`agyrs-edits::tests::windows_locking::windows_exclusive_handle_lock_rejected_cleanly`、`agyrs-edits::tests::windows_locking::windows_read_share_without_delete_fails_rename_and_cleans_up`、`agyrs-edits::tests::windows_locking::windows_transient_read_share_lock_retries_and_commits_cleanly`、`agyrs-edits::tests::windows_locking::cleanup_backup_failure_surfaces_warning_and_capped_read_enforces_limit`、`node tests/run-blackbox-stress.mjs`（`S4`）
- **内联 `verify` 与 `rollbackOnVerifyFail` 不变量（不可变更）**：已提交且 `rollbackOnVerifyFail == false` 时，即使 `verify` 失败也必须返回 `is_error == false`、首行显眼 `[VERIFY <status> — fix before proceeding]` 徽章与 `[effects: applied — edits committed; do NOT re-apply, fix forward]`；`rollbackOnVerifyFail == true` 时按逆序完整回滚（先 LIFO 删新建目录再恢复已删文件）、重新通知引擎并返回 `is_error == true`。
  - 挂钩测试：`agyrs-edits::tests::windows_locking::apply_edits_effects_tags_on_abort_rollback_and_forward_verify_failure`、`agyrs-edits::tests::transactions::rollback_on_verify_fail_restores_all_operations_and_keeps_changes_on_pass`、`agyrs-edits::tests::audit_regressions::rollback_removes_created_dirs_in_lifo_order_before_restoring_deleted_file`、`agyrs-edits::tests::verify_and_syntax::two_mb_noisy_verify_log_is_compacted_preserving_errors_and_exit_code`、`node tests/run-blackbox-stress.mjs`（`S4`）
- **无 `roots/list` 时全绝对路径 `edits` 推导 `verifyCwd`**：未提供 `cwd` 且无客户端 `roots/list` 时，若全部 `edits[].path` 为绝对路径且携带 `verify` 但省略 `verifyCwd`，从 `edits[].path` 推导公共工作区根作为默认校验目录并继续执行边界校验。
  - 挂钩测试：`agyrs-mcp::tools::tests::apply_edits_abs_targets_allow_omitted_verify_cwd`

- **内联校验注入与续读**：会话的 `VerifyRunner` 接收命令、已解析工作目录、从请求到达起计的截止时间和渲染预算。跨平台独立调用使用本地校验器。两条路径共用压噪规则，进程清理结束后处理回滚。当 `log_read` 已启用，捕获或首屏渲染截断、或执行超时，结果才附上留存的 `log_id`。响应正文包含句柄，结构化结果包含 `log_id`、`timed_out` 和 `exit_code`。
  - 挂钩测试：`agyrs-edits::tests::verify_runner::injected_runner_obeys_rollback_and_exposes_only_reachable_clipped_logs`、`agyrs-edits::tests::verify_runner::expired_request_skips_local_spawn_and_rolls_back`、`node tests/unified-blackbox.mjs`。

- **执行权限与文件锁归因**：工具面隐藏全部执行工具时，MCP、CLI 和 IPC 服务端在写入前拒绝带 `verify` 或 `verifyCwd` 的请求，返回 `[effects: none]`。预演仅按原规则校验参数。规划、CAS 二次读取与提交遇到的持续 Windows 共享锁错误只查询实际失败的现存文件，正文与 `structuredContent.file_locks` 给出占用进程名、PID 和匹配的会话 `job_id`。无占用者或查询失败时保留 OS 错误。
  - 挂钩测试：`agyrs-edits::tests::verify_runner::disabled_execution_rejects_string_object_and_cwd_before_writing`、`agyrs-edits::tests::verify_runner::sharing_failures_identify_the_locked_file_in_planning_and_parallel_commit`、`agyrs-edits::tests::windows_locking::cas_reread_attributes_locks_acquired_after_planning_on_rename_source_or_destination`、`node tests/unified-blackbox.mjs`。

- **改后公开 API 签名变更轻量预警**：非 `dryRun` 提交修改现有代码文件后，在失效通知前复用 `FileAstCache` 预取旧符号并结合内存前后文本与 `Arc<dyn AstAnalyzer>` 零额外磁盘 IO 并行比对公开导出符号签名与删除变更（`candidates.len() >= 4` 启用 Rayon 并行，`verify` 通过保留暖缓存、真实回滚则清理）；仅在确实改动公开 API 时、在剩余字节预算允许范围内附带一行 `[api-impact: ... — run diff_impact to check callers]`，纯函数体改动零输出、绝不抢占 `verify`/`diff`/语法告警预算。
  - 挂钩测试：`agyrs-mcp::tools::api_impact_tests::apply_edits_reports_exported_signature_changes_without_false_positives_on_body_edits`、`agyrs-edits::tests::transactions::sig_impact_reuses_ast_cache_in_parallel_and_verify_pass_preserves_warm_cache`

## 5. 明确不做什么（Non-Goals）

- **不提供 `sequential` 链式 hunk 模式**：所有 hunk 均基于原始文件内容匹配，连续改动应合并为单个 hunk。
- **不提供纯行号盲替换模式**：任何区间编辑都必须锚定文本（`target` + 可选 `endTarget`），杜绝行号漂移导致静默改错。
- **`dryRun: true` 下不执行内联 `verify`**：预演未改动磁盘，直接跳过校验。
- **不改写系统底层文件不存在错误文案**：缺文件时直接透出清晰 OS 错误信息。

## 6. 技术约束（Constraints）

- **硬上限**：`MAX_EDITS_PER_CALL = 50`、`MAX_EDIT_FILE_BYTES = 10 MiB`、`LOCK_SLOTS = 256`、`verify` 默认超时 `60s`、`maxVerifyChars` 下限 `300`（默认 `4,000`）。
- **Schema 白名单锁步**：`crates/agyrs-edits/src/parse/diagnostics.rs` 中的全部参数键白名单（顶层、`edits[i]`、`hunks[j]` 与 `VERIFY_SPEC_KEYS`）必须与 `apply_edits` MCP Schema 完全一致（由 `agyrs-mcp::contract_tests::apply_edits_schema_keys_match_validator_whitelists_exactly` 强制锁死）。
- **C 语法库与校验隔离**：语法检查仅经 `Arc<dyn agyrs_core::AstAnalyzer>`，内联校验统一经 L1 `agyrs-verify`。
