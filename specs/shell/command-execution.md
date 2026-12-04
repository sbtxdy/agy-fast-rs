# 模块规格：命令执行与环境适配（command-execution）

> 归属代码与资产：`crates/agyrs-shell/src/exec/`、`crates/agyrs-shell/src/env/`、`crates/agyrs-shell/assets/wsl-probe.py`、`crates/agyrs-shell/assets/wsl-command.py`、`crates/agyrs-shell/assets/wsl-session-guard.py`

## 1. 解决什么问题（Problem）

在 Windows 上通过单一原生入口稳定运行 `bash`（Git Bash / MSYS2）、`pwsh`（PowerShell 7）、`python` 与 `wsl`（WSL 2）四类命令行工具，消除路径格式冲突、中文编码错乱、长脚本命令行超限、Microsoft Store Python 弹窗占位以及子进程异常残留等问题。

## 2. 可量化达标标准（Metrics）

- **唯一启动与输入边界**：四类运行时统一经 `exec::runner::launch` 直接冷启（零常驻空闲预热进程）；单次 `stdin` 硬上限 `1 MiB` UTF-8（写完即关闭）。
- **长脚本分级传输阈值**：Bash 超 `7,000` 字节或含 `\\` 时，非登录且无 `BASH_ENV` 在 `<= 16 KiB` 走环境变量单进程传输、超 `16 KiB` 走临时脚本；PowerShell 经 UTF-16LE Base64 编码后超 `24,000` 字符、Python 超 `7,000` 字节自动转临时脚本，退出与失败时经 Windows 抢锁重试自动清理。
- **探测缓存与守卫时限**：Windows 注册表 `Path` 缓存 TTL `5 s`；WSL 发行版探测缓存 TTL `60 s`；会话级 WSL 守卫就绪上限 `5 s`，停机等待上限 `3,000 ms` 超时即强杀。
- **默认环境保真**：宿主未设非空 `LANG`/`LC_ALL` 时注入 `LANG=C.UTF-8`；默认关闭 MSYS2 路径转换（`MSYS_NO_PATHCONV=1`）；非 ASCII `USERPROFILE` 自动补 UTF-8 `$HOME`。

## 3. 核心使用场景（Scenarios）

1. **四运行时常规与长脚本执行**：传入短命令、长脚本、含中文/特殊字符/连续反斜杠或 `1 MiB` `stdin` 的请求，准确透传输入、保留真实退出码并自动回收临时脚本。
2. **无缝环境自适应**：自动定位 Git Bash（含非 MSYS2 布局与 Scoop shim 升级）、PowerShell 7 与真实 Python（静态跳过商店占位别名），并把注册表新增的 `Path` 追加到子进程 `PATH` 末尾，无需重启宿主客户端。
3. **WSL 2 托管与故障提示**：WSL 2 命令在独立 systemd user scope 内运行，优先复用每会话常驻守卫并在异常时回退独立守卫；常见启动失败或崩溃码（如 `0xC0000142`、端口冲突、商店 Python、WSL CRLF）附带可操作 `hint`。

## 4. 验收条件与测试锚点（Acceptance Criteria）

- Windows 使用 `AGYRS_BASH` 指定 Git Bash 路径。升级期仍接受 `AGYRS_SHELL_BASH`，两者均非空时优先使用前者。两者切换会刷新探测缓存。
  - `env::detect::tests::configured_bash_prefers_canonical_name_and_falls_back_to_legacy_alias`

- [x] **Bash 短/长命令、连续反斜杠、1 MiB `stdin` 与整树强杀**：
  - `exec::runner::tests::real_bash_executes_short_long_backslashes_early_exit_1mib_stdin_and_tree_kill`
  - `exec::bash_process::tests::prepares_direct_and_script_bash_commands`
  - `tests/shell-blackbox/run.mjs`（Case 3、Case 13）
- [x] **PowerShell 7 安全单层直嵌快路径、AST 包装回退、管道 `stdin`、`[Console]::In` 与 `clean` 块退出码语义**：无 `stdin` 且通过 `can_use_direct_pwsh_wrapper` 词法安全判定的命令直走单层 `try { ... } finally { ... }` 包装（`build_pwsh_direct_source`），免除嵌套 Base64 与双重 `[ScriptBlock]::Create` 开销；携带 `stdin` 或含脚本根声明（`param`/`begin`/`process`/`end`/`clean`/`using`/`#requires`/`class`/`enum`/`trap`）、顶层 `return`/`break`/`continue`、here-string、反引号、块注释、双引号内 `$(`、智能引号或括号/引号不匹配时保守回退 `build_pwsh_ast_source` AST 包装。
  - `exec::runner::tests::real_pwsh_preserves_pipeline_stdin_raw_stdin_and_clean_block_exit_codes`
  - `exec::native_process::tests::prepares_inline_and_file_pwsh_commands`
- [x] **Python `-X utf8 -u` 内联与长脚本执行**：
  - `exec::runner::tests::real_python_executes_inline_and_long_script_with_utf8_and_stdin`
  - `exec::native_process::tests::prepares_inline_and_file_python_commands`
