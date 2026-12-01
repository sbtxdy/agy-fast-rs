# agy-fast-rs — 项目架构宪法与 SDD 协作规范

> 定位：本仓库全局工程约束（星型架构红线、数据与平台安全不变量、规格驱动开发流程与模块导航）。
> 各模块的行为契约（量化指标、验收标准、Non-Goals 与测试锚点）均在 [`specs/`](specs/) 目录下维护。**修改任何模块契约前，须先阅读对应 `specs/<模块>.md`。**

## 1. 全局红线（不可突破的工程底线）

### 架构与目录边界
- **星型分层（L0 `agy-core` 零污染）**：`crates/agy-core` 严禁引入任何 Tree-sitter 依赖，也严禁硬编码上层工具名、Schema 或示例（`EXAMPLE_*` 归各功能 crate，工具目标提取器归 `crates/agy-mcp/src/tools.rs` 的 `TOOL_SPECS`）。
- **C 语法库隔离**：`agy-search`、`agy-edits`、`agy-analyze` 严禁在 `[dependencies]` 中依赖 `agy-outline`，必须统一通过 `Arc<dyn agy_core::AstAnalyzer>` 调用 AST 能力（仅 `[dev-dependencies]` 与 `agy-mcp` 可链接 `agy-outline`）。
- **统一校验层（L1 `agy-verify`）**：`agy-edits` 的内联自检与 `agy-mcp` 的 `agy-fast verify` 共享 `agy-verify` 的执行器与日志压缩器（`CI=1 NO_COLOR=1`、`8 MiB` 捕获上限）。
- **代码安全与文件规范**：全仓启用 `unsafe_code = "forbid"`，生产代码零 `#[allow(...)]`，`clippy::all` 配合 `-D warnings` 零警告；源码与文档一律 UTF-8（无 BOM）+ LF 换行；单文件保持约 800 行可读性纪律（不对高内聚模块机械拆碎）；仓库内规则文件（含本 `AGENTS.md`）必须远低于 Antigravity 的 `24,000 B` 截断上限。

### 数据安全、平台兼容与行为不变量
- **默认工作区写入边界**：`apply_edits` 默认禁止写入、重命名或删除工作区 `cwd` 之外的路径（含 `../`、越界绝对路径和符号链接逃逸），越界须在第 0 阶段以 `[effects: none]` 拒绝；跨工作区写入仅允许通过环境变量 `AGY_FAST_ALLOW_OUTSIDE_CWD=1` 显式放行。
- **提交后内联校验语义（不可变更）**：`apply_edits` 原子落盘成功且 `rollbackOnVerifyFail == false` 时，即使内联 `verify` 失败，也必须返回 `ToolOutput.is_error == false` 并带 `[effects: applied — ...]`；仅当 `rollbackOnVerifyFail == true` 时才执行回滚并返回 `is_error == true`。
- **响应字节硬上限**：所有工具返回内容必须严格 `<= inline_max_bytes`（默认 `9,800 B`），并在合法 UTF-8 字符边界截断（`agy_core::budget`）。
- **立即退出防挂死**：`crates/agy-mcp/src/main.rs` 退出前必须刷新 stdio 并调用 `std::process::exit(...)`，防止宿主未关闭的 stdin 或孤儿校验子进程阻塞运行时销毁。
- **Windows 句柄与文件锁安全**：`WorkspaceEngine` 必须在 `std::env::temp_dir()` 下跳过系统目录监听（改用 stat-diff，防止测试清理触发 `EBUSY`）；`gix_odb::Store` 读完 Git 对象后必须立即释放（防止 Windows packfile mmap 锁死）；`apply_edits` 在 `COMMIT_MUTEX` + 256 槽文件锁下提交，失败零临时/备份文件残留。
- **强类型请求、四处防漂移与版本锁步**：各功能 crate 须暴露强类型 `*Request` + `run_*_request(...)` 与 `parse_*_from_json(...)`（保留宿主参数序列化损坏诊断）；任何参数或上限改动必须同步更新 `tools.rs`、`cli/*.rs`、`cli/help.rs` 与 `contract_tests.rs`（含 MCP Schema 字节预算）；`Cargo.toml` 版本号必须与 `plugin/plugin.json` 严格一致（当前 `0.4.1`）。

## 2. 规格驱动开发（SDD）分级流程

按改动影响面选择对应流程：

