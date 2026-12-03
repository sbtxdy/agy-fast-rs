# 模块规格：AI 接口与命令行入口（mcp-and-cli）

> 归属代码与资产：`crates/agyrs-shell/src/mcp/`、`crates/agyrs-shell/src/cli/`、`crates/agyrs-shell/src/main.rs`、`skills/agyrs-shell/SKILL.md`

## 1. 解决什么问题（Problem）

为 AI 编程客户端和上层插件提供标准化、极低 token 占用、按需可裁剪的 MCP 协议入口，同时保留轻量本地命令行入口用于一次性执行、宿主诊断与审计查询。

## 2. 可量化达标标准（Metrics）

- **独立 shell 入口的 11 工具契约与字节预算**（由 `crates/agyrs-shell/tests/contract_snapshot.rs` 锁定）：精确暴露 `11` 个工具，默认仅 `3` 个高频工具（`exec`、`exec_batch`、`log_read`）标记预加载；序列化 Schema 体积严格受 `MAX_EAGER_SCHEMA_BYTES = 12,000` 与 `MAX_ALL_TOOLS_SCHEMA_BYTES = 24,000` 守卫（含 `exec`/`exec_batch` `options.verify_compact` 及其与 `filter_regex`/`tail_*` 互斥说明、`ready.abort_on_error`、`job_wait.ready`/`options` 完整嵌套说明与 `exec_batch` 失败语义说明）。
- **按需裁剪、只读模式与懒加载开关**：支持顶层启动参数 `--tools <csv>`、`--eager-tools <csv|none>`、`--read-only` 与 `--workspace <DIR>`；11 个工具均输出完整 4-hint `ToolAnnotations`；`--read-only` 仅暴露 7 个 `readOnlyHint: true` 工具（移除 `exec`/`exec_batch`/`job_start`/`job_kill`），与 `--tools` 交集为空时报错退出；未开启工具既不出现在 `tools/list`，调用时也在 `tools/call` 入口直接返回 `-32602` 拦截；`--eager-tools none` 可彻底移除所有 `_meta["anthropic/alwaysLoad"]`；非法工具名、空段或与 CLI 子命令混用均以退出码 `1` 报错退出。
- **双纪元 MCP `2026-07-28` 协议**：保持 2025-era `initialize` 与既有返回零破坏，同时支持 MCP `2026-07-28` 的 `server/discover`、无状态每请求 `_meta["io.modelcontextprotocol/protocolVersion"]` 解析与未知版本 `-32022`（附 `data: { supported, requested }`）、`resultType: "complete"` 与 `ttlMs`/`cacheScope` 缓存语义（动态会话日志与 `resources/list` 标记 `"private"` + `ttlMs: 0`，静态工具/提示词/内嵌技能标记 `"public"`）；`2026-07-28` 模式下（含无状态 `_meta`、省略或相对 `cwd` 及 `exec_batch` 单项相对 `cwd`）禁止反向发起 `roots/list`，并完整保留 `AGYRS_SHELL_REQUIRE_CWD=1`、`--workspace <DIR>`、`AGYRS_SHELL_DEFAULT_CWD` 与回退告警去重语义。
- **中立与出口可达握手指引**：`INSTRUCTIONS` 仅客观说明 Windows 多运行时与诊断能力，不包含“覆盖/劫持客户端默认 shell”类指令，避免插件内多服务路由冲突；当 `--tools` 隐藏部分或全部诊断 MCP 工具时，`instructions_for` 与 `ReachableExits` 自动将握手指引和运行时故障 `hint` 路由至始终可达的 `agyrs doctor|wsl-doctor|port-listeners|file-locks --json` CLI 出口。
- **构建指纹自省**：支持顶层 `--build-info` 输出与 `agyrs --build-info` 同构的编译期来源 JSON（`name`/`version`/`git_sha`/`git_dirty`/`profile`/`target`），保持 `--version` 纯 semver 格式零破坏。
- **协议帧与一次性输入上限**：MCP 入站单条 NDJSON / Content-Length 帧与 CLI `exec --stdin-json` 输入硬上限均为 `16 MiB`；超限帧返回 JSON-RPC `-32600` 并无缝恢复解析下一帧，不崩溃断连。
- **工作区 `roots` 缓存自适应 TTL**：客户端声明 `capabilities.roots.listChanged: true` 且根已校验时缓存 `60 s`；未声明或回退路径保持 `3 s`；收到 `notifications/roots/list_changed` 立即失效。

