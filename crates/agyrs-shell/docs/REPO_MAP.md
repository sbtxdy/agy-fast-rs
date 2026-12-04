# 仓库地图（REPO_MAP）

本文件按 7 层无环 DAG（由 `tests/architecture.rs` 强制守卫）索引 `agyrs-shell` 全部生产源码模块、内嵌资产、架构守卫与高频改动剧本，便于改动前快速定位文件和定向回归命令。核心设计意图与高频暗礁详见 [设计意图与防踩坑](DESIGN_NOTES.md)，公开契约详见 [契约规范](CONTRACT.md)。

> **架构与代码组织约定（由 `tests/architecture.rs` 强制守卫）**：
> 1. **7 层严格单向无环 DAG**：覆盖 `src/` 下全部模块及 `src/main.rs`（含花括号聚合导入），禁止同层互依与反向依赖。
> 2. **`unsafe` 隔离**：`agyrs-shell` 继承工作区的 `forbid`，仅 `../agyrs-win32/src/win32/` 允许 `#![allow(unsafe_code)]` 且所有 Win32 句柄均以 RAII 确定性释放。
> 3. **零 `clippy` 绕过**：生产代码中禁止 `allow(clippy::...)`。
> 4. **Tier 1–6 严格私密子模块门面**：各顶层域模块 `mod.rs` 仅使用私密 `mod` 声明并通过 `pub use` 统一重导出公共 API，禁止 `pub`/`pub(...) mod` 及跨模块深层路径导入（例如外部须经 `crate::output::RawByteTap` 而非内部子模块路径访问）。
> 5. **生产代码行数上限**：`agyrs-shell`、`agyrs-win32`、`agyrs-app` 的生产 `.rs` 文件（`mod tests` 之前）严格上限 `MAX_PROD_LINES = 700`（`PROD_LINE_RATCHET` 已清零）。
> 6. **外置单元测试文件**：大模块的单元测试外置为同级 `*_tests.rs`（不计入生产文件清单），须通过 `#[cfg(test)]` + `#[path = "..."]` 挂载，否则被 `tests/architecture.rs` 拦截。
> 7. **精确 1:1 模块索引与工作区反向依赖守卫**：本文件所列模块与 `agyrs-shell` 生产源码文件严格 1:1 对应；同时守卫全工作区单向依赖边界（`agyrs-win32` 零工作区依赖、`agyrs-shell` 仅依赖 `agyrs-win32`、代码引擎禁止反向依赖 Windows 专属 crate）。

## 1. 入口与内嵌资产

| 路径 | 职责 |
| :--- | :--- |
| `src/main.rs` | 极薄入口：在 tokio 初始化前拦截 `__win32-console-break` 自调用助手并调用 `win32::suppress_wer_dialogs`；无参或仅传 `--tools`/`--eager-tools`/`--read-only`/`--workspace` 进 `mcp::run_stdio_server*`，`--build-info` 输出构建指纹，其余子命令进 `cli::run_cli` |
| `src/lib.rs` | 终端引擎模块入口与外部 Win32 安全门面重导出 |
| `../../skills/agyrs-shell/SKILL.md` | `include_str!` 内嵌于 `src/shared/tools.rs`（`EMBEDDED_SKILL_MD`），供 `prompts/get`（`agyrs-shell-guide`）剥离 YAML frontmatter 后返回 |
| `assets/wsl-probe.py` | `include_str!` 内嵌于 `src/shared/mod.rs`（`WSL_PROBE_PY`），供 `src/env/wsl.rs`（及经其调用的 `src/diag/wsl_doctor.rs`）探测 WSL 2 发行版与 systemd scope |
| `assets/wsl-command.py` | `include_str!` 内嵌于 `src/shared/mod.rs`（`WSL_COMMAND_PY`），供 `src/exec/wsl_spawn.rs` 运行隔离的 systemd user scope 与优雅清理 |
| `assets/wsl-session-guard.py` | `include_str!` 内嵌于 `src/exec/wsl_session_guard.rs`（`SESSION_GUARD_PY`），运行于每会话单例 `agyrs-shell-sess-<uuid>.service`，复用单 `wsl.exe` 管道处理 `CWD`/`WATCH`/`STATE`/`GRACE`/`STOP` 并通过 `BindsTo=` 保障崩溃自清理 |

## 2. 按分层索引全部生产源码模块

### Tier 0 — `src/shared/`（零业务依赖 SSOT）

