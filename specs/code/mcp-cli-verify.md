# 模块规格：双壳入口、校验与启动快照（MCP / CLI / `verify` / `snapshot`）

> 负责目录：`crates/agyrs-app/src/`、`crates/agyrs-mcp/src/`、`crates/agyrs-verify/src/`、`crates/agyrs-snapshot/src/`

## 1. 解决什么问题（Problem）

单个原生 `agyrs` 可执行文件需要同时优雅支撑三种截然不同的运行形态：（1）长生命周期、高并发、严格控制工具 Schema 体积的 MCP stdio 服务；（2）给子代理和脚本使用的零开销一次性 CLI（退出码确定、无卡死）；（3）`<50 ms` 且故障降级不拦路的 `SessionStart` 启动快照钩子，以及自动压噪保根因的 `verify` 校验器。一旦 MCP Schema、CLI 参数、帮助文案或校验/快照契约发生漂移，就会直接破坏工具调用与上下文预算。

## 2. 可量化达标标准（Success Metrics）

- **MCP Schema 字节预算（由 `contract_tests` 硬校验，含 4-hint `ToolAnnotations`）**：
  - Eager 工具：`batch_search <= 3600 B`、`apply_edits <= 4400 B`（扁平 `verify` + `verifyCwd` + 扁平单 hunk 简写字段 + 精准逐字段说明，全工具禁 `oneOf`/`anyOf`/`$ref`）（Eager 总计 `<= 8000 B`）。
  - Lazy 工具：`quick_outline <= 2400 B`（含精确 `symbols[]`）、`diff_impact <= 1600 B`、`dep_graph <= 1600 B`（Lazy 总计 `<= 5600 B`）。
  - Windows 统一入口（`agyrs-app`）：默认 Eager 3 工具 `<= 11,500 B`，默认全量 12 工具 `<= 28,000 B`。
- **启动速度与无挂死退出**：`--version`、`--build-info`、`--help` 与参数用法错误完全不初始化 Tokio；`--build-info` 输出含 `name`/`version`/`git_sha`/`git_dirty`/`profile`/`target` 的编译期来源 JSON（保持 `--version` 纯 semver 契约）；CLI 与 `session-start` 刷新输出后立即退出；`session-start` 严格 `<= 2,800 B` UTF-8（`MAX_SNAPSHOT_BYTES`）且 Git 超时默认 `800 ms`（`DEFAULT_SNAPSHOT_GIT_TIMEOUT_MS`）。
- **校验日志捕获与原样保留**：`agyrs-verify` 捕获上限 `8 MiB`（`VERIFY_MAX_CAPTURE_BYTES`），缺省注入 `CI=1 NO_COLOR=1`；短通过日志（`<= 20` 行且 `<= 2,000` 字符）原样保留（`PassVerbatim`）。

## 3. 使用场景（User Stories）

- 作为 MCP 宿主加载 `agyrs`，希望工具定义精简可控、同时兼容 NDJSON 与 `Content-Length` 帧协议并能从畸形帧中恢复、支持高并发且单个工具 panic 不拖垮整个服务。
- 作为脚本或子代理调用 CLI，希望严格遵守 `0`（成功）/ `1`（业务失败）/ `2`（用法错误）退出码，支持 MSYS `/d/...` 路径，且与 MCP 工具行为 100% 一致。
- 作为每次新对话的开场钩子或构建校验助手，希望瞬间拿到去毒后的项目快照（区分已改与未跟踪文件、超 24KB 规则文件预警），并在构建测试失败时直接看到根因而不是满屏通过进度条。

## 4. 验收标准（Acceptance Criteria）

- Windows 统一入口由 `agyrs-app` 构建。跨平台独立代码程序由 `agyrs-mcp` 构建为 `agyrs-code`。Windows 的 `--version`、`schema` 与控制台中断助手直接返回，`session-start` 使用单线程运行时。统一 stdio 与 IPC 共享一套代码处理函数、工具权限和工作区。受限工具面遇带校验的编辑时在写入前终止；IPC 认证后禁用的编辑返回明确拒绝，CLI 保留终态。
  - 默认工作区索引、活动作业、两类历史记录与独立内联校验的双流缓冲容量合计为 372 MiB 加 32 KiB。各项口径见[终端协议规格](../shell/mcp-and-cli.md)。
  - 挂钩测试：`agyrs-app::options::tests::preserves_subcommand_arguments_that_resemble_host_switches`、`agyrs-app::registry::tests::combined_default_index_and_output_buffers_stay_bounded`、`agyrs-app::registry::tests::unified_catalog_preserves_full_schemas_and_filters_aliases`、`agyrs-app::registry::tests::unified_default_schema_byte_budgets_stay_bounded`、`agyrs-shell::mcp::protocol::tests::dual_framing_batch_and_tool_panic_preserve_connection`。

