# 模块规格：改动影响与静态依赖图（`diff_impact`、`dep_graph`）

> 负责目录：`crates/agyrs-analyze/src/`

## 1. 解决什么问题（Problem）

在重构模块或合并分支前，如果不开重型 LSP，传统做法只能手工看 `git diff` 再拿正则满仓搜，既容易漏掉构造函数、Rust 限定路径、JS/TS monorepo 工作区和未跟踪新文件，又容易被无关噪音淹没。本模块提供两项零 LSP 静态分析：一是精准识别签名破坏性改动与跨文件调用方波及面（`diff_impact`），二是解析双向文件依赖并定位焦点相关循环依赖（`dep_graph`）。

## 2. 可量化达标标准（Success Metrics）

- **输入与输出硬上限**：
  - `diff_impact`：`paths <= 40`、`maxCallersPerSymbol` `1..=30`（默认 `8`）、`MAX_AST_FILES = 80`、`maxChars >= 1,000`。
  - `dep_graph`：`paths <= 20`、`depth` `1..=5`（默认 `1`）、`MAX_FOCUS_FILES = 60`、`MAX_SCAN_FILES = 10,000`、`MAX_KNOWN_FILES = 20,000`、`maxChars >= 1,000`。
- **常驻热态加速**：`diff_impact` 命中基于 Git 状态指纹的验证缓存，调用方扫描复用 `dep_graph` 已缓存的新鲜 `ImportResolver`（`cached_resolver_if_fresh`）并把构造函数目标所属类名纳入三元组索引剪枝；`dep_graph` 在 `CachedRepoDepGraph` 中以 `Arc<Vec<ImportedModule>>` 增量复用与跨 `FileAstCache` 零重解析重建（仅文件集变动时经 `with_updated_known_files` 增量更新 `ImportResolver`），同时按代际键缓存渲染结果且无并发死锁。
- **Windows 零 packfile 句柄锁泄漏**：纯 Rust `gix-odb` 对象库在读完所需 blob 后立即释放，避免后续 `git gc` 或清理临时仓库遭遇 Windows mmap 锁。

## 3. 使用场景（User Stories）

- 代码评审或交接前，执行 `diff_impact --base main...WORKTREE`，一眼看清新增、删除与 `[SIG CHANGED]` 破坏性签名改动（含未跟踪新源码文件），并在紧预算下优先展示高风险改动与真实跨文件调用方。
- 规划跨模块重构前，运行 `dep_graph` 看清某个文件依赖谁、被谁依赖，支持 Rust 限定路径、JS/TS monorepo 与 `tsconfig.json` `references`/`extends`、Python/Go/C/C++，并在输出顶部优先展示 `## Focus Nodes` 再给焦点作用域内的 `## Cycles`。

## 4. 验收标准（Acceptance Criteria）

### `diff_impact`
- **基准范围校验与 Git 安全**：支持 `ref`、`a..b`、`a...b` 与 `<ref>...WORKTREE`；拦截 Git 参数注入；拒绝 `staged: true` 与区间/`...WORKTREE` 混用；兼容 `diff.mnemonicPrefix=true` 及大锁文件跳过。
  - 挂钩测试：`agyrs-analyze::tests::diff_impact::validates_git_base_refs_and_blocks_flag_injection`、`agyrs-analyze::tests::diff_impact_ext::validates_three_dot_worktree_base_ref_and_lockfile_pathspecs`、`agyrs-analyze::tests::diff_impact_ext::diff_impact_handles_mnemonic_prefix_large_lockfile_and_over_12_symbols_warning`、`node tests/run-blackbox-stress.mjs`（`S9`）