| 文件 | 职责 |
| :--- | :--- |
| `src/shared/mod.rs` | `PACKAGE_NAME` / `PACKAGE_VERSION`、编译期构建溯源（`BUILD_GIT_SHA` / `BUILD_GIT_DIRTY` / `BUILD_PROFILE` / `BUILD_TARGET` / `build_info_json`）与内嵌 `WSL_PROBE_PY` / `WSL_COMMAND_PY` 导出根 |
| `src/shared/limits.rs` | 全部执行/作业/输出/首屏/协议硬限制常量（`FOREGROUND_MS=45000`、`OUTPUT_CAP_BYTES=65536`、`CHANNEL_MEMORY_CAP_BYTES=524288`、`COMPACT_SCREEN_BYTES=4096`、`DEFAULT_PLUGIN_COMPACT_SCREEN_BYTES=9216`、`MAX_COMPACT_SCREEN_BYTES=9800`、`MAX_RESOURCE_LOG_BYTES=1048576`、`MAX_TAIL_LINES=1000`、`MAX_CONTEXT_LINES=20`、`SPAWN_PATH_CHECK_MS=300`、`ROOTS_CACHE_TTL_MS=3000`、`ROOTS_LIST_CHANGED_CACHE_TTL_MS=60000`、`MAX_MATCHES_CAP=1000`、`MAX_ABORT_TEXT_ITEMS=16` 等） |
| `src/shared/schemas.rs` | 11 工具严格内联 JSON Schema 唯一真源（无 `$ref`/`$defs`/`anyOf`/`oneOf`/`outputSchema`、`additionalProperties: false`），供 Tier 6 MCP (`tools/list`) 与 CLI (`schema`) 无耦合复用 |
| `src/shared/settings.rs` | `AGYRS_BASH` 与 13 个 `AGYRS_SHELL_*` 兼容设置目录（含 7 个布尔开关，统一解析器 `parse_bool_str`：`1|true` vs `0|false`） |
| `src/shared/error_code.rs` | 全部 38 个公开机器可读 `ErrorCode`（`SCREAMING_SNAKE_CASE`） |
| `src/shared/credentials.rs` | 凭据环境变量名识别与豁免白名单（`TOKEN_EXPIRES_IN`、`TOKEN_TYPE`、`AWS_DEFAULT_OUTPUT` 等） |
| `src/shared/tools.rs` | 11 个工具名 SSOT、`EAGER_TOOLS`（`exec`/`exec_batch`/`log_read`）、中立 `INSTRUCTIONS` 与按暴露子集路由的 `instructions_for` / `ReachableExits`、`ToolFilter`（`--tools`/`--eager-tools` 解析）、工具注解与内嵌 `SKILL.md` 剥离辅助 |
| `src/shared/preview.rs` | UTF-16 码元与 JSON 转义 UTF-8 字节安全裁剪辅助（`clip_utf16` / `clip_json_utf8_bytes` / `json_content_len`） |
| `src/shared/present.rs` | 统一 JSON 呈现管线 SSOT：紧凑字段裁剪（`compact_object`）、健康 `doctor` 投影（`compact_doctor_json`）、`previewOverlap` 去重、未选空流游标省略、结果/批次/诊断键稳定排序与单次序列化（`present_value` / `present_to_json_string` / `order_outcome_object`）及精确紧凑首屏线长测量（`compact_wire_len` / `exceeds_screen_budget`） |
| `src/shared/win_path.rs` | 纯词法 Windows / UNC / MSYS2 / WSL 路径分类与拆根折叠 SSOT（`is_network_path`、`is_bare_drive`、`has_drive_prefix`、`has_drive_root_prefix`、`is_root_relative`、`parse_msys_drive_path`、`is_msys_drive_path`、`is_self_contained_windows_cwd`、`is_direct_wsl_cwd`、`split_windows_root`、`collapse_windows_segments`）及 Windows 瞬态文件共享锁退避重试（`is_transient_sharing_error`、`retry_sharing`） |

### Tier 1 — `../agyrs-win32/src/win32/`（唯一允许 `#![allow(unsafe_code)]` 边界，严格门面）

| 文件 | 职责 |
| :--- | :--- |
| `../agyrs-win32/src/win32/mod.rs` | 唯一 `#![allow(unsafe_code)]` 根与严格门面重导出；提供 `CREATE_NO_WINDOW`、`suppress_wer_dialogs`、`active_code_page`、`is_pid_alive` 与 `process_start_ms` |
| `../agyrs-win32/src/win32/handle.rs` | `OwnedHandle` RAII 封装、宽字符串编解码与句柄等待原语 |
| `../agyrs-win32/src/win32/job.rs` | `ServerJob`（服务退出连带回收）与 `CommandJob`（每命令子 Job Object、活跃进程列举、优雅/强杀） |
| `../agyrs-win32/src/win32/spawn.rs` | `CreateProcessW` + `STARTUPINFOEXW` + 作用域绑定 `ScopedAttrList<'a>` 的 `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` 句柄白名单、长目录短路径解析、环境块缓存、隐藏独立控制台（`spawn_process`）与无控制台通道（`spawn_process_no_console`）及合并流管道 |
| `../agyrs-win32/src/win32/console_break.rs` | 独立短生命周期自调用助手 `__win32-console-break` 发送 `CTRL_BREAK_EVENT`（主 MCP 进程绝不 `FreeConsole`/`AttachConsole`） |
| `../agyrs-win32/src/win32/tcp.rs` | 进程内 `GetExtendedTcpTable` 查询 IPv4/IPv6 TCP 监听进程、单遍双栈回环监听探测（`probe_loopback_port_owners`）与作业/进程端口归属校验 |
| `../agyrs-win32/src/win32/file_locks.rs` | 进程内 Windows `RestartManager` RAII 会话查询文件句柄占用进程与防 PID 复用校验 |
| `../agyrs-win32/src/win32/proc_info.rs` | `QueryFullProcessImageNameW` / `NtQueryInformationProcess` 进程路径、命令行查询与 `FILETIME` 防 PID 复用校验 |
| `../agyrs-win32/src/win32/pipe_lock.rs` | 基于 `CreateNamedPipeW`（`FILE_FLAG_FIRST_PIPE_INSTANCE`）的跨进程独占互斥锁（审计轮转写锁） |
| `../agyrs-win32/src/win32/registry.rs` | RAII `OwnedHkey` 读取系统（`HKLM`）与用户（`HKCU`）注册表 `Path` 值（`RegistryPathSnapshot` / `read_registry_paths`，经 `ExpandEnvironmentStringsW` 展开 `REG_EXPAND_SZ`） |
| `../agyrs-win32/src/win32/reparse.rs` | `FSCTL_GET_REPARSE_POINT` 解析 `IO_REPARSE_TAG_APPEXECLINK`（WindowsApps 别名）、符号链接与目录联接点 |

