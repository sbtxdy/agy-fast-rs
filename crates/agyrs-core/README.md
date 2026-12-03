# agyrs-core

L0 核心底座 crate：跨平台工作区实时索引引擎、路径与编码边界、只读 Git 守卫与 `AstAnalyzer` 抽象契约。

## 职责边界
- 提供 `WorkspaceEngine`（实时监听 + trigram 内存索引；临时目录自动退回 stat-diff，普通仓库空闲时释放 watcher）。
- 提供统一编码探测、路径越界校验、UTF-8 响应预算、只读 Git 守卫与 `AstAnalyzer` trait。
- **硬红线**：严禁引入 Tree-sitter 依赖，不得硬编码具体工具名、Schema 或示例。

## 入口与依赖
- 对外契约以 `src/lib.rs` 具名导出为准（含 `workspace`、`git`、`paths`、`encoding`、`budget`、`process` 等底座模块）。
- Workspace 正向依赖：**无**（唯一 L0 底座）。

## 规格与校验
- 基准规格：[`specs/code/workspace-engine.md`](../../specs/code/workspace-engine.md)
- 快速校验：`pwsh -File scripts/check.ps1 l1 agyrs-core` / `l2 agyrs-core`
