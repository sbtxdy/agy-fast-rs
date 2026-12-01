# AGENTS.md — agyrs 项目宪法（两级记忆 & 纯 AI 自治 SDD）

> **定位**：`agyrs` 双引擎 AI 编程工作台的全局宪法与顶层导航（跨平台代码引擎 `agyrs` + Windows 终端与诊断引擎 `agyrs-shell`）。
> **开工顺序**：先读本文件 → 查第 4 节子域导航表 → **只读本次要碰的 `specs/<域>/<模块>.md` 与目标 `crates/<name>/README.md`** → 动手（严禁把 `specs/` 全读一遍）。详尽维护细则按需查阅 [`docs/maintenance.md`](docs/maintenance.md)；改动 `agyrs-shell` 配合查 [`REPO_MAP.md`](crates/agyrs-shell/docs/REPO_MAP.md) 与 [`CONTRACT.md`](crates/agyrs-shell/docs/CONTRACT.md)。

---

## 1. 角色、沟通与分级执行铁律

- **所有者是非技术用户**：技术决策（模块划分、选库、借用、分支与合并）一律由 AI 按最稳妥、最简单原则自主拍板；**全程说人话**，不抛术语或 `git diff` 问用户。
- **仅三类事停下来问**：功能取舍、数据安全风险、真卡死绕不过去。请示时给 **2–3 个选项并标「推荐」及后果**。
- **唯一真源**：只认根目录 `AGENTS.md`、`specs/`、`crates/*/README.md` 与 `docs/`，**严禁新建 `HANDOFF.md` / `TODO.md` / `NOTES.md`**。
- **大小改分界**：
  - **小改**（文案、单 crate 内部局部修 Bug/清理、补测试、同步文档）：读对应 Spec 与 crate `README.md` → 直接改并跑 L1/L2 → 一句话报结果。
  - **大改**（新功能、跨 crate 契约、工具 Schema/预算、`win32/` `unsafe`、并发锁/缓存、Non-Goals）：走 SDD 四步（**Specify** 写齐 6 板块并发 3 条白话确认 → **Plan** → **Implement & 钉死测试锚点** → **Validate** 跑 L3 + 独立冷审，完工立刻合回基准 Spec 并删 `specs/changes/` 临时稿）。

---

## 2. 硬红线与熔断纪律

- **文件与规范**：UTF-8（无 BOM）+ LF 换行；本文件严格 **≤150 行**（且 `< 24,000 B`），各 crate `README.md` **≤40 行**；`Cargo.toml` 与 `plugin/plugin.json` 版本号严格锁步；Windows / Linux / macOS 全仓零警告编测通过。
- **Rust 结构红线**：生产代码零 `#[allow(clippy::...)]`、零裸 `.unwrap()`、零 `pub use *` 及非 prelude `use *`、严禁 `utils`/`helpers`/`common`/`misc` 垃圾桶命名、单 crate `src/` 深度 ≤3 层、生产文件严禁 >1000 行（`agyrs-shell` 由 `tests/architecture.rs` 强锁 ≤700 行）；严禁作弊凑绿灯、套壳糊弄、机械拆碎或顺手扩范围。
- **双引擎不可变契约**（完整细则见 [`docs/maintenance.md`](docs/maintenance.md)）：
  - **代码引擎（8 crate）**：零 `unsafe`；`agyrs-core` 禁引入 Tree-sitter；`search`/`edits`/`analyze` 禁直接依赖 `agyrs-outline`（统一经 `Arc<dyn AstAnalyzer>`）；`apply_edits` 默认拒绝逃逸 `cwd` 且保留提交后 `rollbackOnVerifyFail == false` 返回 `is_error == false` 语义；输出 `<= inline_max_bytes`；`agyrs-mcp` 退出前刷新 stdio 并 `std::process::exit(...)`。
  - **终端引擎（`agyrs-shell`）**：7 层无环 DAG 与仅 `src/win32/` 允许 `unsafe` 由 `tests/architecture.rs` 强守卫；命令干净冷启；审计走 `audit::redaction` + `spawn_audit_append`；11 工具手写内联 Schema 守住 `8,500 B / 16,500 B` 预算；禁 `#[serde(flatten)]` 叠加 `#[serde(deny_unknown_fields)]`。
- **分支与熔断**：大改在独立分支分步提交，合回本地 `main` 前打 `backup/...` tag、正常合并、**绝不自动推送远端**。常规排错 **3 次熔断**（第 2 次失败转只读归因，第 3 次停手给 2 个止损选项）；大重构 **2 轮熔断**（连续 2 轮修不好立刻退回上个存档）。

---

## 3. 三级痛觉校验与本机同步