### Tier 2 — `src/env/`、`src/output/`、`src/audit/`（各自严格门面）

#### `src/env/`（运行时探测、环境构造与 WSL 探测）

| 文件 | 职责 |
| :--- | :--- |
| `src/env/mod.rs` | `env` 严格门面重导出根、异步单飞请求合并 `coalesce_in_flight` 与 POSIX 单引号转义辅助 `bash_single_quote` |
| `src/env/detect/mod.rs` | Git Bash / PowerShell 7 / Python 惰性探测公共类型（`RuntimeKind`、`BashCandidate`、`BashDetection`、`PythonAliasStatus`、`DetectError`）、`EnvSnapshot` 合并大小写 `PATH` 并末尾追加注册表缺失 `Path` 目录、缓存失效与异步 `PATH` 查找公共引擎 |
| `src/env/detect/bash.rs` | Git Bash / MSYS2 路径探测、MSYS2 及非 MSYS2 布局（如 Niubash / Cygwin）有界伴随工具目录扫描、`Git\bin\bash.exe` 升级为 `Git\usr\bin\bash.exe` 与缓存 |
| `src/env/detect/native.rs` | PowerShell 7 与 Python 惰性探测缓存（含 30 秒 TTL `NotFound` 负缓存）、`WindowsApps` 路径识别与商店占位符/已装别名校验（`inspect_windowsapps_python_alias`） |
| `src/env/child_env.rs` | 子进程环境变量构造（Windows 大小写无关合并、`build_child_env` 末尾追加缺失的注册表 `Path` 目录且不重排已有顺序、宿主未设非空 `LANG`/`LC_ALL` 时注入 `LANG=C.UTF-8`、非交互变量注入、MSYS2 PATH 前置、WindowsApps 降权、UTF-8 `$HOME` 与可选凭据过滤） |
| `src/env/path_stat.rs` | 网络/UNC 路径分类（重导出 `is_network_path`）、文件系统根提取（`filesystem_root`）与异步有界且请求合并的目录/文件元数据探针 `shared_stat_info`（`PathKindInfo`，防离线 UNC 阻塞） |
| `src/env/registry_path.rs` | 5 秒 TTL 注册表 `Path` 缓存（`cached_registry_paths`）、目录键归一化（`normalize_path_dir_key`）、先系统后用户去重差异追加（`missing_registry_path_entries` / `missing_registry_path_entries_for_process`）与合并进程/注册表 `PATH` 辅助（`effective_process_path`） |
| `src/env/windows_tools.rs` | `cmd` / `powershell` / `wsl` 与 `System32` 工具（含 `netsh`）绝对系统路径解析 |
| `src/env/wsl.rs` | WSL 2 发行版枚举、目标发行版选择、guest 环境探针（消费 `WSL_PROBE_PY`、`60 s` 探测缓存 `cached_wsl_distro_info`）、候选目录映射（`translate_wsl_cwd_candidate`）与 `WSLENV` 环境变量透传 |

#### `src/output/`（解码、通道、转存与分页）

| 文件 | 职责 |
| :--- | :--- |
| `src/output/mod.rs` | `output` 严格门面重导出根（统一暴露 `OutputChannel`、`RawByteTap`、`describe_fatal_exit_code` 等） |
| `src/output/encoding.rs` | `encoding_rs` UTF-8 快路径 / GB18030 / UTF-16LE / Windows ACP 流式解码与字符边界辅助 |
| `src/output/ansi.rs` | 跨分片边界的 ANSI / CSI / OSC 状态机剥离、块级行对齐剥离（`strip_ansi_block_line_aligned`）、可见文本到原始字节偏移映射与 7-bit ESC / C1 CSI/OSC 原始字节引导符快检（`has_ansi_start_bytes`） |
| `src/output/tail_ring.rs` | 固定容量环形真尾原始字节缓冲区（转存触顶或失败时仍保留真尾） |
| `src/output/spill.rs` | 64 MiB 单流磁盘转存（64 KiB 缓冲写、Windows `FILE_SHARE_DELETE` 共享读句柄缓存 + `seek_read` + `stat_len` 失效检测）、临时命令脚本写入（`write_command_script`）与 512 MiB 全局配额归属感知 GC |
| `src/output/channel.rs` | 线程安全 `OutputChannel`（512 KiB 内存头 + 真尾环 + 分离 `spill`/`inner` 双锁可选转存 + 异步唤醒 + 实时流式 `RawByteTap`） |
| `src/output/window_read/mod.rs` | 字符边界对齐的字节偏移/尾部窗口分页（`read_window`）与 2 KiB 有界回看跨页 ANSI 状态恢复（`ansi_state_at`） |
| `src/output/window_read/decoders.rs` | UTF-16LE、GB18030 与 Auto 流的原始字节窗口切片与字符边界对齐解码器 |
| `src/output/window_read/preview.rs` | 前台执行头尾组合预览（`preview_head_and_tail`）与紧凑去重用 `preview_overlap` 区间计算 |
| `src/output/line_scan.rs` | 单句柄 `RawReader`、正反向换行查找、行尾剥离、行首回退与字符边界二分映射（`log_lines` 与 `text_wait` 共用） |
| `src/output/log_lines.rs` | 完整行扫描、1 MiB 块级行对齐 ANSI 剥离跳扫、RE2 正则行过滤、`context_lines` 去重、`tail_lines`、生成 `TailSelectionSnapshot` 与 `clipped_line_start` 行首直跳 |
| `src/output/log_lines_fast.rs` | `log_lines` 块级 SIMD 正则预筛、超长行步进证明、零分配复用前驱上下文环与 `TailSelectionSnapshot` 预算适配选行结构 |
| `src/output/silence.rs` | 静默时长、4 秒交互提示（含 SSH / npm / 中文 / `[Y,N]?`）、锁等待与 0 输出静默统一只读探针（`probe_silence` / `probe_silence_with_elapsed` / `SilenceDiagnosis`，不终止进程） |
| `src/output/sanitize.rs` | 展示层裸 `\r` 进度条折叠（`collapse_bare_cr`，零分配快路径）与 UTF-16 感知的二进制/NUL 流检测占位（`detect_binary_stream` / `format_binary_placeholder`） |
| `src/output/read_hint.rs` | 紧凑首屏 `log_read` 续读提示生成，以及基于 4 KiB 采样实测 UTF-8 / UTF-16LE 的 JSON 转义膨胀率 + 8% 安全余量按屏宽动态估算安全页大小（未落定流、单字节未对齐 UTF-16LE 或非 UTF-8 流回退保守 2 倍估算） |

