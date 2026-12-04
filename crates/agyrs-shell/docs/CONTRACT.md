# 公开契约与架构不变量（CONTRACT）

本文件是 `agyrs-shell`（Windows 原生终端与诊断引擎 crate）的权威契约，明确公开 MCP / CLI 接口、运行时与系统不变量，以及为单插件集成所做的刻意精简边界。

---

## 1. 安全边界

- 服务运行在宿主客户端沙箱之外，拥有启动进程的全部本机用户权限，**不存在文件系统沙箱**。
- MCP 工具调用是否需要人工确认由宿主客户端自身权限机制决定；一次性 CLI（`agyrs exec --stdin-json`，亦兼容独立 `agyrs-shell exec --stdin-json`）直接由终端执行，无 MCP 客户端代为确认。
- shell 使用工作区的 `unsafe_code = "forbid"`，仅 `agyrs-win32/src/win32/` 允许 Win32 FFI 使用 `unsafe`；所有 Win32 内核句柄必须经 RAII（`OwnedHandle` / `OwnedHkey` / `ServerJob` / `CommandJob` / `ScopedAttrList<'a>`）在 `Drop` 时确定性关闭。

---

## 2. MCP 协议与 11 工具契约（由 `tests/contract_snapshot.rs` 守卫）

- **传输与双纪元协议**：stdio NDJSON / Content-Length JSON-RPC 2.0（响应沿用请求帧格式）（单帧硬上限 16 MiB），日志输出严格走 `stderr`，`stdout` 仅用于协议帧；向下兼容 2025-era `initialize`（双向 `roots/list` 查询：已校验根在客户端声明 `capabilities.roots.listChanged: true` 时缓存 `60 s`、回退及未声明时保持 `3 s`，收到 `notifications/roots/list_changed` 立即失效），同时支持 MCP `2026-07-28` 的 `server/discover`、无状态每请求 `_meta["io.modelcontextprotocol/protocolVersion"]`（未知版本返 `-32022`）、`resultType`/`cacheScope`/`ttlMs` 缓存标注与零 `roots/list`（完整保留 `AGYRS_SHELL_REQUIRE_CWD`、`--workspace` 与 `AGYRS_SHELL_DEFAULT_CWD` 语义）；支持请求并发派发、`notifications/cancelled` 取消与 `notifications/progress` 节流心跳。
- **工具清单（精确 11 个，完整 4-hint `ToolAnnotations`）**：
  - 默认预加载（`_meta["anthropic/alwaysLoad"]: true`）：`exec`、`exec_batch`、`log_read`
  - 默认按需发现：`job_start`、`job_wait`、`job_list`、`job_kill`、`doctor`、`wsl_doctor`、`port_listeners`、`file_locks`
