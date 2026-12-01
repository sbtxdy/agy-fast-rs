# AGENTS.md — agyrs 项目宪法（纯 AI 自治版 SDD）

> **定位**：`agyrs` 统一仓库的全局工程宪法与唯一长期记忆入口。本项目交付一套原生 Rust 双引擎 AI 编程工作台：跨平台代码引擎 `agyrs`（MCP + CLI + `verify` + `snapshot`）与 Windows 终端及系统诊断引擎 `agyrs-shell`（Git Bash / PowerShell 7 / Python / WSL 2 / 后台作业 / 端口与文件锁诊断）。
> **强制阅读顺序**：修改任意业务模块前，**必须先读**下文第 5 节对应的 `specs/<域>/<模块>.md`；改动 `crates/agyrs-shell` 时配合查阅其 crate 内技术档案 [`REPO_MAP.md`](crates/agyrs-shell/docs/REPO_MAP.md)、[`CONTRACT.md`](crates/agyrs-shell/docs/CONTRACT.md) 与 [`DESIGN_NOTES.md`](crates/agyrs-shell/docs/DESIGN_NOTES.md)。

---

## 1. 用户角色与沟通铁律（全程生效）

- **用户画像与 AI 自治权**：项目维护者为非技术用户。架构分层、库选型、目录拆分、算法与分支管理一律由 AI 按“最稳妥、最简单、优先复用现有代码、不乱加新依赖”自主拍板，**严禁抛技术术语或 `git diff` 让用户做技术决定**。
- **全程说人话**：对外汇报用日常直白语言，不堆砌源码内部名词、缩写或黑话；只有涉及 **功能取舍、数据安全风险、或真绕不过去的卡点** 时才停下来请示。
- **需要确认时只给选择题**：用大白话说明影响，给出 **2–3 个选项并标出「推荐」**，让用户只需回一个选项或“按推荐来”。
- **重大改动前 3 条白话确认**：进入大改或跨模块重构前，先向用户复述以下 3 点并获同意后再动代码：
  1. **改完能看到什么效果**（用户可感知的变化）；
  2. **明确不会动哪些已有功能**（对应 Non-Goals）；
  3. **怎么验证没改坏**（将跑哪些自动测试、实测与独立审查）。

---

## 2. 防官僚分界、SDD 四步工作流与大重构底线

### 2.1 小改直接做（不走重流程、不打扰用户）

适用范围：修改文案/错误提示、修范围明确且不改变外部接口/数据格式/跨模块行为的局部小 Bug、单 crate 内部清理优化、补齐测试或同步过期文档。

- 执行方式：先读对应 `specs/` 确认未越界 → 直接修改并跑相关测试与静态门禁 → 用一句话大白话告知结果。

### 2.2 大改 / 跨模块必须走 SDD 四步

适用范围：新增能力、调整工具参数/输出格式/字节预算、改动跨 crate 接口（`AstAnalyzer`、`WorkspaceEngine`、`TOOL_SPECS`）、变更错误/副作用/回滚语义、改动 `win32/` `unsafe` 或并发/锁/缓存/文件监听机制，或修改 Non-Goals。

1. **先改规格（Specify）**：更新对应 `specs/<域>/<模块>.md`，或多模块大改期间在 `specs/changes/<变更名>.md` 建临时增量稿，写齐 6 块内容（问题、量化指标、使用场景、验收标准、**明确不做什么 Non-Goals**、**技术约束 Constraints**）；只写“要达成什么效果（WHAT）”，不写底层伪代码。先发用户 3 条白话确认再动代码。
2. **拆任务（Plan）**：拆为可独立验证的小步骤，明确受影响文件、依赖方向与测试锚点。
3. **写代码并钉测试（Implement & Spec-Anchored）**：按规格落地实现，并将每条核心验收标准固化为真实自动化测试（单测 / 架构守卫 / 端到端黑盒测试），同步维护规格中挂载的测试锚点，严禁编造测试名或留下悬空锚点。
4. **独立质检与归档（Validate）**：真实跑通相关/全量测试、静态门禁与真实使用路径端到端实测；涉及多模块、≥10 个生产文件、`win32/` `unsafe`、安全边界、持久化或并发锁改动时，必须切换独立审查视角（优先派 `reviewer`/`verifier` 子代理，否则按“安全漏洞 / 数据丢失 / 破坏旧功能 / 违背 Non-Goals”四项独立冷审）。验收通过后**立刻**将增量稿合回基准 Spec 并删除 `specs/changes/` 临时稿。

