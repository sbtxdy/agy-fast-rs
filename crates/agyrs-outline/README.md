# agyrs-outline

Tree-sitter 多语言 AST 解析与轻量结构大纲 crate（对应 `quick_outline` 工具与 `agyrs outline` 子命令）。

## 职责边界
- 唯一允许引入 `tree-sitter-*` C 语法库的 crate，通过 `TreeSitterAstAnalyzer` 实现 `agyrs_core::AstAnalyzer`。
- 提供文件/目录大纲（`names`/`standard`、`kinds`、`filter`/`symbols`、行号切片）、签名骨架、源码体提取、语法检查、噪音区间与静态导入分析。

## 入口与依赖
- 对外契约以 `src/lib.rs` 为准（`TreeSitterAstAnalyzer` 与 `quick_outline` 执行/解析入口）。
- Workspace 正向依赖：`agyrs-core`。

## 规格与校验
- 基准规格：[`specs/code/quick-outline.md`](../../specs/code/quick-outline.md)
- 快速校验：`pwsh -File scripts/check.ps1 l1 agyrs-outline` / `l2 agyrs-outline`