- **按需暴露、只读模式与懒加载过滤**：启动参数支持 `--tools <csv>`、`--eager-tools <csv|none>`、`--read-only`、`--workspace <DIR>` 与 `--build-info`（由 `ToolFilter::parse` 严格校验：拒绝空值、空逗号段、未知/退役工具名、未启用工具置为 eager、交集为空及与 CLI 子命令混用）；`tools/list` 仅输出启用子集与对应 `_meta`，`tools/call` 在入口拒绝未启用工具（`-32602`）。
- **中立且出口可达的握手指引**：`INSTRUCTIONS` 仅客观陈述本服务能力，不宣称或抢占“全局默认 shell”；当 `--tools` 隐藏部分或全部诊断工具时，`instructions_for` 与 `ReachableExits` 自动将指引和运行时 `hint` 路由至始终可达的 CLI 诊断子命令。
- **Schema 纪律**：全部 11 个工具采用手写内联 JSON Schema（SSOT 位于 `src/shared/schemas.rs`），禁止 `$ref`、`$defs`、`definitions`、`anyOf`、`oneOf` 与 `outputSchema`；全部对象 Schema 声明 `additionalProperties: false`。`tests/contract_snapshot.rs` 守卫序列化 Schema 字节预算（预加载 3 工具 `MAX_EAGER_SCHEMA_BYTES = 12_000`、全部 11 工具 `MAX_ALL_TOOLS_SCHEMA_BYTES = 24_000`；超预算时仅精简冗余说明，不得削弱参数边界、枚举、`additionalProperties: false` 或互斥约束）。
- **Prompt 与只读 `resources`**：`prompts/list` / `prompts/get` 提供内嵌的 `agyrs-shell-guide`（来源 `skills/agyrs-shell/SKILL.md`，剥离 YAML frontmatter）；`resources/list`、`resources/templates/list` 与 `resources/read` 暴露内嵌 `skill://agyrs-shell/SKILL.md`（带 `size` 与 `_meta.sha256`）及受 `1 MiB` 保护的会话日志模板 `agyrs-shell://logs/{id}`。
- **错误与校验语义**：
  - 参数校验在占用并发名额前完成；可选字段允许传 JSON `null`（等价于省略），未知字段与已下线字段（`request_id`、`compact_mode`）由 `#[serde(deny_unknown_fields)]` 严格拒绝；无效参数或已退役工具（`job_output`、`request_status`）返回 MCP `-32602` 风格文本错误结果（`isError: true`，不含 `structuredContent`）。
  - 启动失败与命令非零退出返回普通 JSON 结果对象（含 `exit_code` 及可选 `error_code` / `hint`）：失败诊断放行 Windows 负值 NTSTATUS 崩溃码（仅跳过 `0` 与预检/准入哨兵 `-1`）；遇到 `0xC0000142`（`STATUS_DLL_INIT_FAILED`，`-1073741502`）或 `CreateFileMapping S-... Win32 error 5`（MSYS 共享段冲突）时提示排查残留外部 MSYS/Bash 进程、运行 `doctor` 并在核查状态后再决定是否重试；前台超时/取消强杀、后台作业超时（`JobStatus::Timeout`）及致命崩溃码（POSIX `137`/`139`/`134` 与 Windows `0xC0000005`/`0xC00000FD`/`0xC0000409`/`0xC0000142`）均附带副作用边界提示（重试前先核查现场状态）。
  - 非一次性前台命令若干净退出、无其他 `hint` 且当前会话存在运行中的后台作业，对孤立长睡眠命令（`bash`/`wsl` 独立 `sleep >= 20s` 或 `pwsh` 独立 `Start-Sleep >= 20s`）温和附带改用 `job_wait` 的提示（不阻断执行）。
  - 四个诊断工具（`doctor`、`wsl_doctor`、`port_listeners`、`file_locks`）固定返回 JSON；`doctor` 与 `wsl_doctor` 遇到工作目录解析超时时统一返回 `isError: true` 且正文为 `{"ok":false,"hint":"..."}`（不含 `error_code`）；宿主 `doctor` 强刷 Windows 注册表 `Path` 并在宿主进程 `PATH` 缺少注册表条目时在 `warnings` 中提示缺失项（最多预览 3 条并附剩余数量，同时注明子进程已自动追加、重启宿主客户端可同步进程环境）。
  - 全部 11 工具对称支持 `compact` 参数，受 `AGYRS_SHELL_COMPACT_DEFAULT` 与 `AGYRS_SHELL_STRUCTURED_CONTENT` 统一控制。

---

## 3. 执行、进程树与作业不变量

