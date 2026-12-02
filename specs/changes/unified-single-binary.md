# 增量规格：双引擎融合为单二进制 `agyrs.exe`

> 状态：实施中（用户已确认 Windows 插件发布范围与工具列表预算）。合入完成后，本文件内容按模块拆回 `specs/code/*` 与 `specs/shell/*`，并删除本文件。
> 范围：Windows 插件交付、单 MCP 服务、共享执行器与作业/日志体系。
> 实施分支：`feat/unified-single-binary`；合并回 `main` 前按 `AGENTS.md` 打 `backup/` tag。

## 1. 解决什么问题（Problem）

当前插件在宿主里注册两个 MCP 服务（`mcpServers.code` 与 `mcpServers.shell`），两条链路各自维护执行器、路径解析、协议栈和工具表，导致五个具体问题：

- **执行链路套娃**：`exec` 里要再包一层 `agyrs verify` 才能压噪，外层超时必须大于内层，两层超时互相打架；`apply_edits` 的内联 `verify` 又走 `agyrs-core` 的第三套执行器。
- **日志割裂**：shell 的 `JobRegistry` 已能把结束的前台命令留存为可续读的 `log_id`，但 `apply_edits(verify)` 截断后无法续读，AI 只能重跑构建。
- **权限洞**：`--tools` 隐藏 `exec` 之后，`apply_edits` 的 `verify.command` 仍能执行任意命令；现有 `--read-only` 只能整块隐藏写工具，表达不了“可改代码、不可跑命令”。
- **重复实现**：Windows 进程创建、Git Bash 探测、PATH 刷新在 `agyrs-core/src/process.rs` 与 `agyrs-shell/src/win32/` 各有一套；路径解析在 `agyrs-core/src/paths.rs` 与 `agyrs-shell/src/shared/win_path.rs` 各有一套。
- **故障归因断裂**：`apply_edits` 遇到 Windows 文件锁只能提示用户去跑 CLI，无法在进程内给出占用进程与对应后台作业。

## 2. 可量化达标标准（Success Metrics）

- **单服务单二进制**：插件只注册一个 `mcpServers.agyrs`，只交付一个 `bin/agyrs.exe`；`--version`、`schema`、`session-start`、`__win32-console-break` 四个快路径不经过多线程运行时初始化。
- **默认工具面**：默认暴露 12 个工具（代码 5 + shell 7），可启用 16 个（代码 5 + shell 11）；eager 3 个（`batch_search`、`apply_edits`、`exec`）。保留完整工具定义与性能，记录默认首屏 `tools/list` 字节数；融合完成后再决定是否调低预算。
- **验证只跑一次**：端到端场景中，一次 `apply_edits` 带失败 `verify` 的构建在审计日志里只有一次 spawn；截断后 `log_read` 能读到完整 8 MiB 捕获内容。
- **行为不变**：`rollbackOnVerifyFail == false` 时校验失败仍返回 `is_error == false` 与 `[effects: applied — edits committed; do NOT re-apply, fix forward]`；`true` 时完整回滚并返回 `is_error == true`。
- **启动开销**：`agyrs --version` p50 < 20 ms；`session-start` p50 < 50 ms；均在融合产物上实测。
- **零孤儿**：服务断开或退出后 2 秒内所有 Job Object 成员进程被回收；`job_list` 不再有 running 记录。
- **无新增 unsafe**：全仓 `unsafe` 只出现在 `agyrs-win32`，由 `tests/architecture.rs` 白名单断言。

## 3. 使用场景（User Stories）

- 在 Antigravity 里改一个跨文件重构，内联 `verify` 构建失败且首屏被截断；AI 直接用返回的 `log_id` 调 `log_read` 看到完整报错，不需要重跑构建，也不需要再套一层 `agyrs verify`。
- 团队只想开放“读 + 改”，不想让 AI 跑任意命令；启用 `--profile code` 或在 `--tools` 中去掉执行族工具后，任何带 `verify` 的 `apply_edits` 在写盘前被拒绝并返回 `[effects: none]`。
- `apply_edits` 撞上 Windows 文件锁并重试耗尽；错误里直接给出占用进程名、PID，若该进程属于本会话 `job_start` 拉起的服务，再补上 `job_id`。
- 后台跑着长任务时改文件；内联 `verify` 不被后台作业排队的等待吃满超时预算。
- 从旧版插件升级；安装脚本把 `code` + `shell` 两个条目迁移成一个 `agyrs` 条目，保留用户自定义的 Bash 路径与工具过滤。