- **ODB 读取、指纹缓存与未跟踪新文件合成**：优先用 `gix-odb` 读历史 blob（读完立即释放句柄）并在必要时透明回退 `git cat-file --batch`；按 Git 状态指纹缓存结果；把未跟踪的非二进制、非锁文件源码自动合成为 `+` 新增符号，仅剩非 AST/超大/超上限未跟踪文件时给出准确提示（不误导用户去 `git add` 非代码文件），同时在调用方扫描中排除锁文件与非代码文档/配置，并拦截 Windows 盘符相对路径。
  - 挂钩测试：`agyrs-analyze::tests::diff_impact::diff_impact_detects_sig_changes_add_remove_callers_staged_and_rejects_hostile_base`、`agyrs-analyze::tests::diff_impact::diff_impact_skips_lockfiles_and_filters_doc_config_from_caller_scans`、`agyrs-analyze::tests::diff_impact_new::diff_impact_includes_untracked_code_files_in_changed_symbols`、`agyrs-analyze::tests::diff_impact_fixes::diff_impact_reports_accurate_hint_for_non_ast_untracked_files_only`、`agyrs-analyze::tests::diff_impact_fixes::diff_impact_rejects_windows_drive_relative_and_control_char_paths`、`agyrs-analyze::diff_impact::odb::tests::git_state_fingerprint_tracks_branch_updates_and_rejects_complex_refs`、`node tests/run-blackbox-stress.mjs`（`S5`、`S10`）
- **精确签名 vs 函数体区分与构造函数调用追踪**：仅改函数体（含 Rust 生命周期标注与 Python 多行装饰器场景）绝不误报 `[SIG CHANGED]`；准确追踪构造函数调用（`Type::new`、Python `ClassName(`、TS/JS `new ClassName(`），`kind == "path"` 不误被导入行压制，高频噪音破坏符号标记 `[skipped: noise name]`，紧预算下优先保住破坏性改动与调用方。
  - 挂钩测试：`agyrs-analyze::tests::diff_impact::diff_impact_preserves_breaking_changes_and_callers_under_tight_budget`、`agyrs-analyze::tests::diff_impact_ext::diff_impact_rust_lifetime_body_edit_is_not_sig_changed_and_python_multiline_decorator_works`、`agyrs-analyze::tests::diff_impact_new::diff_impact_scans_rust_python_ts_constructors_and_marks_noise_skipped`、`node tests/run-blackbox-stress.mjs`（`S9`、`S10`）

### `dep_graph`
- **多语言与 Monorepo 依赖解析**：支持 JS/TS（`package.json` workspaces、`pnpm-workspace.yaml`、根目录与子包 `tsconfig.json`/`jsconfig.json` 含 `references`/`extends`/`${configDir}`、`.d.ts`，且从子包目录调用时向上追溯所属 workspace 根）、Rust（`mod`/`crate`/workspace 跨 crate 及 `kind: "path"` 限定路径且不污染 `External`）、Python、Go（含多语言混仓子目录 `go.mod`）、C/C++、Vue/Svelte。
  - 挂钩测试：`agyrs-analyze::tests::dep_resolve::resolves_tsconfig_references_extends_and_dts_files`、`agyrs-analyze::tests::dep_resolve::dep_graph_resolves_js_ts_monorepo_workspaces_and_pnpm_workspace`、`agyrs-analyze::tests::dep_resolve::dep_graph_resolves_subdirectory_and_multi_module_go_mod`、`agyrs-analyze::tests::dep_resolve::resolves_rust_qualified_path_imports_without_polluting_externals`、`agyrs-analyze::tests::dep_graph_fixes::dep_graph_discovers_subpackage_tsconfigs_with_config_dir_without_root_references`、`agyrs-analyze::tests::dep_graph_fixes::dep_graph_promotes_js_subpackage_cwd_to_enclosing_pnpm_and_npm_workspace_root`、`agyrs-analyze::tests::dep_graph_fixes::dep_graph_rejects_windows_drive_relative_and_control_char_paths`、`node tests/run-blackbox-stress.mjs`（`S6`、`S9`、`S10`）