#### `src/audit/`（脱敏、轮转存储与查询）

| 文件 | 职责 |
| :--- | :--- |
| `src/audit/mod.rs` | `audit` 严格门面重导出根 |
| `src/audit/redaction.rs` | 严格线性时间正则 + `shared::credentials` 命令行与文本凭据脱敏 |
| `src/audit/storage.rs` | `%LOCALAPPDATA%\agyrs-shell\audit.jsonl` 路径解析、Named Pipe 互斥锁保护的 5 MiB 轮转写入、超长截断、统一异步入队与刷盘屏障（`spawn_audit_append` / `flush_audit`）与可写性探针 |
| `src/audit/query.rs` | 跨活跃与轮转日志（`audit.jsonl` / `audit.jsonl.1`）查询（`--id` / `--errors` / `--phase` / `--tool` / `--job-id` / `--since` / `--until`；带 `limit` 查询走 64 KiB 尾部逆向分块扫描与 `memmem` 字节预筛） |

### Tier 3 — `src/exec/`（多运行时执行引擎，严格门面）

| 文件 | 职责 |
| :--- | :--- |
| `src/exec/mod.rs` | `exec` 严格门面重导出根 |
| `src/exec/runtimes.rs` | `Runtime` 枚举（`bash` / `pwsh` / `python` / `wsl`）与元数据辅助 |
| `src/exec/inputs.rs` | 共享 `ExecOptions`、命令/`stdin`/编码校验、与 `jobs::ReadOptions` 共用的选项边界校验（`validate_common_option_bounds`）与正则过滤编译 |
| `src/exec/pathconv.rs` | 非改写式 MSYS2 路径转换开关告警检测（针对直接调用 `cmd` / `cmd.exe`） |
| `src/exec/preflight.rs` | 异步有界 Windows / WSL 工作目录规范化与预检 |
| `src/exec/bash_process.rs` | `bash.exe` 命令准备：`-c`/`-lc` 直传与 >7000 字节 / 连续反斜杠分级传输（非登录且无 `BASH_ENV` `<=16 KiB` 走 `AGYRS_SHELL_COMMAND_SOURCE` 单进程 `builtin eval`，超 16 KiB 走临时脚本单进程 `builtin eval`，`login`/`BASH_ENV` `<=1 MiB` 保留 `-p` loader 隔离） |
| `src/exec/native_process.rs` | PowerShell 7 安全单层直嵌快路径（`can_use_direct_pwsh_wrapper` / `build_pwsh_direct_source`）与复杂语法/stdin AST 包装回退（`build_pwsh_ast_source`，`ValueFromPipeline` 逐行绑定与 `clean` 退出码语义），及 Python `-X utf8 -u` 启动准备 |
| `src/exec/wsl_process.rs` | WSL 2 systemd user scope 控制器（`WslScopeControl`）、guard 生命周期监控与会话关闭 guard 排空 |
| `src/exec/wsl_session_guard.rs` | 会话级复用 WSL 2 systemd 守卫守护进程（内嵌 `assets/wsl-session-guard.py`，单 `wsl.exe` 管道复用 `CWD`/`WATCH`/`STATE`/`GRACE`/`STOP` 与 `BindsTo` 崩溃自清） |
| `src/exec/wsl_spawn.rs` | WSL 2 命令启动分发（消费 `WSL_COMMAND_PY`，复用会话守卫单 `wsl.exe` 快路径与独立 per-job guard 回退） |
| `src/exec/process_handle/mod.rs` | `ProcessHandle` 生命周期状态机、管道排空、`stdin` 写入、超时定时、临时脚本回收与 `RawByteTap` 接入 |
| `src/exec/process_handle/stop.rs` | `ProcessHandle::stop` 整树终止编排（Windows `CommandJob` 与 WSL scope 清理）、后代存活检查与活跃进程树紧凑摘要（`active_process_tree_summary`） |
| `src/exec/failure_hint/mod.rs` | 启动失败（`describe_spawn_failure`，含 `ENOENT` 缓存失效复检）、非零退出（含 Windows 负值 NTSTATUS 崩溃码）智能提示主流程（`diagnose_failure_hint` / `diagnose_handle_failure_hint`）与 `is_long_standalone_sleep` 重导出 |
| `src/exec/failure_hint/rules.rs` | 预编译高信号故障匹配规则（`0xC0000142` / `CreateFileMapping ... Win32 error 5`、`apply_patch`、文件锁、10013/10048 监听冲突、权限/长路径、WSL CRLF、商店 Python 别名、MSYS 路径与 GB18030 `U+FFFD` 编码提示）与孤立长睡眠判定（`is_long_standalone_sleep`） |
| `src/exec/runner.rs` | 唯一统一启动原语 `launch()`、`Heartbeat` trait、`format_heartbeat_detail()` 与前台预算/取消移交控制 `run_with_foreground_budget()` |

