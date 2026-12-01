# agyrs-analyze

高层静态代码分析 crate（对应 `diff_impact` 与 `dep_graph` 工具及 CLI 子命令）。

## 职责边界
- `diff_impact`：基于 `gix-odb`（读完即释放防 Windows mmap 锁）与 AST 分析 Git 变更符号增删/签名改动及跨文件调用方影响面。
- `dep_graph`：零 LSP 静态模块依赖图、多语言路径解析（含 JS/TS workspace 与 tsconfig）与聚焦 Tarjan SCC 循环依赖检测。
- **严禁**直接依赖 `agyrs-outline`，统一通过 `Arc<dyn agyrs_core::AstAnalyzer>` 消费 AST。

## 对外入口（`src/lib.rs`）
- `diff_impact`：`run_diff_impact`、`run_diff_impact_request`、`parse_diff_impact_from_json`、`DiffImpactRequest`。
- `dep_graph`：`run_dep_graph`、`run_dep_graph_request`、`parse_dep_graph_from_json`、`DepGraphRequest`、`DepDirection`。

## 依赖关系
- Workspace 内部依赖：`agyrs-core`。
- 被依赖方：`agyrs-mcp`。

## 规格与校验
- 基准规格：[`specs/code/analyze.md`](../../specs/code/analyze.md)
- L1 快检：`cargo check -p agyrs-analyze && cargo nextest run -p agyrs-analyze --lib`
- L2 收尾：`cargo clippy -p agyrs-analyze --all-targets -- -D warnings && cargo nextest run -p agyrs-analyze`
