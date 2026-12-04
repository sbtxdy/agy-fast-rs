# 模块规格：底层工作区引擎与通用底座（`agyrs-core`）

> 负责目录：`crates/agyrs-core/src/{workspace,git}/`、`crates/agyrs-core/src/{args,budget,encoding,ignore_rules,lang,lex,lib,limits,paths,process,rayon_bridge,toml}.rs`

## 1. 解决什么问题（Problem）

在超过 10 万行的大型仓库里，每次工具调用都重新扫盘、解码文件和解析语法树会造成明显卡顿；与此同时，所有上层工具都共同依赖路径安全校验、UTF-8 字节预算裁剪、只读 Git 加固以及 Windows 防文件锁死机制。如果没有统一的底层契约，性能优化很容易引入读到旧数据、并发死锁、Windows 清理临时目录报 `EBUSY`，或各工具路径规则不统一的问题。

## 2. 可量化达标标准（Success Metrics）

- **热路径零盘检**：常驻 MCP 服务在监听到干净仓库时，状态检查不触发额外磁盘遍历；内部 `apply_edits` 或编辑器通过临时文件原子重命名覆盖已知文件时，走增量脏路径刷新（`apply_incremental_dirty_paths` 在 `state.write()` 之外并行执行 `stat`/读盘/解码/三元组提取，再单次短写锁原子提交）而非盲目全盘重扫，且并发同步期间严禁向读请求暴露空文件表或半成品状态；`FileAstCache` 按 16 分片（`AST_CACHE_SHARDS = 16`）加锁并走词法路径先行（`lexical_ast_cache_key`）热路径，热命中零 `canonicalize` 系统调用。
- **严格内存封顶**：引擎总内存上限 `256 MiB`（`DEFAULT_MAX_ENGINE_BYTES`），其中 `FileAstCache` 最多占用 `64 MiB`（`AST_CACHE_BUDGET_BYTES`，按 `(total / 4).min(64 MiB)` 计算），其余预留给仓库内容与索引（`>= 8 MiB`）；仓库触及配额进入 `content_partial` 时立即释放已装入文本，`evict_content` 可回收任意残留内容，加载内容后主动执行跨仓库 LRU 淘汰（计量纳入三元组索引估算）；`diff_impact` 验证结果缓存封顶 `32` 条 LRU（`MAX_DIFF_CACHE_ENTRIES`）。
- **响应字节上限**：所有工具返回严格遵守 `inline_max_bytes`（默认 `9,800 B`，可通过 `AGYRS_MAX_INLINE_BYTES` 钳制在 `1,024..=65,536 B`），并在合法 UTF-8 字符边界截断；`clamp_tool_output_to_wire_bytes` 同时约束 MCP JSON-RPC 序列化后的整行字节数（含转义与信封开销），防止高密度转义触发宿主 10 KB 溢盘。
- **结果完全等价**：内存索引搜索与缓存语法分析必须与冷盘扫描语义一致（单文件索引上限与目录搜索上限统一为 `2 MiB`），允许保守多扫、严禁漏报（零假阴性）。

## 3. 使用场景（User Stories）

- 作为常驻 MCP 服务，高频响应 `batch_search`、`quick_outline`、`diff_impact`、`dep_graph` 并发请求时，需要一套在内存里实时保持新鲜的仓库目录、三元组索引与 AST 缓存，同时正确响应内部改文件和外部编辑器/Git 改动。
- 作为一次性命令行调用（`agyrs search|outline|apply|diff-impact|dep-graph|snapshot`），希望零后台监听开销，同时复用同一套路径、编码、预算和 Git 安全规则。
- 作为 Windows 用户或自动化测试套件，频繁创建和删除临时测试仓库时，不能因为进程残留目录句柄而触发 `EBUSY` 删除失败。

## 4. 验收标准（Acceptance Criteria）

