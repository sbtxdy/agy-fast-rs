# 模块规格：日志脱敏与全局安全底线（security-and-audit）

> 归属代码目录：`crates/agyrs-shell/src/audit/`、`crates/agyrs-win32/src/win32/`、`crates/agyrs-shell/src/shared/`、`crates/agyrs-shell/src/lib.rs`

## 1. 解决什么问题（Problem）

在无文件系统沙箱的本机权限环境下，用最小化的系统级安全边界管好三件事：把高危 Windows 底层系统调用锁进单一隔离区杜绝句柄泄露、悬垂指针与孤儿进程；把每次执行自动记账并在落盘前给密码、密钥与 Token 打码防泄漏；把全仓常量、布尔开关、错误码与架构守卫集中到唯一真源，防止各模块各自为政导致“改这里坏那里”。

## 2. 可量化达标标准（Metrics）

- **`unsafe` 隔离与代码边界**：全仓仅 `crates/agyrs-win32/src/win32/` 允许 `unsafe`；所有生产 `.rs` 文件 `mod tests` 之前上限 `700` 行（`PROD_LINE_RATCHET` 清零）；生产代码 `#[allow(clippy::...)]` 数量恒为 `0`。
- **审计存储与轮转**：日志写入 `%LOCALAPPDATA%\agyrs-shell\audit.jsonl`（依次回退 `XDG_STATE_HOME` 与 `%TEMP%`）；单条记录上限 `64 KiB`（超长截断为可关联摘要）；文件达 `5 MiB` 自动轮转至 `audit.jsonl.1`；按 `limit` 查询走 `64 KiB` 逆向分块扫描。
- **全局开关与错误码 SSOT**：Bash 路径的规范名 `AGYRS_BASH` 与兼容别名 `AGYRS_SHELL_BASH` 共用设置，`7` 个布尔开关统一走对称解析（`1|true` vs `0|false`）；全部 `38` 个机器可读 `ErrorCode` 统一序列化为 `SCREAMING_SNAKE_CASE`。
- **进程与锁隔离**：每个原生命令绑定独立 `CommandJob` 且进程创建仅继承 `[stdin, stdout, stderr]` 白名单句柄（经作用域绑定 `ScopedAttrList<'a>` 杜绝自引用移动悬垂）；跨进程审计互斥走 Named Pipe，进程崩溃后由内核即时释放、零磁盘残留锁文件。

## 3. 核心使用场景（Scenarios）

1. **自动凭据脱敏审计**：命令启动、完成、移交或失败时自动异步记账；落盘前自动识别并打码 PEM 私钥、JWT、Bearer/Basic、常见 API Token、URL 内嵌密码、赋值语句与高危参数（`curl` 短标志严格区分大小写，打码 `-b`/`-E`/`-u`/`-x`/`-U` 而保留普通 `-X POST/PUT/DELETE`），Python 源码统一脱敏为 `[python source omitted]`，同时不误伤普通路径、SQL 与公开配置名。
2. **跨轮转审计检索与优雅刷盘**：支持按 `audit_id`、错误状态、阶段、工具名、`job_id` 与 ISO 时间范围跨活跃及历史两代日志检索；服务退出时经统一刷盘屏障等待所有在途异步审计写完落盘，避免丢失最后几条记录。
3. **Win32 句柄隔离、优雅中断与原生系统查询**：并发派生子进程时互不泄露管道写端，深层目录自动转短路径；主进程永不改动自身控制台绑定，靠独立自调用助手投递控制台中断信号；进程内安全封装 TCP 表、RestartManager 文件锁、注册表 `Path`（自动展开 `%SystemRoot%` 等变量）与 `WindowsApps` 重解析点解析。
4. **全仓架构与契约自动守卫**：每次改动通过自动化守卫验证 7 层无环依赖、Tier 1–6 门面边界、外置测试挂载以及 `crates/agyrs-shell/docs/REPO_MAP.md` 与全部生产 `.rs` 文件精确 1:1 映射。

## 4. 验收条件与测试锚点（Acceptance Criteria）

- [x] **7 层无环 DAG、`unsafe` 隔离、零 `clippy` 绕过、700 行上限与 `REPO_MAP.md` 1:1 映射**：
  - `workspace_confines_unsafe_to_win32_ffi_and_limits_native_modules`（扫描全工作区 Rust 标记，检查 FFI 单向依赖和新 crate 文件上限）
  - `enforces_layered_dag_facades_ratchet_and_unsafe_quarantine`（`cargo test -p agyrs-shell --test architecture`）
- [x] **凭据脱敏（Token/JWT/PEM/URL/赋值/Python 源码）且不误伤正常命令**：
  - `audit::redaction::tests::redacts_bearer_basic_api_tokens_jwt_and_pem_keys`
  - `audit::redaction::tests::redacts_assignments_options_and_ambiguous_cli_operands`
  - `audit::redaction::tests::redacts_url_credentials_across_common_schemes`
  - `audit::redaction::tests::omits_python_source_but_redacts_diagnostic_text`
  - `audit::redaction::tests::preserves_ordinary_commands_paths_sql_and_public_config_values`