### 双壳 MCP 与 CLI（`agyrs-mcp`）
- **四处防漂移契约、ToolAnnotations 与 `--read-only`**：`TOOL_SPECS`（`crates/agyrs-mcp/src/tools.rs`）、CLI 解析（`crates/agyrs-mcp/src/cli/*.rs`）、CLI 帮助（`crates/agyrs-mcp/src/cli/help.rs`）与 `crates/agyrs-mcp/src/contract_tests.rs` 在工具名、参数名、领域上限常量、`apply_edits` 键白名单与 Schema 字节预算上严格一致；5 个工具均输出完整 4-hint MCP `ToolAnnotations`（`readOnlyHint`、`destructiveHint`、`idempotentHint`、`openWorldHint`）；在代码 profile 下，`--read-only` 基于 `read_only` 过滤仅注册 4 个只读工具（排除 `apply_edits`），与 `--tools` 交集为空时报退出码 `2`。
  - 挂钩测试：`agyrs-mcp::contract_tests::registry_tools_filter_and_cli_help_stay_aligned`、`agyrs-mcp::contract_tests::mcp_schema_bounds_match_domain_ssot_constants`、`agyrs-mcp::contract_tests::mcp_schema_fields_are_covered_by_cli_help`、`agyrs-mcp::contract_tests::mcp_schema_byte_budgets_stay_bounded`、`agyrs-mcp::contract_tests::mcp_tool_schemas_forbid_one_of_any_of_and_ref`、`agyrs-mcp::contract_tests::apply_edits_schema_keys_match_validator_whitelists_exactly`、`agyrs-mcp::contract_tests::mcp_tools_expose_complete_annotations_and_read_only_filter`
- **双纪元 MCP `2026-07-28` 协议与 `--workspace`**：向下兼容 2025-era `initialize` 零破坏，同时支持 MCP `2026-07-28` 的 `server/discover`（顺序执行并带 `supportedVersions`/`resultType`/`ttlMs`/`cacheScope`）、无状态每请求 `_meta["io.modelcontextprotocol/protocolVersion"]` 解析与未知版本 `-32022`（附 `data: { supported, requested }`）、结果装饰（`resultType: "complete"`，静态目录/技能资源 `cacheScope: "public"`，动态 `agyrs://snapshot` 设 `cacheScope: "private"` 与 `ttlMs: 0`）；`2026-07-28` 模式下禁止反向发起 `roots/list`，并支持 `--workspace <DIR>` / `AGYRS_WORKSPACE` 指定默认工作区。
  - 挂钩测试：`agyrs-mcp::protocol::tests::supports_mcp_2026_07_28_discover_stateless_meta_caching_and_no_roots`
- **运行时形态、立即退出与可选 IPC 桥接不变量**：同步 `fn main()` 对 `--version`/`--build-info`/`--help`/`schema`/用法错误零 Tokio 启动；`session-start` 与 CLI 子命令用 `current_thread` + 本地回退 `workspace_engine: None`；`mcp` 用有界 `multi_thread`（`2..=8` 线程）+ `WorkspaceEngine::global()`；退出前先排空可选 IPC 在途任务并刷新 stdio，再调 `std::process::exit(...)`。
  - 挂钩测试：`agyrs-mcp::help_version_and_unknown_subcommand_exit_codes`（`crates/agyrs-mcp/tests/cli_integration.rs`）、`agyrs-mcp::verify_pass_and_fail_exit_codes`（`crates/agyrs-mcp/tests/cli_integration.rs`）、`node tests/run-blackbox-stress.mjs`（`S1`、`S8`、`S12`）
- **单源 CLI Schema 自省（`agyrs schema`）**：零 Tokio 同步读取 Windows 统一注册表（便携代码入口读取 `TOOL_SPECS`），支持 `agyrs schema [TOOL] [--pretty]`（同时兼容 MCP 工具名与 CLI 子命令别名，未知工具/多余参数返回退出码 `2` 并列出有效名称）。
  - 挂钩测试：`agyrs-mcp::cli::schema::tests::schema_lists_all_tools_in_order_as_compact_json`、`agyrs-mcp::cli::schema::tests::schema_resolves_both_mcp_tool_name_and_cli_subcommand`、`agyrs-mcp::cli::schema::tests::schema_rejects_unknown_name_extra_args_and_unknown_flags`、`node tests/run-blackbox-stress.mjs`（`S12`）
