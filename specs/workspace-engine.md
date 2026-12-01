# 模块规格：底层工作区引擎与通用底座（`agy-core`）

> 状态：现状基准（v0.4.0）
> 负责目录：`crates/agy-core/src/workspace/`、`crates/agy-core/src/{limits,paths,encoding,git,budget,process,lib}.rs`

## 1. 解决什么问题（Problem）

在超过 10 万行的大型仓库里，每次工具调用都重新扫盘、解码文件和解析语法树会造成明显卡顿；与此同时，所有上层工具都共同依赖路径安全校验、UTF-8 字节预算裁剪、只读 Git 加固以及 Windows 防文件锁死机制。如果没有统一的底层契约，性能优化很容易引入读到旧数据、并发死锁、Windows 清理临时目录报 `EBUSY`，或各工具路径规则不统一的问题。

## 2. 可量化达标标准（Success Metrics）

- **热路径零盘检**：常驻 MCP 服务在监听到干净仓库时，状态检查不触发额外磁盘遍历；内部 `apply_edits` 写入后同步失效对应文件缓存，无需等待系统监听防抖。
- **严格内存封顶**：引擎总内存上限 `256 MiB`（`DEFAULT_MAX_ENGINE_BYTES`），其中 `FileAstCache` 最多占用 `64 MiB`（`AST_CACHE_BUDGET_BYTES`，按 `(total / 4).min(64 MiB)` 计算），其余预留给仓库内容与索引（`>= 8 MiB`）；`diff_impact` 验证结果缓存封顶 `32` 条 LRU（`MAX_DIFF_CACHE_ENTRIES`）。
- **响应字节上限**：所有工具返回严格遵守 `inline_max_bytes`（默认 `9,800 B`，可通过 `AGY_FAST_MAX_INLINE_BYTES` 钳制在 `1,024..=65,536 B`），并在合法 UTF-8 字符边界截断。
- **结果完全等价**：内存索引搜索与缓存语法分析必须与冷盘扫描语义一致，允许保守多扫、严禁漏报（零假阴性）。

## 3. 使用场景（User Stories）

- 作为常驻 MCP 服务，高频响应 `batch_search`、`quick_outline`、`diff_impact`、`dep_graph` 并发请求时，需要一套在内存里实时保持新鲜的仓库目录、三元组索引与 AST 缓存，同时正确响应内部改文件和外部编辑器/Git 改动。
- 作为一次性命令行调用（`agy-fast search|outline|apply|diff-impact|dep-graph|snapshot`），希望零后台监听开销，同时复用同一套路径、编码、预算和 Git 安全规则。
- 作为 Windows 用户或自动化测试套件，频繁创建和删除临时测试仓库时，不能因为进程残留目录句柄而触发 `EBUSY` 删除失败。

## 4. 验收标准（Acceptance Criteria）

- **先监听后扫盘 & 热路径一致性**：非临时仓库在首次建目录索引前即启动文件监听，避免扫盘中途丢改动；增量脏路径遇到未知新文件时保持代际计数准确。
  - 挂钩测试：`agy-core::workspace::tests::incremental_dirty_paths_with_unknown_new_file_preserves_generations`、`node tests/run-blackbox-stress.mjs`（`S1`）
  - 真实系统目录监听（OS watcher）收到外部写入后自动触发增量失效的专项测试：`[待补测试]`
- **Windows 临时目录防句柄锁死**：位于 `std::env::temp_dir()` 下的仓库自动跳过系统目录监听（`ephemeral_temp = true`），改用并行 `(len, mtime_ns)` 差异对比，确保临时目录可随时删除不报 `EBUSY`。
  - 挂钩测试：`node tests/run-blackbox-stress.mjs`（`S1`–`S10` 全量临时目录场景）
- **写穿透同步失效**：`WorkspaceEngine::notify_paths_mutated` 同步失效对应 `FileAstCache` 并标记受影响仓库为脏（脏路径超过 `256` 自动升格全量重扫），覆盖文件删除及 `tsconfig`/清单目录变动。
  - 挂钩测试：`agy-core::workspace::tests::workspace_engine_tracks_incremental_write_through_and_deletions`、`agy-core::workspace::tests::tsconfig_extended_manifest_and_dir_dirty_events_invalidate_cleanly`
- **并发同步无死锁**：仓库同步在独立线程池执行，即使在全局 Rayon 线程池内部并发调用 `sync_if_needed` 也不会自死锁。
  - 挂钩测试：`agy-core::workspace::tests::concurrent_sync_if_needed_inside_global_rayon_pool_never_deadlocks`
