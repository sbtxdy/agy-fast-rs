# agyrs-app

Windows 插件使用此 crate 构建 `agyrs.exe`。同一会话内的代码与终端工具共享工作区、执行器和作业日志。

## 入口

- `src/main.rs` 和 `windows.rs` 路由 MCP、代码 CLI、终端 CLI 与 SessionStart。非 Windows 的应用入口返回 2。
- `registry.rs` 从两套工具的既有定义构建统一注册表。默认开放 12 个，显式启用诊断后最多 16 个。可用 `--profile all|code|shell`、`--tools`、`--eager-tools`、`--read-only` 修改工具面。
- `session.rs` 将跨平台代码处理函数挂到终端协议驱动，向 IPC 和 stdio 提供同一组代码工具、工作区和权限设置；`edit_backend.rs` 注入 Windows 会话校验与文件锁归因后端。
- `options.rs` 处理统一选项与工作区路径。

## 规格与校验

- [协议、CLI 与校验](../../specs/code/mcp-cli-verify.md)，[Windows MCP](../../specs/shell/mcp-and-cli.md)。
- `pwsh -File scripts/check.ps1 l2 agyrs-app`。