### Tier 4 — `src/jobs/`、`src/diag/`（各自严格门面）

#### `src/jobs/`（作业/留档日志注册表、就绪等待与查询控制）

| 文件 | 职责 |
| :--- | :--- |
| `src/jobs/mod.rs` | `jobs` 严格门面重导出根 |
| `src/jobs/outcomes.rs` | Tier 4 强类型作业/日志共享响应载荷（`StreamPair`、`MissingHandleOutcome`、`JobMetadataPayload` 与 `to_json_map`） |
| `src/jobs/registry/mod.rs` | 会话级 `JobRegistry`（32 保留作业 / 256 MiB 转存上限、`evicted_controls` 托管后代计数、单锁一致性快照 `list_snapshot` 与会话关闭并行回收） |
| `src/jobs/registry/record.rs` | `JobRecord` / `RetainedLogRecord` / `JobMode` / `JobStatus` / `JobStateSnapshot` 定义与状态访问器 |
| `src/jobs/registry/lifecycle.rs` | 后台作业生命周期观察、超时/非零崩溃副作用边界提示、完成顺序与转存配额淘汰、退出后托管后代标记与按需探测（淘汰时保留 `evicted_controls` 控制句柄并惰性回收已确认清空项）及异步结束/停机失败审计写入 |
| `src/jobs/registry/resources.rs` | 面向 MCP `resources` 的会话作业与留档日志只读枚举（`ResourceLogHandle`）与受 `MAX_RESOURCE_LOG_BYTES`（1 MiB）保护的字符边界安全分片读取（`ResourceLogReadResult`） |
| `src/jobs/text_wait/mod.rs` | 事件驱动文本就绪等待（`WaitOptions`、`ready.text` / `abort_on_text` / `abort_on_error` 单循环流仲裁与无损 `search_resume`） |
| `src/jobs/text_wait/error_abort.rs` | 内建 `ready.abort_on_error` 常见编译/测试/Panic 首错行 RE2 匹配器与 `AbortEngine` 双引擎早退扫描 |
| `src/jobs/text_wait/scanner.rs` | 流式字面量引擎 `LiteralStreamState`（有界滑窗 + 200 ms `LINE_GRACE_MS` 行尾宽限）与完整行 RE2 正则引擎 `RegexLineState`（共享 `PageCfg` 与 `RawReader`，支持 UTF-16LE/UTF-8/GB18030 解码、ANSI 惰性回看与 `MAX_REGEX_LINE` 超长行跳过） |
| `src/jobs/port_wait.rs` | 双栈（`127.0.0.1` + `::1`）回环端口就绪等待（先经内核表 `probe_loopback_port_owners` 确认归属再 `connect_timeout` 复核、表不可用回退双栈直连、外部占用退避与并发 `abort_on_text`） |
| `src/jobs/service.rs` | 共享作业/日志服务类型（`StreamSelection` / `ReadySpec` / `ReadOptions` / `ReadTarget`）、快照载荷渲染与目录键规范化 |
| `src/jobs/read.rs` | `log_read` / `job_wait` 参数校验（`prepare_read`）、读取/等待主流程（`read_job` / `read_prepared_job`）、错误句柄类型提示与紧凑首屏预算 `read_hint` 生成 |
| `src/jobs/read_pages.rs` | `log_read` / `job_wait` 选页渲染（正则/`tail_lines` 行选择与窗口分页） |
| `src/jobs/wait.rs` | 就绪条件校验（`validate_readiness`）、文本/端口等待编排、字节游标增量等待与运行中心跳 |
| `src/jobs/list.rs` | `job_list` 状态/审计/目录过滤、序列游标分页、256 UTF-16 字段预览与紧凑首屏预算适配 |
| `src/jobs/kill.rs` | 单个/批量 `job_kill` 进程树终止、优雅退出等待、残留后代清理、可选句柄丢弃与有序失败摘要 |

#### `src/diag/`（宿主、WSL、端口与文件锁诊断）