- **先监听后扫盘 & 热路径一致性**：非临时仓库在首次建目录索引前即启动文件监听，避免扫盘中途丢改动；增量脏路径遇到未知新文件时保持代际计数准确。
  - 挂钩测试：`agyrs-core::workspace::tests::incremental_dirty_paths_with_unknown_new_file_preserves_generations`、`agyrs-core::workspace::tests::concurrent_full_sync_and_populate_never_expose_empty_or_inconsistent_state`、`agyrs-core::workspace::tests::real_os_watcher_handles_external_write_and_atomic_rename_incrementally`、`node tests/run-blackbox-stress.mjs`（`S1`）
- **临时目录防句柄锁死（全平台生效）**：位于 `std::env::temp_dir()` 下的仓库自动跳过系统目录监听（`ephemeral_temp = true`），改用并行 `(len, mtime_ns)` 差异对比，确保测试与临时目录可随时删除不报 Windows `EBUSY`。
  - 挂钩测试：`node tests/run-blackbox-stress.mjs`（`S1`–`S10` 全量临时目录场景）
- **写穿透同步失效与跨平台路径统一**：`WorkspaceEngine::notify_paths_mutated` 同步失效对应 `FileAstCache`（缓存内部统一规范化路径键，兼容软链与 Windows 大小写）并标记受影响仓库为脏（含冷启动首次扫盘窗口内的通知不丢失；已知文件原子覆盖走增量刷新，脏路径超过 `256` 自动升格全量重扫），覆盖 Windows 大小写偏差删除、文件瞬时不可读保护及 `tsconfig`/清单目录变动。
  - 挂钩测试：`agyrs-core::workspace::tests::workspace_engine_tracks_incremental_write_through_and_deletions`、`agyrs-core::workspace::tests::tsconfig_extended_manifest_and_dir_dirty_events_invalidate_cleanly`、`agyrs-core::workspace::tests::write_through_before_init_notify_flags_and_case_insensitive_delete_work_cleanly`、`agyrs-core::workspace::ast_cache::tests::path_key_normalization_matches_across_formats_case_and_deleted_files`
- **并发同步无死锁**：仓库同步在独立线程池执行，即使在全局 Rayon 线程池内部并发调用 `sync_if_needed` 也不会自死锁。
  - 挂钩测试：`agyrs-core::workspace::tests::concurrent_sync_if_needed_inside_global_rayon_pool_never_deadlocks`
- **三元组索引裁剪零漏报**：16 分片 `TrigramIndex` 采用零依赖 `FxHash`（`FastU32Map`）与两阶段线程局部代际去重表（`TrigramDedupTable`）提取及并行分片合并，维护 $O(1)$ 增量内存计量（`cached_approx_bytes`）与批量增量更新（`batch_update_files`）；对字面量、忽略大小写与正则（含量词、分支、多字符转义、嵌套 POSIX 类）均准确裁剪且零假阴性，增量更新/删除保持倒排一致。
  - 挂钩测试：`agyrs-core::workspace::trigram::tests::literal_and_case_insensitive_queries_prune_accurately`、`agyrs-core::workspace::trigram::tests::regex_soundness_handles_quantifiers_and_alternation`、`agyrs-core::workspace::trigram::tests::incremental_upsert_and_remove_keep_postings_consistent`、`agyrs-core::workspace::trigram::tests::batch_update_files_matches_exact_bytes_and_queries`、`agyrs-core::workspace::trigram::tests::regex_multi_char_escapes_and_nested_posix_classes_never_false_negative`
- **内存上限优雅降级与缓存淘汰**：仓库内容触及内存上限（`content_partial = true`）时平稳关闭三元组索引且热同步不再反复触发全量填充；`diff_impact` 缓存严格执行 LRU 上限。
  - 挂钩测试：`agyrs-core::workspace::tests::partial_content_cap_does_not_retrigger_populate_on_warm_sync`、`agyrs-core::workspace::tests::content_partial_releases_all_loaded_content_and_trigram_budget_is_enforced`、`agyrs-core::workspace::tests::cross_repo_lru_eviction_triggers_on_content_load`、`agyrs-core::workspace::tests::diff_cache_enforces_lru_cap`、`agyrs-core::workspace::ast_cache::tests::lru_eviction_reclaims_least_recently_used_entries_past_budget`、`agyrs-core::workspace::ast_cache::tests::fingerprint_change_invalidates_stale_outline_and_bundle_and_caches_partial_slices`
