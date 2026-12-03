# agyrs-win32

Windows 进程、Job Object、管道、注册表与 Restart Manager 的安全 Rust 门面；工作区全部 Win32 FFI 集中于此。

## 职责与边界
- `src/win32/` 为全仓唯一放宽 `unsafe_code = "deny"` 的 FFI 边界，所有内核句柄经 RAII 守卫确定性释放。
- 非 Windows 构建只生成空库；**硬红线**：本 crate 严禁依赖任何工作区内部 crate。

## 规格与校验
- 基准规格：[`specs/shell/security-and-audit.md`](../../specs/shell/security-and-audit.md)
- 快速校验：`cargo test -p agyrs-win32 && cargo test -p agyrs-shell --test architecture`