| 文件 | 职责 |
| :--- | :--- |
| `src/diag/mod.rs` | `diag` 严格门面重导出根与进程身份缓存 `ServerIdentity`（`pid`/`started_at`/`entry`/`package_version`/`git_sha`/`git_dirty`/`build_profile`） |
| `src/diag/system_checks.rs` | 独立 Windows/宿主校验器、`port_listeners`（含 `netsh` 排除端口段解析）与 `file_locks` 诊断服务 |
| `src/diag/doctor/mod.rs` | 宿主 `doctor` 主编排（15 项工具清单 `DOCTOR_TOOLS`、`DoctorQuery`、`DoctorReport`、`diagnose_host`）、强刷注册表 `Path` 与紧凑投影委托（`compact_doctor_value`） |
| `src/diag/doctor/format.rs` | 宿主 `doctor` 人类可读文本报告格式化 |
| `src/diag/doctor_probes/mod.rs` | 宿主 `doctor` 子进程探针执行、结合注册表缺失 `Path` 的有效 `PATH` 与 `WindowsApps` Python 降权对齐、Bash 环境探测、可用工具筛选（`available_tool_names`）与取消钩子 |
| `src/diag/doctor_probes/parse.rs` | Bash 诊断命令构造（含 `which` 探针）与结构化 stdout 输出解析 |
| `src/diag/doctor_probes/host_checks.rs` | Bash 探针后的有界 Windows 检查：审计目录可写性、原生 Job Object 创建与工作目录二次校验 |
| `src/diag/pwsh_which.rs` | `doctor` 独立 PowerShell 7 `which`（`which_shell: pwsh`）探测与结构化失败报告 |
| `src/diag/wsl_doctor.rs` | `wsl_doctor` 实现（WSL 2 发行版、工作目录预检、磁盘挂载、interop、systemd 与 Linux 工具链诊断） |
| `src/diag/tracker.rs` | 会话级活跃诊断任务追踪、每请求/会话取消联动与关闭排空 |

### Tier 5 — `src/session/`（会话执行编排，严格门面）

| 文件 | 职责 |
| :--- | :--- |
| `src/session/mod.rs` | `session` 严格门面重导出根 |
| `src/session/outcomes.rs` | Tier 5 强类型执行响应载荷（`PreviewOverlap`、`ExecOutcome`、`BackgroundStartedOutcome`、`BatchOutcome` 及批次摘要行类型） |
| `src/session/semaphore.rs` | 基于 Tokio 公平 `Semaphore` 的 FIFO 前台并发闸门（`MAX_CONCURRENCY=4`）、独立期限与队列取消 |
| `src/session/admission/mod.rs` | 启动前准入编排（运行时探测、WSL 优先借 `probe_wsl_cwd_via_session_guard` 暖通道校验目录、借 `effective_process_path` 统一探测 `WindowsApps` 与真实 Python、子进程环境构造、原生开关告警）、取消包装、会话审计委托（`spawn_session_audit` 经 `audit::spawn_audit_append` 统一刷盘屏障）与准入拒绝响应构建 |
| `src/session/admission/workspace.rs` | 协议无关 `WorkspaceProvider` trait、`StaticWorkspaceProvider` 与 Windows / MSYS2 / WSL 工作目录预检解析（含新鲜校验本地默认根 `freshly_verified`/`cwd_verified` 标记传递） |
| `src/session/foreground_result/mod.rs` | 前台完成与移交（保持 `timed_out: false`）结果组装、预览/行过滤渲染、静默提示、失败/崩溃副作用边界与活跃后台作业孤立长 `sleep` 提示，以及委托 `screen_fit` 完成紧凑首屏拟合与延迟留档 |
| `src/session/foreground_result/handoff_hint.rs` | 移交提示与活跃进程树紧凑摘要组装（`build_handoff_hint`，含强杀失败恢复、静默/锁诊断与可达出口路由） |
| `src/session/foreground_result/screen_fit.rs` | 紧凑首屏头尾预览二分拟合（`fit_outcome_to_compact_screen`）、共享头尾流渲染、延迟留档（`DeferredScreenLog`）与防重放/EOF 偏移计算（`effective_head_end_offset`、`deferred_head_offset`） |
| `src/session/batch.rs` | `exec_batch` 并行引擎（1–8 项前置校验、共享前台期限、`fail_fast`、`omit_passing_output` 未截断干净成功项仅留 `log_id` 省 `read_hint`、紧凑摘要与超屏留档） |
| `src/session/batch_fit.rs` | `exec_batch` 紧凑首屏拟合（延迟留档、单项头尾重拟合、成功项收口与失败项尾段预算裁剪） |
| `src/session/validate.rs` | `ExecuteRequest` / `JobStartReady` 类型定义与 `exec`/`job_start`/`exec_batch`/一次性 CLI 共享的前置参数校验与正则预编译 |
| `src/session/background.rs` | `job_start` 后台作业启动与可选 `ready.text`/`ready.port` 启动就绪观察 |
| `src/session/foreground_queue.rs` | 前台 FIFO 并发名额获取、出队后 Windows 工作目录复核（未排队且已新鲜校验的本地默认根跳过重复 `check_windows_cwd`）与启动前预算/容量检查 |
| `src/session/foreground.rs` | 前台执行流水线（`exec`/`exec_batch` 单项/一次性 CLI）与原子句柄追踪器 `TrackedHandles`（同步关闭竞态与残留后代追踪）：进程启动、前台预算等待与完成/移交结算 |
| `src/session/inline_verify.rs` | 独立验证通道、绝对截止时间、共享进程树和日志捕获 |
| `src/session/verify_compact.rs` | 零反向依赖的构建/测试压噪钩子接口（`BuildOutputCompactor`）与 `options.verify_compact` 前台压缩拟合 |
| `src/session/service.rs` | `ExecutionService` 顶层编排（`ServerJob` 绑定、单条/批次/一次性执行入口与会话 `close()` / `Drop` 确定性回收 WSL 守卫） |

### Tier 6 — `src/mcp/`、`src/cli/`（同层互斥，禁止互依赖，各自严格门面）

#### `src/mcp/`（MCP Stdio JSON-RPC 2.0 协议层）