- **只读 MCP `resources` 协议**：`initialize` 宣告 `capabilities.resources: { subscribe: false, listChanged: false }`；`resources/list` 暴露 3 份内嵌 `skill://`（附 `size` 与 `_meta.sha256`）及动态 `agyrs://snapshot`（`<= 2,800 B`、`800 ms` Git 超时、拦截不安全目录）；未知/遍历 URI 返 `-32002`，缺省/空白 `uri` 返 `-32602`。
  - 挂钩测试：`agyrs-mcp::resources::tests::list_resources_exposes_three_skills_with_size_sha256_and_snapshot`、`agyrs-mcp::resources::tests::read_resource_serves_skills_and_rejects_unknown_or_traversal_uris`、`agyrs-mcp::resources::tests::snapshot_resource_builds_bounded_briefing_and_guards_unsafe_cwds`、`agyrs-mcp::contract_snapshot_tests::public_contract_snapshot_resources_wire_protocol`、`agyrs-mcp::mcp_resources_protocol_end_to_end`（`crates/agyrs-mcp/tests/cli_integration.rs`）、`node tests/run-blackbox-stress.mjs`（`S12`）
- **本机热索引 IPC 桥接（插件默认开启 `--ipc`）**：`agyrs mcp --ipc`（或 `AGYRS_SESSION_IPC=1`）在独立命令行显式启用、在 Windows/Unix 插件配置模板默认开启；开启后通过纯 Safe Rust Windows Named Pipe（`reject_remote_clients`）/ Unix Domain Socket（`0o700`/`0o600`）按 PID 隔离监听并在用户私有目录写 `session-<pid>.json`（128-bit 常量时间校验 Token、4 MiB 帧上限、16 并发限流、启动即同步 `--workspace`/默认根并跟踪 `roots/list` 更新、退出排空并删除）；CLI 5 个代码子命令（`--no-ipc` / `AGYRS_NO_IPC=1` 可显式关闭）在 `<= 50 ms` 握手超时内安全降级回本地，对非幂等 `apply_edits` 派发后严禁静默重放。
  - 挂钩测试：`agyrs-mcp::ipc::tests::generates_unique_128bit_hex_tokens_and_compares_in_constant_time`、`agyrs-mcp::ipc::tests::live_ipc_roundtrip_auth_rejection_tool_filter_and_stale_cleanup`、`agyrs-mcp::ipc::tests::ipc_server_advertises_default_workspace_root_without_roots_list`、`agyrs-mcp::ipc::tests::stalled_ipc_peer_falls_back_within_handshake_budget`、`agyrs-mcp::ipc::tests::shutdown_drains_inflight_ipc_tool_and_apply_edits_never_replays_on_protocol_error`、`agyrs-mcp::phase_c_ipc_bridge_live_host_forwarding_write_through_and_cleanup`（`crates/agyrs-mcp/tests/cli_integration.rs`）、`node tests/run-blackbox-stress.mjs`（`S12`）