### 2.3 大重构与文档保鲜铁律

- **唯一真源、绝不造两套账**：本仓库以根目录 `AGENTS.md` + `specs/` 为唯一契约真源，**绝不另建 `HANDOFF.md` 或保留过期流水账/历史审计归档**；否掉的方向写进对应 Spec 的 `Non-Goals`，已过时内容及时删除。
- **隔离干活、收尾合回本地主版本、不自动推远端**：大改动在独立分支分步提交验证；合并回本地 `main` 前先打可整体退回的备份 tag（如 `backup/...`），确认旧功能全正常后由 AI 正常合并回本地 `main`（绝不强推），**绝不自动推送远端仓库**，交付时给出人话版一键退回方式。
- **四严禁**：严禁作弊凑绿灯（禁跳过检查、放宽断言、加 `#[allow(clippy::...)]` 或 mock 核心逻辑假测试）；严禁套壳糊弄（旧调用迁干净、旧代码真删掉）；严禁机械拆碎与过度抽象；严禁脱离真实日常使用场景做理论边角过度防御或顺手扩范围（撞见非本次问题只记待办不顺手改）。

---

## 3. 熔断止损纪律

- **常规排错 3 次熔断**：同一根因或报错最多试修 **3 次**，每次必须基于新证据；第 **2 次**失败后停止直接改代码，先转只读根因排查（或派 `debugger`）；第 **3 次**仍未解决立即停手，用大白话说明卡点、已排除方向并给 2 个止损选项。
- **大重构 2 轮熔断**：同一处重构改动连续 **2 轮**修不好或引发未预料连锁破坏，立刻退回上一个已验证通过的存档，把卡点与已排除方向记入 `specs/changes/` 后再决策。

---

## 4. 全局工程红线（双引擎双域边界）

### 4.1 代码规范与跨平台底线
- **文件与体积规范**：源码与文档一律 UTF-8（无 BOM）+ LF 换行；`clippy::all` 配合 `-D warnings` 零警告，生产代码零 `#[allow(clippy::...)]`；本 `AGENTS.md` 及所有插件规则、技能单文件必须远低于 Antigravity 的 `24,000 B` 截断上限。
- **跨平台工作区构建**：`cargo clippy --workspace --all-targets -- -D warnings` 与 `cargo test --workspace` 必须在 Windows、Linux、macOS 上均零错误通过（`crates/agyrs-shell` 在非 Windows 下通过 `#[cfg(windows)]` 隔离依赖与模块，仅保留返回退出码 `2` 的轻量提示入口）。
- **版本号锁步**：工作区 `Cargo.toml`（`[workspace.package].version`）必须与 `plugin/plugin.json` 严格一致。

