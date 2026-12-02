# 模块规格：本机体检与故障排查（diagnostics）

> 归属代码目录：`crates/agyrs-shell/src/diag/`

## 1. 解决什么问题（Problem）

在 Windows 开发环境中遇到“命令找不到”“中文路径异常”“WSL 跑不起来”“端口被谁占了”“文件被哪个进程锁住了”等问题时，提供免外部脚本、进程内原生执行的快速体检与只读排障工具，既能通过 MCP 供 AI 自助定位，也能通过 CLI 直接在本地终端排查。

## 2. 可量化达标标准（Metrics）

- **4 项只读诊断能力**：统一覆盖宿主环境体检（`doctor`，内含 `15` 项标准工具检查清单，并在 `server` 身份中附带编译期 `git_sha`/`git_dirty`/`build_profile`）、WSL 2 体检（`wsl_doctor`）、TCP 端口监听与 Windows 排除端口段排查（`port_listeners`，端口 `1`–`65535`）以及文件锁排查（`file_locks`，单次最多汇报 `16` 个占用进程）。
- **低延迟与原生无依赖**：端口监听与文件锁直接调用进程内 Win32 原语，不派生 C# 编译器或外部辅助脚本（参考基准：`port_listeners` 亚毫秒级、`file_locks` 毫秒级）。
- **紧凑裁剪与异常保留**：开启 `compact: true` 时，健康态 `doctor` 自动精简冗余明细；一旦存在异常、告警或检查失败，必须完整保留异常字段与排查提示。
- **超时与取消一致语义**：`doctor` 与 `wsl_doctor` 遇到工作目录解析超时时，统一返回结构化 `{"ok":false,"hint":"..."}`（不带 `error_code`）；单请求取消或会话关闭须立即中止在途诊断且不串扰其他会话。

## 3. 核心使用场景（Scenarios）

1. **宿主环境一键体检（`doctor`）**：核查 Git Bash、PowerShell 7、Python、常用开发工具、审计目录可写性、Windows Job Object 能力与工作目录状态；同时强刷注册表 `Path`，若宿主进程缺少新装工具目录则在 `warnings` 中预警（最多预览 3 条并附剩余数）。
2. **定向查工具路径（`which`）**：支持在 Bash 或 PowerShell 7（`which_shell: "pwsh"`，识别应用/Cmdlet/别名/通配符）下定位具体命令并规避 Windows `System32` 同名 `find`/`sort` 干扰。
3. **WSL 2 环境体检（`wsl_doctor`）**：核查目标发行版是否为 WSL 2、cgroup v2、systemd user scope、磁盘挂载、Windows interop 与 Linux 工具链可用性，并先校验工作目录有效性再决定是否拉起 WSL。
4. **端口占用与文件锁排障（`port_listeners` / `file_locks`）**：列出占用指定端口的本机进程（含脱敏且统一裁剪至 256 字符的命令行、防 PID 复用校验、高权限进程归属经 `CommandJob::job_pids()` 回退避免误判与精简 `pid_summary`）及中英文系统 `netsh` 排除端口段；列出锁住指定绝对路径文件的进程。

## 4. 验收条件与测试锚点（Acceptance Criteria）

- [x] **宿主 `doctor` 全量检查、工具清单顺序、紧凑投影与注册表 `Path` 缺失告警**：
  - `diag::doctor::tests::diagnoses_real_host_bash_which_and_invalid_cwd`
  - `diag::doctor::tests::compacts_healthy_doctor_and_preserves_anomalies_and_failures`
  - `diag::doctor::tests::doctor_tools_matches_canonical_order`
  - `diag::doctor::tests::formats_registry_path_warning_for_zero_small_and_overflow_lists`
  - `diag::doctor_probes::tests::available_tool_names_strips_exe_and_filters_system32_find_sort`
  - `diag::doctor_probes::tests::parses_bash_probe_output_and_emits_system32_and_home_warnings`
  - `tests/shell-blackbox/run.mjs`（Case 8）
- [x] **PowerShell 7 `which` 全类型矩阵与预取消响应**：
  - `diag::pwsh_which::tests::real_pwsh_which_probe_matrix_covers_application_cmdlet_alias_wildcard_and_missing`
  - `diag::pwsh_which::tests::pwsh_which_precancelled_token_returns_cancelled_immediately`