- **MCP 帧协议、并发隔离与 CLI 严格退出码**：支持 NDJSON（含纯空白行自动跳过不阻塞后续帧）与 `Content-Length`、畸形帧恢复、40 路并发与工具 panic 隔离；CLI 严格遵守 `0`/`1`/`2` 退出码，仅在显式传 `--json-file` 或 `--json-stdin` 时读取 JSON（非 TTY 漏传位置参数直接报清晰用法错而不误读/卡死 stdin），误传 MCP 驼峰参数（如 `--outputMode`/`--dryRun`）时给出可执行的正确 CLI 参数提示，显式传 `--max-chars`/`--max-verify-chars` 或 JSON 内 `maxVerifyChars` 超出默认 `9,800` 且未显式指定 `--max-bytes` 时自动抬升字节上限。
  - 挂钩测试：`agyrs-mcp::contract_snapshot_tests::public_contract_snapshot_initialize_and_tools_list`、`agyrs-mcp::contract_snapshot_tests::supports_content_length_batch_and_malformed_frame_recovery`、`agyrs-mcp::framing::framing_tests::isolates_tool_panic_and_keeps_serving_subsequent_requests`、`agyrs-mcp::framing::framing_tests::pipelined_initialize_completes_before_following_tool_call`、`agyrs-mcp::framing::framing_tests::ndjson_skips_whitespace_only_lines_without_stalling_buffered_frames`、`agyrs-mcp::cli::options::tests::max_chars_raises_default_max_bytes_unless_max_bytes_is_explicit`、`agyrs-mcp::cli::apply::tests::apply_cli_supports_flat_ipc_verify_cwd_override_and_json_max_verify_chars_budget`、`agyrs-mcp::snapshot_and_outline_subcommands`、`agyrs-mcp::outline_directory_view_and_kinds_subcommand`、`agyrs-mcp::outline_line_range_subcommand_and_validation`、`agyrs-mcp::search_single_flags_and_bom_json_stdin_batch`、`agyrs-mcp::apply_dry_run_commit_and_failure_rollback`、`agyrs-mcp::apply_verify_cwd_flag_and_validation`、`agyrs-mcp::non_tty_missing_positionals_return_usage_error_instead_of_reading_stdin`、`agyrs-mcp::cli_usage_errors_return_exit_code_2_consistently`、`agyrs-mcp::cli_mcp_flag_misuse_emits_actionable_hints`（以上 9 项均位于 `crates/agyrs-mcp/tests/cli_integration.rs`）、`node tests/run-blackbox-stress.mjs`（`S1`、`S8`、`S9`）
- **MCP 单次调用超时熔断**：`McpServer` 在 `tools/call` 分发层使用 `tokio::time::timeout` 强制执行 `MCP_CALL_BUDGET_SEC`（`150s`）超时熔断（对写入工具 `apply_edits` 内联校验在 `150s` 内预留 `5s` 进程树清理与回滚余量，并在分发层给生产预算额外留 `5s` 回滚宽限窗，避免回滚中途被强杀），超时返回明确错误且不阻断后续请求。
  - 挂钩测试：`agyrs-mcp::contract_tests::mcp_schema_bounds_match_domain_ssot_constants`、`agyrs-mcp::protocol::tests::tools_call_enforces_call_budget_timeout_and_keeps_serving`

### 独立与共享校验器（`agyrs-verify`）
- **通过日志保留、Cargo 多目标汇总、首错源码上下文摘录、执行底座加固与失败根因压噪**：Windows 统一入口的独立和内联验证共用 `ExecutionService`，便携回退使用 `agyrs-core` 进程模块；失败且存在工作区内常规文本首错 `file:line` 定位时在剩余预算内附带 5–7 行源码上下文（严格校验 `canonicalize` 在 `cwd` 内、非二进制且 `<= 2 MiB`），并由 `agyrs-app` 经依赖反转 trait 注入 `agyrs-shell` 的 `exec`/`exec_batch` `options.verify_compact` 模式（同时保留 `log_id`）。两者均采用保头+环形真尾捕获（`8 MiB`）与 UTF-8 → GB18030 防乱码解码、`-c --` 防短横线误判、Windows `CREATE_NO_WINDOW`、5 秒 TTL 缓存的 `HKLM`/`HKCU` 注册表 `PATH` 刷新（纯 Safe Rust 零 `unsafe`）及伴随 Git Bash `PATH` 注入；Windows 下无论 Git Bash 还是 `cmd.exe` 回退分支均缺省注入 `PYTHONUTF8=1` 与 `CI=1 NO_COLOR=1`；短通过日志原样保留；长 Cargo workspace 通过日志汇总所有 `test result:` 并排除 `Doc-tests` 标题；非 Cargo 通过摘要可扩展至 `maxChars.min(1_200)`；失败时优先保留 panic/根因行并折叠绿灯阶段（含 pytest 嵌套括号 `PASSED` 与纯点号 `.py .... [N%]` 行，不折叠 `F`/`E`/`x`/`s`）。
  - 挂钩测试：`agyrs-verify::source_context::tests::extracts_workspace_bounded_context_across_languages_and_rejects_escapes`、`agyrs-app::edit_backend::tests::windows_verify_compactor_renders_compact_summary_and_source_context`、`agyrs-core::process::tests::windows_registry_path_parses_expands_dedupes_and_decodes_gb18030`、`agyrs-core::process::tests::windows_registry_path_cache_reads_real_entries_on_windows`、`agyrs-verify::compactor::tests::short_multiline_passing_output_is_preserved_verbatim`、`agyrs-verify::compactor::tests::cargo_workspace_test_output_aggregates_targets_and_ignores_doc_test_headers`、`agyrs-verify::compactor::tests::non_cargo_long_test_outputs_keep_full_summaries_beyond_320_chars`、`agyrs-verify::compactor::tests::root_cause_panic_takes_priority_over_earlier_test_failed_progress_tick`、`agyrs-verify::compactor::tests::pass_verbatim_boundaries_and_node_test_summary_are_accurate`、`agyrs-verify::log_rules::tests::folds_pytest_dot_and_nested_verbose_passes_while_preserving_failures`、`agyrs-verify::runner::tests::standalone_verify_reports_pass_fail_and_validation_errors`、`agyrs-verify::runner::tests::execute_verify_shell_uses_dash_dash_separator_so_leading_dash_is_not_option`、`agyrs-verify::runner::tests::verify_shell_invocation_sets_pythonutf8_and_refreshed_path_on_windows_branches`、`node tests/run-blackbox-stress.mjs`（`S10`）