- **直接改动（局部与非契约变更）**：修改错误提示或文档文案、修复边界清晰且不影响既有契约的局部 Bug、单 crate 内部性能优化或清理、补充测试 → 直接实现并运行相关测试与静态门禁。
- **规格先行（Spec-First，契约与跨模块变更必走）**：新增能力、调整工具参数/输出格式/字节预算、改动跨 crate 接口（`AstAnalyzer`、`WorkspaceEngine`、`TOOL_SPECS`）、变更错误/副作用/回滚语义、调整并发/缓存/文件锁机制，或修改 Non-Goals → 按四步推进：
  1. **先改规格（Specify）**：更新对应 `specs/<模块>.md`（或建临时增量稿 `specs/changes/<主题>.md`），写齐 6 块内容（问题、量化指标、场景、验收标准、**Non-Goals**、**Constraints**）；只描述预期行为（WHAT），不写底层伪代码，确保更换底层实现时规格依然成立。
  2. **拆解计划（Plan）**：拆为可独立验证的小步骤，明确受影响文件清单与测试锚点。
  3. **实现与测试锚定（Implement & Spec-Anchored）**：按规格落地实现，并将每条核心验收标准固化为单元测试或 `S1–S11` 黑盒测试，防止回归。
  4. **独立校验与归档（Validate）**：真实跑通相关/全量测试与静态门禁；涉及多模块、≥10 个生产文件或高风险改动（安全/持久化/并发锁/缓存/文件监听）时执行独立代码审查（聚焦安全边界、数据一致性、向后兼容与 Non-Goals）。验收通过后立即将增量规格合回 `specs/<模块>.md` 并删除临时稿，避免规格腐烂。

## 3. 排障熔断纪律

- 同一根因或同类报错累计试修不超过 **3 次**，每次必须基于新证据定位，禁止无依据盲猜微调。
- 连续 2 次失败后停止直接改代码，先转只读根因诊断并构造最小复现。
- 第 3 次仍未解决时暂停修改，整理已排除假设、完整报错、最小复现命令及备选方案后再决策。

## 4. 模块规格导航表（改任何模块前先读对应 Spec）

| 功能模块 | 基准规格（先读再改） | 负责的代码与文件目录 |
| :--- | :--- | :--- |
| 底层工作区引擎与通用底座 | [`specs/workspace-engine.md`](specs/workspace-engine.md) | `crates/agy-core/src/workspace/`, `crates/agy-core/src/{args,budget,encoding,git,lang,lex,lib,limits,paths,process,rayon_bridge,toml}.rs` |
| 并行搜索（`batch_search` / `search`） | [`specs/batch-search.md`](specs/batch-search.md) | `crates/agy-search/src/{parse,scan,ast,render}/` |
| 代码结构大纲与 AST 引擎（`quick_outline`） | [`specs/quick-outline.md`](specs/quick-outline.md) | `crates/agy-outline/src/{ts,lightweight,render}/`, `crates/agy-outline/src/{lang,tool}.rs` |
| 批量原子改文件（`apply_edits` / `apply`） | [`specs/apply-edits.md`](specs/apply-edits.md) | `crates/agy-edits/src/{parse,plan,commit,render}/`, `crates/agy-edits/src/types.rs` |
| 改动影响与静态依赖图（`diff_impact` / `dep_graph`） | [`specs/analyze.md`](specs/analyze.md) | `crates/agy-analyze/src/{diff_impact,dep_graph}/`, `crates/agy-analyze/src/common.rs` |
| 双壳入口、校验与启动快照（MCP / CLI / verify / snapshot） | [`specs/cli-and-mcp.md`](specs/cli-and-mcp.md) | `crates/agy-mcp/src/`, `crates/agy-verify/src/`, `crates/agy-snapshot/src/` |
| 插件打包、模板配置与本机同步脚本 | [`specs/plugin-packaging.md`](specs/plugin-packaging.md) | `plugin/`, `scripts/`, `rules/AGENTS.md`, `skills/*/SKILL.md`, `.github/workflows/` |
| 端到端黑盒压力与回归测试（S1–S11） | — | `tests/run-blackbox-stress.mjs`, `tests/s10-audit-2026-12-01.mjs`, `tests/s11-plugin-sync.mjs` |
| 历史审计与交接归档（v0.4.0） | — | `docs/archive/{audit-2026-12-01,handoff-2026-12-01}.md` |

## 5. 标准验证与本机插件同步命令

```bash
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release
node tests/run-blackbox-stress.mjs
```

本机 Antigravity 插件同步（校验版本号一致、编译 Release、安全替换 Windows 占用中的 `.exe`、同步 `plugin.json`/`assets/`/`skills/`/`rules/` 并跑冒烟检查）：

```powershell
# Windows
pwsh -File scripts/sync-plugin.ps1
```

```bash
# macOS / Linux
bash scripts/install-plugin.sh
```
