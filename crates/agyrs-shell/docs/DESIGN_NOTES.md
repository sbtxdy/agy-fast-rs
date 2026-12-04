# 设计意图与防踩坑手册（DESIGN_NOTES）

本手册面向维护 `agyrs-shell`（Windows 原生终端与诊断引擎 crate）的开发者与 AI Agent，记录经源码核实的端到端数据流、不可随意“简化”的高价值复杂实现、高频并发/编码/架构暗礁，以及本地验证与本机升级注意事项。

配套文档：[仓库地图](REPO_MAP.md) · [公开契约与不变量](CONTRACT.md)

---

## 1. 端到端数据流与核心边界

系统按 `tests/architecture.rs` 强守卫的 **7 层严格单向无环 DAG** 分层，请求自顶向下流动，禁止同层互依与反向依赖：

```text
Entry   src/main.rs
          ├─ 拦截 `__win32-console-break`（Tokio 初始化前直接退出）
          ├─ 调用 `win32::suppress_wer_dialogs()`
          └─ 无参 → `mcp::run_stdio_server()` ｜ 有参 → `cli::run_cli(args)` → `ServeMcp(ToolFilter)` / `Exit(code)`
Tier 6  src/mcp/（NDJSON stdio JSON-RPC 2.0 + ToolFilter） ‖ src/cli/（clap 一次性执行/本地诊断/审计）
          └─ 同层严格互斥；MCP 经 `schemas` 严格校验与 `McpSession` 派发，呈现委托 `shared::present`
Tier 5  src/session/（`ExecutionService` 会话编排）
          ├─ `validate` 前置校验 → `admission` 运行时探测、工作目录预检与子进程环境构造
          ├─ 前台经 `FifoSemaphore`（基于 Tokio 公平 `Semaphore`，`MAX_CONCURRENCY = 4`）严格 FIFO 排队
          └─ 前台预算（默认 `FOREGROUND_MS = 45_000` ms）到期/取消/强杀失败 → 移交同一 `ProcessHandle`
Tier 4  src/jobs/（`JobRegistry` 与读/等/列/杀） ‖ src/diag/（`doctor`/`wsl_doctor`/`port_listeners`/`file_locks`）
          └─ 维护活动/已移交作业（上限 32 保留 / 256 MiB 转存 / 16 后台 / 32 活跃进程）与 `log_id` 留档
Tier 3  src/exec/（唯一统一启动原语 `exec::runner::launch` 与 `wsl_session_guard`）
          └─ 按 `Runtime` 分派 `bash_process` / `native_process` / `wsl_spawn`（`wsl_process`） → 返回 `ProcessHandle`
Tier 2  src/env/（探测/环境/有界 stat）｜ src/output/（解码/通道/转存/分页/行过滤）｜ src/audit/（脱敏/轮转/刷盘）
Tier 1  ../agyrs-win32/src/win32/（全仓唯一 `#![allow(unsafe_code)]` 边界，全部 Win32 句柄 RAII 封装）
Tier 0  src/shared/（零业务依赖 SSOT：常量、设置、错误码、凭据名、工具元数据与过滤、呈现管线、路径谓词与共享文件锁重试）
```

核心边界纪律：
- **唯一启动入口**：前台 `exec`、`exec_batch` 单项、`job_start`、一次性 CLI `exec --stdin-json` 均经 `src/exec/runner.rs` 的 `launch()` 直接冷启派生子进程，避免在多处重复拼接进程隔离与清理逻辑。
- **句柄同体移交**：前台超时或取消移交后台时，转移的是**同一个 `Arc<ProcessHandle>`**（不重启、不丢缓冲、不截断管道），并经 `run_with_foreground_budget()` 只清除默认 60s 超时而保留显式 `timeout_ms` 剩余时长。
- **Tier 1–6 私密子模块门面**：跨顶层模块只能通过 `crate::<tier_mod>::*` 顶层 `pub use` 访问，禁止深层子模块路径导入。

---

## 2. 高价值复杂实现“防误删”清单

以下实现看似繁琐，实为规避 Windows/MSYS2/WSL 2/编码/客户端真实缺陷而设，**切勿顺手“简化”成标准库默认写法或通用宏**：

### 2.1 `../agyrs-win32/src/win32/` — 原生进程隔离、控制台、锁与诊断原语

- **`CreateProcessW` 句柄白名单与继承锁**（`../agyrs-win32/src/win32/spawn.rs`）：
  - `spawn_process` 使用 `STARTUPINFOEXW` + `EXTENDED_STARTUPINFO_PRESENT` + `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` 将可继承句柄严格限定为 `[child_stdin, child_stdout, child_stderr]`，并在进程级互斥锁 `SPAWN_INHERIT_LOCK` 内完成“短暂置 `HANDLE_FLAG_INHERIT` → `CreateProcessW` → 立即关闭子端句柄”。
  - **作用域绑定 `ScopedAttrList<'a>`**：通过 `with_handle_list_attr(handles, |attr_ptr| ...)` 将属性表缓冲 `Vec<u64>`（8 字节对齐）与只读 `handles: &[HANDLE]` 固定在闭包栈帧上，用 `PhantomData<(&'a mut [u64], &'a [HANDLE])>` 在编译期绑定生命周期，消除旧版自引用结构体移动悬垂风险，并在失败或 panic 展开时确定性调用 `DeleteProcThreadAttributeList`。
  - **为什么不能简化为 `std::process::Command`**：并发 `exec_batch` 若不加白名单与串行继承窗口，子进程会互相继承彼此的管道写端，导致某命令退出后管道永不触发 EOF 而死锁。
  - 其他保留细节：`CREATE_SUSPENDED` 挂起创建并在 `ResumeThread` 前绑定 `CommandJob`（失败由 `TerminateOnFail` 立即强杀，杜绝孤儿）；不设 `CREATE_DEFAULT_ERROR_MODE` 以继承主进程 WER 弹窗抑制；`resolve_working_directory` 对 `>= 248` UTF-16 码元的深层目录经 `\\?\` + `GetShortPathNameW` 降短；`quote_win32_arg` 按 `QUOTE_TRIGGERS` 同时对齐 MSVC CRT 与 MSYS2 `build_argv`；`merge_stderr` 用 `duplicate_inheritable` 复制子端 stdout 句柄使子进程可独立关闭 stdout/stderr 且保序。
- **隐藏独立控制台 + `__win32-console-break` 自调用助手 + 无控制台通道**（`../agyrs-win32/src/win32/spawn.rs`、`../agyrs-win32/src/win32/console_break.rs`、`src/main.rs`）：
  - 原生子进程（`spawn_process`）以 `CREATE_NEW_CONSOLE | CREATE_NEW_PROCESS_GROUP` + `STARTF_USESHOWWINDOW` (`SW_HIDE`) 运行在独立隐藏控制台，并借 `build_environment_block_cached` 缓存已构造的 UTF-16 环境块；无需 Win32 `CTRL_BREAK_EVENT` 的 `wsl.exe` 走 `spawn_process_no_console`（`CREATE_NO_WINDOW`），省去多余 `conhost.exe` 开销。
  - **安全不变量**：主 MCP 服务进程**绝不可**调用 `FreeConsole()` / `AttachConsole()`（会拆断宿主终端或在并发 `job_kill` 间竞态）。因此 `CommandJob::graceful_stop` 通过 `send_ctrl_break_via_helper` 启动 `current_exe()` 带哨兵参数 `CONSOLE_BREAK_HELPER_ARG`（`"__win32-console-break"`）与 `CREATE_NO_WINDOW`，在 `src/main.rs` 顶部、Tokio 初始化之前拦截进入 `run_console_break_helper`。助手在附着目标控制台并发送 `GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, 0)` 后，用 `GetConsoleProcessList` 将同一控制台内的其余待发 PID 去重，并通过 `observe_break_handler` 等到自身观测到 BREAK 信号后再切换下一个控制台。
- **`ServerJob` 与 `CommandJob` RAII**（`../agyrs-win32/src/win32/job.rs`、`src/session/service.rs`）：
  - `ServerJob::attach_current_process` 绑定 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` 确保服务端异常退出时由内核回收整棵子进程树。**极重要**：`ServerJob` 必须存放在进程级 `static OUTER_SERVER_JOB: OnceLock<Option<ServerJob>>`（见 `src/session/service.rs`），绝不可放进单次会话结构体随 `Drop` 释放，否则关闭句柄会立刻杀死当前服务进程本身。
  - `CommandJob` 为每条命令创建子 Job Object（`JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION`），提供 `active_processes` / `job_pids` / `contains_pid` / `graceful_stop` / `terminate`；`spec.use_job == true` 时创建或绑定失败直接报错并由 `TerminateOnFail` 清理挂起子进程（不降级为 `job: None`，无 `taskkill` 回退）。