- **三元组索引裁剪零漏报**：16 分片 `TrigramIndex` 对字面量、忽略大小写与正则（含量词、分支、多字符转义、嵌套 POSIX 类）均准确裁剪且零假阴性，增量更新/删除保持倒排一致。
  - 挂钩测试：`agy-core::workspace::trigram::tests::literal_and_case_insensitive_queries_prune_accurately`、`agy-core::workspace::trigram::tests::regex_soundness_handles_quantifiers_and_alternation`、`agy-core::workspace::trigram::tests::incremental_upsert_and_remove_keep_postings_consistent`、`agy-core::workspace::trigram::tests::regex_multi_char_escapes_and_nested_posix_classes_never_false_negative`
- **内存上限优雅降级与缓存淘汰**：仓库内容触及内存上限（`content_partial = true`）时平稳关闭三元组索引且热同步不再反复触发全量填充；`diff_impact` 缓存严格执行 LRU 上限。
  - 挂钩测试：`agy-core::workspace::tests::partial_content_cap_does_not_retrigger_populate_on_warm_sync`、`agy-core::workspace::tests::diff_cache_enforces_lru_cap`
  - `FileAstCache` 达到 `AST_CACHE_BUDGET_BYTES`（`64 MiB`）后的 LRU 逐出与指纹失效边界（`crates/agy-core/src/workspace/ast_cache.rs`）：`[待补测试]`
- **路径、编码、预算、进程与只读 Git 通用安全**：
  - 合法截断多字节中文/Emoji 不破坏 UTF-8；无损往返 UTF-16LE/BE BOM、UTF-8 BOM 与 GB18030/GBK；拒绝 Windows 保留设备名与不安全公共父目录推断；只读 Git 阻止写命令并注入 `--no-ext-diff`；子进程超时清理进程树不死锁。
  - 挂钩测试：`agy-core::limits::tests::clamps_inline_limits`、`agy-core::budget::tests::emoji_and_cjk_truncation_stays_valid_and_within_budget`、`agy-core::encoding::tests::round_trips_utf16le_bom_and_utf8_bom`、`agy-core::encoding::tests::preserves_utf8_bom_identity_under_gb18030_and_round_trips_utf16be_and_gbk`、`agy-core::paths::tests::infer_common_existing_dir_rejects_unsafe_common_ancestors`、`agy-core::paths::tests::windows_device_and_file_uri_checks`、`agy-core::git::tests::blocks_mutating_git_payloads_and_allows_readonly`、`agy-core::git::tests::harden_git_exec_args_avoids_empty_diff_external_and_adds_no_ext_diff`、`agy-core::process::tests::timeout_kills_process_tree_and_does_not_deadlock_on_inherited_stdout`、`node tests/run-blackbox-stress.mjs`（`S10`）

## 5. 明确不做什么（Non-Goals）

- **命令行模式不启监听或后台常驻**：一次性 CLI 调用必须保持 `ToolRuntimeConfig::workspace_engine = None`，严禁悄悄拉起后台守护进程或目录监听。
- **不在用户仓库落盘缓存文件**：所有目录表、三元组与 AST 缓存仅存于进程内存，严禁往用户项目写入 `.agy-fast` 等隐藏缓存文件。
- **L0 零语法树与零上层工具耦合**：`agy-core` 绝不直接解析源码，也不存放具体工具名、Schema 或示例。

## 6. 技术约束（Constraints）

- **核心硬上限**：`MAX_INDEXED_FILE_BYTES = 5 MiB`、`MAX_INDEXED_FILES = 50,000`、`DIRTY_PATH_PROMOTE_THRESHOLD = 256`、`MAX_WALK_DEPTH = 32`、`POSTING_SHARDS = 16`、`DEFAULT_INLINE_MAX_BYTES = 9,800`、`MIN_VERIFY_MAX_CHARS = 300`、`DEFAULT_VERIFY_MAX_CHARS = 4,000`、`DEFAULT_SEARCH_MIN_MAX_CHARS = 500`、`DEFAULT_OUTLINE_MIN_MAX_CHARS = 1,000`、`DEFAULT_ANALYZE_MIN_MAX_CHARS = 1,000`。
- **单次打开有界读文件**：`read_text_file_bounded` 直接基于已打开句柄校验类型与大小，不额外发独立预检查 `stat`。
- **依赖与安全纪律**：零 Tree-sitter 依赖、`unsafe_code = "forbid"`、生产代码零 `#[allow(...)]`。