| 级别 | 触发时机 | 标准命令 | 目标耗时 |
| :--- | :--- | :--- | :--- |
| **L1 小步快检** | 每改完一小步（禁 `--release`） | `cargo check -p <crate> && cargo nextest run -p <crate> --lib` | ≤10 秒 |
| **L2 模块收尾** | 单模块/需求改完 | `cargo clippy -p <crate> --all-targets -- -D warnings && cargo nextest run -p <crate> && cargo fmt -p <crate> -- --check` | ≤1 分钟 |
| **L3 合并终检** | 合并回本地 `main` 前 | `cargo clippy --workspace --all-targets -- -D warnings && cargo test -p agyrs-shell --test architecture --test contract_snapshot && cargo nextest run --workspace && cargo build --release` + 双引擎黑盒实测 | 全量必跑 |

双引擎端到端黑盒与本机插件同步：

```bash
node tests/run-blackbox-stress.mjs
AGYRS_SHELL_BIN="./target/release/agyrs-shell.exe" node --test tests/shell-blackbox/run.mjs
# 本机同步：Windows 用 pwsh -File scripts/sync-plugin.ps1；Unix 用 bash scripts/install-plugin.sh
```

---

## 4. 模块与规格导航表（改前必读对应 Spec + Crate README）

### 代码引擎（`agyrs`）

| 子域 | 基准规格（WHAT） | Crate 微导航与目录 |
| :--- | :--- | :--- |
| 工作区引擎与 L0 底座 | [`specs/code/workspace-engine.md`](specs/code/workspace-engine.md) | [`crates/agyrs-core/README.md`](crates/agyrs-core/README.md) |
| 并行搜索（`batch_search`） | [`specs/code/batch-search.md`](specs/code/batch-search.md) | [`crates/agyrs-search/README.md`](crates/agyrs-search/README.md) |
| 大纲与 AST 引擎（`quick_outline`） | [`specs/code/quick-outline.md`](specs/code/quick-outline.md) | [`crates/agyrs-outline/README.md`](crates/agyrs-outline/README.md) |
| 原子多文件编辑（`apply_edits`） | [`specs/code/apply-edits.md`](specs/code/apply-edits.md) | [`crates/agyrs-edits/README.md`](crates/agyrs-edits/README.md) |
| 改动影响与依赖图（`diff_impact`/`dep_graph`） | [`specs/code/analyze.md`](specs/code/analyze.md) | [`crates/agyrs-analyze/README.md`](crates/agyrs-analyze/README.md) |
| 双壳入口、校验与快照（MCP/CLI/verify/snapshot） | [`specs/code/mcp-cli-verify.md`](specs/code/mcp-cli-verify.md) | [`agyrs-mcp`](crates/agyrs-mcp/README.md) / [`agyrs-verify`](crates/agyrs-verify/README.md) / [`agyrs-snapshot`](crates/agyrs-snapshot/README.md) |

### Windows 终端与诊断引擎（`agyrs-shell`，微导航：[`crates/agyrs-shell/README.md`](crates/agyrs-shell/README.md)）

| 子域 | 基准规格（WHAT） | 负责目录 |
| :--- | :--- | :--- |
| 命令执行与环境适配 | [`specs/shell/command-execution.md`](specs/shell/command-execution.md) | `crates/agyrs-shell/src/{exec,env}/`、`assets/wsl-*.py` |
| 并发排队、批处理与后台作业 | [`specs/shell/session-and-jobs.md`](specs/shell/session-and-jobs.md) | `crates/agyrs-shell/src/{session,jobs}/` |
| 流式解码、转存分页与 4 KiB 首屏 | [`specs/shell/output-and-logging.md`](specs/shell/output-and-logging.md) | `crates/agyrs-shell/src/output/`、`shared/{present,preview}.rs` |
| 本机体检与端口/文件锁诊断 | [`specs/shell/diagnostics.md`](specs/shell/diagnostics.md) | `crates/agyrs-shell/src/diag/` |
| 11 工具 MCP 接口与终端 CLI | [`specs/shell/mcp-and-cli.md`](specs/shell/mcp-and-cli.md) | `crates/agyrs-shell/src/{mcp,cli,main.rs}`、`skills/agyrs-shell/` |
| 脱敏审计、Win32 隔离与全局 SSOT | [`specs/shell/security-and-audit.md`](specs/shell/security-and-audit.md) | `crates/agyrs-shell/src/{audit,win32,shared,lib.rs}` |

### 统一打包与增量变更

| 模块 / 目录 | 规格说明 | 负责目录 |
| :--- | :--- | :--- |
| 插件打包、模板规则与本机同步 | [`specs/plugin-packaging.md`](specs/plugin-packaging.md) | `plugin/`、`scripts/`、`skills/`、`.github/workflows/` |
| 多模块临时增量规格（日常为空） | [`specs/changes/README.md`](specs/changes/README.md) | `specs/changes/` |
