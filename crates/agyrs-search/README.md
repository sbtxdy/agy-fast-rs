# agyrs-search

并发代码检索 crate（对应 `batch_search` 工具与 `agyrs search` 子命令）。

## 职责边界
- 合并执行文本、正则、文件名通配与只读 Git 检索，遵守字节预算与 `[incomplete scan]` 诚实覆盖承诺。
- 常驻态复用 `WorkspaceEngine` 内存三元组索引，冷态单趟融合扫盘，支持混合编码与 AST 语义过滤。
- **硬红线**：严禁直接依赖 `agyrs-outline`，统一通过 `Arc<dyn agyrs_core::AstAnalyzer>` 消费 AST。

## 入口与依赖
- 对外契约以 `src/lib.rs` 为准（含强类型请求与 MCP/CLI 执行入口）。
- Workspace 正向依赖：`agyrs-core`（`dev-dependencies` 含 `agyrs-outline`）。

## 规格与校验
- 基准规格：[`specs/code/batch-search.md`](../../specs/code/batch-search.md)
- 快速校验：`pwsh -File scripts/check.ps1 l1 agyrs-search` / `l2 agyrs-search`