- **Named Pipe 跨进程互斥锁**（`../agyrs-win32/src/win32/pipe_lock.rs`）：
  - `with_named_pipe_lock` 使用 `CreateNamedPipeW` + `PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE` + `PIPE_REJECT_REMOTE_CLIENTS`（命名 `\\.\pipe\{prefix}{sha256_hex_32}`），供 `audit/storage.rs`（前缀 `agyrs-shell-audit-`）跨进程审计轮转互斥。进程崩溃时内核自动销毁实例，零磁盘残留锁文件。
- **进程内 `RestartManager` 文件锁查询**（`../agyrs-win32/src/win32/file_locks.rs`）：
  - `query_file_locks` 直接调用 `RmStartSession` / `RmRegisterResources` / `RmGetList`，由 RAII `RmSession` 在 `Drop` 中确保 `RmEndSession`；内部上限 `MAX_RM_OWNERS = 4_096`、对外汇报上限 `MAX_REPORTED_OWNERS = 16`，并通过 `query_process_metadata_with_filetime` 校验 `ProcessStartTime` (`FILETIME`) 防 PID 复用张冠李戴。
- **`IO_REPARSE_TAG_APPEXECLINK` 重解析点解析**（`../agyrs-win32/src/win32/reparse.rs`）：
  - `read_link_or_app_exec_target` / `parse_app_exec_link_buffer` 以 `dwDesiredAccess = 0` + `FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS` 打开别名并执行 `FSCTL_GET_REPARSE_POINT`，解析 tag `0x8000_001B` v3 载荷的第 3 个 UTF-16LE 字符串（`TargetPath`）。借此无需执行别名进程即可静态区分 Microsoft Store Python 占位重定向器（`AppInstallerPythonRedirector.exe`）与真实商店 Python / `pymanager.exe`。
- **注册表 `Path` RAII 读取与 `REG_EXPAND_SZ` 展开**（`../agyrs-win32/src/win32/registry.rs`）：
  - `OwnedHkey` 独占封装 `HKEY` 并在 `Drop` 中确定性调用 `RegCloseKey`。`read_path_value` 先传空指针查询值类型与字节长，仅接受 `REG_SZ`/`REG_EXPAND_SZ`（硬上限 `MAX_REG_PATH_BYTES = 1 MiB`），遇并发写导致的 `ERROR_MORE_DATA` 最多重试 `MAX_QUERY_RETRIES = 2` 次，并对 `REG_EXPAND_SZ` 经 `ExpandEnvironmentStringsW`（上限 `MAX_EXPAND_CHARS = 512 * 1024` UTF-16 码元）展开 `%SystemRoot%` 等环境变量引用；奇数长度字节缓冲在解码时安全丢弃末尾半码元。
  - **切勿移除展开或重试**：Windows 系统 `Path` 默认包含 `%SystemRoot%\System32` 等 `REG_EXPAND_SZ` 引用，不展开会导致进程/注册表去重失准并向子进程注入未展开占位符。

