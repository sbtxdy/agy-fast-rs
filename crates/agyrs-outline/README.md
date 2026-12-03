# agyrs-outline

Tree-sitter 多语言 AST 解析与轻量结构大纲 crate（对应 `quick_outline` 工具与 `agyrs outline` 子命令）。

## 职责边界
- 唯一允许引入 `tree-sitter-*` C 语法库的 crate，通过 `TreeSitterAstAnalyzer` 实现 `agyrs_core::AstAnalyzer`。
- 负责 30 种格式（18 Tree-sitter + 12 轻量）的文件/目录大纲（含紧凑 `names` 视图、`kinds` 过滤与文件 `startLine`/`endLine` 切片续翻）、函数签名骨架、源码体裁剪、语法检查、注释/字符串噪声区间与静态导入提取。

## 对外入口（`src/lib.rs`）
- AST 提供者：`TreeSitterAstAnalyzer`。
- 工具入口：`run_quick_outline`、`run_quick_outline_request`、`parse_quick_outline_from_json`、`QuickOutlineRequest`、`OutlineRenderMode`、`OutlineRuntimeConfig`、`MAX_OUTLINES`、`MAX_DIR_OUTLINE_FILES`、`MAX_SYMBOLS_FILTER`。

## 依赖关系
- Workspace 内部依赖：`agyrs-core`。
- 被依赖方：`agyrs-mcp`（及 `agyrs-search`/`agyrs-edits`/`agyrs-analyze` 的 `dev-dependencies`）。

## 规格与校验
- 基准规格：[`specs/code/quick-outline.md`](../../specs/code/quick-outline.md)
- L1 快检：`cargo check -p agyrs-outline && cargo nextest run -p agyrs-outline --lib`
- L2 收尾：`cargo clippy -p agyrs-outline --all-targets -- -D warnings && cargo nextest run -p agyrs-outline`