### 4.2 代码引擎红线（`crates/agyrs-{core,verify,search,outline,edits,snapshot,analyze,mcp}`）
- **星型分层与零 `unsafe`**：8 个代码引擎 crate 全部继承工作区 `unsafe_code = "forbid"`，生产代码零 `#[allow(...)]`。L0 `agyrs-core` 严禁引入 Tree-sitter，也不得硬编码工具名、Schema 或示例；`agyrs-search`、`agyrs-edits`、`agyrs-analyze` 严禁在 `[dependencies]` 中依赖 `agyrs-outline`，统一通过 `Arc<dyn agyrs_core::AstAnalyzer>` 消费 AST；L1 `agyrs-verify` 为 `agyrs-edits` 内联校验与 `agyrs verify` 共享执行与压噪层（`CI=1 NO_COLOR=1`、`8 MiB` 捕获上限）。
- **默认工作区写入边界**：`apply_edits` 默认在第 0 阶段以 `[effects: none]` 拒绝任何逃逸 `cwd` 的写/改名/删及 `verify.cwd`（含 `../`、越界绝对路径、符号链接逃逸）；跨工作区写入仅允许 `AGYRS_ALLOW_OUTSIDE_CWD=1` 显式放行。
- **提交后内联校验语义（不可变更）**：`apply_edits` 原子落盘成功且 `rollbackOnVerifyFail == false` 时，即使内联 `verify` 失败，必须返回 `is_error == false` 与 `[effects: applied — ...]`；仅当 `rollbackOnVerifyFail == true` 时回滚并返回 `is_error == true`。
- **响应预算与立即退出**：所有输出严格 `<= inline_max_bytes`（默认 `9,800 B`，合法 UTF-8 边界截断）；`crates/agyrs-mcp/src/main.rs` 退出前必须刷新 stdio 并调用 `std::process::exit(...)`。
- **Windows 句柄安全与四处防漂移**：`WorkspaceEngine` 在 `std::env::temp_dir()` 下自动跳过目录监听改用 stat-diff；`gix_odb::Store` 读完即释放防 mmap 锁；`apply_edits` 在 `COMMIT_MUTEX` + 256 槽锁下提交、失败零残留；参数与上限改动必须同步更新 `tools.rs`、`cli/*.rs`、`cli/help.rs` 与 `contract_tests.rs`。

### 4.3 Windows 终端与诊断引擎红线（`crates/agyrs-shell`）
- **7 层严格单向无环 DAG 与 `unsafe` 隔离**：由 `crates/agyrs-shell/tests/architecture.rs` 强守卫——`shared(T0) ← win32(T1) ← env/output/audit(T2) ← exec(T3) ← jobs/diag(T4) ← session(T5) ← mcp/cli(T6) ← main`；全局 `#![deny(unsafe_code)]`，仅 `src/win32/` 允许 `unsafe` 且所有 Win32 句柄须 RAII 封装、`PROC_THREAD_ATTRIBUTE_HANDLE_LIST` 经 `ScopedAttrList<'a>` 守护；生产 `.rs` 文件 `mod tests` 前上限 `700` 行；`crates/agyrs-shell/docs/REPO_MAP.md` 与生产 `src/**/*.rs` 精确 1:1 映射。
- **零常驻池、进程隔离与脱敏审计**：命令一律干净冷启（不维护预热 shell 池）；本工具以当前 Windows 用户权限运行、无文件系统沙箱；审计与诊断命令行须经 `audit::redaction` 脱敏，所有异步审计必须经 `audit::spawn_audit_append` 先登记刷盘屏障再 spawn；`ServerJob` 存进程全局 `OUTER_SERVER_JOB`；主进程严禁 `FreeConsole`/`AttachConsole`（优雅中断走 `__win32-console-break`）；关闭移交竞态由单锁 `TrackedHandles` 保护。
- **11 工具手写内联 Schema 与预算**：零 `$ref`/`$defs`/`anyOf`/`oneOf`/`outputSchema`，强制 `additionalProperties: false` 且守住 `8,500 B / 16,500 B` 预算；支持 `--tools`/`--eager-tools` 过滤并在 `tools/call` 拦截隐藏工具；全部 13 个 `AGYRS_SHELL_*` 设置对称解析，严禁在 `#[serde(flatten)]` 上叠加 `#[serde(deny_unknown_fields)]`。

---

## 5. 模块规格导航表（改任何模块前必读对应 Spec）

### 代码引擎（`agyrs`）

| 功能模块 | 基准规格（改前必读） | 负责目录 |
| :--- | :--- | :--- |
| 工作区实时引擎与 L0 底座 | [`specs/code/workspace-engine.md`](specs/code/workspace-engine.md) | `crates/agyrs-core/src/` |
| 并行搜索（`batch_search` / `search`） | [`specs/code/batch-search.md`](specs/code/batch-search.md) | `crates/agyrs-search/src/` |
| 代码结构大纲与 AST 引擎（`quick_outline`） | [`specs/code/quick-outline.md`](specs/code/quick-outline.md) | `crates/agyrs-outline/src/` |
| 批量原子改文件（`apply_edits` / `apply`） | [`specs/code/apply-edits.md`](specs/code/apply-edits.md) | `crates/agyrs-edits/src/` |
| 改动影响与静态依赖图（`diff_impact` / `dep_graph`） | [`specs/code/analyze.md`](specs/code/analyze.md) | `crates/agyrs-analyze/src/` |
| 双壳入口、校验与启动快照（MCP / CLI / `verify` / `snapshot`） | [`specs/code/mcp-cli-verify.md`](specs/code/mcp-cli-verify.md) | `crates/agyrs-mcp/src/`、`crates/agyrs-verify/src/`、`crates/agyrs-snapshot/src/` |

