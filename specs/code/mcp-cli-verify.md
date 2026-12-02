# 模块规格：双壳入口、校验与启动快照（MCP / CLI / `verify` / `snapshot`）

> 负责目录：`crates/agyrs-mcp/src/`、`crates/agyrs-verify/src/`、`crates/agyrs-snapshot/src/`

## 1. 解决什么问题（Problem）

单个原生 `agyrs` 可执行文件需要同时优雅支撑三种截然不同的运行形态：（1）长生命周期、高并发、严格控制工具 Schema 体积的 MCP stdio 服务；（2）给子代理和脚本使用的零开销一次性 CLI（退出码确定、无卡死）；（3）`<50 ms` 且故障降级不拦路的 `SessionStart` 启动快照钩子，以及自动压噪保根因的 `verify` 校验器。一旦 MCP Schema、CLI 参数、帮助文案或校验/快照契约发生漂移，就会直接破坏工具调用与上下文预算。

## 2. 可量化达标标准（Success Metrics）

- **MCP Schema 字节预算（由 `contract_tests` 硬校验）**：
  - Eager 工具：`batch_search <= 1570 B`、`apply_edits <= 1650 B`（含 `verify` 字符串/对象双形态定义）、`quick_outline <= 880 B`（Eager 总计 `<= 4020 B`）。
  - Lazy 工具：`diff_impact <= 640 B`、`dep_graph <= 725 B`（Lazy 总计 `<= 1340 B`）。
- **启动速度与无挂死退出**：`--version`、`--help` 与参数用法错误完全不初始化 Tokio；CLI 与 `session-start` 刷新输出后立即退出；`session-start` 严格 `<= 2,800 B` UTF-8（`MAX_SNAPSHOT_BYTES`）且 Git 超时默认 `800 ms`（`DEFAULT_SNAPSHOT_GIT_TIMEOUT_MS`）。
- **校验日志捕获与原样保留**：`agyrs-verify` 捕获上限 `8 MiB`（`VERIFY_MAX_CAPTURE_BYTES`），缺省注入 `CI=1 NO_COLOR=1`；短通过日志（`<= 20` 行且 `<= 2,000` 字符）原样保留（`PassVerbatim`）。

## 3. 使用场景（User Stories）

- 作为 MCP 宿主加载 `agyrs`，希望工具定义精简可控、同时兼容 NDJSON 与 `Content-Length` 帧协议并能从畸形帧中恢复、支持高并发且单个工具 panic 不拖垮整个服务。
- 作为脚本或子代理调用 CLI，希望严格遵守 `0`（成功）/ `1`（业务失败）/ `2`（用法错误）退出码，支持 MSYS `/d/...` 路径，且与 MCP 工具行为 100% 一致。
- 作为每次新对话的开场钩子或构建校验助手，希望瞬间拿到去毒后的项目快照（区分已改与未跟踪文件、超 24KB 规则文件预警），并在构建测试失败时直接看到根因而不是满屏通过进度条。

## 4. 验收标准（Acceptance Criteria）

### 双壳 MCP 与 CLI（`agyrs-mcp`）
- **四处防漂移契约**：`TOOL_SPECS`（`crates/agyrs-mcp/src/tools.rs`）、CLI 解析（`crates/agyrs-mcp/src/cli/*.rs`）、CLI 帮助（`crates/agyrs-mcp/src/cli/help.rs`）与 `crates/agyrs-mcp/src/contract_tests.rs` 在工具名、参数名、领域上限常量、`apply_edits` 键白名单与 Schema 字节预算上严格一致。
  - 挂钩测试：`agyrs-mcp::contract_tests::registry_tools_filter_and_cli_help_stay_aligned`、`agyrs-mcp::contract_tests::mcp_schema_bounds_match_domain_ssot_constants`、`agyrs-mcp::contract_tests::mcp_schema_fields_are_covered_by_cli_help`、`agyrs-mcp::contract_tests::mcp_schema_byte_budgets_stay_bounded`、`agyrs-mcp::contract_tests::apply_edits_schema_keys_match_validator_whitelists_exactly`
