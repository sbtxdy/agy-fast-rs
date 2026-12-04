# AGENTS.md — agyrs 工程导航

> 动手前先核对下方自动化边界与 [`specs/NON_GOALS.md`](specs/NON_GOALS.md)；禁止编写违背 Non-Goals 的实现或重复造轮子。

## 1. 协作与熔断

- **决策边界**：工程细节自主推进；遇功能取舍、数据/安全风险或外部阻塞时暂停，给 **2–3 方案及推荐项**。
- **大小改**：小改直改并跑 L1/L2；大改（新功能、跨 crate 契约、Schema/预算、FFI、并发锁/缓存、Non-Goals）先核对 [`specs/NON_GOALS.md`](specs/NON_GOALS.md) 与影响面后再实施，并跑 L3 与独立审查。
- **分支与熔断**：大改走独立分支分步提交，合回 `main` 前打 `backup/` tag，**绝不自动推送**；排错 **3 次熔断**（2 次失败转只读，3 次停手给 2 选项），大重构 **2 轮熔断**。

## 2. 自动化守卫与边界

- **依赖与分层**：`check-hygiene.mjs` 与 `agyrs-shell/tests/architecture.rs` 强制守卫星型隔离（仅 `agyrs-mcp` 可依 `agyrs-outline`）、跨引擎零反向依赖、`agyrs-win32` 零内部依赖、`agyrs-shell` 7 层无环 DAG 与其它 crate 模块无环。
- **安全与代码卫生**：全仓工作区 `unsafe_code = "forbid"`（仅 `crates/agyrs-win32/src/win32/mod.rs` 豁免）、`FreeConsole`/`AttachConsole` 仅限 `console_break.rs`、生产代码零 `#[allow]` / `.unwrap()` / 通配符导出、UTF-8 无 BOM + LF。
- **契约与预算**：`contract_snapshot.rs`、`agyrs-mcp::contract_tests` 与 `prefix-budget.mjs` 锁死 Schema/CLI 键白名单、版本锁步、14 个统一工具（7 个代码、7 个 Shell）手写内联（禁 `$ref`/`anyOf`/`oneOf`/`outputSchema`）、`serde(flatten)` 禁混 `deny_unknown_fields` 及 Turn-0 前缀预算。
- **人工边界与取舍**：所有无法由静态规则捕获的故意不变量与 Non-Goals 统一沉淀在 [`specs/NON_GOALS.md`](specs/NON_GOALS.md)。

## 3. 校验与同步

- **L1/L2**：`pwsh -File scripts/check.ps1 l1|l2 <crate>` ｜ **巡检**：`node scripts/check-hygiene.mjs`
- **L3 终检**：`pwsh -File scripts/check.ps1 l3 -WithE2e`（Unix `bash scripts/check.sh l3 --e2e`）
- **本机同步**：`pwsh -File scripts/sync-plugin.ps1`（`-SkipShell` 纯代码）｜ Unix `bash scripts/install-plugin.sh`

## 4. 模块目录速览

- **代码引擎（跨平台）**：`crates/agyrs-core`（L0 索引/缓存/路径解码）、`crates/agyrs-verify`（校验压噪）、`crates/agyrs-search`（并行与融合检索）、`crates/agyrs-outline`（Tree-sitter 与轻量大纲）、`crates/agyrs-edits`（CAS 事务编辑）、`crates/agyrs-snapshot`（快速工作区速览）、`crates/agyrs-analyze`（`diff_impact` / `dep_graph`）、`crates/agyrs-mcp`（MCP 服务与代码引擎 CLI）。
- **Windows Host & Win32**：`crates/agyrs-win32`（Win32 FFI 隔离层）、`crates/agyrs-shell`（执行、作业、分页解码、只读诊断、审计）、`crates/agyrs-app`（Windows 统一二进制 `agyrs.exe`）。
- **插件与黑盒校验**：`plugin/`（规则与清单模板）、`skills/`（代理技能）、`scripts/`（校验与同步脚本）、`tests/`（跨平台与 Windows 黑盒套件）。
