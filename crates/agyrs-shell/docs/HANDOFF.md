# 交接文档（HANDOFF）

本文件面向接手 `D:\agyrs` 的开发者与 AI Agent，汇总基于体检报告 [体检报告/2026-12-01.md](../体检报告/2026-12-01.md) 实施的全部改动、刻意未改项、架构与安全核查结论，以及后续验收与本机发布步骤。

配套文档：[仓库地图](REPO_MAP.md) · [公开契约](CONTRACT.md) · [设计意图与防踩坑](DESIGN_NOTES.md)

---

## 1. 背景与基线

- **Git 基线**：`HEAD = 0a2b7ff`（`fix: scan past absent WindowsApps entries, tighten verify truncation, and match Windows/Unicode paths`）
- **改动来源**：日常 dogfooding 体检报告 `体检报告/2026-12-01.md` 中确认实施的全部 8 项（第一节 2 项、第二节 3 项、第三节 4 项，其中一.1 与三.2 合并实现），外加独立只读代码审查收口的 2 项边界补齐。
- **变更规模**：修改 21 个既有文件（`Cargo.toml` 新增 `Win32_System_Environment` / `Win32_System_Registry` features + 20 个 `src/` 源码与单测文件）、新增 3 个生产源码文件（`src/win32/registry.rs`、`src/env/registry_path.rs`、`src/session/foreground_result/screen_fit.rs`）并同步仓内文档。当前工作区全部改动尚未 `git commit`。

---

## 2. 已完成项清单（按体检报告编号映射）

### 一.1 / 三.2 — 启动子进程合并 Windows 注册表最新 `Path` 与 `doctor` 缺失提示

- **涉及文件**：`Cargo.toml`、`src/win32/registry.rs`（新增）、`src/win32/mod.rs`、`src/env/registry_path.rs`（新增）、`src/env/mod.rs`、`src/env/child_env.rs`、`src/env/detect/mod.rs`、`src/diag/doctor/mod.rs`、`src/diag/doctor_probes/mod.rs`
- **核心机制**：
  - `src/win32/registry.rs`：以 RAII `OwnedHkey` 读取 `HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Environment` 与 `HKCU\Environment` 的 `Path` 值，仅接受 `REG_SZ`/`REG_EXPAND_SZ`（上限 `1 MiB`、遇 `ERROR_MORE_DATA` 最多重试 2 次），对 `REG_EXPAND_SZ` 经 `ExpandEnvironmentStringsW`（上限 `512K` UTF-16 码元）展开 `%VAR%` 引用。
  - `src/env/registry_path.rs`：提供 5 秒 TTL 缓存（`cached_registry_paths`）、路径目录键归一化（`normalize_path_dir_key`）、先系统后用户去重且仅末尾追加不重排（`missing_registry_path_entries` / `missing_registry_path_entries_for_process`）及进程+注册表有效 `PATH` 拼接（`effective_process_path`）。
  - `src/env/child_env.rs` 与 `src/env/detect/mod.rs`：`build_child_env` 与 `EnvSnapshot::from_process` 自动把缺失的注册表目录追加到 `PATH` 末尾，宿主运行期间新装工具（如 LLVM `lld-link.exe`、winget/scoop 工具）无需重启客户端即可被探测与执行。
  - `src/diag/doctor/mod.rs` 与 `src/diag/doctor_probes/mod.rs`：`doctor` 调用 `missing_registry_path_entries_for_process(true)` 强刷缓存，在宿主进程缺失注册表条目时输出 `warnings`（最多预览 3 条并附 `... (+N more)`），并用合并后的有效 `PATH` 对齐 `WindowsApps` Python 降权探测。
