# agyrs-shell

Windows 插件通过 `agyrs-app` 调用本库。开发与兼容测试仍可编译独立入口 `agyrs-shell` / `agyrs-shell.exe`；非 Windows 仅保留返回退出码 `2` 的轻量入口。

## 职责边界
- 提供 Git Bash / PowerShell 7 / Python / WSL 2 干净冷启执行、批处理并发控制、后台作业与动态紧凑首屏（`1–9.8 KiB`，插件默认 `9 KiB`）流式转存分页。
- 提供本机环境体检（`doctor` / `wsl_doctor`）、TCP 端口监听（`port_listeners`）与文件占用锁（`file_locks`）诊断，以及脱敏审计日志。
- 内部由 `tests/architecture.rs` 物理强守卫 7 层严格单向无环 DAG（`shared(T0) ← win32(T1) ← env/output/audit(T2) ← exec(T3) ← jobs/diag(T4) ← session(T5) ← mcp/cli(T6) ← main`）、仅独立 crate `agyrs-win32` 的 FFI 模块允许 `unsafe`、单生产文件 ≤700 行与 `docs/REPO_MAP.md` 1:1 映射。

## 对外入口（`src/lib.rs` / `src/main.rs`）
- 二进制入口：`agyrs-shell`（默认 stdio MCP 11 工具与只读 `resources` 服务，支持 `--tools`/`--eager-tools`/`--read-only`/`--workspace`/`--build-info`，以及 `exec` / `schema` / `doctor` / `wsl-doctor` / `port-listeners` / `file-locks` / `audit` 子命令）。
- 库门面模块：`shared`、`win32`、`env`、`output`、`audit`、`exec`、`jobs`、`diag`、`session`、`mcp`、`cli`。

## 依赖关系
- Workspace 内部依赖：Windows 上使用 `agyrs-win32`。被依赖方：`agyrs-app`。内联验证和前后台作业共享一个 `ExecutionService` 与日志注册表。
- 内部技术档案：[`docs/REPO_MAP.md`](docs/REPO_MAP.md)、[`docs/CONTRACT.md`](docs/CONTRACT.md)、[`docs/DESIGN_NOTES.md`](docs/DESIGN_NOTES.md)。

## 规格与校验
- 基准规格：[`specs/shell/`](../../specs/shell/) 下 6 份子域规格
- L1 快检：`cargo check -p agyrs-shell && cargo nextest run -p agyrs-shell --lib`
- L2 收尾：`cargo clippy -p agyrs-shell --all-targets -- -D warnings && cargo test -p agyrs-shell --test architecture --test contract_snapshot && cargo nextest run -p agyrs-shell`
