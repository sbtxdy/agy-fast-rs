# agyrs-core

L0 核心底座 crate：跨平台工作区实时索引引擎、路径与编码边界、只读 Git 守卫与 AST 抽象契约。

## 职责边界
- 提供 `WorkspaceEngine`（实时文件监听 + trigram 内存索引；临时目录自动退回 stat-diff，普通仓库空闲时释放 watcher，下次读取重新同步）。
- 提供编码探测（UTF-8 / UTF-16 BOM / GB18030）、路径越界校验、UTF-8 响应预算、只读 Git 白名单与 `AstAnalyzer` trait。
- **严禁**引入 Tree-sitter 依赖，也不得硬编码具体工具名、Schema 或示例。

## 对外入口（`src/lib.rs`）
- 核心类型与契约：`ToolRuntimeConfig`、`ToolOutput`、`AstAnalyzer`、`NoopAstAnalyzer`、`OutlineSymbol`、`SyntaxCheckReport`、`NoiseSpan`、`ImportedModule`、`AstBundle`。
- 基础能力模块：`args`、`budget`、`encoding`、`git`、`lang`、`lex`、`limits`、`paths`、`process`、`rayon_bridge`、`toml`、`workspace`。

## 依赖关系
- Workspace 内部依赖：**无**（唯一 L0 底座）。
- 被依赖方：所有其余 7 个代码引擎 crate 及 Windows 统一入口 `agyrs-app`。

## 规格与校验
- 基准规格：[`specs/code/workspace-engine.md`](../../specs/code/workspace-engine.md)
- L1 快检：`cargo check -p agyrs-core && cargo nextest run -p agyrs-core --lib`
- L2 收尾：`cargo clippy -p agyrs-core --all-targets -- -D warnings && cargo nextest run -p agyrs-core`
