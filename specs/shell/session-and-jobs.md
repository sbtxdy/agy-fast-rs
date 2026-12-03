# 模块规格：并发排队与后台任务（session-and-jobs）

> 归属代码目录：`crates/agyrs-shell/src/session/`、`crates/agyrs-shell/src/jobs/`

## 1. 解决什么问题（Problem）

在单会话同时发起多条命令、批处理校验或长时间运行服务时，提供公平排队、前台超时或取消自动无损移交后台、按文本或端口归属等待就绪，以及可靠的后台进程树查询与清理能力，避免任务互相阻塞或退出后留下一堆失控孤儿进程。

## 2. 可量化达标标准（Metrics）

- **并发与容量硬上限**（SSOT 见 `crates/agyrs-shell/src/shared/limits.rs`）：前台最大并发 `4`（严格 FIFO）；显式后台作业上限 `16`；活跃执行进程总上限 `32`；保留作业历史上限 `32` 条且会话转存上限 `256 MiB`。
- **时间与生命周期预算**：默认前台等待 `45,000 ms`；单命令默认超时 `60,000 ms`（显式范围 `1,000`–`3,600,000 ms`，显式后台默认无超时）；单批 `exec_batch` 支持 `1`–`8` 项。
- **语义唯一性**：`timed_out: true` 仅用于生命周期到点被强杀或启动前排队/探测超时；达到 `foreground_wait_ms` 移交后台或取消移交时 `timed_out` 恒为 `false`。

## 3. 核心使用场景（Scenarios）

1. **公平排队与前台移交**：多条前台命令按先来先服务排队；长耗时命令超过前台预算或被取消时，原地移交同一活动句柄为后台 `job_id`（不重启、不丢输出，可经 `job_list` 找回），仅清除默认 60 秒超时、保留显式剩余超时；一次性 CLI 到点直接强杀不移交。
2. **多命令批处理与门禁流水线**：`exec_batch` 支持并发执行或串行校验门禁（`concurrency: 1`、`fail_fast: true`、`omit_passing_output: true`），共享前台预算，未调度项清晰标记 `BATCH_FAIL_FAST`。
3. **后台就绪等待、首错早退与进程树清理**：`job_start` / `job_wait` 支持按字面量/正则文本（含 `abort_on_text` / `abort_on_error` 仲裁与断点续扫）、纯早退模式（仅设 `abort_on_text` 或 `abort_on_error: true`，正常等退出、首错毫秒唤醒并附诊断尾屏）或回环 TCP 端口（IPv4/IPv6 内核表归属确认，拒绝把外部进程监听的端口误判为就绪）等待；`job_list` 分页展示并在 `active_total` 中计入未清空后代；`job_kill` 终止整棵进程树并可释放句柄。

## 4. 验收条件与测试锚点（Acceptance Criteria）

- `apply_edits` 的内联验证独享一个执行名额，入场采用调用方传入的绝对截止时间。启动、超时、取消及关闭共用 Windows Job Object，回收整棵树后再交回事务处理。原始两路输出分别按常规额度转存，内存摘要每路最多 8 MiB，命令的 start 事件只记一次。
  - `session::inline_verify::tests::verify_bypasses_foreground_queue_and_pages_original_failure_once`
  - `session::inline_verify::tests::verify_queue_deadline_and_cancellation_stop_the_owned_tree`
  - 独立 `agyrs verify` 使用相同执行器，审计事件的工具名为 `verify`。见 `session::inline_verify::tests::standalone_verify_records_its_own_audit_source_without_retaining_an_unreachable_log`。
  - `node --test tests/unified-blackbox.mjs` 在统一 MCP 会话核对超过 8 MiB 的逐页 SHA-256、唯一启动记录与后台作业状态，检查两种回滚开关在超时和取消时的文件内容与父子 PID，另测真实锁归属和 EOF 的两秒回收。
- 文件锁归属通过会话 Job Object 查询 PID。最近 32 个被淘汰的日志仅保留句柄与两路字节范围，读取时返回可区分的 `LOG_NOT_FOUND` 原因。
  - `jobs::registry::tests::enforces_background_and_active_quotas_while_allowing_foreground_handoff`
  - `jobs::registry::tests::evicts_oldest_retained_jobs_logs_and_enforces_spill_budget`

- [x] **FIFO 前台闸门与独立超时/取消唤醒**：
  - `session::semaphore::tests::enforces_strict_fifo_order_and_capacity`
  - `session::semaphore::tests::independent_deadline_cancel_and_shutdown_wake_waiters`
- [x] **前置参数校验与 `cwd` 必填检查**：
  - `session::validate::tests::validates_execute_request_rejects_invalid_inputs_before_launch`
  - `session::admission::tests::enforces_cwd_required_for_omitted_and_relative_paths`
- [x] **前台完成、超时移交、高并发冷启/超时结算竞态、一次性超时强杀与关闭竞态原子保护**：
  - `session::service::tests::real_git_bash_foreground_completion_and_timeout_handoff`
  - `session::service::tests::real_git_bash_one_shot_kills_at_timeout_without_handoff`
  - `session::service::tests::real_git_bash_high_concurrency_cold_start_and_timeout_settlement`
  - `session::foreground::tests::settle_foreground_handoff_during_close_stops_process_discards_job_and_returns_server_closed`
  - `session::foreground_queue::tests::acquire_foreground_slot_skips_recheck_only_when_verified_and_unqueued`
  - `session::service::tests::service_close_stops_in_flight_foreground_and_background_jobs`