- **按需正向扫图、焦点环路与无死锁缓存**：`direction: "deps"` 仅解析前向可达子图；Tarjan SCC 环路检测严格限定在焦点相关范围内（`rdeps` 模式不输出无关环），且 `## Focus Nodes` 永远排在 `## Cycles` 之前；全局 Rayon 线程池内并发访问缓存无死锁，且 `Deps`/`Both`/`Rdeps` 全路径在重获锁写回前均校验 `catalog_generation`/`manifest_generation`/`synced_content_generation`/`rendered_generation`，阻止旧代际并发覆盖新边表。
  - 挂钩测试：`agyrs-analyze::tests::dep_graph::tarjan_scc_identifies_cycles_and_singletons`、`agyrs-analyze::tests::dep_graph::dep_graph_handles_ts_cycles_paths_depth_and_external_deps`、`agyrs-analyze::tests::dep_graph_ext::dep_graph_deps_scans_only_reachable_subgraph_and_filters_unrelated_cycles`、`agyrs-analyze::tests::dep_graph_ext::dep_graph_scopes_cycles_to_focus_and_renders_focus_before_cycles`、`agyrs-analyze::dep_graph::cache::tests::concurrent_dep_graph_cached_on_global_rayon_pool_never_deadlocks`、`agyrs-analyze::dep_graph::cache::tests::both_and_rdeps_stale_writeback_aborts_when_content_or_rendered_generation_advances`、`node tests/run-blackbox-stress.mjs`（`S9`、`S10`）
- **超 60 文件目录确定性焦点截取与 `.antigravityignore` 过滤**：当 `dep_graph` 目标目录包含超过 `MAX_FOCUS_FILES`（`60`）个文件时，冷盘与热索引两条路径均按字典序确定性选取前 `60` 个焦点文件，避免遍历顺序造成结果漂移；仓库遍历自动遵守 `.gitignore`/`.ignore`/`.antigravityignore`。
  - 挂钩测试：`agyrs-analyze::dep_graph::tests::dep_graph_cold_directory_focus_is_deterministic_beyond_60_files`、`agyrs-analyze::tests::dep_graph::dep_graph_respects_antigravityignore`

### 共享跨仓库保护与严格参数校验
- **外部绝对路径推断、跨仓混传拦截与未知键/类型校验**：所有目标路径均为 `base_cwd` 外部绝对路径时，通过 `infer_common_existing_dir` 安全推断目标仓库根（拒绝根目录/HOME/Temp），混传多个不同仓库路径时明确报错提示 `Pass 'cwd' pointing to the target repository root.`；`diff_impact` 与 `dep_graph` 均严格拦截未知参数键（带拼写建议，放行 `toolSummary`）与错误标量类型。
  - 挂钩测试：`agyrs-analyze::tests::dep_graph_ext::dep_graph_accepts_absolute_paths_outside_base_cwd_and_hints_on_cross_repo`、`agyrs-analyze::tests::diff_impact_new::diff_impact_accepts_absolute_paths_outside_base_cwd_and_hints_on_cross_repo`、`agyrs-analyze::tests::diff_impact::diff_impact_request_enforces_constraints_and_runs_typed_request`、`agyrs-analyze::diff_impact::strict_arg_tests::diff_impact_rejects_unknown_keys_and_bad_types`、`agyrs-analyze::dep_graph::strict_arg_tests::dep_graph_rejects_unknown_keys_and_bad_types`、`node tests/run-blackbox-stress.mjs`（`S10`）

## 5. 明确不做什么（Non-Goals）

- **不做编译器/LSP 级类型推导调用图**：调用方与依赖边基于语法和 AST 静态分析，动态派发、反射及过程宏生成代码不在覆盖范围内。
- **不隐藏真实的双向循环依赖**：焦点与深度范围内的真实模块互引（如 Rust 兄弟模块互相导入）必须如实报告（仅过滤 Rust 直接父子模块间的结构性互引，避免 `mod`/`super::` 噪音）。

## 6. 技术约束（Constraints）

- **C 语法库隔离**：`agyrs-analyze` 严禁在 `[dependencies]` 依赖 `agyrs-outline`，全部 AST 能力通过 `Arc<dyn agyrs_core::AstAnalyzer>` 获取。
- **强类型请求单一真源**：`DiffImpactRequest` 与 `DepGraphRequest` 由 MCP JSON 解析与 CLI 子命令共同复用。
- **Windows 句柄安全**：`gix_odb::Store` 读完即丢弃，严禁跨请求持有长生命周期 packfile 内存映射。