| 文件 | 职责 |
| :--- | :--- |
| `src/mcp/mod.rs` | `mcp` 严格门面重导出根（复导共享底座 `agyrs_core::mcp_proto`） |
| `src/mcp/workspace.rs` | MCP `roots/list` 并行探测、自适应 TTL 缓存（基础 3 秒、客户端声明 `capabilities.roots.listChanged` 时已校验根 60 秒；回退保持 3 秒且 `list_changed` 通知立即失效）、新鲜校验标记（`freshly_verified`）、本地优先 stat 与回退告警去重 |
| `src/mcp/workspace_roots.rs` | 在同一截止时间内收集并行目录检查并将已验证根目录发布给 IPC |
| `src/mcp/progress.rs` | 节流 MCP `notifications/progress` 心跳实现 |
| `src/mcp/resources.rs` | MCP `resources/list`、`resources/templates/list` 与 `resources/read` 处理器（暴露带 SHA-256 的内嵌 `skill://agyrs-shell/SKILL.md` 及有界 `agyrs-shell://logs/{id}` 会话日志流） |
| `src/mcp/schemas/mod.rs` | 11 工具内联 JSON Schema 具名重导出（复用 Tier 0 `shared::schemas`）与参数解析门面 |
| `src/mcp/schemas/parse.rs` | 11 工具的严格参数结构体与校验解析（平铺 `#[serde(deny_unknown_fields)]`，直接反序列化 `jobs::ReadOptions` / `ReadySpec`） |
| `src/mcp/responses.rs` | MCP `CallToolResult` / `structuredContent` 封装、动态紧凑首屏模式判定、`pid_summary` 注入、`-32602` 及诊断超时错误响应（全部呈现规则委托 `shared::present`） |
| `src/mcp/server.rs` | `McpSession` 组合、`ToolFilter` 路由门禁、11 工具分发、`agyrs-shell-guide` Prompt、诊断目录解析与协调关闭 |
| `src/mcp/stdio.rs` | 生产 Stdio MCP 服务器启动入口（支持 `ToolFilter`）、信号处理与有界优雅退出 |

#### `src/cli/`（一次性执行、本地诊断与审计 CLI）

| 文件 | 职责 |
| :--- | :--- |
| `src/cli/mod.rs` | `clap` CLI 解析与路由：顶层 MCP 过滤参数（`--tools`/`--eager-tools`/`--read-only`/`--workspace` 返回 `CliAction::ServeMcp`，`--build-info` 返回构建指纹）及本地子命令（`exec`/`run`、`schema`、`doctor`、`wsl-doctor`/`wsl_doctor`、`port-listeners`/`port_listeners`、`file-locks`/`file_locks`、`audit`） |
| `src/cli/exec_args.rs` | `exec`/`run` 的 `ExecArgs` 解析、三模式（`--stdin-json`/`-`、位置 JSON、具名参数）互斥校验与 `ExecuteRequest` 组装 |
| `src/cli/exec_cmd.rs` | 一次性 `exec` 执行管线（支持 `--pretty` 与通过 `output::RawByteTap` 直通 `ExecutionService` 实时落盘 `--log-dir` 原始字节） |
| `src/cli/schema_cmd.rs` | `agyrs-shell schema [TOOL] [--pretty]` CLI 自省子命令（直读 Tier 0 `shared::schemas`，兼容连字符别名） |
| `src/cli/doctor_cmd.rs` | 本地 CLI `doctor`、`wsl-doctor`、`port-listeners`、`file-locks` 参数校验与诊断入口 |
| `src/cli/audit_cmd.rs` | `audit` 查询输出与 `audit clean` 过期转存/临时脚本清理 |

## 3. 测试与定向验证索引

大模块的单元测试外置为同级 `*_tests.rs` 文件（由 `#[cfg(test)] #[path = "..."]` 挂载），直接随 `cargo test <module>::` 一起运行。

| 改动领域 | 定向命令 |
| :--- | :--- |
| 8 项架构守卫：7 层 DAG、`unsafe` 隔离、零 `clippy` 绕过、Tier 1–6 门面、700 行上限、`*_tests.rs` 挂载、1:1 索引与工作区反向依赖边界（`tests/architecture.rs`） | `cargo test -p agyrs-shell --test architecture` |
| 11 工具公开 MCP 契约、`ToolFilter`、Schema 不变量与字节预算守卫（`tests/contract_snapshot.rs`） | `cargo test -p agyrs-shell --test contract_snapshot` |
| 按模块跑单测（自动包含外置 `*_tests.rs`） | `cargo test -p agyrs-shell shared::` / `env::` / `output::` / `audit::` / `exec::` / `jobs::` / `diag::` / `session::` / `mcp::` / `cli::`；Win32 FFI：`cargo test -p agyrs-win32` |
| 全量静态门禁 + 单测 | `cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace` |
| 跨引擎统一与 17 项端到端 MCP 黑盒测试（`tests/unified-blackbox.mjs`、`tests/shell-blackbox/run.mjs`） | `node --test tests/unified-blackbox.mjs && AGYRS_SHELL_BIN="./target/release/agyrs.exe" node --test tests/shell-blackbox/run.mjs`（亦兼容独立 `agyrs-shell.exe`） |

## 4. 高频改动剧本（Common Change Playbooks）

### (a) 新增或修改执行选项