- [x] **批处理并发、`fail_fast`、`omit_passing_output` 与超屏汇总**：
  - `session::service::tests::real_git_bash_exec_batch_concurrency_fail_fast_and_omit_passing`
  - `session::batch::tests::eight_maximal_failure_summaries_fit_inside_4kib_screen`
  - `tests/shell-blackbox/run.mjs`（Case 6）
- [x] **作业配额、历史淘汰与存活后代控制句柄保留/惰性回收**：
  - `jobs::registry::tests::enforces_background_and_active_quotas_while_allowing_foreground_handoff`
  - `jobs::registry::tests::evicts_oldest_retained_jobs_logs_and_enforces_spill_budget`
  - `jobs::registry::tests::retains_evicted_control_when_windows_job_descendants_outlive_shell`
  - `jobs::registry::tests::naturally_exited_wsl_jobs_do_not_leak_evicted_controls_or_exhaust_quota`
- [x] **文本就绪/`abort_on_text` 与 `abort_on_error` 纯早退仲裁与跨调用断点续扫**：
  - `jobs::text_wait::tests::ready_and_abort_arbitration_same_stream_and_cross_stream`
  - `jobs::text_wait::tests::literal_timeout_search_resume_finds_split_marker_across_calls`
  - `jobs::text_wait::tests::abort_on_text_aborts_live_job_wait`
  - `jobs::text_wait::error_abort::tests::error_abort_regex_catches_common_failures_and_skips_green_summaries`
  - `jobs::text_wait::tests::abort_on_error_wakes_immediately_on_first_error_and_ignores_green_lines`
  - `jobs::read::tests::validate_readiness_supports_pure_abort_only_and_rejects_empty_or_both`
  - `jobs::read::tests::pure_abort_on_error_wait_returns_diagnostic_tail_and_aborted_reason`
- [x] **`exec` / `exec_batch` 依赖反转 `options.verify_compact` 构建压噪（保留 `log_id`、无跨引擎反向依赖）**：
  - `session::service::tests::verify_compact_uses_injected_compactor_and_retains_log_id`
  - `agyrs-app::edit_backend::tests::windows_verify_compactor_renders_compact_summary_and_source_context`
- [x] **双栈回环端口归属校验（防外部端口误判）与并发 `abort_on_text`**：
  - `jobs::port_wait::tests::detects_owned_tcp_listener_inside_command_job`
  - `jobs::port_wait::tests::ignores_foreign_listener_and_times_out_with_owner_diagnostics`
  - `jobs::port_wait::tests::verifies_ipv6_loopback_ownership_alone_and_alongside_foreign_ipv4_listener`
  - `jobs::port_wait::buffered_abort_tests::listening_port_drains_buffered_abort_on_text_deterministically`
  - `tests/shell-blackbox/run.mjs`（Case 7）
- [x] **作业列表分页、单/批量终止与断连自动回收**：
  - `jobs::list::tests::list_job_summaries_filters_paginates_clips_and_enforces_screen_budget`
  - `jobs::kill::tests::stop_job_and_batch_stop_jobs_handle_kill_discard_and_failure_summary`
  - `session::foreground_result::tests::completed_hints_cover_crash_side_effects_and_standalone_sleep_with_bg_job`
  - `tests/shell-blackbox/run.mjs`（Case 9、Case 11）
- [x] **`job_wait` 增量输出等待主路径（`stdout`/`stderr`/超时/取消/退出）**：
  - `jobs::read::tests::job_wait_for_output_wakes_incrementally_across_stdout_stderr_timeout_cancel_and_exit`
- [x] **Windows 原生后台作业优雅停机与忽略信号升级强杀（`graceful_ms > 0`）**：
  - `tests/shell-blackbox/run.mjs`（Case 12）

## 5. 明确不做什么（Non-Goals）

- **不提供跨会话持久化作业**：服务进程退出或客户端断连后，所有托管后台作业立即终止清理，不做断线续连恢复。
- **不维护 `request_id` 幂等存储与 `request_status` 工具**：被取消或移交的后台作业直接经 `job_list` / `job_wait` 找回。
- **不主动杀掉自然退出的后台子进程**：只有生命周期到点、显式 `job_kill` 或会话关闭才终止整棵进程树；直属 shell 退出后仍存活的后代仅纳入追踪与配额计数。
- **不对淘汰后代启动常驻后台轮询线程**：`evicted_controls` 仅在查询、结算或准入入口惰性清理，避免空闲期空耗 CPU。

## 6. 技术约束（Constraints）

- 归属分层：`crates/agyrs-shell/src/jobs/` 属 Tier 4、`crates/agyrs-shell/src/session/` 属 Tier 5，严格遵循 7 层无环 DAG 与私密门面导出（`cargo test -p agyrs-shell --test architecture`）。
- 进程级 `ServerJob` 必须存放在进程全局 `OUTER_SERVER_JOB`（`OnceLock`），绝不可随单个 `ExecutionService` 实例 `Drop` 释放。
- 关闭与移交竞态必须由单锁 `TrackedHandles` 原子守护；会话关闭时一旦捕获移交，必须立刻停机、丢弃作业并返回关闭错误，禁止泄露无效 `job_id` 或误记 `"handoff"` 审计。
- 端口就绪探测优先读取内核 TCP 监听表确认归属后再复核连通，仅在内核表不可用时回退双栈直连。
- 定向验证命令：`cargo test -p agyrs-shell session:: && cargo test -p agyrs-shell jobs::`（全量高并发下若偶发 MSYS2 冷启抖动，按 `AGENTS.md` 规范单独复跑 `session::service::tests::real_git_bash_one_shot_kills_at_timeout_without_handoff`）。