- **新增单测**：
  - `src/win32/registry.rs`：`decodes_reg_wide_with_multiple_nuls_missing_nul_and_odd_bytes`、`expands_environment_strings_and_preserves_plain_paths`、`reads_real_windows_registry_paths_without_panicking`
  - `src/env/registry_path.rs`：`normalizes_path_dir_keys_across_quotes_slashes_casing_and_drive_roots`、`missing_registry_path_entries_appends_system_then_user_and_deduplicates`、`missing_registry_path_entries_handles_empty_process_and_empty_registry`、`cached_registry_paths_reads_and_refreshes_real_snapshot`
  - `src/env/child_env_tests.rs`：`merges_trailing_path_entries_without_reordering_host_path`
  - `src/env/detect/detect_tests.rs`：`env_snapshot_appends_missing_registry_paths_without_reordering`
  - `src/diag/doctor/doctor_tests.rs`：`formats_registry_path_warning_for_zero_small_and_overflow_lists`

### 一.2 — 宿主未设 `LANG` / `LC_ALL` 时默认注入 `LANG=C.UTF-8`

- **涉及文件**：`src/env/child_env.rs`、`src/env/child_env_tests.rs`
- **核心机制**：`build_child_env_from` 检查合并后环境中 `LANG` 与 `LC_ALL` 是否均未设置或仅空白；满足时注入 `LANG=C.UTF-8`（保持程序英文消息并按 UTF-8 处理中文字符统计/正则与路径报错），宿主已有非空设置时原样尊重。
- **新增/调整单测**：`src/env/child_env_tests.rs` 更新 `enforces_non_interactive_overrides_defaults_and_omissions` 并新增 `injects_utf8_lang_only_when_lang_and_lc_all_are_unset_or_empty`。

### 二.1 — 4 KiB 紧凑首屏二分拟合与 `read_hint` 起点推进

- **涉及文件**：`src/session/foreground_result/screen_fit.rs`（新增）、`src/session/foreground_result/mod.rs`、`src/session/service_tests.rs`
- **核心机制**：
  - 将首屏留档与拟合逻辑独立到 `screen_fit.rs`；单条常规头尾预览超 4 KiB 紧凑屏预算时，经 `ensure_retained_log` 复用唯一 `log_id`，再在 `[MIN_FIT_BUDGET = 64, min(max_stream_bytes, preview_budget) - 1]` 上以 `FIT_SEARCH_TOLERANCE = 32` 二分缩减预览预算，使含 `log_id` 与 `read_hint` 的完整紧凑 JSON 落入 `<= 4096` 字节。
  - `effective_head_end_offset` 在存在 `preview_overlap` 时取 `tail_offset.min(head_next_offset)` 扣减被紧凑裁剪的重叠尾部；`deferred_head_offset` 强制 `0 < offset < total_bytes` 且拟合成功，确保续读起点不重放已展示开头且永不指向 EOF。
  - `verify`、`json`、行过滤/`tail_lines`、`tail_bytes`、`omit_passing` 及最小拟合预算仍溢出场景维持 `0`（或 `clipped_line_start`）起点；`DeferredScreenLog` 同步携带安全头偏移供 `exec_batch` / `request_status` 使用。
- **新增单测**：
  - `src/session/foreground_result/mod.rs`：`screen_fit_offset_helpers_guard_overlap_and_eof`
  - `src/session/service_tests.rs`：`real_git_bash_compact_screen_fit_advances_read_hint_without_replaying_head`（覆盖 5467 B、3900 B、`verify` 超屏与 `exec_batch` 延迟留档）

### 二.2 — 翻页大小按采样实测 JSON 转义密度估算

