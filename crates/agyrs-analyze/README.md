# agyrs-analyze

高层静态代码分析 crate（对应 `diff_impact` 与 `dep_graph` 工具及 CLI 子命令）。

## 职责边界
- `diff_impact`：基于 `gix-odb`（读完即释放防 Windows mmap 锁）与 AST 分析符号增删/签名改动及跨文件调用方影响面。
- `dep_graph`：零 LSP 静态模块依赖图、多语言/Monorepo 路径解析与焦点作用域 Tarjan SCC 循环依赖检测。
- **硬红线**：严禁直接依赖 `agyrs-outline`，统一通过 `Arc<dyn agyrs_core::AstAnalyzer>` 消费 AST。

## 入口与依赖
- 对外契约以 `src/lib.rs` 为准（`diff_impact` 与 `dep_graph` 请求契约和执行入口）。
- Workspace 正向依赖：`agyrs-core`（`dev-dependencies` 含 `agyrs-outline`）。

## 规格与校验
- 基准规格：[`specs/code/analyze.md`](../../specs/code/analyze.md)
- 快速校验：`pwsh -File scripts/check.ps1 l1 agyrs-analyze` / `l2 agyrs-analyze`