- [x] **WSL 2 托管执行、后代清空确认、失联守卫强杀与优雅清理输出**：
  - `exec::wsl_process::tests::guard_retained_then_natural_exit_zero_marks_confirmed_stopped`
  - `exec::wsl_process::tests::stop_wsl_scope_force_terminates_hung_guard_ignoring_stdin_eof`
  - `tests/shell-blackbox/run.mjs`（Case 10）
- [x] **工作目录规范化与有界并发预检（Windows / MSYS2 / UNC / WSL）**：
  - `exec::preflight::tests::normalizes_windows_cwd_variants`
  - `exec::preflight::tests::normalizes_and_validates_wsl_cwds`
  - `exec::preflight::tests::rejects_incomplete_unc_path`
  - `env::path_stat::tests::concurrent_waiters_respect_individual_cancel_and_timeout_without_breaking_peers`
- [x] **运行时探测、`NotFound` 短 TTL（30 s）负缓存、并发单飞合并（`coalesce_in_flight`）、注册表 `Path` 末尾追加、`WindowsApps` 降权与 UTF-8 环境**：
  - `env::detect::tests::detect_bash_includes_companion_dirs_for_non_msys_layouts`
  - `env::detect::tests::detect_python_skips_windowsapps_stub_and_finds_real_install`
  - `env::detect::tests::detect_python_windowsapps_only_returns_timeout_when_budget_expired`
  - `env::detect::native::tests::caches_not_found_within_ttl_until_force_refresh`
  - `env::tests::coalesce_in_flight_shares_single_probe_across_concurrent_callers`
  - `env::detect::tests::env_snapshot_appends_missing_registry_paths_without_reordering`
  - `env::child_env::tests::injects_utf8_lang_only_when_lang_and_lc_all_are_unset_or_empty`
  - `env::child_env::tests::injects_utf8_home_for_non_ascii_userprofile_without_overwriting_explicit_home`
  - `env::child_env::tests::scrubs_credentials_only_when_enabled_and_honors_preserve_and_public_names`
- [x] **失败智能提示与非改写路径告警**：
  - `exec::failure_hint::tests::diagnoses_windows_dll_init_and_msys_shared_section_crashes`
  - `exec::failure_hint::tests::diagnoses_store_python_wsl_crlf_and_encoding_override`
  - `exec::failure_hint::tests::diagnoses_access_denied_os_error_5_with_av_and_icacls_guidance`
  - `exec::runner::tests::launch_reports_enoent_and_invalidates_missing_executable`
  - `exec::pathconv::tests::warns_when_direct_cmd_switch_conflicts_with_session_pathconv`
- [x] **WSL 2 会话级常驻守卫协议（含 `CWD` 探测后复位 `/` 防锁目录）、崩溃回退与超时清理**：
  - `exec::wsl_session_guard::tests::session_guard_rpc_protocol_handles_cwd_state_grace_stop_and_watchers`
  - `exec::wsl_session_guard::tests::session_guard_crash_unblocks_rpcs_preserves_unconfirmed_watchers_and_falls_back`
  - `exec::wsl_session_guard::tests::acquire_session_guard_handles_cancel_missing_exe_and_sync_drain_kills_hung_daemon`
- [x] **高并发 Git Bash 冷启与超时结算边界无丢通知/无挂起**：
  - `session::service::tests::real_git_bash_high_concurrency_cold_start_and_timeout_settlement`

## 5. 明确不做什么（Non-Goals）

- **不维护常驻预热 shell 池**：每次执行均为干净冷启进程，零常驻空闲内存占用，不做跨命令复用或单次预热槽维护。
- **不自动改写用户命令文本**：检测到 `cmd //c` 等路径转换冲突时仅给告警，不篡改原始命令。
- **不回退 C# / Node / PowerShell 外部脚本**：全部 WSL 辅助脚本编译期内嵌，不依赖外部运行环境。
- **不缓存网络共享路径可执行文件**：UNC/网络路径探测结果永不写入本地运行时缓存。

## 6. 技术约束（Constraints）

- 归属分层：`crates/agyrs-shell/src/env/` 属 Tier 2、`crates/agyrs-shell/src/exec/` 属 Tier 3，只能单向向下依赖且对外严格经 `mod.rs` 门面暴露（`cargo test -p agyrs-shell --test architecture`）。
- 本模块禁止任何 `unsafe` 代码，所有进程创建、Job 绑定与重解析点查询必须经 `crates/agyrs-win32/src/win32/` 公共门面调用。
- 追加注册表 `Path` 严禁重排宿主已有 `PATH` 顺序；宿主显式设置了非空 `LANG` 或 `LC_ALL` 时不得覆盖。
- WSL 会话守卫必须在会话关闭与 `Drop` 时确定性取消并排空，不得遗留后台孤儿进程。
- 定向验证命令：`cargo test -p agyrs-shell exec:: && cargo test -p agyrs-shell env::`。