## 3. 核心使用场景（Scenarios）

1. **MCP 握手、按需过滤与实时协同**：插件以 `agyrs.exe mcp` 启动统一服务，stdio 同时接受 NDJSON 与 Content-Length。旧 shell 原生入口仍可单独构建，支持并发请求、`prompts/get` 获取内嵌使用指南 `agyrs-shell-guide`、反向 `roots/list` 获取工作区、节流进度心跳与取消转后台（经 `job_list` 找回）。
2. **严格入参防错**：所有工具在占用并发槽前完成参数校验；允许可选字段传 JSON `null`，严格拒绝未知字段、已下线字段（`request_id`、`compact_mode`）、非法类型、越界数值及退役工具名（`job_output`、`request_status`），统一返回 `-32602` 错误文本。
3. **一次性终端执行、Schema 自省、本地诊断与审计**：`exec` 支持三种严格互斥入参模式（`--stdin-json`/`-`、位置 JSON 参数、具名标志 `--command`/`--shell`/`--cwd`/`--tail-bytes`/`--stdout-encoding`/`--stderr-encoding`/`--verify-compact` 等，及 `--pretty` 美化输出）复用与 MCP 一致的执行引擎并支持 `--log-dir` 全量落盘（Windows 统一入口为 CLI `exec --verify-compact` 注入 `BuildOutputCompactor` 并拒绝与 `--filter-regex`/`--tail-*` 互斥组合）；`schema [TOOL] [--pretty]` 直读 Tier 0 `src/shared/schemas.rs` 输出单源内联 Schema；本地子命令支持 `doctor`（含 `--port` + `--cwd` 同时执行宿主体检与端口查询）、`wsl-doctor`、`port-listeners`、`file-locks` 与 `audit`（含 `audit clean`）。
4. **只读 MCP `resources` 暴露**：通过 `resources/list`、`resources/templates/list` 与 `resources/read` 提供内嵌 `skill://agyrs-shell/SKILL.md`（含 `size` 与 `_meta.sha256`）及模板 `agyrs-shell://logs/{id}`（仅限会话内句柄、支持 `stream`/`offset`/`limit` 且严格封顶 `1 MiB`）。

## 4. 验收条件与测试锚点（Acceptance Criteria）

- Windows 插件入口 `agyrs mcp` 将 5 个代码工具与 7 个终端工具列在同一服务，显式 `--tools` 可启用其余 4 个诊断。默认按 eager 加载 `batch_search`、`apply_edits`、`exec`，`--profile code|shell` 可独立运行各引擎。统一前缀 `agyrs_agyrs_` 与原服务前缀仅为已启用工具转发；统一会话的 `prompts`、`resources` 与 `resourceTemplates` 同样按启用 profile 严格过滤（`--profile code` 不暴露终端提示词/技能/日志模板，`--profile shell` 不暴露代码技能与快照资源）。工具定义与原引擎保持一致，发布时记录默认 `tools/list` 实测字节数。
  - 挂钩测试：`agyrs-app::registry::tests::unified_catalog_preserves_full_schemas_and_filters_aliases`、`agyrs-app::registry::tests::unified_default_schema_byte_budgets_stay_bounded`、`agyrs_app::session::tests::unified_session_scopes_prompts_and_resources_by_profile`。
- 默认工作区索引配置为 256 MiB。普通执行和作业最多占 32 个活动名额，已完成作业与独立日志各有 32 个历史名额。每个名额的 stdout、stderr 两路各最多保留 512 KiB 头部与 16 KiB 尾部。独立校验的 1 个名额另有一对普通日志缓冲，每路再留 8 MiB 压噪捕获。普通名额为 99 MiB，校验名额为 17 MiB 加 32 KiB，配置容量总计 372 MiB 加 32 KiB。传递同一输出句柄时共享其缓冲。磁盘转存有独立配额，进程 RSS 还包含解析临时数据及运行时分配。
  - 挂钩测试：`agyrs-app::registry::tests::combined_default_index_and_output_buffers_stay_bounded`。
