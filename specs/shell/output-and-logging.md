# 模块规格：输出处理与日志分页（output-and-logging）

> 归属代码目录：`crates/agyrs-shell/src/output/`、`crates/agyrs-shell/src/shared/present.rs`、`crates/agyrs-shell/src/shared/preview.rs`

## 1. 解决什么问题（Problem）

在 Windows 终端命令常输出中文多编码混杂文本、彩色控制符和数十兆日志的场景下，防止中文乱码、截断丢尾部报错或单次返回撑爆 AI 上下文窗口，同时保证完整原始日志随时可无损分页续读与正则筛选。

## 2. 可量化达标标准（Metrics）

- **三层流缓冲与转存上限**：单流内存保留前 `512 KiB`（`CHANNEL_MEMORY_CAP_BYTES`）+ 环形真尾（默认 `16 KiB`）+ 单流磁盘转存 `64 MiB`（`SPILL_CAP_BYTES`，全局配额 `512 MiB`）；一次性 CLI `--log-dir` 经直通通道落盘不受 `64 MiB` 截断。
- **首屏预算与单页边界**：紧凑纯文本首屏在 `compact` 启用、`structuredContent` 关闭且 `AGYRS_SHELL_DEFAULT_PREVIEW_BYTES` 处于 `1,024..=9,800` UTF-8 字节（`MIN_PREVIEW_BYTES..=MAX_COMPACT_SCREEN_BYTES`；Windows 统一插件默认 `9,216 B` / 9 KiB，历史 `4,096 B` / 4 KiB 保持 100% 兼容，未设该变量时保持 `16 KiB` 常规预览不启用控屏）时严格控制在配置字节预算内；单流 API 预览/分页与 GB18030 行首回溯对齐上限 `64 KiB`（`OUTPUT_CAP_BYTES`）；跨页 ANSI/OSC 状态恢复有界回看 `2 KiB`（`ANSI_RECOVERY_LOOKBACK_BYTES`）。
- **静默探测阈值**：连续无输出达 `4 s` 且末尾命中交互式提示（含 SSH / npm / PowerShell / 中文 / `[Y,N]?`）、锁等待（Cargo/Git/包管理器锁）或全程 0 输出长时间静默时，给出只读诊断并附带活跃作业进程树紧凑摘要（不终止进程）。

## 3. 核心使用场景（Scenarios）

1. **多编码保真与控制符清洗**：按 `auto`（UTF-8 优先 + Windows ACP / `AGYRS_SHELL_OUTPUT_ENCODING` 回退）、`gb18030` 或 `utf-16le` 准确解码中英文与代理对，自动剥离 ANSI/CSI/OSC 序列且跨分页不断字、不漏颜色残留。
2. **超大日志分页与精准过滤**：通过 `log_read` 按字节偏移、尾部字节、`tail_lines` 或 RE2 正则（含上下文行去重）翻阅已转存日志；命中尾部被截断行时在 `read_hint` 给出该行起始偏移，支持直接从行首重读。
3. **动态紧凑首屏自适应拟合（默认 9 KiB，兼容 4 KiB）**：常规长输出超首屏时自动留档 `log_id`、在内存中缩小头尾预览以整体压进配置的紧凑首屏预算，并把 `read_hint` 起点精确推到已展示开头之后（不重复回放开头、扣减头尾重叠、永不指向 EOF），按实测转义密度与当前屏宽动态给出合理翻页页长。

## 4. 验收条件与测试锚点（Acceptance Criteria）

- [x] **UTF-8 / GB18030 / UTF-16LE / 混合编码边界与 ANSI 状态机（含 7-bit ESC 与 C1 CSI/OSC 起始字节快检 `has_ansi_start_bytes`）**：
  - `output::encoding::tests::decodes_gb18030_two_and_four_byte_boundaries`
  - `output::encoding::tests::decodes_utf16le_bom_and_surrogate_pairs`
  - `output::encoding::tests::decodes_mixed_utf8_and_gb18030_lines_without_poisoning`
  - `output::ansi::tests::strips_csi_osc_and_single_char_escapes`
  - `output::ansi::tests::streams_ansi_state_across_page_boundaries`
- [x] **三层存储（`OutputChannel` 分离 `spill`/`inner` 双锁防读端阻塞磁盘转存 I/O）、磁盘转存上限、共享读失效处理与直通全量落盘**：
  - `output::channel::tests::spills_beyond_memory_cap_and_handles_vanished_spill_error`
  - `output::channel::tests::raw_tap_streams_all_bytes_beyond_memory_and_spill_caps`
  - `output::tail_ring::tests::retains_partial_and_wrapped_bytes_in_order`
  - `output::spill::tests::spill_sink_enforces_cap_and_reads_back`
  - `output::spill::tests::clean_spill_dir_respects_live_dead_reused_and_age`
- [x] **有界回看随机分页与头尾重叠预览**：
  - `output::window_read::tests::restores_cross_page_csi_and_long_osc_ansi_states`
  - `output::window_read::tests::read_auto_window_aligns_gb18030_without_newlines_under_64kib`
  - `output::window_read::tests::preview_head_and_tail_computes_overlap_and_failure_tail`
- [x] **正则行过滤、1 MiB 块级行对齐快速 ANSI 剥离与 SIMD 跳扫（含零宽/空匹配正则防死循环）、`TailSelectionSnapshot` 跨预算重渲染复用与被截断行首直跳**：
  - `output::log_lines::tests::filters_regex_with_deduplicated_context_and_ansi_stripping`
  - `output::log_lines::tests::block_prefilter_handles_overlong_lines_bare_cr_case_insensitive_and_cross_chunk_context`
  - `output::log_lines::tests::block_prefilter_terminates_cleanly_on_empty_matching_regexes`
  - `output::log_lines::tests::ansi_block_fast_path_matches_exact_selection_with_context_and_osc_fallback`
  - `output::log_lines::tests::tail_selection_snapshot_matches_fresh_select_log_lines_across_budgets`
  - `output::log_lines::tests::tail_bytes_without_offset_selects_newest_and_sets_clipped_line_start`
  - `tests/shell-blackbox/run.mjs`（Case 5）
