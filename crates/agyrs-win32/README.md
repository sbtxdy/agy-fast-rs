# agyrs-win32

Windows 进程、Job Object、管道、注册表与 Restart Manager 的安全 Rust 接口。工作区中的 Win32 FFI 集中在本 crate。

## 接口与平台

- `agyrs_win32::win32` 导出进程启动、树终止、文件锁及端口归属查询。
- Windows 句柄由 RAII 守卫释放。仅 `src/win32/` 放宽本 crate 的 `unsafe_code = "deny"`。
- 非 Windows 构建只生成空库。代码引擎保持跨平台，`agyrs-shell` 与 `agyrs-app` 按平台引用此库。

## 验证

见 [脱敏审计与 Win32 规格](../../specs/shell/security-and-audit.md)。执行 `cargo test -p agyrs-win32` 检查 FFI 契约，执行 `cargo test -p agyrs-shell --test architecture` 检查工作区隔离边界。