### 2.2 `src/exec/` — 四运行时传输与生命周期包装

- **Git Bash 四档命令传输策略**（`src/exec/bash_process.rs`）：统一经真实 `bash.exe` 执行，规避 Win32 32,767 字符命令行上限与 MSYS2 argv 对连续反斜杠 `\\`（如 UNC 路径）的破坏：
  1. **直传**：估算引号转义后 `<= MAX_DIRECT_COMMAND_BYTES`（`7_000` 字节）且不含 `\\` → 直接 `-c`/`-lc -- <command>`。
  2. **单进程环境变量 `builtin eval`**：非 `login`、无非空 `BASH_ENV` 且 `<= MAX_ENV_COMMAND_BYTES`（`16 KiB`）→ 通过 `AGYRS_SHELL_COMMAND_SOURCE` + `EVALUATE_ENV_SCRIPT` 单进程执行（免写临时文件、免二次派生）。
  3. **单进程临时脚本 `builtin eval`**：超 16 KiB 且非 `profile_isolated`（或超 `MSYS_EXEC_ARGUMENT_BYTES = 1 MiB`）→ 写入带尾部 `.` 哨兵（防 `$(<file)` 吞掉源码末尾换行）的临时脚本，经 `AGYRS_SHELL_COMMAND_SCRIPT` + `EVALUATE_SCRIPT` 执行（启动失败由 `cleanup_failed_temp_script`、退出与释放由 `ProcessHandle::cleanup_temp_script` 清理）。
  4. **`-p` 隔离 loader**：`login` 或非空 `BASH_ENV` 且 `<= 1 MiB` 时，先起 `bash -p -c <loader>` 读出脚本并 `unset AGYRS_SHELL_COMMAND_SCRIPT`，再 `exec "$BASH" -lc/-c -- "${1%.}"`，防止用户 profile/`BASH_ENV` 干扰读脚本阶段。
- **PowerShell 7 安全直嵌快路径与 AST 包装回退**（`src/exec/native_process.rs`）：
  - `build_pwsh_source` 在 `!has_stdin && can_use_direct_pwsh_wrapper(command)` 成立时走 `build_pwsh_direct_source`，直接将命令嵌入单层 `try { ... } finally { ... }` 包装并沿用 `PostCommandLookupAction` 与 `LASTEXITCODE` 引用变化结算逻辑，免除嵌套 Base64 与双次 `[ScriptBlock]::Create` 开销；
  - 凡包含脚本根声明（`param`/`begin`/`process`/`end`/`clean`/`dynamicparam`/`using`/`trap`/`class`/`enum`/`cmdletbinding`/`outputtype`/`#requires`）、顶层控制流（`return`/`break`/`continue`）、here-string（`@'`/`@"`）、反引号、块注释（`<#`）、双引号内 `$(`、智能引号、花括号/引号不匹配或存在 `stdin` 时，保守回退至 `build_pwsh_ast_source`，在 PowerShell 7 端通过 `[ScriptBlock]::Create($body)` 获取 AST 按源码偏移倒序改写 `BeginBlock` / `ProcessBlock` / `EndBlock` / `CleanBlock`：
    - 非 Clean 块包裹 `try { ... } finally { ... }`，结合 `PostCommandLookupAction` 记录命令前后的 `LASTEXITCODE` 引用变化（`ReferenceEquals`），精确区分原生退出码与 PowerShell 异常失败；
    - `CleanBlock` 单独包裹 `try { ... } catch { if (!$gitbashExitCode) { $gitbashExitCode = 1 }; throw }`，保证 `clean` 块抛错时脚本最终返回非零退出码而非被吞为 0；
    - 仅当 `has_stdin` 时进一步静态扫描 AST（`$input`、`CommandMetadata` 的 `ValueFromPipeline`、`ProcessBlock` 外层未被 `catch`/`trap`/`switch`/局部 `foreach` 遮蔽的 `$_`/`$PSItem`），仅在确需管道输入时才用 `[Console]::ReadLine()` 逐行喂入；
    - 编码为 UTF-16LE Base64 走 `-EncodedCommand`，超过 `PWSH_INLINE_LIMIT = 24_000` 自动落盘临时 `.ps1` + `-File`。
  - Python（`prepare_python_spawn`）：固定 `-X utf8 -u -c`，超过 `PYTHON_DIRECT_LIMIT = 7_000` 字节时落盘 `.py` 并经 `PYTHON_FILE_LOADER`（`compile(..., '<string>', 'exec')` + 弹出 `AGYRS_SHELL_COMMAND_SCRIPT`）保持 `<string>` 语义。