## 4. 验收标准（Acceptance Criteria）

每条都必须有对应的自动化测试或可复现的黑盒脚本；标注“黑盒”的进入 `tests/run-blackbox-stress.mjs` 或 L3 的 `-WithE2e`。

1. **单服务形态**：安装后 `mcp_config.json` 只有一个 `agyrs` 条目，`command` 指向 `bin/agyrs.exe`，无 `shell` 残留；`verify-install.mjs` 断言通过。
2. **默认工具面**：不传 `--tools` 时 `tools/list` 恰好 12 个工具、3 个 eager；传 `--tools` 时子集生效；隐藏全部执行族工具时 `tools/list` 不含 `exec`/`exec_batch`/`job_start`。
3. **权限门（黑盒）**：隐藏执行族工具后，`apply_edits` 带 `verify` 返回 `[effects: none]`，磁盘零改动；同样请求走 CLI `agyrs apply --verify` 与 IPC 转发时也被拒绝；`dryRun: true` 不触发该拒绝。
4. **验证日志续读（黑盒）**：构造 >8 MiB 失败构建日志，`apply_edits(verify)` 首屏截断并返回 `log_id`；`log_read` 读到完整根因与退出码；审计只有一次 spawn。
5. **回滚两种开关**：`rollbackOnVerifyFail=true` 失败后文件恢复、`is_error=true`、`[effects: none]`；`false` 时文件保留、`is_error=false`、`[effects: applied]`。
6. **超时与取消（黑盒）**：`verify` 超时或取消后，进程树 2 秒内消失；回滚语义按开关执行；输出标记 `timed_out`。
7. **优先通道**：先启动一个长后台作业，再触发内联 `verify`；`verify` 的实际启动延迟不随后台队列增长，截止时间从请求进入开始计算。
8. **文件锁归因**：构造共享锁冲突，重试耗尽后错误包含占用进程名与 PID；若占用者属于本会话作业，包含 `job_id`；普通权限拒绝保留原始错误。
9. **协议兼容**：同一服务同时接受 NDJSON 与 `Content-Length` 帧，响应沿用请求的帧格式；`2026-07-28` 与四个历史版本握手正常；`resources/list` 仍暴露 `agyrs://snapshot`、会话日志与 `SKILL.md`。
10. **崩溃域**：单个工具触发 panic 时服务存活，后续工具调用正常；长作业在服务断开后被回收，`job_list` 为空。
11. **watcher 一致性**：空闲释放后，监听期间修改的文件在下一次 `batch_search`/`quick_outline` 可见，无陈旧缓存。
12. **跨平台**：代码引擎 8 个 crate 在 Linux/macOS 继续零警告编译；`agyrs-shell`、`agyrs-win32`、`agyrs-app` 在非 Windows 上只编译空壳并以退出码 2 结束。
13. **启动与体积（实测）**：12 工具首屏字节、`agyrs.exe` 体积、`--version`/`session-start` p50 三项写入验收记录；体积不高于融合前两产物之和。

## 5. 明确不做什么（Non-Goals）

- 不改变 `apply_edits` 事务、CAS、语法门禁与锁顺序的任何语义；本变更只替换其执行与日志来源。
- 不改变 `exec`/`job_*`/`log_read` 的现有参数、输出格式与分页语义。
- 不为 `agyrs-shell` 增加 Linux/macOS 实现；shell 能力继续 Windows-only。
- 不做“按命令文本推断会改哪些目录”的 watcher 提前释放；目录移动的强制释放留到后续独立变更。
- 不引入沙箱或权限降低机制；权限门是功能开关，不是对抗恶意调用方的安全边界。
- 不删除 `--profile code|shell` 回退模式；它作为定位故障与宿主兼容的长期开关保留。
- 不改变已发布的协议版本列表与 `roots/list` TTL 默认值。

## 6. 技术约束（Constraints）

