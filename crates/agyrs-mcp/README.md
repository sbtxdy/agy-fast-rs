# agyrs-mcp

代码引擎统一二进制入口 crate（编译产出 `agyrs` / `agyrs.exe`），薄装配 MCP stdio 服务、CLI 子命令与 `session-start` Hook。

## 职责边界
- 通过单一工具注册表 `TOOL_SPECS` 显式串接各业务 crate 与 `TreeSitterAstAnalyzer`，守卫 MCP Schema、CLI 帮助与解析四处防漂移。
- 负责 stdio NDJSON / `Content-Length` 帧收发、调用超时与热工作区引擎挂载；退出前必须刷新 stdio 并立即 `std::process::exit(...)`。

## 对外入口（`src/main.rs`）
- 无库导出（纯 `bin` crate）；对外暴露 `agyrs` 二进制的 MCP 服务模式及 `search` / `outline` / `apply` / `diff-impact` / `dep-graph` / `verify` / `snapshot` / `session-start` 子命令。

## 依赖关系
- Workspace 内部依赖：`agyrs-core`、`agyrs-verify`、`agyrs-search`、`agyrs-outline`、`agyrs-edits`、`agyrs-snapshot`、`agyrs-analyze`。
- 被依赖方：无（顶层装配入口）。

## 规格与校验
- 基准规格：[`specs/code/mcp-cli-verify.md`](../../specs/code/mcp-cli-verify.md)
- L1 快检：`cargo check -p agyrs-mcp && cargo nextest run -p agyrs-mcp --bins`
- L2 收尾：`cargo clippy -p agyrs-mcp --all-targets -- -D warnings && cargo nextest run -p agyrs-mcp`