- **唯一启动入口**：全部子进程均经 `src/exec/runner.rs::launch()` 直接干净冷启（无常驻预热 shell 池，零空闲子进程内存开销）；Bash 探测惰性缓存，缺 Bash 时 MCP 仍正常握手，`exec` 返回 `BASH_NOT_FOUND`。伴随工具目录（`companion_dirs`）除标准 MSYS2 布局（`.../usr/bin/bash.exe` 并发探测 `usr/bin` 与子系统 `bin`）外，对非 MSYS2 布局（如显式配置的 Niubash/rubash 或 Cygwin `bin/bash.exe`）亦经有界目录核验纳入可执行文件所在目录（父目录为 `bin` 时额外探测同级 `usr/bin`）。
- **句柄与控制台隔离**：Windows 下使用 `CreateProcessW` + `STARTUPINFOEXW` + `PROC_THREAD_ATTRIBUTE_HANDLE_LIST`（作用域绑定 `ScopedAttrList<'a>`）仅显式继承子进程管道句柄（防泄漏 MCP stdio）；原生运行时分配隐藏独立控制台，优雅中断通过自调用 `__win32-console-break` 进程投递 `CTRL_BREAK_EVENT`，主进程永不调用 `FreeConsole`/`AttachConsole`；无需 Win32 `CTRL_BREAK_EVENT` 的 `wsl.exe` 启动器使用无控制台 `CREATE_NO_WINDOW`（`spawn_process_no_console`）。
- **四运行时语义**：
  - `bash`：统一经 `bash.exe` 执行以保证与真实 Bash 语义 100% 一致：原始文本直传 `-c`/`-lc`，超 7000 字节或含连续反斜杠时，非登录且未设 `BASH_ENV` 且 `<= 16 KiB`（`MAX_ENV_COMMAND_BYTES`）改经环境变量 `AGYRS_SHELL_COMMAND_SOURCE` + 单进程 `builtin eval` 传输（零临时文件），超 16 KiB 走临时脚本 + 单进程 `builtin eval`；`login` 或设 `BASH_ENV` 时 `<= 1 MiB` 保留 `-p` loader + `exec "$BASH"` 隔离、超 1 MiB 改用 `builtin eval`；默认 `MSYS_NO_PATHCONV=1`，原生开关提示仅告警不改写命令。
  - `pwsh`：无 `stdin` 且安全单层语法走直接 `try { ... } finally { ... }` 包装快路径；携带 `stdin` 或含脚本根声明、顶层控制流、复杂转义/引号/块注释/here-string 时回退 PowerShell 7 AST 包装；顶层 `ValueFromPipeline` 或外层管道变量触发逐行 stdin 绑定，否则保留 `[Console]::In` 原始流；`clean` 块未处理停止型错误将成功主体改为退出码 1，保留已有非零退出码与显式 `exit N`。
  - `python`：以 `-X utf8 -u` 运行源码并传 stdin。
  - `wsl`：在目标 WSL 2 发行版内通过独立 systemd user scope 托管；活跃会话优先复用每会话常驻守卫（`assets/wsl-session-guard.py`，经 `BindsTo=<session-guard>.service` 绑定宿主崩溃自清理，并经单 `wsl.exe` 暖通道复用控制命令），无会话或守卫不可用时自动回退每命令独立 guard 进程；优雅停止保留宽限期内同 scope 后代清理输出，强杀核实 Linux 后代已回收；`assets/wsl-probe.py` 仅收集标准整盘 `drvfs` 自动挂载，跳过自定义 bind / 子目录 `drvfs` 挂载（如 Docker / DevContainer）。
- **子进程环境与 `PATH` / `LANG` 语义**：
  - 启动子进程（`build_child_env`）与运行时探测（`EnvSnapshot`）时，读取 Windows 注册表 `Path`（先 `HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Environment` 后 `HKCU\Environment`，展开 `REG_EXPAND_SZ`，5 秒 TTL 缓存），将当前进程 `PATH` 缺失的目录去重后按原序**追加到末尾**（不重排已有 `PATH` 顺序），使宿主运行期间新装工具无需重启客户端即可生效。
  - 当宿主环境未设置非空 `LANG` 且未设置非空 `LC_ALL` 时，默认向子进程注入 `LANG=C.UTF-8`（尊重宿主已有非空设置），确保非登录 Bash 下中文文本统计、正则与路径报错按 UTF-8 处理。
- **并发、超时与生命周期硬上限**（SSOT 见 `src/shared/limits.rs`）：
  - 前台并发 `MAX_CONCURRENCY = 4`（严格 FIFO）；显式后台 `MAX_BACKGROUND_JOBS = 16`；活动执行总计 `MAX_ACTIVE_PROCESSES = 32`。
  - 前台预算 `FOREGROUND_MS = 45_000`；命令生命周期 `1_000`–`3_600_000` ms（默认前台 `60_000` ms，显式后台无上限）；移交后台复用同一句柄，仅清除默认超时、保留显式剩余超时。`timed_out: true` 表示生命周期超时强杀或启动前排队/探测超时；达到 `foreground_wait_ms` 移交后台（`still_running: true`）及取消/强杀失败移交时 `timed_out` 为 `false`（在 `compact: true` 下省略）。
  - `stdin` 上限 1 MiB UTF-8，写完即关闭。
  - 只有生命周期到点、显式 `job_kill` 或客户端断连/服务退出才终止整棵进程树；自然退出的直接 shell 若确认 Windows `CommandJob` 或 WSL scope 仍有存活后代，继续计入 `job_list.active_total`（Windows 历史项按需探测、WSL 历史项凭 guard 正常退出确认停止并按需刷新），并在历史淘汰后保留 `evicted_controls` 控制句柄（无后台轮询）：后代自然清空时在查询/结算入口惰性回收，仍存活者交由显式 `job_kill`、会话关闭 `close()` 或进程级 `ServerJob` 回收。

