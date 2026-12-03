# agyrs-mcp

跨平台代码引擎库与独立 `agyrs-code` 入口，薄装配 MCP stdio 服务、CLI 子命令与 `session-start` Hook。

## 职责边界
- 通过单一工具注册表 `TOOL_SPECS` 显式串接各业务 crate 与 `TreeSitterAstAnalyzer`，守卫 MCP Schema、CLI 帮助与解析四处防漂移。
- 负责 stdio NDJSON / `Content-Length` 帧收发、只读 MCP `resources`（内嵌 Skill 与 `agyrs://snapshot`）、调用超时、热工作区引擎挂载及可选本机热索引 IPC 桥接（`--ipc`）；退出前先排空 IPC 再刷新 stdio 并立即 `std::process::exit(...)`。

## 对外入口（`src/main.rs`）
- 库导出 `run_code_entry`、代码工具注册、协议与 IPC 入口；对外暴露 `agyrs-code` 二进制的 MCP 服务模式（含 `--tools`、`--read-only`、`--read-only-dir`、`--workspace`、`--ipc`、`--build-info`）及 `search` / `outline` / `apply` / `diff-impact` / `dep-graph` / `verify` / `snapshot` / `schema` / `session-start` 子命令。

## 依赖关系
- Workspace 内部依赖：`agyrs-core`、`agyrs-verify`、`agyrs-search`、`agyrs-outline`、`agyrs-edits`、`agyrs-snapshot`、`agyrs-analyze`（通过 `edit_services::EditSessionBackend` 抽象向宿主解耦，不反向依赖 `agyrs-shell` 或 `agyrs-win32`）。
- 被依赖方：Windows 统一入口 `agyrs-app`。

## 规格与校验
- 基准规格：[`specs/code/mcp-cli-verify.md`](../../specs/code/mcp-cli-verify.md)
- L1 快检：`cargo check -p agyrs-mcp && cargo nextest run -p agyrs-mcp --lib`
- L2 收尾：`cargo clippy -p agyrs-mcp --all-targets -- -D warnings && cargo nextest run -p agyrs-mcp`