- [x] **动态紧凑首屏拟合（4 KiB / 9 KiB）、批处理/默认快照/移交收口、实测转义页长与无损重构**：
  - `mcp::responses::tests::resolves_dynamic_compact_text_budget_up_to_cap_and_disables_default_16k`
  - `shared::present::tests::present_value_unifies_overlap_trim_and_screen_budget_measurement`
  - `shared::present::tests::compact_wire_len_matches_full_serialization_for_large_escaped_and_nested_streams`
  - `shared::preview::tests::accounts_for_json_escaping_in_utf8_budget`
  - `output::read_hint::tests::estimates_page_bytes_from_measured_escape_density_and_utf8_boundaries`
  - `output::read_hint::tests::estimates_page_bytes_accurately_for_utf16le_ascii_and_cjk`
  - `output::read_hint::tests::estimates_page_bytes_dynamically_for_9kib_compact_screen_budget`
  - `session::service::tests::real_git_bash_compact_screen_fit_advances_read_hint_without_replaying_head`
  - `session::service::tests::real_git_bash_compact_screen_fit_multibyte_chinese_and_high_escape_reconstructs_exact_bytes`
  - `session::service::tests::real_git_bash_exec_batch_4kib_compacts_passing_and_trims_failing_within_budget`
  - `session::service::tests::real_git_bash_9kib_compact_screen_fit_and_batch_stay_within_budget`
  - `session::foreground_result::tests::single_stream_handoff_preserves_full_budget_and_tightens_extreme_escapes`
  - `jobs::read::tests::default_snapshot_log_read_20kib_fits_4kib_in_place_with_read_hint`
  - `jobs::read::tests::default_snapshot_log_read_fits_9kib_screen_budget_with_scaled_read_hint`
  - `jobs::read::tests::heterogeneous_ascii_then_dense_json_paging_shrinks_read_hint_and_reconstructs_losslessly`
- [x] **致命退出码识别、展示层裸 `\r` 进度条折叠与二进制/NUL 防污染、扩展静默/锁等待/0 输出与活跃进程树诊断、Windows 抢锁删除重试与多会话自动孤儿转存 GC**：
  - `output::tests::describes_known_posix_and_windows_fatal_exit_codes`
  - `output::sanitize::tests::property_collapse_bare_cr_idempotent_non_expanding_and_zero_bare_cr`
  - `output::sanitize::tests::property_binary_detection_spares_valid_text_and_catches_nul_across_encodings`
  - `output::window_read::tests::preview_and_window_collapse_progress_bars_and_guard_binary_streams_while_preserving_raw_bytes`
  - `output::silence::tests::matches_all_expected_interactive_prompt_patterns`
  - `output::silence::tests::matches_ssh_npm_powershell_chinese_lock_wait_and_zero_output_silence`
  - `output::silence::tests::selects_latest_channel_by_sequence_and_enforces_silence_threshold`
  - `session::service::tests::real_git_bash_progress_collapse_binary_guard_and_silent_handoff_process_tree`
  - `output::spill::tests::clean_spill_dir_enforces_multi_session_global_cap_protecting_live_owners`
  - `output::spill::tests::remove_file_with_retry_recovers_from_transient_windows_sharing_lock`
  - `output::spill::tests::background_orphan_spill_gc_skips_current_pid_and_reclaims_dead_owner`
  - `output::spill::tests::clean_spill_dir_refuses_symlink_or_junction_root`

- [x] **MCP 资源有界日志读取（`agyrs-shell://logs/{id}` 仅限会话句柄、`<= 1 MiB` UTF-8 字符边界截断与分页续读）**：
  - `jobs::registry::resources::tests::lists_and_reads_retained_logs_with_stream_offset_limit_and_1mib_cap`
  - `tests/shell-blackbox/run.mjs`（Case 17）

## 5. 明确不做什么（Non-Goals）

- **不内置构建/测试压噪或 JSON 结构摘要**：已移除 `compact_mode: "verify"` / `"json"`（避免与插件内其他验证/压噪工具重叠）；`agyrs-shell` 本身只做通用原始流解码、过滤、分页与动态紧凑首屏拟合（Windows 统一入口的 `options.verify_compact` 由外部 `agyrs-app` 经依赖反转 trait `BuildOutputCompactor` 注入 `agyrs-verify` 压噪器，不向 `agyrs-shell` 引入构建压噪实现）。
- **不做 O(N) 全文件从头重扫**：随机偏移分页严禁为了恢复 ANSI 状态或编码边界从第 `0` 字节重扫整份大日志。

## 6. 技术约束（Constraints）

- 归属分层：`crates/agyrs-shell/src/output/` 属 Tier 2、`crates/agyrs-shell/src/shared/` 属 Tier 0，禁止引入任何 `unsafe` 代码与反向跨层依赖（`cargo test -p agyrs-shell --test architecture`）。
- 所有首屏线长校验、字段顺序与紧凑省略规则必须汇聚在 `crates/agyrs-shell/src/shared/present.rs` 单一真源，禁止在多个调用点各自手算预算。
- 合并流（`merge_stderr: true`）要求 `stdout` 与 `stderr` 有效编码一致。
- 定向验证命令：`cargo test -p agyrs-shell output:: && cargo test -p agyrs-shell shared::present && cargo test -p agyrs-shell shared::preview`。
