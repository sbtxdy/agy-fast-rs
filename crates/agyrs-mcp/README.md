# agyrs-mcp

跨平台代码引擎库与便携 `agyrs-code` 入口，薄装配 MCP stdio 服务、CLI 子命令与 `session-start` Hook。

## 职责边界
- 通过单一工具注册表 `TOOL_SPECS` 串接代码业务 crate 与 `TreeSitterAstAnalyzer`，守卫 MCP Schema、CLI 帮助与解析防漂移。
- 负责双纪元 stdio 帧协议、只读 MCP `resources`、调用超时、热工作区引擎挂载与可选本机 IPC 桥接（`--ipc`）；退出前排空 IPC、刷新 stdio 并立即 `std::process::exit(...)`。
- **硬红线**：通过 `edit_services::EditSessionBackend` 向宿主解耦，严禁反向依赖 Windows 专属 crate。

## 入口与依赖
- 入口：`src/lib.rs`（库导出 `run_code_entry`、工具注册、协议与 IPC）与 `src/main.rs`（`agyrs-code` 二进制）。
- Workspace 正向依赖：其余 7 个跨平台代码引擎 crate（`core`/`verify`/`search`/`outline`/`edits`/`snapshot`/`analyze`）。

## 规格与校验
- 基准规格：[`specs/code/mcp-cli-verify.md`](../../specs/code/mcp-cli-verify.md)
- 快速校验：`pwsh -File scripts/check.ps1 l1 agyrs-mcp` / `l2 agyrs-mcp`