- 统一会话使用同一执行器、作业日志和工作区解析器。静态 `--workspace` 优先于反向查询。NDJSON 和 Content-Length 可混用，单条及批量请求均以各自帧格式回包。工具 panic 只影响该次调用，连接断开即取消运行中的进程和校验。
  - 挂钩测试：`agyrs-core::mcp_proto::tests::dual_framing_batch_and_tool_panic_preserve_connection`。

- [x] **11 工具清单、3 预加载、中立指引、内联 Schema 无禁用关键字、精简字节预算与 `ToolFilter`**：
  - `locks_public_11_tool_mcp_contract`（`cargo test -p agyrs-shell --test contract_snapshot`）
  - `mcp::schemas::tests::tool_definitions_cover_exactly_11_closed_inline_tools_with_three_eager`
  - `mcp::schemas::tests::tool_definitions_for_applies_subset_and_eager_override`
  - `shared::schemas::tests::looks_up_all_canonical_tool_definitions_by_name`
  - `shared::tools::tests::tool_filter_parses_subsets_eager_none_and_rejects_invalid`
  - `shared::tools::tests::reachable_exits_and_instructions_track_tool_filter_subsets`
  - `exec::failure_hint::tests::routes_failure_hints_to_cli_exits_when_mcp_diag_tools_are_hidden`
  - `mcp::server::tests::filtered_tool_profile_routes_instructions_and_exec_hints_to_cli`
  - `tests/shell-blackbox/run.mjs`（Case 1、Case 15）
- [x] **Schema 与参数解析双向一致、拒绝未知/已移除字段与被隐藏工具调用**：
  - `mcp::schemas::tests::schema_parser_bidirectional_consistency_accepts_optional_nulls_and_rejects_unknown_fields`
  - `mcp::schemas::tests::parsers_reject_cross_operation_and_invalid_fields`
  - `mcp::server::tests::strict_parameter_validation_rejects_invalid_inputs_with_is_error_and_32602`
  - `mcp::server::tests::tool_filter_subsets_tools_list_overrides_eager_and_blocks_hidden_calls`
  - `mcp::responses::tests::tool_invalid_params_matches_sdk_format_without_structured_content`
  - `tests/shell-blackbox/run.mjs`（Case 2、Case 15）
- [x] **16 MiB 有界读帧恢复、并发请求保护、取消移交与进度心跳**：
  - `agyrs-core::mcp_proto::tests::read_bounded_line_rejects_oversized_frame_and_recovers_on_next_line`
  - `agyrs-core::mcp_proto::tests::peer_driver_recovers_after_oversized_frame_with_32600_and_serves_next_request`
  - `agyrs-core::mcp_proto::tests::in_flight_guard_reusing_same_id_does_not_evict_newer_request`
  - `mcp::progress::tests::throttles_maps_phases_allows_finish_bypass_and_silences_after_stop`
  - `mcp::server::tests::notifications_cancelled_triggers_foreground_handoff`
  - `mcp::server::tests::handshake_tools_list_prompts_and_protocol_errors`
- [x] **MCP `roots/list` 自适应缓存、即时失效与慢根不拖死后续根**：
  - `mcp::workspace::tests::list_changed_extends_verified_ttl_invalidates_immediately_and_keeps_short_fallback_ttl`
  - `mcp::workspace::tests::collects_ready_later_root_when_earlier_root_stalls_past_deadline`
  - `mcp::server::tests::roots_list_changed_capability_controls_workspace_cache_ttl`
  - `tests/shell-blackbox/run.mjs`（Case 9）