- **unsafe 单点**：根 `Cargo.toml` 的 `unsafe_code = "forbid"` 不能在下游放宽。`agyrs-win32` 禁止 `lints.workspace = true`，须单独声明 `unsafe_code = "deny"`，仅在 FFI 模块上 `allow`；`tests/architecture.rs` 改为全仓扫描 `unsafe` 并白名单到该 crate。
- **依赖方向**：`agyrs-win32` ← `agyrs-shell` ← `agyrs-app`；`agyrs-core` 不依赖 `agyrs-win32`，保留 `exec_binary_async` 供固定内部命令（git、snapshot）使用；`agyrs-edits` 不依赖 `agyrs-shell`，只依赖注入的 `VerifyRunner` trait；`agyrs-verify` 只做压噪，不拥有执行器。
- **单一工具真相源**：统一注册表由 `agyrs-app` 维护，代码工具与 shell 工具各提供 `ToolSpec`，`tools/list`、`--tools`、`--eager-tools`、CLI 映射、schema 预算检查全部从该表派生。
- **文件与规范**：UTF-8 无 BOM + LF；`AGENTS.md` ≤150 行；各 crate `README.md` ≤40 行；`Cargo.toml` 与 `plugin/plugin.json` 版本锁步；生产文件 ≤1000 行（`agyrs-shell` 仍由架构测试锁 ≤700 行，新增 crate 沿用该红线）。
- **Rust 红线**：生产代码零 `#[allow(clippy::...)]`、零裸 `.unwrap()`、零 `pub use *`、禁止垃圾桶命名。
- **校验分级**：每步 L1；每阶段 L2；合回 `main` 前 L3 + `-WithE2e`，并跑独立审查。
- **不许夹带**：不新建 `HANDOFF.md`/`TODO.md`/`NOTES.md`；变更完成后规格合回基准并删除本文件。
- **两项独立决定**（不在本变更内默认执行）：只发布 Windows 插件包；代码引擎是否停止 Linux/macOS 支持。建议前者执行、后者不执行，因为 `AGENTS.md` 的跨平台红线要求三平台零警告编译。

---

# 实施计划（Plan）

## 阶段 0：规格与决策（只写文档，不改代码）

1. 本文件评审通过，确认第 6 节两项独立决定。
2. 在 `specs/code/mcp-cli-verify.md`、`specs/code/apply-edits.md`、`specs/shell/mcp-and-cli.md`、`specs/shell/session-and-jobs.md`、`specs/plugin-packaging.md` 中登记将要修改的条款编号，避免实施时改到未评审的行为。
3. 产出一张“旧工具名 → 新工具名”映射表（只改服务前缀，工具名不变），供阶段 3 重写 rules/skills 使用。
4. 记录融合前的三项基线：两个二进制的体积、两个服务各自的 `tools/list` 字节数、`--version`/`session-start` p50。

阶段门：规格评审通过；基线数据落盘到验收记录。

## 阶段 1：底座（保留双入口，可独立回滚）

### 1.1 抽 `agyrs-win32`

- 新建 `crates/agyrs-win32`，把 `crates/agyrs-shell/src/win32/` 下 10 个模块整体迁入，公开 API 保持同名同签名；`agyrs-shell` 以 `pub(crate) use agyrs_win32 as win32` 或等价方式减小 diff。
- 该 crate 单独声明 lint（`deny`，FFI 模块 `allow`），不继承工作区 lints。
- 重写 `crates/agyrs-shell/tests/architecture.rs`：层级断言改为 `win32 → shell` 的依赖方向；unsafe 白名单只允许 `agyrs-win32`；保留 ≤700 行文件上限。
- 更新 `AGENTS.md` 第 4 节导航表与 crate 计数，新增 `crates/agyrs-win32/README.md`（≤40 行）。
- `agyrs-core` 不新增依赖；`core/src/process.rs` 暂不动，阶段 2 再决定去留。

验收：`agyrs-shell` 全测通过；`agyrs-win32` 单测通过；全仓零警告；原有 `--tools`/`console-break`/诊断行为不变。

### 1.2 统一执行器（runtime 侧）