- **WSL 2 会话级常驻守卫、systemd user scope 与 `guard_proc` 超时强杀兜底**（`src/exec/wsl_session_guard.rs`、`src/exec/wsl_spawn.rs`、`src/exec/wsl_process.rs`、`assets/wsl-session-guard.py`、`assets/wsl-command.py`）：
  - **活跃会话快路径**：`wsl_spawn.rs` 优先复用每 `(session_id, distro)` 单例的持久化 `SessionWslGuard`（运行 `agyrs-shell-sess-<uuid>.service` + 内嵌 `assets/wsl-session-guard.py`，就绪超时 `5 s`），每条命令仅需单次无控制台 `wsl.exe`（`spawn_process_no_console`，免 `conhost.exe` 与 `LAUNCH_GATE`），其独立 `agyrs-shell-<uuid>.scope` 通过 `BindsTo=<session-guard>.service` / `After=<session-guard>.service` 绑定会话守卫，宿主机异常退出时由 systemd 自动清理全部子 scope。
  - **暖管道控制协议与透明回退**：会话守卫单管道复用 `CWD`（`probe_wsl_cwd_via_session_guard`，在 `session/admission/mod.rs` 命中 `60 s` `WSL_PROBE_CACHE` 时经 Linux `os.chdir` + `os.getcwd()` 校验目录并省去冷启 `wsl-probe.py`）、`WATCH`（shell 退出后监测残留后代并回报 `RETAINED`/`STOPPED`）、`STATE`、`GRACE`（建 `/run/user/$UID/<unit>/grace` + `SIGTERM`）与 `STOP`（`systemctl --user stop` + 清理 `/run/user/$UID/<unit>`）。暖通道不可用或 RPC 失败时经 `query_or_fallback` / `stop_or_fallback` 自动回退直接 `wsl.exe` 控制命令；无 `session_id`（如一次性 CLI）或会话守卫启动失败时，`wsl_spawn.rs` 自动回退为每命令独立 `agyrs-shell-<uuid>.service`（`GUARD_SCRIPT` + `LAUNCH_GATE`）。
  - **不吞 `stdin` 与优雅清理输出**：per-job 回退路径在 `LAUNCH_GATE` 收到 `ready\n` 后由独立线程写入 `run\n` + 精确字节数命令帧 + 用户 `stdin`（会话守卫路径直接写命令帧 + 用户 `stdin`）；`assets/wsl-command.py` 用无缓冲 `os.read(0, ...)` 精确读出源码（超 `120 KiB` 改用匿名 `TemporaryFile` + `/proc/self/fd/{fd}`），并因 `wsl.exe` 在直属 guest 进程退出时会立刻断开 stdout/stderr 转发，故忽略 `SIGTERM`、`fork` 出 Bash，在检测到 `/run/user/$UID/<unit>/grace` 时轮询 `/sys/fs/cgroup/.../cgroup.procs` 及子 cgroup `cgroup.events` 等待后代退出或超时（`MAX_GRACEFUL_MS`），保住优雅清理输出。
  - **停机兜底与自然清空**：per-job `WslScopeControl::stop_wsl_scope_with_exit` 关闭 `guard_stdin` 后等待 `WSL_GUARD_RELEASE_TIMEOUT`（`3_000 ms`），超时未退则直接 `terminate_process_handle(&self.guard_proc, 1)` 强杀并再等 `500 ms`，再辅以 `systemctl --user stop` 复检；会话守卫关闭（`drain_session_daemons` / `drain_session_daemons_sync`）同样关闭 stdin 后有界等待并强杀兜底。正常退出且后代清空时，会话守卫收到 `STOPPED <unit>`（`on_session_guard_stopped`）或 per-job `run_wsl_guard_monitor` 观测到 `guard_proc` 以 `0` 退出（且 `opened && shell_exited && !closing`）即自动置位 `confirmed_stopped`（经 `WslScopeControl::is_confirmed_stopped()` 暴露），避免已清空的 scope 滞留于托管后代计数。

### 2.3 `src/output/` — 三层缓冲、有界回看与单句柄扫描

- **三层混合流存储、分离 `spill` 锁与共享只读转存句柄**（`src/output/channel.rs`、`src/output/tail_ring.rs`、`src/output/spill.rs`、`src/output/ansi.rs`）：
  - `OutputChannel` 结合 **`CHANNEL_MEMORY_CAP_BYTES = 512 KiB` 内存头** + **`TailRing`（默认 `DEFAULT_TAIL_RING_CAPACITY = 16 KiB`）环形真尾** + **`SPILL_CAP_BYTES = 64 MiB` 单流磁盘转存**（`64 KiB` `BufWriter`、全局 `SPILL_TOTAL_CAP_BYTES = 512 MiB` 归属感知 GC）；将磁盘转存 `spill: Mutex<Option<SpillSink>>` 与内存状态 `inner: Mutex<ChannelInner>` 拆锁（严格锁序：先 `spill` 后 `inner`，内存快路径仅锁 `inner`），使读端查询状态不阻塞于磁盘 I/O；写入侧调用 `has_ansi_start_bytes` 同时快速扫描 7-bit ESC（`0x1B`）与 UTF-8 / UTF-16LE 的 C1 CSI/OSC 引导字节记录 `first_ansi_offset`。另有 `RawByteTap` 在截断前直通全量原始字节（服务于一次性 CLI `--log-dir`）。即使转存触顶或外部删除临时文件，内存头与环形真尾仍可支撑失败诊断和静默提示。
  - Windows 下 `SpillSink::open_reader` 以 `FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE` 打开并缓存共享只读句柄及 `creation_time`（`CachedReadHandle`），续读先借 `fs::metadata` 核验路径存在且 `creation_time` 一致再复用，避免连续 `log_read` 分页反复触发 `CreateFileW`/杀软重扫；`SpillReader` 使用无状态 `FileExt::seek_read` 消除 `seek` 系统调用；`SpillSink::stat_len` 遇元数据失败先释放 `cached_reader` 再复查，确保 NTFS delete-pending 准确收敛为 `NotFound`。
- **有界回看分页与跨页 ANSI 状态恢复**（`src/output/window_read/mod.rs`、`src/output/window_read/decoders.rs`）：
  - GB18030 / Auto-GB 随机 seek 向前回溯最多 `OUTPUT_CAP_BYTES`（`64 KiB`）定位最近 `\n` 行首以对齐字符边界（`read_gb_window` 在 `min_offset == 0 && requested <= 128 KiB` 且无换行时回退至 0）；
  - 跨页 ANSI/OSC 状态由 `ansi_state_at_with_fallback` 在 `ANSI_RECOVERY_LOOKBACK_BYTES = 2048` 字节有界窗口内（起点不早于 `first_ansi_offset`）扫描恢复，避免随机分页退化为 O(文件大小) 从头重扫。