- [x] **CLI 子命令解析（含 `schema`、`--tools`/`--eager-tools`、`doctor --port --cwd` 与拒绝已下线 `init`/`uninstall`/`update`）、一次性 `exec` 三模式互斥（`--stdin-json`/`-`/位置 JSON/具名参数含 `--tail-bytes`/`--stdout-encoding`/`--stderr-encoding`/`--verify-compact` 及互斥校验与 Windows 统一入口注入 `BuildOutputCompactor` + `--pretty`）与 `--log-dir` 全量落盘**：
  - `cli::tests::parses_all_subcommands_aliases_version_and_mcp_filter_flags`
  - `cli::tests::run_cli_routes_mcp_tool_filter_and_rejects_invalid_combinations`
  - `cli::doctor_cmd::tests::doctor_port_with_cwd_runs_host_and_port_while_port_alone_short_circuits`
  - `cli::schema_cmd::tests::renders_all_tools_compact_and_pretty`
  - `cli::schema_cmd::tests::resolves_canonical_names_and_hyphenated_aliases`
  - `cli::schema_cmd::tests::rejects_unknown_tool_name_listing_all_11_valid_tools`
  - `cli::exec_args::tests::named_args_build_exact_equivalent_execute_request_to_json`
  - `cli::exec_args::tests::rejects_missing_mode_mutual_exclusion_conflicts_and_invalid_values`
  - `cli::exec_args::tests::verify_compact_flag_sets_option_and_rejects_conflicting_filters`
  - `cli::exec_cmd::tests::real_bash_exec_all_three_input_modes_pretty_and_options_match`
  - `cli::exec_cmd::tests::real_git_bash_named_flags_tail_bytes_and_per_stream_encodings`
  - `cli::exec_cmd::tests::real_bash_exec_bom_exit_code_timeout_cancel_and_raw_log_dir`
  - `cli::exec_cmd::tests::rejects_missing_flag_unknown_fields_oversized_and_blank_log_dir`
  - `cli::exec_cmd::tests::exec_cli_injects_output_compactor_for_verify_compact`
  - `cli::audit_cmd::tests::audit_query_jsonl_filters_id_miss_and_clean`
  - `tests/shell-blackbox/run.mjs`（Case 16）
- [x] **MCP `resources` 协议（内嵌 `skill://agyrs-shell/SKILL.md` + `agyrs-shell://logs/{id}` 模板与安全错误码）**：
  - `mcp::resources::tests::parses_valid_and_invalid_log_queries_and_validates_ids`
  - `mcp::server::tests::resources_expose_embedded_skill_and_bounded_session_logs_with_strict_error_codes`
  - `tests/shell-blackbox/run.mjs`（Case 17）
- [x] **双纪元 MCP `2026-07-28`（`server/discover`、无状态 `_meta`、`-32022`、缓存标注、`AGYRS_SHELL_REQUIRE_CWD` 守卫与 `--workspace` 零 `roots/list`）**：
  - `mcp::workspace::tests::no_roots_resolution_enforces_cwd_required_and_deduplicates_fallback_warning`
  - `mcp::server::tests::mcp_2026_07_28_discover_stateless_caching_and_workspace_no_roots`
  - `mcp::server::tests::modern_2026_enforces_require_cwd_and_never_emits_roots_list_across_stateless_and_relative_cwd`
- [x] **一次性 CLI 收到真实 `Ctrl-C`（`SIGINT`）清理整树并返回退出码 `130`**：
  - `tests/shell-blackbox/run.mjs`（Case 14）

## 5. 明确不做什么（Non-Goals）

- **不内置第三方客户端配置写入与自升级器**：已移除 `init`/`uninstall`/`doctor --target --probe`/`update` 与 `scripts/install.ps1`，安装与分发由上层插件体系负责，服务端本体零外部联网更新代码。
- **不恢复退役工具或字段**：不恢复 v4 `job_output`、v5 `approval*`、已下线 `request_status`/`request_id` 与 `compact_mode`。
- **不使用自动派生生成 MCP Schema**：严禁引入产出 `$ref`/`$defs`/`anyOf`/`oneOf`/`outputSchema` 的生成器破坏客户端兼容性。
- **不向 MCP `stdout` 输出任何日志**：协议模式 `stdout` 严格只写 JSON-RPC 帧，一切诊断日志仅走 `stderr`。

## 6. 技术约束（Constraints）

- 归属分层：`crates/agyrs-shell/src/mcp/` 与 `crates/agyrs-shell/src/cli/` 同属 Tier 6，**严格禁止同层互相依赖**（`cli::run_cli` 返回 `CliAction::ServeMcp { filter, workspace }` 交由 `crates/agyrs-shell/src/main.rs` 分派至 `mcp`），且不得被任何下层依赖（`cargo test -p agyrs-shell --test architecture`）。
- `crates/agyrs-shell/src/main.rs` 必须在 Tokio 初始化前拦截自调用助手参数（`__win32-console-break`）并抑制 Windows 错误弹窗。
- 严禁在含 `#[serde(flatten)]` 的结构体上叠加 `#[serde(deny_unknown_fields)]`。
- 定向验证命令：`cargo test -p agyrs-shell mcp:: && cargo test -p agyrs-shell cli:: && cargo test -p agyrs-shell --test contract_snapshot`。