1. **选项结构与校验（Tier 3 / Tier 4）**：更新 `src/exec/inputs.rs`（`ExecOptions` 字段、默认值与共用边界校验 `validate_common_option_bounds`）；若同时作用于 `log_read`/`job_wait`，同步更新 `src/jobs/service.rs`（`ReadOptions`）与 `src/jobs/read.rs`（`prepare_read` 校验）。
2. **环境与启动透传（按需，Tier 2–5）**：若选项影响子进程环境或启动行为，同步 `src/env/child_env.rs`、`src/session/admission/mod.rs` 与 `src/exec/runner.rs`。
3. **前置校验与消费（Tier 4–5）**：在 `src/session/validate.rs` 完成前置校验，并在 `src/session/foreground_result/mod.rs`、`src/session/batch.rs` 及 `src/jobs/read.rs` / `src/jobs/read_pages.rs` 接入渲染。
4. **MCP Schema 与参数解析（Tier 0 + Tier 6）**：更新 `src/shared/schemas.rs`（11 工具内联 Schema 唯一真源，确保仍无 `$ref`/`anyOf`/`oneOf` 且保持 `additionalProperties: false`；`src/mcp/schemas/mod.rs` 负责具名重导出）与 `src/mcp/schemas/parse.rs`（严格参数解析）。
5. **定向回归**：`cargo test -p agyrs-shell exec::`、`cargo test -p agyrs-shell jobs::`、`cargo test -p agyrs-shell session::`、`cargo test -p agyrs-shell mcp::` + `cargo test -p agyrs-shell --test architecture --test contract_snapshot`。

### (b) 新增或修改诊断工具或检查项

1. **底层原语与探测（按需，Tier 1–2）**：新增原生 Win32 能力先在 `../agyrs-win32/src/win32/` 封装 RAII 原语并经 `../agyrs-win32/src/win32/mod.rs` 重导出；新增宿主/WSL 探测放在 `src/env/detect/`、`src/env/windows_tools.rs` 或 `src/env/wsl.rs` 并经 `src/env/mod.rs` 重导出。
2. **诊断核心（Tier 4）**：
   - 宿主 `doctor`：`src/diag/doctor/mod.rs`、`src/diag/doctor/format.rs`、`src/diag/doctor_probes/mod.rs`、`src/diag/doctor_probes/parse.rs`、`src/diag/doctor_probes/host_checks.rs`、`src/diag/pwsh_which.rs`；
   - WSL：`src/diag/wsl_doctor.rs`；
   - 端口/文件锁与共享校验：`src/diag/system_checks.rs`；
   - 新增公共类型/函数统一经 `src/diag/mod.rs` 门面重导出。
3. **错误码与紧凑呈现（按需，Tier 0）**：新增错误码加进 `src/shared/error_code.rs`；若影响健康态 `doctor` 裁剪或诊断键排序，更新 `src/shared/present.rs`。
4. **MCP 暴露与取消追踪（Tier 0 + Tier 6）**：若新增工具须先同步 `src/shared/tools.rs`、`src/shared/schemas.rs` 与 `tests/contract_snapshot.rs`；参数解析在 `src/mcp/schemas/parse.rs`（经 `src/mcp/schemas/mod.rs` 导出），调度与 `DiagnosticsTracker` 取消追踪及 `pid_summary`/超时封装在 `src/mcp/server.rs` 与 `src/mcp/responses.rs`。
5. **CLI 入口（按需，Tier 6）**：子命令与参数在 `src/cli/mod.rs`，本地执行与 `--json` 输出在 `src/cli/doctor_cmd.rs`。
6. **定向回归**：`cargo test -p agyrs-shell diag::`、`cargo test -p agyrs-shell mcp::`、`cargo test -p agyrs-shell cli::` + `cargo test -p agyrs-shell --test architecture --test contract_snapshot`。

### (c) 调整 MCP 响应呈现与动态紧凑首屏压缩规则

1. **统一呈现与预算 SSOT（Tier 0）**：常量在 `src/shared/limits.rs`（`COMPACT_SCREEN_BYTES`、`DEFAULT_PLUGIN_COMPACT_SCREEN_BYTES`、`MAX_COMPACT_SCREEN_BYTES`）；所有紧凑省略、健康 `doctor` 投影、`previewOverlap` 去重、未选空流游标裁剪、结果/批次/诊断键序及精确线长测量均集中在 `src/shared/present.rs`（UTF-16/JSON 转义裁剪辅助在 `src/shared/preview.rs`）。
2. **续读页大小与头尾重叠（Tier 2）**：`read_hint` 生成与转义膨胀估算在 `src/output/read_hint.rs`；前台头尾预览与 `preview_overlap` 计算在 `src/output/window_read/preview.rs`。
3. **各域载荷结构与超屏留档/裁剪（Tier 4–5）**：
   - 作业/日志：`src/jobs/outcomes.rs`、`src/jobs/read.rs`（超屏 `read_hint`）、`src/jobs/list.rs`（紧凑首屏列表分页与超屏最小作业摘要回退）；
   - 会话执行：`src/session/outcomes.rs`、`src/session/foreground_result/mod.rs`、`src/session/foreground_result/screen_fit.rs`（单条紧凑首屏二分拟合与 `DeferredScreenLog` 留档）、`src/session/batch.rs` 与 `src/session/batch_fit.rs`（批次超屏留档、紧凑收口与 `omit_passing_output` 摘要）。
4. **MCP 信封与顶层字段提升（Tier 6）**：`src/mcp/responses.rs`（`compact_text_budget`、`tool_ok_json`、`tool_ok_json_with_pid_summary`、`tool_read_ok_json`、`tool_error_json`）与调用点 `src/mcp/server.rs`。
5. **定向回归**：`cargo test -p agyrs-shell shared::present`、`cargo test -p agyrs-shell output::read_hint`、`cargo test -p agyrs-shell jobs::`、`cargo test -p agyrs-shell session::`、`cargo test -p agyrs-shell mcp::responses` + `cargo test -p agyrs-shell --test architecture`。