- **共享单句柄行扫描、块级 ANSI 剥离、SIMD 正则跳扫与尾部预算快照**（`src/output/line_scan.rs`、`src/output/log_lines.rs`、`src/output/log_lines_fast.rs`）：
  - `RawReader` 内存头直读 + 单句柄复用 `SpillReader`，连同 `newline_forward` / `newline_backward` / `strip_line_ending` / `rewind_to_line_start` / `index_at_byte` 由 `log_lines` 与 `text_wait` 共用，避免重复实现并消除逐块重复 `open`/`stat`。
  - `log_lines_fast.rs` 提供 `BlockPrefilter`（基于 `multi_line(true)`，含 `$` 且不含 `.` 时另备 `crlf(true)`），对 `SCAN_CHUNK_BYTES = 1 MiB` 整块数据先经 `no_overlong_lines`（步长 `OVERLONG_STEP_BYTES = MAX_REGEX_LINE / 2`）步进证明无超长行：无 ANSI 时直接走 SIMD 跳扫；存在 ANSI 且块首处于 `AnsiMode::Normal` 时经 `strip_ansi_block_line_aligned` 块级剥离后继续整块 SIMD 跳扫（遇跨行 OSC/未闭合序列自动回退逐行状态机），命中行再以原始单行正则复核；显式排除 `\A`/`\z`/`\Z` 及 `has_inline_multiline_or_negated_flag` 捕获的 `(?m)` / 含 `-` 否定标志组（防覆盖 `.multi_line(true)` 语义）；`context_lines > 0` 的非匹配行通过固定容量 `PrecedingRing` 复用槽位缓冲实现稳态零堆分配；`from_end` 选行同时生成 `TailSelectionSnapshot`，供紧凑首屏二分拟合以不同 `tail_bytes` 预算直接重渲染，无需重复扫描日志。
- **实测转义密度翻页估算**（`src/output/read_hint.rs`）：
  - `channel_expansion_ratio` 扫描前 `SAMPLE_SCAN_BYTES = 4096` 字节，对已落定 UTF-8（4 KiB 采样切片截断末尾多字节字符且 `err.error_len().is_none()` 时取合法前缀）与 `StreamEncoding::Utf16Le`（经 `complete_utf16_end` 对齐解码）按实际 JSON 转义增量叠加 `+8%` 安全余量（`108 / 100`，单流正文上限 `body_budget_cap(screen_budget)` 在 4 KiB 下为 `3072` B、9 KiB 下为 `8192` B）计算建议页大小；仅对未落定流、单字节未对齐 UTF-16LE 或真实非 UTF-8（如 GB18030）流回退保守 2 倍估算，避免因普通换行或 UTF-16LE 字节流触发 2 倍估算而使翻页轮数翻倍。

### 2.4 `src/shared/schemas.rs` 与 `src/mcp/schemas/` — 刻意手写的严格内联 JSON Schema 与按需过滤

- 全部 11 工具的 Schema 唯一真源在 `src/shared/schemas.rs` 中手写内联生成（由 `src/mcp/schemas/mod.rs` 与 CLI `schema` 共同复用，严格参数解析统一位于 `src/mcp/schemas/parse.rs`），并由 `tests/contract_snapshot.rs`（`walk_schema_invariants` + `locks_public_11_tool_mcp_contract`）强制守卫：
  - **严禁** `$ref`、`$defs`、`definitions`、`anyOf`、`oneOf`、`outputSchema`；
  - 每一层 `type: "object"` 必须显式声明 `"additionalProperties": false`；
  - 序列化 Schema 字节预算受 `MAX_EAGER_SCHEMA_BYTES = 12_000` 与 `MAX_ALL_TOOLS_SCHEMA_BYTES = 24_000` 守卫（超预算仅精简冗余说明，不削弱边界与互斥约束）；
  - 按需过滤由 `ToolFilter`（`--tools`/`--eager-tools`）在 `McpSession` 构造期预生成不可变 `tools_list_json` 并在 `dispatch_tool_inner` 首行拦截未启用工具调用；
  - 解析统一经 `parse_strict`（直接 `serde_json::from_value` + `#[serde(deny_unknown_fields)]`，允许可选字段传 JSON `null`，仍严格拒绝未知字段与非法类型）。
- **切勿改用 `schemars` 等自动派生**：自动生成器极易产出 `$defs`/`$ref`/`anyOf` 导致部分 MCP 客户端或模型校验器拒载工具定义。

### 2.5 `src/jobs/port_wait.rs` 与 `src/audit/query.rs` — 热路径探测与逆向扫描

- **回环端口内核表优先探测**（`src/jobs/port_wait.rs`、`../agyrs-win32/src/win32/tcp.rs`）：
  - `probe_dual_stack_once` 先经 `win32::probe_loopback_port_owners` 单遍扫描 IPv4/IPv6 内核监听表判定端口是否归属本作业（优先 `127.0.0.1` 再 `::1`），确认 `LISTEN` 后再以 `TcpStream::connect_timeout`（`350 ms`）与 `lookup_port_owner` 二次确认可接收连接，消除未绑定期间反复 SYN 握手等待；未绑定按 `TABLE_POLL_SCHEDULE_MS = [2, 4, 8, 12, 16, 25]` ms 阶梯轮询，外部占用按 `50..=200 ms` 指数退避，仅当内核表不可用时回退双栈并发 `connect_timeout` 探测。
- **审计日志尾部 64 KiB 逆向分块扫描与字节预筛**（`src/audit/query.rs`）：
  - `query_audit` 在未指定 `audit_id` 且 `limit > 0` 时，先经 `validate_audit_file_kind` 校验两代路径类型，再由 `read_matching_records_reverse` 从 `audit.jsonl`（不足时继续回扫 `audit.jsonl.1`）末尾按 `TAIL_READ_CHUNK_BYTES = 64 KiB` 逆向分块扫描并忽略末尾未闭合半行，收满 `limit` 条即提前停止再反转恢复时间顺序；反序列化前先由 `line_may_match_filter` 经 `memmem` 对 ASCII 过滤字面量快速排错（遇 `\u` 转义或控制/引号/反斜杠字符时回退完整 `serde_json` 解析保真）。

---

## 3. 关键并发、编码与架构暗礁（改前必读）