---

- 内联验证在独立单槽中使用绝对截止时间，取消和超时主动回收整棵树。需要分页时保存原始 `OutputChannel`，退出码、`timed_out` 与命令关联的唯一审计 ID 一同写入注册表。

## 4. 输出通道、编码与动态紧凑首屏预算

- 单流内存保留 `CHANNEL_MEMORY_CAP_BYTES = 512 KiB` 头部 + 环形真尾 + `SPILL_CAP_BYTES = 64 MiB` 磁盘转存（`OutputChannel` 分离 `spill`/`inner` 互斥锁防止读端阻塞于转存 I/O，64 KiB 缓冲写，会话保留转存上限 `256 MiB`，全局 GC 上限 `512 MiB`；MCP 常驻模式启动时异步触发节流孤儿转存清理，跳过当前进程活跃文件）；`OUTPUT_CAP_BYTES = 64 KiB` 作为单流 API 预览/分页与 GB18030 / Auto-GB 行首回溯对齐上限；正则过滤与 `from_end` 选行支持 1 MiB 块级行对齐 ANSI 剥离及 `TailSelectionSnapshot` 预算适配复用。
- 支持 `auto`（UTF-8 优先 + `AGYRS_SHELL_OUTPUT_ENCODING` / Windows ACP 回退）、`gb18030`、`utf-16le`，并保持跨分片 ANSI/OSC 状态机（随机分页经 2 KiB 有界回看恢复）与 GB18030 / Auto-GB 行首回溯对齐；合并流要求两流有效编码一致。
- 动态紧凑纯文本模式（`AGYRS_SHELL_COMPACT_DEFAULT=1` + `AGYRS_SHELL_STRUCTURED_CONTENT=0` + `AGYRS_SHELL_DEFAULT_PREVIEW_BYTES` 设于 `1024..=9800`，Windows 统一插件默认 `9216` / 9 KiB，历史 `4096` / 4 KiB 保持 100% 兼容，未设该变量时保持 `16384` 不激活控屏）按实际序列化 UTF-8 JSON 字节检查单条 `exec`（含前台移交）、整批 `exec_batch`、`log_read` 默认快照与 `job_list` 首屏，超屏自动留档 `log_id` 并附带 `read_hint`：单条常规头尾预览及 `log_read` 默认快照超屏时自动在内存中二分拟合缩减窗口以整体适配 `<= screen_budget` 字节首屏；`exec_batch` 超屏时按“留档 → 单项原位重拟合 → 收口已留档成功项 → 尾段预算裁剪失败项”分级收口至 `<= screen_budget` 字节；前台移交按当前有字节流分配预算（单流不被空流折半）并在极端 JSON 转义下兜底收缩；`read_hint` 起点推进到已展示连续开头之后的精确原始字节位置（不重放已展示开头、遇 `preview_overlap` 扣减重叠尾部且永不指向 EOF；若最小拟合预算仍溢出则回退 `0`）；无连续原始开头的模式（行过滤/`tail_lines`、`tail_bytes`、`omit_passing_output`）以及超屏留档的未截断短流保持从 `0`（或尾部匹配行首 `clipped_line_start`）起读；`read_hint` 的建议翻页大小（`options.tail_bytes`）对已落定合法 UTF-8 与 UTF-16LE 流基于前 4 KiB 采样实测 JSON 转义密度叠加 8% 安全余量（单流正文上限随屏宽联动：`max(screen_budget - 1024, screen_budget * 3 / 4)`，4 KiB 下为 `3072` B，9 KiB 下为 `8192` B）估算，对未落定流、单字节未对齐 UTF-16LE 或非 UTF-8 流回退保守 2 倍估算。其中 `exec_batch` 开启 `omit_passing_output: true` 时，干净成功项直接按原始流是否超出预览预算或发生截断判定 `truncated` 并跳过冗余预览渲染，短输出通过项仅留 `log_id`、省略冗余 `read_hint`（超屏留档时仍维护 `success_log_summary`）。
- 作业历史上限 32 条。