- 在 `agyrs-shell` 的 `ExecutionService` 上增加内联验证执行入口：接受命令、cwd、超时、捕获上限，复用同一 Job Object、流式解码、审计、spill 与 `JobRegistry::register_log`。
- 新增独立优先通道（独立信号量，容量 1–2），内联验证不排入后台作业队列；截止时间从请求进入开始计算，覆盖排队、执行、清理三段。
- 超时/取消路径：先终止进程树，再返回结构化结果（`timed_out`、`killed_by`、`exit_code`、`log_id`）。
- 留存配额沿用 `RegistryLimits`（`max_retained_jobs`、`max_retained_spill_bytes`）；被淘汰的 `log_id` 在 `log_read` 时返回显式“已淘汰/字节范围”错误，不返回空内容。

### 1.3 注入式 `VerifyRunner`

- 在 `agyrs-edits` 定义 `VerifyRunner` trait：输入命令、cwd、超时、渲染预算；输出退出状态、压噪后载荷、`log_id`、`timed_out`。
- `InlineVerifyContext` 改为持有 `&dyn VerifyRunner`；未注入时回退到现有 `agyrs-verify` 本地实现（保证 CLI 与单测不受影响）。
- `agyrs-verify` 保留 `execute_verify_shell` 作为默认实现与跨平台回退，不新增对 shell 的依赖。
- `agyrs-mcp` 在 Windows 下用 shell 的 `ExecutionService` 实现 runner 并注入；非 Windows 保持旧实现。`agyrs-mcp` 对 `agyrs-shell` 的依赖必须 `cfg(windows)` 门控。

### 1.4 `log_id` 契约

- 仅当 `log_read` 在当前工具面启用，且（输出被渲染预算截断或 `timed_out`）时，`apply_edits` 返回 `log_id`。
- 未启用 `log_read` 时不返回该字段，输出与当前行为逐字节一致。
- 规格同步更新 `specs/code/apply-edits.md` 第 4 节与内联 verify 条款，新增挂钩测试名。

阶段门：L2 全绿；新旧 runner 对同一 fixture 命令的退出码与压噪输出一致（差分测试）；回滚两种开关行为不变；`agyrs.exe` 在非 Windows 仍可编译（runner 走回退）。

## 阶段 2：单进程单服务（协议与工具面融合）

### 2.1 协议合并

- 以 `agyrs-shell/src/mcp/protocol` 为基座（NDJSON、`2026-07-28`、`notifications/cancelled`、`notifications/progress`、`prompts/get`），合入代码引擎的：`Content-Length` 双帧、每请求 panic 隔离、调用超时熔断、`agyrs://snapshot` 资源。
- 一个 `McpSession` 持有统一 `WorkspaceEngine`、`JobRegistry`、`ExecutionService`、diagnostics 与工具注册表；`roots/list` 只保留一份缓存，`--workspace` 静态覆盖优先。
- 响应帧格式跟随请求；历史版本握手与错误码保持现状。

### 2.2 统一工具注册表

- `agyrs-app` 维护一张合并表：代码 5 条来自代码引擎现有的工具表（`crates/agyrs-mcp/src/tools.rs`），shell 11 条来自 shell 侧工具名常量（`crates/agyrs-shell/src/shared/tools.rs`）；每条声明 name、schema、eager、profile 归属、read_only、dispatch。
- `--profile all|code|shell` 与 `--tools`/`--eager-tools` 作用于同一张表；`all` 默认 12 个工具（shell 诊断 4 个需显式 `--tools` 开启）。
- 在测试期校验默认列表的名称、参数与 eager 属性并测量字节数，融合后的新字节上限留待实测后决定。

### 2.3 权限门

- 判定条件：当前工具面不含 `exec`、`exec_batch`、`job_start` 中任意一个时，视为“不可执行命令”。
- 在该模式下，`apply_edits` 的 phase-0 参数校验拒绝 `verify`（字符串或对象）、`verifyCwd`，返回 `[effects: none]` 与可操作提示；`dryRun: true` 不拒绝。
- 同一判定在 MCP dispatch、CLI `agyrs apply --verify*`、IPC 转发入口各执行一次；IPC 服务端二次校验，防止旧客户端绕过。
- `--read-only` 继续隐藏所有写工具，语义不变。

### 2.4 文件锁归因