### 工作区启动快照（`agyrs-snapshot`）
- **故障放行、安全边界、超 24KB 规则预警与输出去毒**：空或畸形 stdin 直接安全放行（fail-open）；拒绝系统根目录、HOME 与已安装插件目录；规范化 MSYS `/<drive>/...` 路径；并发获取 `gix-odb` 最近提交与 `git status` 并分开展示 `Modified`/`Untracked`；对 `AGENTS.md`/`GEMINI.md`/`CLAUDE.md` 及规则目录做 `<1 ms` 纯 `stat` 检查，仅在超过 `24,000 B` 时发出截断预警；剥离 ANSI 转义、控制字符与 Unicode 双向覆盖符，中文/Emoji 路径下仍严守 `<= 2,800 B` UTF-8。
  - 挂钩测试：`agyrs-snapshot::tests::fails_open_on_empty_malformed_and_non_object_stdin`、`agyrs-snapshot::tests::rejects_filesystem_root_home_and_installed_plugin_dirs`、`agyrs-snapshot::tests::builds_project_snapshot_with_manifests_tree_and_ignores_noisy_dirs`、`agyrs-snapshot::tests::enforces_utf8_byte_budget_under_heavy_cjk_and_emoji_filenames`、`agyrs-snapshot::tests::warns_only_when_workspace_rule_files_exceed_24kb_cap`、`agyrs-snapshot::git_summary::tests::formats_modified_and_untracked_status_separately`、`agyrs-snapshot::workspace::tests::resolves_msys_git_bash_drive_paths_for_workspace_and_plugin_roots`、`agyrs-snapshot::sanitize::tests::strips_ansi_controls_and_bidi_overrides`、`node tests/run-blackbox-stress.mjs`（`S7`、`S10`）

## 5. 明确不做什么（Non-Goals）

- **`verify` 不做按时间戳穿插交错的 stdout/stderr 合并**：校验失败时将 stderr 附在 stdout 之后，保证堆栈与根因行完整不被拆碎。
- **CLI 不拉起后台常驻进程**：所有 CLI 子命令必须保持短生命周期、绝不自动启动后台守护进程；可选 IPC 仅在用户显式启动 `agyrs mcp --ipc` 时按需短连接复用宿主热索引。

## 6. 技术约束（Constraints）

- **版本号锁步**：工作区 `Cargo.toml` 版本必须与 `plugin/plugin.json` 严格一致。
- **单次调用超时上限**：MCP 工具单次调用预算上限 `MCP_CALL_BUDGET_SEC = 150`。
- **单二进制零运行依赖交付**：MCP 服务、全部 CLI 子命令、`session-start` 与 `verify` 编译为单一静态可执行文件交付，无需外部运行时。

Windows 会话验证器与跨平台回退共同使用压噪和字节解码规则；独立 CLI 审计来源为 `verify`，内联为 `apply_edits.verify`。挂钩测试 `agyrs-shell::session::inline_verify::tests::standalone_verify_records_its_own_audit_source_without_retaining_an_unreachable_log`、`agyrs-app::edit_backend::tests::windows_session_and_portable_verifier_render_the_same_capture`；融合 CLI、宿主 IPC 和旧版直接 IPC 写入的权限见 `node tests/run-blackbox-stress.mjs`（`unifiedExecutionPermissions`）。