---

## 5. 本地 CLI 契约

- **MCP 启动参数与自省**：无参启动默认暴露全部 11 个工具；传入 `--tools <csv>`、`--eager-tools <csv|none>`、`--read-only` 或 `--workspace <DIR>` 按过滤配置进入 MCP stdio 模式（不可与本地 CLI 子命令混用）；`--build-info` 输出编译期来源 JSON；`schema [TOOL] [--pretty]` 同步输出单源内联 Schema。
- **一次性 CLI（`exec` / `run`）**：支持三种严格互斥模式——具名标志（`--command`/`--shell`/`--cwd`/`--tail-bytes`/`--stdout-encoding`/`--stderr-encoding` 等）、单个位置 JSON 参数或 `--stdin-json`/`-`（允许 BOM，上限 16 MiB），均支持 `--pretty` 与 `--log-dir`（经 `output::RawByteTap` 实时流式落盘完整原始字节，不受 64 MiB 转存上限截断），经与 MCP 相同的 `ExecutionService` 执行；返回子进程退出码、超时 `124`、错误 `1`、中断 `129/130/143`（Windows 下监听 Ctrl-C 即 `SIGINT` → `130`）。
- **本地诊断 CLI（`doctor` / `wsl-doctor` / `port-listeners` / `file-locks`）**：`doctor` 支持 `--cwd` / `--which` / `--which-shell` / `--check-wsl` / `--port` / `--check-excluded` / `--file-locks` / `--json`（同时传 `--port` 与 `--cwd` 时完整执行宿主体检与端口查询，仅传 `--port` 才走纯端口快路径）；同时提供与 MCP 诊断工具一一对齐的 3 个独立子命令及下划线别名——`wsl-doctor`（`wsl_doctor`）、`port-listeners <PORT>`（`port_listeners`）与 `file-locks <PATH>`（`file_locks`），共享同一本地诊断内核；诊断成功退出码 `0`、失败或校验错误退出码 `1`。
- **审计脱敏与查询（`audit` / `audit clean`）**：保留凭据变量名识别（`shared::credentials`）、PEM 私钥 / 已知 token 前缀 / JWT / Bearer / Basic 替换、高危登录与敏感 header/CLI 操作替换、quote-aware 凭据赋值与敏感标志脱敏及 URL 凭据原位脱敏（`python` 源码固定记为 `[python source omitted]`）。

---

## 6. 刻意裁剪与统一

本 Rust 原生实现面向插件化集成，**刻意不背负以下重复或历史功能**：

1. **移除外部运行依赖与常驻预热池**：无 Node.js / Bun / C# `csc.exe` 依赖，不维护常驻预热 shell 池（零空闲子进程内存开销）。
2. **移除与上层插件/验证工具重叠的功能**：移除 `options.compact_mode`（`verify`/`json`）、`request_status`/`request_id` 幂等存储、第三方四客户端配置写入（`init`/`uninstall`/`doctor --target --probe`）与内置自升级（`update`/`scripts/install.ps1`/`AGYRS_SHELL_UPDATE_*`），并卸载 `jsonc-parser` 与 `toml_edit`。
3. **移除已退役配置与审计迁移**：不做 v4 `job_output` 继承迁移，不处理 v5 `approval*`/`policy`/`AGYRS_SHELL_RISKY`，`audit` 不含 `--tier` 及 v5 历史字段。
4. **统一布尔与诊断行为**：14 个公开环境变量（`SETTING_DESCRIPTIONS`：规范名 `AGYRS_BASH` 与 13 个 `AGYRS_SHELL_*`）中的 7 个布尔开关统一使用 `parse_bool_str`（`1|true` vs `0|false`）。全部 11 工具统一支持对称 `compact`；`wsl_doctor` 目录解析超时与 `doctor` 统一返回结构化 `{ ok: false, hint }`。