- `apply_edits` 的 Windows 共享锁/权限冲突在短暂重试耗尽后，调用 `agyrs_win32::win32::file_locks::query_file_locks` 查询占用者（仅对已存在路径）。
- 命中 PID 时用 `JobRegistry` 的 `contains_pid` 核对是否属于本会话作业，是则补 `job_id`；查询失败或路径不存在时保留原始错误，不掩盖。
- 归因结果进入错误文本与结构化字段，不改变 `[effects: ...]` 判定。

### 2.5 watcher 空闲释放

- 为 `WorkspaceEngine` 的仓库句柄增加空闲计时：超过可配置阈值（默认 10 分钟）且无在飞搜索时释放 OS watcher，并置脏标记。
- 释放期间的变化由下一次访问触发增量全量同步；验收用例覆盖“空闲期间写文件 → 下次搜索可见”。
- 不实现目录移动前的强制释放（Non-Goal）。

### 2.6 崩溃域与停机

- 每个工具 dispatch 包裹 panic 捕获；`release` profile 保持 `panic = "unwind"`。
- 日志缓冲、spill、schema 均沿用现有上限；新增合并后的总内存预算断言。
- stdio EOF、断连、信号：先 `McpSession::close` 停止作业与诊断，再退出；Job Object `KILL_ON_JOB_CLOSE` 兜底。

阶段门：L3 + `-WithE2e`；第 4 节 1–11 条验收全过；`--profile code|shell` 回退模式可用；旧的双服务配置仍能被这一版二进制以两个 profile 启动。

## 阶段 3：插件、迁移与发布

### 3.1 安装与迁移

- `scripts/sync-plugin.ps1` 改写 `mcp_config.json`：删除旧 `code`/`shell` 两个条目，写入单个 `agyrs`；从旧 `shell` 条目继承用户自定义的 Bash 路径与工具过滤。
- 环境变量收敛：`AGYRS_BASH` 为规范名，接受 `AGYRS_SHELL_BASH` 作为一版弃用别名；`AGYRS_SHELL_*` 其余变量保留原名，避免破坏用户配置。
- `scripts/verify-install.mjs` 增加断言：恰好一个 server、命令路径存在、`--version` 与 `plugin.json` 一致、无 `shell` 键、rules 中不再出现旧前缀。

### 3.2 规则与技能

- `plugin/rules/AGENTS.windows.md`、`skills/agyrs-*` 全量替换工具前缀为 `agyrs_*`；CLI 命令名保持不变。
- 文案去掉“在 shell 里再包一层 `agyrs verify`”的主路径，改为 `exec` 的 `compact_verify` 或直接 `apply_edits(verify)`；保留 `agyrs verify` 作为独立 CLI 用法。
- 旧前缀在服务端保留一版别名映射（仅名称转发，不改行为），下一版删除。

### 3.3 实测与发布

- 用融合产物重测：12 工具首屏字节、exe 体积、`--version`/`session-start` p50、`session-start` 的 Git 查询路径。
- 只发布 Windows 包；`install-plugin.sh`、`AGENTS.unix.md` 的去留按阶段 0 的决定单独提交，不与本变更混在一个 PR。
- 发布前跑一次“旧配置升级”演练：在已安装旧插件的环境执行同步脚本，确认单条目、Bash 路径保留、工具可调。

阶段门：安装演练通过；L3 全绿；独立审查无阻断项；规格合回并删除本文件；打 `backup/` tag 后合并 `main`，不自动推送远端。

---

# 给实施者的边界

- 每个阶段单独提交、单独跑门禁；阶段 1 不碰协议，阶段 2 不改插件配置，阶段 3 不改执行语义。
- 不允许为了“先跑通”临时放宽 lint、增加 `unwrap`、或在 `agyrs-edits` 里直接 `use agyrs_shell`；依赖方向是硬约束。
- 任何需要改变第 5 节 Non-Goals 的想法，先回到阶段 0 改规格，不在实现里顺手扩范围。
- 遇到 `unsafe_code = "forbid"` 编译失败时，正确做法是给 `agyrs-win32` 单独 lint 表，不是把根配置改成 `deny`。
- 所有新增测试名登记到对应模块规格的挂钩测试列表；没有测试锚点的条款视为未完成。