- [x] **端口监听、中英文 `netsh` 排除段解析与文件锁诊断**：
  - `diag::system_checks::tests::diagnoses_real_local_tcp_listener_with_current_pid`
  - `diag::system_checks::tests::parses_netsh_excluded_ranges_in_english_and_chinese`
  - `diag::system_checks::tests::diagnoses_real_file_locks_for_open_and_missing_files`
  - `diag::system_checks::tests::validates_file_lock_paths_and_rejects_control_chars`
  - `diag::system_checks::tests::builds_bounded_deduplicated_pid_summary`
  - `tests/shell-blackbox/run.mjs`（Case 8）
- [x] **诊断命令行凭据脱敏与预取消守卫**：
  - `diag::system_checks::tests::sanitizes_and_redacts_command_lines`
  - `diag::system_checks::tests::honors_pre_cancelled_tokens_for_port_and_file_lock_checks`
- [x] **WSL 2 体检健康路径与无效目录拦截**：
  - `diag::wsl_doctor::tests::diagnose_wsl_rejects_invalid_cwd_without_launching_wsl`
  - `tests/shell-blackbox/run.mjs`（Case 10）
- [x] **`doctor` / `wsl_doctor` 目录超时统一响应与独立 CLI 复用同一内核**：
  - `mcp::server::tests::doctor_and_wsl_doctor_cwd_timeout_return_unified_tool_error_json`
  - `cli::doctor_cmd::tests::standalone_diagnostic_subcommand_cores_validate_and_query_live_host`
- [x] **活跃诊断任务隔离取消与关闭排空**：
  - `diag::tracker::tests::close_cancels_and_awaits_in_flight_probes_without_affecting_other_sessions`
  - `diag::tracker::tests::per_request_cancellation_cancels_only_that_probe`
- [x] **`wsl_doctor` 各类异常环境分支与跳过非标准 `drvfs` 自定义 bind 挂载**：
  - `diag::wsl_doctor::tests::wsl_doctor_reports_structured_failures_and_probe_ignores_custom_drvfs_bind_mounts`
  - `env::wsl::tests::run_wsl_command_returns_detection_timeout_and_not_found`
- [x] **无 Git Bash 宿主的 `doctor` 降级体检（保留可行动提示与其余宿主检查项）**：
  - `diag::doctor::tests::diagnose_host_degrades_gracefully_without_git_bash`

## 5. 明确不做什么（Non-Goals）

- **不做自动杀进程或自动修复**：所有 4 个诊断工具严格只读，只汇报占用进程与建议，绝不替用户强杀进程、释放文件锁或修改系统环境。
- **不返回未脱敏的进程命令行**：查询到的本机进程命令行在输出前必须经过脱敏，不把其他进程的密码、Token 或密钥明文带进诊断报告。
- **不区分 `doctor` 与 `wsl_doctor` 的目录超时响应结构**：两者必须保持统一结构化 `{ ok: false, hint }`，不引入额外 `error_code` 分叉。
- **不把自定义 Docker/DevContainer bind 挂载误报为整盘 WSL 挂载**。
- **不做外部客户端配置探针或版本检查**：已移除 `doctor --target`/`--probe` 与更新提醒逻辑，诊断严格聚焦本机运行时与系统状态。

## 6. 技术约束（Constraints）

- 归属分层：`crates/agyrs-shell/src/diag/` 属 Tier 4，与 `crates/agyrs-shell/src/jobs/` 同层互斥（禁止互依），严禁直接包含 `unsafe`，底层 TCP / RestartManager / 进程信息查询必须经 `crates/agyrs-shell/src/win32/` 门面调用（`cargo test -p agyrs-shell --test architecture`）。
- 4 个 MCP 诊断工具统一经 `DiagnosticsTracker` 登记取消令牌，且均固定返回 JSON（`compact` 投影规则统一委托 `crates/agyrs-shell/src/shared/present.rs`）。
- 独立 CLI 子命令（`wsl-doctor`、`port-listeners`、`file-locks` 及其下划线别名）必须与 `doctor` 组合参数复用同一 `crates/agyrs-shell/src/diag/` 核心实现，禁止分叉两套诊断逻辑。
- 定向验证命令：`cargo test -p agyrs-shell diag:: && cargo test -p agyrs-shell cli::doctor_cmd`。
