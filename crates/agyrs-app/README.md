# agyrs-app

Windows 统一插件主机 crate（构建 `agyrs.exe`），在同一会话内组合代码引擎与终端引擎，共享工作区、执行器、作业日志与文件锁归因。

## 入口与依赖
- `src/main.rs` / `windows.rs` 路由 MCP、代码/终端 CLI 与 `session-start`（非 Windows 返回退出码 `2`）。
- `options.rs`、`registry.rs`、`session.rs` 与 `edit_backend.rs` 负责统一参数、工具面裁剪、共享会话驱动与 Windows 验证/锁归因后端注入。
- Workspace 正向依赖（仅 Windows）：`agyrs-core`、`agyrs-edits`、`agyrs-mcp`、`agyrs-shell`、`agyrs-verify`、`agyrs-win32`。

## 规格与校验
- 基准规格：[`specs/code/mcp-cli-verify.md`](../../specs/code/mcp-cli-verify.md)、[`specs/shell/mcp-and-cli.md`](../../specs/shell/mcp-and-cli.md)
- 快速校验：`pwsh -File scripts/check.ps1 l1 agyrs-app` / `l2 agyrs-app`