- **运行时形态与立即退出不变量（不可变更）**：同步 `fn main()` 对 `--version`/`--help`/用法错误零 Tokio 启动；`session-start` 与 CLI 子命令用 `current_thread` + `workspace_engine: None`；`mcp` 用有界 `multi_thread`（`2..=8` 线程）+ `WorkspaceEngine::global()`；退出前刷新 stdio 并调 `std::process::exit(...)`。
  - 挂钩测试：`agyrs-mcp::help_version_and_unknown_subcommand_exit_codes`（`crates/agyrs-mcp/tests/cli_integration.rs`）、`agyrs-mcp::verify_pass_and_fail_exit_codes`（`crates/agyrs-mcp/tests/cli_integration.rs`）、`node tests/run-blackbox-stress.mjs`（`S1`、`S8`）
- **MCP 帧协议、并发隔离与 CLI 严格退出码**：支持 NDJSON（含纯空白行自动跳过不阻塞后续帧）与 `Content-Length`、畸形帧恢复、40 路并发与工具 panic 隔离；CLI 严格遵守 `0`/`1`/`2` 退出码，仅在显式传 `--json-file` 或 `--json-stdin` 时读取 JSON（非 TTY 漏传位置参数直接报清晰用法错而不误读/卡死 stdin），误传 MCP 驼峰参数（如 `--outputMode`/`--dryRun`）时给出可执行的正确 CLI 参数提示，显式传 `--max-chars`/`--max-verify-chars` 超出默认 `9,800` 且未显式指定 `--max-bytes` 时自动抬升字节上限。
  - 挂钩测试：`agyrs-mcp::contract_snapshot_tests::public_contract_snapshot_initialize_and_tools_list`、`agyrs-mcp::contract_snapshot_tests::supports_content_length_batch_and_malformed_frame_recovery`、`agyrs-mcp::framing::framing_tests::isolates_tool_panic_and_keeps_serving_subsequent_requests`、`agyrs-mcp::framing::framing_tests::pipelined_initialize_completes_before_following_tool_call`、`agyrs-mcp::framing::framing_tests::ndjson_skips_whitespace_only_lines_without_stalling_buffered_frames`、`agyrs-mcp::cli::options::tests::max_chars_raises_default_max_bytes_unless_max_bytes_is_explicit`、`agyrs-mcp::snapshot_and_outline_subcommands`、`agyrs-mcp::outline_directory_view_and_kinds_subcommand`、`agyrs-mcp::outline_line_range_subcommand_and_validation`、`agyrs-mcp::search_single_flags_and_bom_json_stdin_batch`、`agyrs-mcp::apply_dry_run_commit_and_failure_rollback`、`agyrs-mcp::apply_verify_cwd_flag_and_validation`、`agyrs-mcp::non_tty_missing_positionals_return_usage_error_instead_of_reading_stdin`、`agyrs-mcp::cli_usage_errors_return_exit_code_2_consistently`、`agyrs-mcp::cli_mcp_flag_misuse_emits_actionable_hints`（以上 9 项均位于 `crates/agyrs-mcp/tests/cli_integration.rs`）、`node tests/run-blackbox-stress.mjs`（`S1`、`S8`、`S9`）
- **MCP 单次调用超时熔断**：`McpServer` 在 `tools/call` 分发层使用 `tokio::time::timeout` 强制执行 `MCP_CALL_BUDGET_SEC`（`150s`）超时熔断（对写入工具 `apply_edits` 内联校验在 `150s` 内预留 `5s` 进程树清理与回滚余量，并在分发层给生产预算额外留 `5s` 回滚宽限窗，避免回滚中途被强杀），超时返回明确错误且不阻断后续请求。
  - 挂钩测试：`agyrs-mcp::contract_tests::mcp_schema_bounds_match_domain_ssot_constants`、`agyrs-mcp::protocol::tests::tools_call_enforces_call_budget_timeout_and_keeps_serving`