### 3.1 Serde `flatten` 与 `deny_unknown_fields` 冲突（`src/jobs/service.rs`、`src/session/validate.rs`、`src/mcp/schemas/`）

- **根因**：Serde 不支持在同一结构体上同时启用 `#[serde(flatten)]` 与 `#[serde(deny_unknown_fields)]`（会导致反序列化失败或拒收合法字段）。
- **红线**：
  - `jobs::ReadOptions` 与 `jobs::ReadySpec`（`src/jobs/service.rs`）均直接带 `#[serde(deny_unknown_fields)]`，在 `src/mcp/schemas/parse.rs` 中作为 `LogReadArgs.options` / `JobWaitArgs.ready` / `JobWaitArgs.options` 的嵌套字段直接反序列化（不经过 `flatten`）。
  - 内部域类型 `session::validate::JobStartReady` 使用 `#[serde(flatten)] pub spec: ReadySpec` 组合 `wait_ms`，因此**刻意不加** `deny_unknown_fields`；MCP 入口层 `src/mcp/schemas/parse.rs` 则单独定义平铺结构体 `JobStartReadyInput`（显式列出全部字段 + `#[serde(deny_unknown_fields)]`）后再手工构造 `JobStartReady`。
  - 切勿对含 `#[serde(flatten)]` 的结构体顺手添加 `#[serde(deny_unknown_fields)]`，也不要把 `JobStartReadyInput` “重构”为 `#[serde(flatten)]`。

### 3.2 统一异步审计刷盘屏障（`src/audit/storage.rs`、`src/jobs/registry/lifecycle.rs`、`src/session/admission/mod.rs`）

- **根因**：若在调用点直接 `tokio::spawn(async { append_audit(...).await })`，在后台任务真正运行并锁住 `COORDINATOR` 之前，`ExecutionService::close()` 调用的 `flush_audit()` 会看到 `in_flight == 0` 而提前返回，导致审计记录漏刷。
- **红线**：所有 fire-and-forget 异步审计写入（包括 Tier 4 `jobs/registry/lifecycle.rs` 与 Tier 5 `session/admission/mod.rs`）**必须**经 `audit::spawn_audit_append` 入队。该函数先同步调用 `enqueue_audit_write` 锁住 `COORDINATOR` 将 `in_flight += 1` 并接入单路径串行尾链 `tails`，之后再 `tokio::spawn` 落盘并由 `InFlightGuard::drop` 递减唤醒 `flush_audit()`。

### 3.3 前台关闭与移交原子性（`src/session/foreground.rs`、`src/session/service.rs`）

- **根因**：若前台完成/移交与 `ExecutionService::close()` 分锁操作，关闭动作刚排空句柄后，另一协程可能把刚启动或移交的进程塞进 `JobRegistry` 或残留后代集合，导致孤儿进程逃逸、向客户端泄露无效 `job_id` 或误写 `"handoff"` 审计。
- **红线**：`TrackedHandles` 用**单把互斥锁**（`Mutex<TrackedHandlesInner>`）原子保护 `closed`、`in_flight` 与 `foreground_descendants`：
  - `register_in_flight` / `finish_in_flight` 观察到 `st.closed == true` 时立即异步触发 `KillReason::Shutdown` 停机；
  - `settle_foreground_handoff` 先向 `JobRegistry` 注册作业，再调用 `tracked_handles.remove_in_flight(handle_key)`；一旦返回 `closed_during_handoff == true`，**必须**立刻停机、调用 `self.jobs.discard_job(&job.job_id)` 并经 `ExecOutcome::server_closed` + `record_post_admit_failure(..., "session-closed")` 返回关闭错误（记录 `"session-closed"` 审计），严禁返回无效 `job_id` 或写 `"handoff"` 审计。

### 3.4 淘汰后代控制句柄保留与轻量回收（`src/jobs/registry/lifecycle.rs`、`src/jobs/registry/mod.rs`、`src/jobs/kill.rs`、`src/exec/wsl_process.rs`）

- **根因**：已完成作业的直接 shell 退出后，其 Windows `CommandJob` 或 WSL systemd user scope 内仍可能存在存活后代；若历史记录达到保留上限（32 条或 256 MiB 转存配额）被淘汰时直接丢弃其控制句柄，会丢失停机控制权并放生孤儿进程树；反之，若后代自然退出后不及时释放淘汰句柄，则会长期虚占 `evicted_controls` 与 `active_total`。
- **红线**：`evict_history_job` 在淘汰历史作业时检查 `has_managed_tree_control(&job)`（Windows `CommandJob` 经 `probe_windows_descendants` 未确认清空，或 WSL scope 经 `WslScopeControl::is_confirmed_stopped()` 尚未确认停止且仍可能存活）；满足条件时将其移入 `evicted_controls` 保留控制句柄（不启后台轮询协程）并计入 `job_list.active_total`。后代自然清空时：WSL 侧由会话守卫收到 `STOPPED <unit>`（`on_session_guard_stopped`）或 per-job `run_wsl_guard_monitor` 在 guard 正常退出（`guard_exit == Some(0)` 且 `opened && shell_exited && !closing`）后自动置位 `confirmed_stopped`，注册表在 `finalize_job_record`、`get_job`、`list_snapshot`、`active_job_count`（含后台准入检查）、`evicted_control_count`、`kill_all_jobs` 入口调用 `prune_settled_evicted_controls` 惰性移除已确认清空的 Windows/WSL 淘汰句柄（`active_job_count(true)` 亦同步刷新清除已完成历史项的 `retained_descendants`）；仍存活或未确认清空的条目继续由显式 `job_kill`（确认清空后 `discard_evicted_job`）、会话关闭 `kill_all_jobs()` 或进程级 `ServerJob` 回收。

### 3.5 Windows `env` 边界（`src/env/registry_path.rs`、`src/env/child_env.rs`、`src/env/detect/`、`src/session/admission/mod.rs`）

