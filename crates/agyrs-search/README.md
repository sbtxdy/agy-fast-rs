# agyrs-search

并发代码检索 crate（对应 `batch_search` 工具与 `agyrs search` 子命令）。

## 职责边界
- 单次合并执行 `1..=20` 条文本、正则、文件名通配与只读 Git 检索，遵守字节预算与 `[incomplete scan]` 诚实覆盖承诺。
- 常驻态复用 `WorkspaceEngine` 内存三元组索引，冷态单趟融合扫盘，支持混合编码与 AST 注释/字符串/所属符号过滤。
- **严禁**直接依赖 `agyrs-outline`，统一通过 `Arc<dyn agyrs_core::AstAnalyzer>` 消费 AST。

## 对外入口（`src/lib.rs`）
- 执行入口：`run_batch_search`、`run_batch_search_request`、`SearchRuntimeConfig`。
- 请求契约：`BatchSearchRequest`、`SearchQuery`、`SearchQueryType`、`OutputMode`、`EnclosingRole`、`GlobKind`、`SortBy`、`EXAMPLE_BATCH_SEARCH`。

## 依赖关系
- Workspace 内部依赖：`agyrs-core`（dev-dependencies 含 `agyrs-outline` 供集成单测验证）。
- 被依赖方：`agyrs-mcp`。

## 规格与校验
- 基准规格：[`specs/code/batch-search.md`](../../specs/code/batch-search.md)
- L1 快检：`cargo check -p agyrs-search && cargo nextest run -p agyrs-search --lib`
- L2 收尾：`cargo clippy -p agyrs-search --all-targets -- -D warnings && cargo nextest run -p agyrs-search`