- [x] **审计 5 MiB 轮转、64 KiB 截断、跨进程锁与异步刷盘屏障**：
  - `audit::storage::tests::rotates_at_5_mib_boundary_and_preserves_fifo_order`
  - `audit::storage::tests::truncates_oversized_records_above_64_kib_to_correlatable_summary`
  - `audit::storage::tests::spawn_audit_append_registers_with_flush_barrier_before_spawning`
  - `audit::storage::tests::spawn_audit_append_and_flush_audit_wait_for_cross_process_named_pipe_lock`
- [x] **跨代审计检索与 64 KiB 逆向分块扫描**：
  - `audit::query::tests::queries_across_rotated_generations_filters_and_excludes_start_handoff_from_errors`
  - `audit::query::tests::reverse_tail_query_spans_multiple_chunks_and_unicode_escapes`
- [x] **Win32 作用域绑定句柄白名单（`ScopedAttrList<'a>`）、并发防管道泄露、深路径与 CommandJob 回收**：
  - `agyrs_win32::win32::spawn::tests::spawn_process_does_not_inherit_unrelated_inheritable_handles`
  - `agyrs_win32::win32::spawn::tests::spawn_process_concurrent_mixed_outcomes_do_not_leak_pipe_handles`
  - `agyrs_win32::win32::spawn::tests::resolve_working_directory_handles_short_extended_and_long_paths`
  - `agyrs_win32::win32::job::tests::command_job_tracks_and_terminates_spawned_process`
  - `agyrs_win32::win32::console_break::tests::parses_helper_args_with_sentinel`
- [x] **无控制台子进程优雅中断快速升级强杀（`CommandJob::graceful_stop`）**：当全部目标子进程均无控制台时，自调用中断助手以专用退出码标识无控制台状态，`CommandJob::graceful_stop` 识别后直接升级强杀、不空等满额 `grace_ms`：
  - `agyrs_win32::win32::job::tests::graceful_stop_skips_grace_wait_for_no_console_process`
- [x] **Win32 Named Pipe 锁、TCP、文件锁、重解析点与注册表展开**：
  - `agyrs_win32::win32::pipe_lock::tests::named_pipe_lock_enforces_mutual_exclusion_and_releases_on_drop`
  - `agyrs_win32::win32::file_locks::tests::queries_locks_on_open_temp_file`
  - `agyrs_win32::win32::tcp::tests::enumerates_and_identifies_ephemeral_loopback_listener`
  - `agyrs_win32::win32::reparse::tests::parses_v3_app_exec_link_payload`
  - `agyrs_win32::win32::registry::tests::expands_environment_strings_and_preserves_plain_paths`
- [x] **全局设置布尔解析、凭据名白名单、URL 内嵌凭据值脱敏、错误码与路径词法边界**：
  - `shared::settings::tests::parses_bools_symmetrically`
  - `shared::credentials::tests::filters_known_secret_patterns_and_allows_safe_cloud_config`
  - `shared::credentials::tests::detects_url_embedded_credentials_without_false_positives`
  - `env::child_env::tests::scrubs_url_credential_values_and_dev_tokens_without_touching_safe_names`
  - `shared::error_code::tests::serializes_as_screaming_snake_case`
  - `shared::win_path::tests::handles_non_ascii_utf8_msys_and_device_prefix_matrix_without_panicking`
  - `tests/shell-blackbox/run.mjs`（Case 4、Case 11）
- [x] **Windows 控制台优雅中断自调用助手实测（`__win32-console-break` 投递 `CTRL_BREAK_EVENT` 与升级强杀）**：
  - `tests/shell-blackbox/run.mjs`（Case 12）
- [x] **服务主进程异常强杀后 `ServerJob` 内核级子进程自动清理**：
  - `tests/shell-blackbox/run.mjs`（Case 13）

## 5. 明确不做什么（Non-Goals）

- **不宣称提供文件系统沙箱或命令审批拦截**：本工具直接以当前 Windows 用户权限执行，安全确认由宿主客户端负责，不恢复已退役的 v5 审批/策略字段。
- **不在 `crates/agyrs-win32/src/win32/` 之外放宽 `unsafe_code`**：也不在主 MCP 进程中调用 `FreeConsole` / `AttachConsole`。
- **不做反拆字混淆检测或普通赋值的整行擦除**：脱敏严格保持线性时间正则与可预测边界，防止正则回溯卡死或误毁排障信息。

## 6. 技术约束（Constraints）

- 归属分层：`crates/agyrs-shell/src/shared/` 属 Tier 0、`crates/agyrs-win32/src/win32/` 属 Tier 1、`crates/agyrs-shell/src/audit/` 属 Tier 2，所有 Win32 内核句柄必须封装为 RAII 类型并在 `Drop` 中确定性关闭。
- 全仓一切 fire-and-forget 异步审计写入必须经 `audit::spawn_audit_append` 先同步登记刷盘屏障再 spawn，禁止调用方直接裸 `tokio::spawn`。
- 涉及 `crates/agyrs-win32/src/win32/` `unsafe` 或审计刷盘屏障的任何修改，按 `AGENTS.md` 规范必须经过独立只读审查后方可验收。
- 定向验证命令：`cargo test -p agyrs-shell audit:: && cargo test -p agyrs-win32 && cargo test -p agyrs-shell shared:: && cargo test -p agyrs-shell --test architecture`。
