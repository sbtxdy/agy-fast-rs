# agyrs-shell

Windows 终端与系统诊断引擎库（由 Windows 统一入口调用，并保留独立开发/兼容入口 `agyrs-shell`；非 Windows 仅留退出码 `2` 的空桩）。

## 职责边界
- 提供 Git Bash / PowerShell 7 / Python / WSL 2 干净冷启执行、批处理门禁、后台作业管理、动态紧凑首屏与流式转存分页。
- 提供宿主/WSL 体检、TCP 端口监听与文件占用锁诊断，以及凭据脱敏审计日志。
- **硬红线**：由 `tests/architecture.rs` 强守卫 7 层无环 DAG、仅 `agyrs-win32` 允许 `unsafe`、生产文件 ≤700 行、`docs/REPO_MAP.md` 1:1 索引与工作区反向依赖边界。

## 入口与依赖
- 入口：`src/lib.rs`（各分层门面模块）与 `src/main.rs`（独立 `agyrs-shell` 入口）；内部档案见 [`docs/REPO_MAP.md`](docs/REPO_MAP.md)、[`docs/CONTRACT.md`](docs/CONTRACT.md)、[`docs/DESIGN_NOTES.md`](docs/DESIGN_NOTES.md)。
- Workspace 正向依赖：Windows 上依赖 `agyrs-core` 与 `agyrs-win32`。

## 规格与校验
- 基准规格：[`specs/shell/`](../../specs/shell/) 下 6 份子域规格
- 快速校验：`pwsh -File scripts/check.ps1 l1 agyrs-shell` / `l2 agyrs-shell`（架构与契约守卫：`cargo test -p agyrs-shell --test architecture --test contract_snapshot`）