- **涉及文件**：`src/output/read_hint.rs`
- **核心机制**：`channel_expansion_ratio` 扫描已落定流前 `SAMPLE_SCAN_BYTES = 4096` 字节，按实际 JSON 转义增量（`"`/`\`/`\n`/`\r`/`\t`/`\x08`/`\x0C`/`\u{FFFD}` +1，其余 `0x00..=0x1F` +5）乘 `108 / 100`（+8% 安全余量）估算页大小（单流上限 `BODY_BUDGET_CAP_BYTES = 3072`）；4 KiB 切片恰好截断多字节 UTF-8 字符时（`err.error_len().is_none()`）按合法前缀测算，未落定流或真实非 UTF-8 字节回退保守 2 倍估算。
- **新增/调整单测**：`src/output/read_hint.rs` 更新 `estimates_page_bytes_for_plain_escaped_live_and_metadata` 并新增 `estimates_page_bytes_from_measured_escape_density_and_utf8_boundaries`。

### 二.3 — 前台移交响应 `timed_out` 语义收口

- **涉及文件**：`src/session/foreground_result/handoff.rs`、`src/session/service_tests.rs`
- **核心机制**：`assemble_handoff_result` 固定写入 `outcome.timed_out = false`（在 `compact: true` 下由 `shared::present::compact_object` 自动省略），使 `timed_out: true` 严格唯一表示命令因生命周期超时被强杀。
- **调整单测**：`src/session/service_tests.rs` 更新 `real_git_bash_foreground_completion_and_timeout_handoff`，验证移交响应 `timed_out == false` 且紧凑投影省略 `timed_out`。

### 三.1 — `verify` 失败压缩：屏蔽良性 `warning:` 块、折叠 backtrace、保留多 `RootCause`

- **涉及文件**：`src/output/verify_compact/rules.rs`、`src/output/verify_compact/render.rs`、`src/output/verify_compact/verify_compact_tests.rs`
- **核心机制**：
  - `rules.rs` 新增切片级上下文分类 `classify_failure_lines`（`(in_warning, blank_seen)` 状态机屏蔽 `warning:`/`warning[` 块内的 `-->`/框线/`= note:`/`help:`）与 `scan_backtrace_run` / `INTERNAL_FRAME_RE`（识别真实栈回溯、区分用户帧与 `std`/`core`/`alloc`/`test`/`node:internal` 运行时帧，避免误折叠普通编号列表）。
  - `render.rs` 新增 `fold_backtrace_lines`（超预算时对 `>= 4` 行栈回溯保留前 2 个用户帧、折叠运行时与多余帧为 `... (folded N backtrace frames)`）与 `collect_root_cause_head_indices`（将 62% 开头预算优先给 `RootCause` 块并跳段纳入多个根因块）。
- **新增单测**：
  - `src/output/verify_compact/rules.rs`：`slice_classification_suppresses_warning_blocks_but_keeps_real_error_arrows`、`recognizes_backtrace_frames_and_distinguishes_internal_vs_user_crates`
  - `src/output/verify_compact/verify_compact_tests.rs`：`failure_mode_preserves_multiple_root_causes_and_folds_backtraces_under_budget`、`benign_compiler_warnings_do_not_hijack_real_failure_root_cause`、`short_failure_output_with_backtrace_and_plain_numbered_lists_are_not_misfolded`

### 三.3 — `json` 摘要下钻提取叶子错误样本与忽略数值 `0`

- **涉及文件**：`src/output/json_digest.rs`、`src/output/json_digest_tests.rs`
- **核心机制**：`collect_error_samples` 改用显式栈 `ScanFrame::Enter` / `ScanFrame::Leave` 迭代遍历（上限 `MAX_ERROR_SCAN_NODES = 10_000`、`MAX_ERROR_SAMPLES = 3`），对含非空子容器的错误对象先压入 `Leave` 再下钻提取叶子错误，仅在子树未产出叶子错误或扫描节点耗尽且样本为空时回退外层对象；`is_non_empty_error_value` 明确排除数值 `0`/`0.0`。
- **新增/调整单测**：`src/output/json_digest_tests.rs` 更新 `error_sampling_recognizes_all_four_markers_and_caps_at_three`，并新增 `error_sampling_drills_into_jest_json_report_to_leaf_failure`、`error_sampling_drills_into_wrapper_with_55_ok_and_1_failed`、`error_sampling_ignores_numeric_zero_and_samples_nonzero_error_codes`、`error_sampling_falls_back_to_pending_outer_container_on_scan_budget_exhaustion`。

### 三.4 — Bash 快路径同名目录 / 悬空链接与 `bash -c` 对齐

- **涉及文件**：`src/exec/bash_process.rs`
- **核心机制**：将 `windowsapps_entry_absent` 泛化为 `path_entry_absent`（调用 `std::fs::symlink_metadata`，仅明确 `ErrorKind::NotFound` 视为缺失），统一用于 `WindowsApps` 跳过与常规目录无扩展名条目检查；凡存在脚本、同名目录（如 `System32\Dism\` + `Dism.exe`）、悬空符号链接/重解析点或权限错误时，裸命令均保守回退 `bash.exe`（显式 `*.exe` 仍走直起）。
- **调整单测**：`src/exec/bash_process.rs` 扩展 `prepare_bash_spawn_direct_fast_path_gating_resolution_and_cache_invalidation`，覆盖同目录/前置目录同名子目录、悬空符号链接回退及显式 `.exe` 直起。

### 独立代码审查收口的 2 项边界补齐

1. **`src/output/verify_compact/rules.rs`**：`is_explicit_error_break` 结合 `is_jest_bullet_line` 与非 Rust 失败行模式（缩进的 Jest `●`、`✖`、TAP `not ok`、`fatal:`），确保紧跟 `warning:` 的非 Rust 缩进失败行立即退出警告态并被正常标记为 `Error`（已在 `slice_classification_suppresses_warning_blocks_but_keeps_real_error_arrows` 补全回归断言）。
2. **`src/session/admission/mod.rs`**：`probe_real_python_dir_for_env` 改用共享 `env::effective_process_path(false)` 替代裸 `std::env::var("PATH")`，使大小写混合 `PATH` 与注册表追加目录统一参与 `has_windowsapps_on_path` 判断。

---

## 3. 刻意保持未改动的项（体检报告附录）

以下 5 项按体检报告评估结论保留原样：

1. **`AGYRS_SHELL_BASH` 指向 `Git\bin\bash.exe` 时快路径 PATH 偏差**：生产及本机配置均指向 `usr\bin\bash.exe`，不受影响。
2. **快路径 `10s` 正缓存（`DIRECT_EXE_CACHE_TTL`）**：与运行时探测 `30s` TTL 属同类性能/新鲜度权衡，且 `spawn_process` 失败已有清缓存单次回退 `bash.exe` 兜底。
3. **快路径子进程缺 `PWD` / `SHLVL` / `_`**：常用原生工具不依赖；宿主显式设置非空 `PWD` 时快路径本就自动回退 `bash.exe`。
4. **`node --test` 全通过时 `verify` 汇总省略 pass / skipped 计数**：不影响成败判断，暂不引入针对单一 runner 的特判复杂度。
5. **本机环境卫生（非代码）**：`~/.local/bin` 下残留的旧版热替换备份文件 `agyrs-shell.exe.old*`（约 35 MB），留待本次升级完成后人工一并清理。

---

## 4. 架构与安全审查结论

- **`unsafe` 隔离与 RAII**：新增的 `src/win32/registry.rs` 严格位于全仓唯一允许 `unsafe_code` 的 Tier 1 模块 `src/win32/` 内，所有 `unsafe` 块均附有 `// SAFETY:` 注释；`HKEY` 由 `OwnedHkey` 独占并在 `Drop` 中确定性调用 `RegCloseKey`；`RegQueryValueExW` 与 `ExpandEnvironmentStringsW` 均有明确长度上限（`1 MiB` / `512K` UTF-16 码元）、重试次数上限（2 次）与奇数宽字节安全截断。
- **7 层 DAG、私密门面与 1:1 文档映射**：新增的 3 个生产文件（`win32/registry.rs` T1、`env/registry_path.rs` T2、`session/foreground_result/screen_fit.rs` T5）均经各自顶层 `mod.rs` 私密声明并按需门面重导出，并已同步登记于 `docs/REPO_MAP.md`（当前全仓生产文件 134 个、外置测试文件 31 个）。
- **`MAX_PROD_LINES = 700` 行数余量提示**（按 `tests/architecture.rs` 规则实测）：
  - `src/output/verify_compact/rules.rs`：**696 / 700 行**（仅余 4 行）
  - `src/output/verify_compact/render.rs`：**685 / 700 行**（仅余 15 行）
  - 后续若需继续扩展 `verify_compact` 的分类规则或渲染策略，建议先拆分子模块（例如拆出 `backtrace.rs` 或 `warning.rs`）并同步更新 `docs/REPO_MAP.md`，切勿触碰 700 行硬上限。

---

## 5. 后续操作与本机部署步骤

### 5.1 本机验证环境注意

- 若当前正在运行的宿主 MCP 服务仍是旧版 `agyrs-shell.exe`（尚未合入本次注册表 `Path` 合并改动），通过该旧版 MCP 执行 `cargo test` / `cargo build` 前需在命令中临时把 `C:\Program Files\LLVM\bin` 加入 `PATH`，以免因找不到 `lld-link.exe` 而链接失败：
  ```bash
  export PATH="$PATH:/c/Program Files/LLVM/bin"
  ```
- 完成下方热替换并重启 MCP 客户端后，新版将自动追加注册表中缺失的 `Path` 条目，不再需要上述临时导出。

### 5.2 全量门禁、Release 构建与黑盒验收

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
AGYRS_SHELL_BIN="./target/release/agyrs-shell.exe" node --test tests/blackbox/run.mjs
```

> 若全量 `cargo test` 高并发冷启 MSYS2 时偶发 `session::service::tests::real_git_bash_one_shot_kills_at_timeout_without_handoff` 超时，按 [docs/DESIGN_NOTES.md](DESIGN_NOTES.md) §4.1 单独定向重跑确认，禁放宽断言。

### 5.3 本地二进制热替换部署

假设本机客户端指向 `~/.local/bin/agyrs-shell.exe`（按实际安装路径调整）：

1. 已完成热替换（2026-12-01 13:38）：旧二进制备份为 `~/.local/bin/agyrs-shell.exe.old.20261201133820`，新版 Release 产物已部署至 `~/.local/bin/agyrs-shell.exe`（SHA-256 `f5b4c2e5790f242f29a93c079a3f3b1e1f40028f7b8a5de7f07465f5c728ead3`），冒烟直测已通过。
2. 重连或重启各 MCP 客户端（Antigravity / Codex CLI / Claude Code / Claude Desktop）即可加载新版可执行文件；启动后可用 `doctor` 复核 `warnings`。
3. 确认旧进程全部退出后，按需清理 `~/.local/bin/agyrs-shell.exe.old*`。

### 5.4 Git 提交与工作区状态

- 本批全部源码改造与仓内权威文档（`Cargo.toml`、`src/**`、`docs/CONTRACT.md`、`docs/DESIGN_NOTES.md`、`docs/REPO_MAP.md`，共 27 文件）已提交至本地分支 `main`：`bb09f71`（未推送远端）。
- 工作区仅保留 2 项未跟踪本地参考文件（含本机现场路径信息，刻意未入库）：`docs/HANDOFF.md` 与 `体检报告/`。

---

## 6. 验证状态

以下检查项均已于最终代码状态下实测通过（2026-12-01）：

| 检查项 | 命令 | 结果 / 退出码 | 备注 |
| :--- | :--- | :--- | :--- |
| 格式检查 | `cargo fmt --check` | 通过（exit `0`） | UTF-8 无 BOM + LF |
| 静态检查 | `cargo clippy --all-targets -- -D warnings` | 通过（exit `0`） | 零警告、生产代码零 `#[allow(clippy::...)]` |
| 全量测试（含架构与契约守卫） | `cargo test` | 通过（exit `0`） | 292 passed / 0 failed（lib 290、`architecture` 1、`contract_snapshot` 1，含 `REPO_MAP.md` 134/134 1:1 映射 Guard 7） |
| Release 构建 | `cargo build --release` | 通过（exit `0`） | 产出 `target/release/agyrs-shell.exe` |
| 端到端黑盒测试 | `AGYRS_SHELL_BIN="./target/release/agyrs-shell.exe" node --test tests/blackbox/run.mjs` | 通过（exit `0`） | 11 passed / 0 failed（12.1s） |
| 新版 Release 冒烟实测 | `./target/release/agyrs-shell.exe doctor --json` 与 `exec` | 通过（exit `0`） | 未重启旧宿主下自动识别并追加 4 条缺失注册表 `Path`（含 `C:\Program Files\LLVM\bin`），子进程直接找到 `lld-link.exe` 且默认注入 `LANG=C.UTF-8`，`doctor` 准确输出 `warnings` |