- **路径、编码、预算、进程、严格参数诊断与只读 Git 通用安全**：
  - 合法截断多字节中文/Emoji 不破坏 UTF-8；无损往返 UTF-16LE/BE BOM、UTF-8 BOM 与 GB18030/GBK；语言识别（`detect_file_lang`）栈上小写扩展名零堆分配；拒绝 Windows 保留设备名与不安全公共父目录推断；只读 Git 阻止写命令与 `--ext-diff`/`--textconv`，注入 `--no-ext-diff`/`--no-textconv`、`GIT_LFS_SKIP_SMUDGE=1` 与环境级 `GIT_CONFIG_COUNT` 加固矩阵，并在零额外子进程开销下静态扫描仓库 `.git/config`（含 worktree `commondir`/`config.worktree`、bare 仓库与有界 `[include]`，配合打开句柄元数据 `file.metadata()` 与 2 秒安全窗口 `GIT_CONFIG_CACHE_SAFETY_WINDOW_NANOS` 缓存覆写结果）覆写任意执行型自定义节（`diff.*.textconv`/`command`、`filter.*.smudge/clean/process`、`merge.*.driver`、`lfs.extension.*`、`lfs.customtransfer.*` 等）；子进程输出采用「保头 + 环形真尾」缓冲（`HeadTailBuffer`）与 UTF-8 → GB18030 自动防乱码解码、Windows 注入 `CREATE_NO_WINDOW`、更完整 Git Bash 探测（优先 `AGYRS_BASH`，空白时兼容 `AGYRS_SHELL_BASH`，优先探测 `usr\bin\bash.exe`，支持 Scoop/MSYS2/Cygwin 并跳过 WSL shim）且超时清理进程树不死锁；`crates/agyrs-core/src/args.rs` 统一提供未知参数键拼写建议与严格标量类型校验。
  - 挂钩测试：`agyrs-core::limits::tests::clamps_inline_limits`、`agyrs-core::budget::tests::emoji_and_cjk_truncation_stays_valid_and_within_budget`、`agyrs-core::encoding::tests::round_trips_utf16le_bom_and_utf8_bom`、`agyrs-core::encoding::tests::preserves_utf8_bom_identity_under_gb18030_and_round_trips_utf16be_and_gbk`、`agyrs-core::encoding::tests::auto_gb_fallback_decodes_gb18030_and_handles_invalid_and_bounded_reads`、`agyrs-core::paths::tests::infer_common_existing_dir_rejects_unsafe_common_ancestors`、`agyrs-core::paths::tests::windows_device_and_file_uri_checks`、`agyrs-core::paths::tests::resolve_checked_path_rejects_empty_control_and_windows_drive_relative`、`agyrs-core::lex::tests::lang_has_angle_generics_includes_vue_and_svelte`、`agyrs-core::git::tests::blocks_mutating_git_payloads_and_allows_readonly`、`agyrs-core::git::tests::harden_git_exec_args_avoids_empty_diff_external_and_adds_no_ext_diff`、`agyrs-core::git::config_guard::tests::scans_repo_git_config_including_lfs_filters_textconv_gpg_and_includes`、`agyrs-core::git::config_guard::tests::handles_legacy_dotted_sections_comment_backslash_bom_missing_includes_and_bare_repo`、`agyrs-core::git::config_guard::tests::config_cache_invalidates_when_config_or_included_file_changes`、`agyrs-core::git::config_guard::tests::real_git_repo_blocks_malicious_config_sinks_across_status_diff_and_log`、`agyrs-core::process::tests::timeout_kills_process_tree_and_does_not_deadlock_on_inherited_stdout`、`agyrs-core::process::tests::head_tail_buffer_preserves_head_and_true_tail_and_decodes_gb18030`、`agyrs-core::process::tests::find_windows_git_bash_honors_override_usr_bin_priority_scoop_and_skips_wsl_shims`、`agyrs-core::process::tests::exec_binary_async_preserves_trailing_error_under_small_cap_and_decodes_gb18030`、`node tests/run-blackbox-stress.mjs`（`S10`）

