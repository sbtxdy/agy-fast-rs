# AGENTS.md — agyrs 工程导航

> 先查第 4 节表，按需只读目标 `specs/` 与 `crates/<name>/README.md` 再动手。

## 1. 协作与熔断

- **决策边界**：工程细节自主推进；遇功能取舍、数据/安全风险或外部阻塞时暂停，给 **2–3 方案及推荐项**。
- **大小改**：小改直改并跑 L1/L2；大改（新功能、跨 crate 契约、Schema/预算、FFI、并发锁/缓存、Non-Goals）走 Specify（写齐 `specs/` 6 板块并确认行为/影响/验证）→ Plan → Implement（挂测试锚点）→ Validate（L3 + 独立审查，合回 Spec 并删 `specs/changes/` 临时稿）。
- **分支与熔断**：大改走独立分支分步提交，合回 `main` 前打 `backup/...` tag，**绝不自动推送**；排错 **3 次熔断**（2 次失败转只读，3 次停手给 2 选项），大重构 **2 轮熔断**。

## 2. 核心契约

结构、依赖环、UTF-8/LF、`unsafe`/控制台隔离、零生产 `#[allow]`、`serde(flatten)` 冲突、版本锁步、Schema 预算与前缀确定性已由 `check-hygiene.mjs`、`architecture.rs`、`contract_snapshot.rs` 与 `prefix-budget.mjs` 守卫。不可漂移语义：

- **`apply_edits`**：默认拦逃逸 `cwd`；提交成功且 `rollbackOnVerifyFail == false` 时，即使 `verify` 失败仍须返 `is_error == false` 与 `[effects: applied — ...]`；参数变更同步 `tools.rs`、`cli/*.rs`、`cli/help.rs` 与 `contract_tests.rs`。
- **双引擎**：`agyrs-core` 禁硬编码工具 Schema；MCP CLI 退出前刷 stdio 并 `std::process::exit(...)`；`agyrs-shell` 干净冷启、异步审计走 `audit::spawn_audit_append`、11 工具 Schema 保持手写内联（禁 `$ref`/`anyOf`/`oneOf`/`outputSchema`）。

## 3. 校验与同步

- **L1/L2**：`pwsh -File scripts/check.ps1 l1|l2 <crate>` ｜ **巡检**：`node scripts/check-hygiene.mjs`
- **L3 终检**：`pwsh -File scripts/check.ps1 l3 -WithE2e`（Unix `bash scripts/check.sh l3 --e2e`）
- **本机同步**：`pwsh -File scripts/sync-plugin.ps1`（`-SkipShell` 纯代码）｜ Unix `bash scripts/install-plugin.sh`

## 4. 模块导航（统包 [`agyrs-app`](crates/agyrs-app/README.md) · Win32 [`agyrs-win32`](crates/agyrs-win32/README.md)）

| 子域 | 规格 | Crate / 目录 |
| :--- | :--- | :--- |
| L0 底座 | [workspace-engine](specs/code/workspace-engine.md) | [agyrs-core](crates/agyrs-core/README.md) |
| 并行搜索 | [batch-search](specs/code/batch-search.md) | [agyrs-search](crates/agyrs-search/README.md) |
| AST 大纲 | [quick-outline](specs/code/quick-outline.md) | [agyrs-outline](crates/agyrs-outline/README.md) |
| 原子编辑 | [apply-edits](specs/code/apply-edits.md) | [agyrs-edits](crates/agyrs-edits/README.md) |
| 影响与依赖 | [analyze](specs/code/analyze.md) | [agyrs-analyze](crates/agyrs-analyze/README.md) |
| 双壳/校验/快照 | [mcp-cli-verify](specs/code/mcp-cli-verify.md) | [mcp](crates/agyrs-mcp/README.md) / [verify](crates/agyrs-verify/README.md) / [snapshot](crates/agyrs-snapshot/README.md) |
| 终端执行与环境 | [command-execution](specs/shell/command-execution.md) | [agyrs-shell](crates/agyrs-shell/README.md) (`exec`,`env`) |
| 排队与作业 | [session-and-jobs](specs/shell/session-and-jobs.md) | `agyrs-shell/src/{session,jobs}/` |
| 解码与分页 | [output-and-logging](specs/shell/output-and-logging.md) | `agyrs-shell/src/{output,shared/present.rs}` |
| 系统诊断 | [diagnostics](specs/shell/diagnostics.md) | `agyrs-shell/src/diag/` |
| 11 工具与 CLI | [mcp-and-cli](specs/shell/mcp-and-cli.md) | `agyrs-shell/src/{mcp,cli,main.rs}` |
| 审计与安全 | [security-and-audit](specs/shell/security-and-audit.md) | `agyrs-shell/src/{audit,shared,lib.rs}` |
| 插件打包 | [plugin-packaging](specs/plugin-packaging.md) | `plugin/`、`scripts/`、[changes](specs/changes/README.md) |