- **大小写混用 `PATH`/`Path` 合并**：`EnvSnapshot::from_pairs`（`src/env/detect/mod.rs`）将环境键大写折叠时，若进程环境同时存在 `PATH` 与 `Path` 等大小写变体，必须以 `;` **拼接合并**而非覆盖丢失。
- **注册表 `Path` 仅末尾追加不重排与共享 `effective_process_path`**：`missing_registry_path_entries`（`src/env/registry_path.rs`）通过 `normalize_path_dir_key` 去引号/反斜杠小写化对比后，仅将进程缺失的 `HKLM`（先）与 `HKCU`（后）注册表条目按原序去重**追加到 `PATH` 末尾**，绝不重排宿主 `PATH` 既有顺序；缓存 TTL 为 `REGISTRY_PATH_TTL = 5s`，`doctor` 传 `force_refresh = true` 强刷并向 `warnings` 报告缺失项。所有需检测 `has_windowsapps_on_path` 的调用点（如 `session/admission/mod.rs` 的 `probe_real_python_dir_for_env`）须统一调用 `effective_process_path`（合并大小写 `PATH` 变体与注册表缺失项），不得直读裸 `std::env::var("PATH")`，否则会与子进程实际 `PATH` 脱节。
- **非空 `LANG`/`LC_ALL` 尊重与关键变量大写规范化**：`build_child_env_from` 仅在宿主 `LANG` 与 `LC_ALL` 均未设或仅空白时注入 `LANG=C.UTF-8`，切勿覆盖宿主显式配置；同时将 `MSYSTEM`/`PATH`/`LANG`/`LC_ALL`/`CI` 及默认表键名统一规范化为标准大写并去重大小写变体，避免大小写敏感的 MSYS2 Shell 读不到宿主混合大小写键。
- **网络路径免缓存**：`detect_bash_with_snapshot` 与 `detect_native_with_snapshot` 使用 `!is_network_path(...)` 判定可缓存的本地可执行文件路径，避免缓存易断连的网络共享路径。
- **`WindowsApps` Python 别名、`NotFound` 负缓存与单飞请求合并**（`src/env/detect/native.rs`、`src/env/mod.rs`、`src/env/wsl.rs`）：`detect_native_with_snapshot` 先排除 `WindowsApps` 查找常规 `python.exe`，未命中时再逐个调用 `inspect_windowsapps_python_alias` 静态解析重解析点（避免触发微软商店弹窗）；遍历前后均检查 `deadline` 置位 `timed_out = true`，确保预算耗尽时准确返回 `DetectError::Timeout`（`PYTHON_DETECTION_TIMEOUT`）而非误报 `DetectError::NotFound`。非超时且未命中时按 `DISCOVERY_TTL = 30s` 写入 `NotFound` 负缓存（`force_refresh` 清除）；并发调用同键异步探测（`env::wsl` 与并发探针共享 `env::coalesce_in_flight`）合并为单飞请求并让跟随者各自遵守自身的 `timeout` 与 `cancel`。

### 3.6 MCP 帧大小上限（`agyrs-core/src/mcp_proto/mod.rs`）

- 单条入站 NDJSON 帧硬上限为 `MAX_MCP_FRAME_BYTES = 16 * 1024 * 1024`（16 MiB，与 `MAX_CLI_REQUEST_BYTES` 一致）。
- 读循环必须使用 `read_bounded_line`（不可退回无界 `AsyncBufReadExt::read_line`）：超限帧立即清空 `buf` 并持续消耗字节直到 `\n`，返回 `BoundedLine::TooLarge`（回发 JSON-RPC `-32600` 错误），下一行自动无缝恢复解析。

### 3.7 MCP 工作区 `roots` 自适应缓存与出队目录复核边界（`src/mcp/workspace.rs`、`src/session/admission/workspace.rs`、`src/session/foreground_queue.rs`）

- **自适应 TTL 与回退隔离**：`McpWorkspaceResolver::cache_ttl_for` 仅在客户端于 `initialize` 声明 `capabilities.roots.listChanged: true` 且结果为已校验客户端根目录（`outcome.fallback_reason.is_none()`）时延长至 `ROOTS_LIST_CHANGED_CACHE_TTL_MS`（`60_000 ms`）；任何回退结果必须维持 `ROOTS_CACHE_TTL_MS`（`3_000 ms`），且收到 `notifications/roots/list_changed` 仍立即调用 `invalidate()` 清空缓存并作废在途查询。
- **跳过重复出队 `check_windows_cwd` 的严格条件**：`McpWorkspaceResolver::resolve_default` 仅对当次新鲜查询（非缓存命中）、已校验且非网络路径的根目录置 `freshly_verified = true`，并仅在省略 `cwd` 时由 `resolve_cwd_stage` 传递为 `AdmittedLaunch.cwd_verified`；`acquire_foreground_slot` 仅在非 WSL、`cwd_verified == true` 且未排队（`queued_ms == 0`）时跳过重复 `check_windows_cwd`（仍检查 `shutdown`/`cancel`）。凡缓存命中、显式/相对路径或排队等待（`queued_ms > 0`），**必须**执行 `recheck_directory_after_queue`，防止缓存或排队期间目录被删时漏报 `INVALID_CWD`。

### 3.8 动态紧凑首屏二分拟合与防重放/EOF 偏移不变量（`src/session/foreground_result/screen_fit.rs`、`src/session/foreground_result/mod.rs`、`src/mcp/server.rs`）