### 独立与共享校验器（`agyrs-verify`）
- **通过日志保留、Cargo 多目标汇总、执行底座加固与失败根因压噪**：统一经 `agyrs-core` 进程模块保头+环形真尾捕获（`8 MiB`）与 UTF-8 → GB18030 防乱码解码、`-c --` 防短横线误判、Windows `CREATE_NO_WINDOW` 与伴随 Git Bash `PATH` 注入；缺省注入 `CI=1 NO_COLOR=1`；短通过日志原样保留；长 Cargo workspace 通过日志汇总所有 `test result:` 并排除 `Doc-tests` 标题；非 Cargo 通过摘要可扩展至 `maxChars.min(1_200)`；失败时优先保留 panic/根因行并折叠绿灯阶段（含 pytest 嵌套括号 `PASSED` 与纯点号 `.py .... [N%]` 行，不折叠 `F`/`E`/`x`/`s`）。
  - 挂钩测试：`agyrs-verify::compactor::tests::short_multiline_passing_output_is_preserved_verbatim`、`agyrs-verify::compactor::tests::cargo_workspace_test_output_aggregates_targets_and_ignores_doc_test_headers`、`agyrs-verify::compactor::tests::non_cargo_long_test_outputs_keep_full_summaries_beyond_320_chars`、`agyrs-verify::compactor::tests::root_cause_panic_takes_priority_over_earlier_test_failed_progress_tick`、`agyrs-verify::compactor::tests::pass_verbatim_boundaries_and_node_test_summary_are_accurate`、`agyrs-verify::log_rules::tests::folds_pytest_dot_and_nested_verbose_passes_while_preserving_failures`、`agyrs-verify::runner::tests::standalone_verify_reports_pass_fail_and_validation_errors`、`agyrs-verify::runner::tests::execute_verify_shell_uses_dash_dash_separator_so_leading_dash_is_not_option`、`node tests/run-blackbox-stress.mjs`（`S10`）

### 工作区启动快照（`agyrs-snapshot`）
- **故障放行、安全边界、超 24KB 规则预警与输出去毒**：空或畸形 stdin 直接安全放行（fail-open）；拒绝系统根目录、HOME 与已安装插件目录；规范化 MSYS `/<drive>/...` 路径；并发获取 `gix-odb` 最近提交与 `git status` 并分开展示 `Modified`/`Untracked`；对 `AGENTS.md`/`GEMINI.md`/`CLAUDE.md` 及规则目录做 `<1 ms` 纯 `stat` 检查，仅在超过 `24,000 B` 时发出截断预警；剥离 ANSI 转义、控制字符与 Unicode 双向覆盖符，中文/Emoji 路径下仍严守 `<= 2,800 B` UTF-8。
  - 挂钩测试：`agyrs-snapshot::tests::fails_open_on_empty_malformed_and_non_object_stdin`、`agyrs-snapshot::tests::rejects_filesystem_root_home_and_installed_plugin_dirs`、`agyrs-snapshot::tests::builds_project_snapshot_with_manifests_tree_and_ignores_noisy_dirs`、`agyrs-snapshot::tests::enforces_utf8_byte_budget_under_heavy_cjk_and_emoji_filenames`、`agyrs-snapshot::tests::warns_only_when_workspace_rule_files_exceed_24kb_cap`、`agyrs-snapshot::git_summary::tests::formats_modified_and_untracked_status_separately`、`agyrs-snapshot::workspace::tests::resolves_msys_git_bash_drive_paths_for_workspace_and_plugin_roots`、`agyrs-snapshot::sanitize::tests::strips_ansi_controls_and_bidi_overrides`、`node tests/run-blackbox-stress.mjs`（`S7`、`S10`）

## 5. 明确不做什么（Non-Goals）

- **`verify` 不做按时间戳穿插交错的 stdout/stderr 合并**：校验失败时将 stderr 附在 stdout 之后，保证堆栈与根因行完整不被拆碎。
- **CLI 不拉起后台常驻进程**：所有 CLI 子命令必须保持无状态、短生命周期。

## 6. 技术约束（Constraints）

- **版本号锁步**：工作区 `Cargo.toml` 版本必须与 `plugin/plugin.json` 严格一致。
- **单次调用超时上限**：MCP 工具单次调用预算上限 `MCP_CALL_BUDGET_SEC = 150`。
- **单二进制零运行依赖交付**：MCP 服务、全部 CLI 子命令、`session-start` 与 `verify` 编译为单一静态可执行文件交付，无需外部运行时。