- **`.antigravityignore` 全仓统一忽略规则与热索引自动重载**：`ignore_rules` 提供有界 `256 KiB` 根目录 `.antigravityignore` 匹配器与 `STANDARD_IGNORE_FILENAMES` 常量；`WorkspaceEngine` 扫盘自动遵守 `.antigravityignore`，监听与写穿透检测到任意标准忽略文件改动即自动升格全量重扫。
  - 挂钩测试：`agyrs-core::ignore_rules::tests::antigravity_ignore_matches_dirs_globs_anchors_and_negations`、`agyrs-core::workspace::tests::antigravityignore_filters_catalog_and_reloads_on_edit`、`agyrs-core::budget::tests::json_wire_budget_clamp_accounts_for_dense_escapes_and_utf8`

- **释放空闲监听句柄**：最后一次访问超过十分钟且没有搜索持有仓库句柄时，释放 OS watcher 并标记缓存待同步。`AGYRS_WATCHER_IDLE_SECS` 接受正整数秒。下次索引或大纲读取先恢复 watcher 并重新扫描，写入时保留文件原大小和修改时间也能看到新内容。
  - 挂钩测试：`agyrs-core::workspace::watcher_idle::tests::idle_watcher_waits_for_leases_and_refreshes_files_with_preserved_timestamps`。

## 5. 明确不做什么（Non-Goals）

- **命令行模式不启监听或后台常驻**：一次性 CLI 调用本地执行路径必须保持 `ToolRuntimeConfig::workspace_engine = None`，严禁悄悄拉起后台守护进程或目录监听（仅允许通过显式 opt-in 的本机 IPC 复用已运行的宿主 MCP `WorkspaceEngine`，发现文件仅写用户私有运行目录）。
- **不在用户仓库落盘缓存文件**：所有目录表、三元组与 AST 缓存仅存于进程内存，严禁往用户项目写入 `.agyrs` 等隐藏缓存文件。
- **L0 零语法树与零上层工具耦合**：`agyrs-core` 绝不直接解析源码，也不存放具体工具名、Schema 或示例。

## 6. 技术约束（Constraints）

- **核心硬上限**：`MAX_INDEXED_FILE_BYTES = 2 MiB`、`MAX_INDEXED_FILES = 50,000`、`DIRTY_PATH_PROMOTE_THRESHOLD = 256`、`MAX_WALK_DEPTH = 32`、`POSTING_SHARDS = 16`、`DEFAULT_INLINE_MAX_BYTES = 9,800`、`MIN_VERIFY_MAX_CHARS = 300`、`DEFAULT_VERIFY_MAX_CHARS = 4,000`、`DEFAULT_SEARCH_MIN_MAX_CHARS = 500`、`DEFAULT_OUTLINE_MIN_MAX_CHARS = 1,000`、`DEFAULT_ANALYZE_MIN_MAX_CHARS = 1,000`。
- **单次打开有界读文件与统一路径/编码原语**：`read_text_file_bounded` 直接基于已打开句柄校验类型与大小，不额外发独立预检查 `stat`；`resolve_checked_path` 统一拦截 Windows 盘符相对路径；提供统一 `auto`（UTF-8 → GB18030 → 有损 UTF-8）解码原语供搜索与大纲共用。
- **依赖与安全纪律**：零 Tree-sitter 依赖、`unsafe_code = "forbid"`、生产代码零 `#[allow(...)]`。