- **单次留档 + 二分拟合**：单条常规头尾预览超出配置的紧凑首屏预算（`1,024..=9,800 B`，统一插件默认 `9,216 B` / 9 KiB，兼容 `4,096 B` / 4 KiB）时，`fit_outcome_to_compact_screen` 先经 `ensure_retained_log` 复用或登记**唯一** `log_id`（避免试探循环产生重复注册项），再在 `[MIN_FIT_BUDGET = 64, min(max_stream_bytes, preview_budget) - 1]` 内以 `FIT_SEARCH_TOLERANCE = 32` 二分探测，每次探测按包含最终 `log_id` 与 `read_hint`（仅纳入真实存在未读间隙的 `gap_unread_streams`）的真实紧凑 JSON 线长校验 `exceeds_compact_screen_outcome`。
- **`preview_overlap` 与 EOF 双重防护**：
  - 当头尾存在重叠（`preview_overlap.is_some()`）时，紧凑呈现会裁掉 `head` 末尾重叠段，因此 `effective_head_end_offset` 必须取 `tail_offset.min(head_next_offset)` 作为续读起点，防止漏读或错位；
  - `deferred_head_offset` 与拟合候选均强制 `0 < offset < total_bytes`：凡未截断短流（`offset == total_bytes`）、最小预算仍溢出（`fitted_within_screen == false`）或无连续原始开头的模式（行选择/`tail_bytes`/`omit_passing`），**必须**回退偏移 `0`（或 `clipped_line_start`），严禁生成指向 EOF 的无效 `read_hint`。
- **移交 `timed_out` 语义唯一性**（`src/session/foreground_result/mod.rs`）：达到 `foreground_wait_ms` 移交后台（以及取消/强杀失败移交）时 `outcome.timed_out` 固定为 `false`（紧凑模式由 `shared::present::compact_object` 省略），将 `timed_out: true` 严格保留给生命周期超时强杀。

### 3.9 架构守卫与上限约束（`tests/architecture.rs`）

每次结构性改动都受 `tests/architecture.rs` 的 8 项自动化守卫约束：
1. **7 层严格无环 DAG**：覆盖 `src/*` 与 `src/main.rs`（含花括号聚合导入），禁止同层或反向依赖。
2. **`unsafe` 隔离**：除 `../agyrs-win32/src/win32/` 外禁止任何 `unsafe` 块/函数/impl 或 `allow(unsafe_code)`。
3. **零 `clippy` 绕过**：生产代码禁止 `#[allow(clippy::...)]`。
4. **Tier 1–6 私密子模块门面**：`Tier 1..=6` 顶层 `mod.rs` 禁止 `pub`/`pub(...) mod`，外部禁止跨模块深层子模块导入。
5. **生产代码行数上限**：所有生产 `.rs` 文件 `mod tests` 之前严格上限 **`MAX_PROD_LINES = 700`**（覆盖 `agyrs-shell`、`agyrs-win32`、`agyrs-app`）；`PROD_LINE_RATCHET` 已清零（`&[]`），不得新增豁免项。
6. **外置测试挂载校验**：每个 `*_tests.rs` / `tests.rs` 必须由紧邻的 `#[cfg(test)]` + `#[path = "..."]` 挂载。
7. **`docs/REPO_MAP.md` 精确 1:1 双射**：Guard 7 提取 `docs/REPO_MAP.md` 中所有反引号包裹的 `` `src/...rs` ``（不含 `*`），强制与生产 `src/**/*.rs` 集合完全一致。新增/重命名/删除生产文件必须同步 `docs/REPO_MAP.md`，且切勿在其中写入不存在的 `` `src/...rs` `` 示例路径。
8. **全工作区 crate 反向依赖与边界守卫**：强制 `agyrs-win32` 零工作区依赖、`agyrs-shell` 仅依赖 `agyrs-win32`、8 个跨平台代码引擎 crate 禁止反向依赖 Windows 专属 crate，且 `agyrs-win32` / `agyrs-app` 同步遵守 700 行与 `unsafe` 隔离约束。

---

## 4. 本地验证、已知测试抖动与本机升级注意

### 4.1 已知并发冷启抖动（禁放宽断言）

- 测试：`session::service::tests::real_git_bash_one_shot_kills_at_timeout_without_handoff`（`src/session/service_tests.rs`）
- 场景：执行 `echo before-sleep; sleep 10`，设置 `timeout_ms: Some(1_000)`、`one_shot: true`，断言超时强杀且 `stdout` 包含 `before-sleep`。
- 偶发现象：全量 `cargo test` 高并发冷启大量 MSYS2 `bash.exe` 时，若该进程在首条 `echo before-sleep` 刷出前已耗尽 `1_000 ms` 预算，可能偶发 `stdout` 不含 `before-sleep` 的失败。
- **处理纪律**：**严禁放宽该测试断言或调大业务默认值**；遇到该偶发失败时，使用定向单测独立重跑确认即可：
  ```bash
  cargo test -p agyrs-shell session::service::tests::real_git_bash_one_shot_kills_at_timeout_without_handoff -- --nocapture
  ```

### 4.2 本机固定路径 Release 二进制替换流程

本机插件或 MCP 客户端若指向固定路径（例如 `~/.gemini/config/plugins/agyrs/bin/agyrs.exe` 或独立 `agyrs-shell.exe`），替换前须按以下顺序收口：

1. **全量静态门禁、单测与 Release 构建**：
   ```bash
   cargo fmt --all -- --check
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test -p agyrs-shell --test architecture --test contract_snapshot
   cargo test --workspace
   cargo build --release
   ```
2. **用新建 Release 二进制跑完跨引擎统一黑盒与 `tests/shell-blackbox/run.mjs` 全部 17 项端到端 MCP 黑盒测试**：
   ```bash
   node --test tests/unified-blackbox.mjs
   AGYRS_SHELL_BIN="./target/release/agyrs.exe" node --test tests/shell-blackbox/run.mjs
   ```
3. **热替换正在运行的固定路径 `.exe`**：
   - Windows 禁止直接覆写运行中进程映射的 `.exe`，但**允许对其重命名**；
   - 若旧 `agyrs.exe`（或独立 `agyrs-shell.exe`）正被客户端占用，先将其改名为 `*.old`，再将新的 `target\release\agyrs.exe` 拷贝到目标路径，随后重连或重启客户端生效（旧进程退出后再删除 `.old`）。