### Windows 终端与诊断引擎（`agyrs-shell`）

| 功能模块 | 基准规格（改前必读） | 负责目录 |
| :--- | :--- | :--- |
| 命令执行与环境适配（Bash/Pwsh/Python/WSL） | [`specs/shell/command-execution.md`](specs/shell/command-execution.md) | `crates/agyrs-shell/src/{exec,env}/`、`crates/agyrs-shell/assets/wsl-*.py` |
| 并发排队、批处理与后台作业 | [`specs/shell/session-and-jobs.md`](specs/shell/session-and-jobs.md) | `crates/agyrs-shell/src/{session,jobs}/` |
| 流式解码、转存分页与 4 KiB 首屏 | [`specs/shell/output-and-logging.md`](specs/shell/output-and-logging.md) | `crates/agyrs-shell/src/output/`、`crates/agyrs-shell/src/shared/{present,preview}.rs` |
| 本机体检与端口/文件锁诊断 | [`specs/shell/diagnostics.md`](specs/shell/diagnostics.md) | `crates/agyrs-shell/src/diag/` |
| 11 工具 MCP 接口与终端 CLI | [`specs/shell/mcp-and-cli.md`](specs/shell/mcp-and-cli.md) | `crates/agyrs-shell/src/{mcp,cli,main.rs}`、`skills/agyrs-shell/SKILL.md` |
| 脱敏审计、Win32 安全隔离与全局 SSOT | [`specs/shell/security-and-audit.md`](specs/shell/security-and-audit.md) | `crates/agyrs-shell/src/{audit,win32,shared,lib.rs}` |

### 统一打包与增量变更

| 模块 / 目录 | 规格说明 | 负责目录 |
| :--- | :--- | :--- |
| 插件打包、模板规则与本机同步 | [`specs/plugin-packaging.md`](specs/plugin-packaging.md) | `plugin/`、`scripts/`、`skills/`、`.github/workflows/` |
| 多模块临时增量规格（日常为空） | [`specs/changes/README.md`](specs/changes/README.md) | `specs/changes/` |

---

## 6. 标准构建、全量验证与本机同步命令

```bash
# 1. 静态门禁（全仓 9 个 crate 零警告）
cargo clippy --workspace --all-targets -- -D warnings

# 2. 架构、契约守卫与全量单元/集成测试
cargo test -p agyrs-shell --test architecture --test contract_snapshot
cargo test --workspace

# 3. Release 构建（Windows 同时产出 agyrs.exe + agyrs-shell.exe；Unix 产出 agyrs）
cargo build --release

# 4. 端到端黑盒实测
node tests/run-blackbox-stress.mjs
# Windows 额外执行终端引擎 15 项端到端黑盒实测（无 WSL 宿主可设 AGYRS_SHELL_SKIP_WSL_TESTS=1）
AGYRS_SHELL_BIN="./target/release/agyrs-shell.exe" node --test tests/shell-blackbox/run.mjs
```

> 已知并发抖动纪律：`agyrs-shell` 的 `session::service::tests::real_git_bash_one_shot_kills_at_timeout_without_handoff` 在高并发冷启 MSYS2 时偶发超时，严禁放宽断言，定向单跑复核即可。

本机 Antigravity 插件同步（校验版本一致、编译 Release、安全热替换运行中二进制、同步规则与技能并跑冒烟检查）：

```powershell
# Windows（默认同时安装 agyrs.exe + agyrs-shell.exe；加 -SkipShell 可安装纯代码版）
pwsh -File scripts/sync-plugin.ps1
```

```bash
# macOS / Linux
bash scripts/install-plugin.sh
```
