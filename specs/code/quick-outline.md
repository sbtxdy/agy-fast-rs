# 模块规格：代码结构大纲与 AST 引擎（`quick_outline` / `agyrs outline`）

> 负责目录：`crates/agyrs-outline/src/`

## 1. 解决什么问题（Problem）

为了找一个函数、看清公开接口或定位某个类的方法，把几千行源码整份读进上下文既慢又浪费额度。本模块提供零 LSP 依赖的多语言结构骨架提取（支持接口签名摘要与精准代码块摘取），同时作为共享的 `TreeSitterAstAnalyzer` 为搜索、改文件与影响分析提供语法检查、噪音区间和导入提取能力。

## 2. 可量化达标标准（Success Metrics）

- **多语言覆盖**：支持 **18 种 Tree-sitter 语法**（12 种代码：TS、TSX、JS、Rust、Python、Go、C、C++、Java、C#、PHP、Ruby；6 种标记/配置：HTML、CSS、JSON、TOML、YAML、Bash）与 **12 种轻量格式**（Markdown、Vue、Svelte、SQL、Diff、CSV、TSV、Makefile、Dockerfile、GDScript、Kotlin、Swift）。
- **批量、目录展开与字节预算**：单次支持 `1..=40` 个文件或目录路径（`MAX_OUTLINES = 40`）；目录路径自动遵守 `.gitignore`/`.ignore` 展开最多 `200` 个受支持文件（`MAX_DIR_OUTLINE_FILES = 200`，深度 `<= 32`、`<= 20,000` 目录、`12s` 超时，触限明示 `[incomplete dir scan: ...]`），输出严守 `maxChars`（`1,000..=inline_max_bytes`，默认 `inline_max_bytes - 500 = 9300`）。
- **单次解析复用**：共享 `analyze_bundle` 一次 Tree-sitter 解析同时产出符号表、噪音区间与导入列表，并依托 `(len, mtime_ns)` 校验复用 `FileAstCache`。

## 3. 使用场景（User Stories）

- 摸底陌生目录时，直接把目录传给 `quick_outline`（或 `agyrs outline <dir>`），默认以极省空间的 `names` 分组名录视图展示各文件公开接口（纯内部目录零公开导出时自动回退展示全部顶层符号），并可叠加 `kinds: "struct,enum,fn"` 按跨语言符号类型收窄，或显式切到 `view: "standard"` 拿精确行号。
- 接手大文件时，先看精确到行号范围的目录骨架（连同附属属性与装饰器一起算进起止行），后续精准读/改/删不会留下孤立的 `#[cfg(test)]` 或 `@Get(...)`。
- 审视模块对外契约时，开启 `exportedOnly: true` + `signatures: true` 直接拿文档摘要、函数签名与紧凑字段预览（兼容 ESM、CommonJS、Rust、Go、Python）。
- 只需看个别实现时，通过 `filter: "Parent::member"` + `includeBody: true` 直接拉取目标代码体，并在预算内尽可能多地打包能放下的代码块。

## 4. 验收标准（Acceptance Criteria）

- **全语法加载、混合编码回退与轻量扫描行号准确**：18 种 Tree-sitter 语法均可正常加载解析；12 种轻量格式正确提取章节，Vue/Svelte 等内嵌脚本的行号准确偏移到原文件行号；默认 `encoding: "auto"` 与 `batch_search` 一致按 UTF-8 → GB18030 → 有损 UTF-8 回退且 `FileAstCache` 使用统一规范化路径键，杜绝中文乱码与缓存污染；`quick_outline` 与共享 `AstAnalyzer`（`check_syntax`/`extract_noise_spans`/`extract_imports`）全入口在解析前均统一规范化 UTF-8 BOM 与 CRLF。
  - 挂钩测试：`agyrs-outline::grammar_smoke_tests::all_tree_sitter_grammars_load_and_parse`、`agyrs-outline::tests::lightweight::extracts_lightweight_formats_and_vue_shifted_ts_lines`、`agyrs-outline::tests::tool_and_render::quick_outline_auto_decodes_gb18030_and_preserves_chinese_through_workspace_ast_cache`、`node tests/run-blackbox-stress.mjs`（`S3`）
- **属性、装饰器与 `decl_line` 精确性**：Rust 外层属性（`#[...]`）与 TS/JS 装饰器（`@...`）计入符号 `start_line`、以紧凑标签展示（最多显示 2 个其余折叠）、随 `includeBody` 一并输出、不破坏文档注释摘要提取，且 `decl_line` 始终指向真正声明行。
  - 挂钩测试：`agyrs-outline::tests::outline_enhancements::b3_and_nf3_rust_attributes_extend_span_render_detail_and_preserve_docs_and_body`、`agyrs-outline::tests::outline_enhancements::b3_and_nf3_ts_js_decorators_extend_spans_render_detail_and_include_body`、`agyrs-outline::tests::audit_regressions::rust_cfg_attr_before_long_doc_block_preserves_signature_and_doc_summary`、`agyrs-outline::tests::audit_regressions::decl_line_points_to_declaration_for_decorated_annotated_and_templated_symbols`、`node tests/run-blackbox-stress.mjs`（`S10`）
- **JS/TS 双遍导出与重导出、Rust `pub use` 与 Go/Python 顶层项**：`exportedOnly` 正确识别 `export { a, b as bee, C }`、`export type { ... }`、`export default <ident>`（标记原声明符号而不捏造 `[default] default` 假条目）及 CommonJS `module.exports`/`exports.x`；提取 TS/JS barrel 重导出（`export { ... } from`、`export type { ... } from`、`export * from`、`export * as ns from`）与 Rust `pub use` 为 `[reexport]`；Go 提取包级 `var`（`[var]`），Python 提取模块级大写常量（`[const]`）与带类型标注变量（`[var]`）。
  - 挂钩测试：`agyrs-outline::tests::outline_enhancements::b8_ts_js_exported_only_covers_export_clauses_default_ident_and_commonjs`、`agyrs-outline::tests::outline_enhancements::b9_extracts_go_package_vars_and_python_module_constants`、`agyrs-outline::tests::outline_enhancements::extracts_ts_js_barrel_reexports_and_rust_pub_use_without_private_use`、`agyrs-outline::tests::audit_regressions::js_ts_destructured_exports_aliased_exports_bracket_cjs_and_cjs_class_kind`、`agyrs-outline::tests::audit_regressions::go_const_multi_name_blank_skip_and_generic_receiver_filter`、`node tests/run-blackbox-stress.mjs`（`S10`）
- **过滤匹配、签名准确性、紧凑字段预览与代码体装箱**：`filter` 支持 `Parent.member`/`Parent::member` 限定名、`/regex/` 显式正则与简单 `a|b` 多项或匹配，而以 `/` 开头的路径字面量以及含 `#[...]`/`()`/`*` 等代码符号字面量均按大小写不敏感子串匹配；`signatures` 正确处理 Vue/Svelte 容器标签与 `<script lang="ts">` 内联类型、HTML 内嵌 `<script>` 多行函数及多行 JSON 键，且紧凑字段预览优先于函数签名降级；`includeBody` 与 `signatures` 同时开启时给出优先级提示，遇超预算大块跳过并继续打包后续可容纳小块，页脚仅列出真正未展开的符号。
  - 挂钩测试：`agyrs-outline::tests::audit_regressions::filter_treats_path_literals_as_substring_and_slash_regex_as_regex`、`agyrs-outline::tests::audit_regressions::filter_matches_code_symbol_literals_without_regex_misinterpretation`、`agyrs-outline::tests::audit_regressions::signatures_handle_vue_svelte_ts_generics_html_scripts_and_multiline_json`、`agyrs-outline::tests::outline_enhancements::b13_include_body_skips_oversized_blocks_and_packs_subsequent_small_blocks`、`agyrs-outline::tests::rich_filter_and_fields::f4_compact_field_previews_cover_languages_fold_overflow_and_degrade_before_fn_sigs`、`agyrs-outline::tests::tool_and_render::quick_outline_supports_signatures_and_include_body_with_merging_and_budget`、`node tests/run-blackbox-stress.mjs`（`S9`、`S10`）
- **共享 `AstAnalyzer` 契约（语法检查、噪音区间、导入提取）**：
  - `check_syntax` 准确区分正常、语法错误与不支持语言（含 Vue/Svelte `<script>` 块并精确偏移原文件行号），能越过前导合法项精确定位未闭合括号。
  - `extract_noise_spans` 在 CRLF 与 BOM 下准确划分注释、字符串与模板字面量区间（含 Vue/Svelte 的 `<template>` HTML 注释与 `<style>` CSS 注释）。
  - `extract_imports` 覆盖主流语言，并为 Rust 限定路径产出 `kind: "path"` 同时过滤 `Self`/`std`/`core`/`alloc` 与基础类型误报。
  - 挂钩测试：`agyrs-outline::tests::ast_analysis::check_syntax_reports_clean_broken_and_unsupported_paths`、`agyrs-outline::tests::ast_analysis::check_syntax_pinpoints_unclosed_delimiters_past_leading_items`、`agyrs-outline::tests::ast_analysis::extract_noise_spans_handles_comments_strings_templates_and_crlf`、`agyrs-outline::tests::ast_analysis::ast_analyzer_handles_utf8_bom_across_syntax_noise_imports_and_bundle`、`agyrs-outline::tests::ast_analysis::vue_and_svelte_check_syntax_and_extract_noise_spans_across_script_template_and_style`、`agyrs-outline::tests::ast_analysis::extract_imports_covers_ts_rust_python_go_c_java_csharp_php_ruby_and_vue`、`agyrs-outline::tests::ast_analysis::b2_extract_imports_captures_rust_qualified_paths_and_filters_false_positives`、`agyrs-outline::tests::audit_regressions::rust_leading_double_colon_stdlib_paths_are_filtered_from_imports`、`node tests/run-blackbox-stress.mjs`（`S10`）
- **路径安全校验、严格入参校验与多文件预算保护**：按段拒绝含控制字符（`\0`/`\r`/`\n`）、Windows 盘符相对路径和系统保留设备名的非法路径，不牵连同批合法兄弟文件；拒绝未知参数键（带拼写建议，保留 `toolSummary` 与 `outlines`/`files` 兼容别名）及错误类型参数；40 文件上限与 UTF-8 Emoji 截断安全；深层多文件自动提取公共父目录以节省预算（同批混入空目录/报错等静态条目时不破坏其余已解析源码文件的 `[Base: "..."]` 折叠）。
  - 挂钩测试：`agyrs-outline::tests::tool_and_render::parse_quick_outline_from_json_validates_aliases_priority_and_unsafe_paths`、`agyrs-outline::tool::strict_arg_tests::quick_outline_rejects_unknown_keys_and_bad_types_but_allows_aliases_and_tool_summary`、`agyrs-outline::tests::tool_and_render::quick_outline_enforces_40_file_budget_and_utf8_emoji_safety`、`agyrs-outline::tests::tool_and_render::quick_outline_extracts_common_base_dir_for_deep_multi_file_paths`、`agyrs-outline::tests::dir_and_kinds::common_base_dir_survives_mixed_static_targets_in_standard_and_names_views`、`agyrs-outline::tests::tool_and_render::run_quick_outline_request_executes_typed_request_and_enforces_limits`、`node tests/run-blackbox-stress.mjs`（`S9`、`S10`）
- **嵌套容器、多语言注解与 C/C++ 预处理块覆盖**：支持 Rust `mod`、TS `namespace`、Python 嵌套类、C++/Java/C# 多层嵌套容器（统一遵循 `MAX_CONTAINER_DEPTH = 8`）、Kotlin/Swift 同行 `@...` 注解与深层缩进声明，以及 C/C++ 头文件守卫与条件编译分支内的符号提取，末尾换行不虚增 `end_line` 或输出幽灵空行。
  - 挂钩测试：`agyrs-outline::tests::audit_regressions::nested_containers_extract_items_in_rust_mod_ts_namespace_and_python_classes`、`agyrs-outline::tests::ts_symbols::extracts_deeply_nested_cpp_namespaces_and_java_csharp_nested_classes`、`agyrs-outline::tests::ts_symbols::b10_extracts_c_and_cpp_symbols_inside_header_guards_and_preproc_branches`、`agyrs-outline::tests::lightweight::extracts_kotlin_and_swift_inline_annotations_and_deeply_indented_methods`、`agyrs-outline::tests::rich_filter_and_fields::b7_trailing_newline_does_not_inflate_symbol_end_line_or_emit_ghost_body_line`

- **目录展开、自适应 `names` 视图与跨语言 `kinds` 过滤**：`paths` 支持目录及目录与文件混传（按确定性有序 DFS 遵循 `.gitignore`/`.ignore`、跳过默认忽略目录/符号链接/临时文件/锁文件，Windows 大小写归一化去重，超 `200` 文件或 `4,000` 候选触限稳定确定截断并输出 `[incomplete dir scan: ...]` 且不吞后续显式文件，外部目录保留子路径）；`view` 支持 `auto`（文件走 `standard`、目录默认 `names` 分组名录并聚焦导出，目录零导出且回退有命中时自动展示全部符号，透传 Rust 固有 `impl` 公开方法为 `Type.method`）、`names` 与 `standard`，并按 `includeBody > signatures > view > auto` 保持 MCP 与 CLI 优先级和提示一致；`kinds` 兼容逗号串与字符串数组、自动归一化 `fn`/`function`/`mod`/`module`/`iface`/`const`/`var`/`reexport` 跨语言同义词（保持 `method` 独立，0 匹配时在空结果提示中列出当前文件/目录实际存在的 `available kinds: ...`）并与 `filter`/`signatures`/`includeBody` 自由组合。
  - 挂钩测试：`agyrs-outline::tests::dir_and_kinds::directory_paths_expand_respect_ignores_and_deduplicate`、`agyrs-outline::tests::dir_and_kinds::directory_scan_enforces_file_cap_with_incomplete_banner`、`agyrs-outline::tests::dir_and_kinds::directory_scan_candidate_cap_is_deterministic_in_dfs_order`、`agyrs-outline::tests::dir_and_kinds::view_auto_names_and_standard_modes_with_zero_export_fallback`、`agyrs-outline::tests::dir_and_kinds::names_view_respects_tight_char_and_byte_budget`、`agyrs-outline::tests::dir_and_kinds::kinds_filter_normalizes_aliases_and_composes_with_filter_and_modes`、`agyrs-outline::tests::dir_and_kinds::kinds_filter_keeps_method_independent_and_lists_available_kinds_on_zero_match`、`agyrs-outline::tests::dir_and_kinds::review_regressions_cap_dedup_empty_dir_impl_exports_and_external_dirs`、`agyrs-outline::tool::strict_arg_tests::quick_outline_validates_view_and_kinds_parameters`、`node tests/run-blackbox-stress.mjs`（`S9`）
- **行号区间过滤（`startLine` / `endLine`）与超大文件大纲续翻**：支持 1-based 可单边省略的 `startLine`/`endLine` 按相交区间筛选符号并复用 `FileAstCache`；跨区间大容器（`decl_line` 在区间外）在有子成员命中时仅保留为缩进祖先，区间落在容器空档时 `includeBody` 亦仅输出外层大纲锚点与提示而不倾倒整块容器正文；传行号时禁用导出优先跳采并按行号连续打包，顶层与嵌套省略页脚仅在确实推进且能筛掉已展示项时保留 `startLine=<N>` 续翻提示（否则引导使用 `filter`/`endLine`，杜绝原地死循环）；`QualifiedPath` 预排同步受行号约束；超过文件总行数返回含文件行数的友好空匹配说明；`paths` 含目录且传行号时明确报错拒绝；严格校验 `>= 1` 与 `startLine <= endLine`（附蛇形别名拼写建议）。
  - 挂钩测试：`agyrs-outline::tests::line_range::line_range_filters_overlapping_symbols_and_keeps_wide_container_as_ancestor_only`、`agyrs-outline::tests::line_range::line_range_pagination_footers_guide_next_start_line_for_top_level_and_nested`、`agyrs-outline::tests::line_range::line_range_composes_with_qualified_path_kinds_out_of_bounds_and_rejects_directories`、`agyrs-outline::tests::line_range::nested_omission_suppresses_non_advancing_start_line_hint_and_allows_advancing_one`、`agyrs-outline::tests::line_range::include_body_on_wide_container_gap_keeps_anchor_without_dumping_container_body`

## 5. 明确不做什么（Non-Goals）

- **不做跨文件类型推导或宏展开**：纯语法级提取，零 LSP、零编译器调用。
- **不在 `quick_outline` 中叠加 `imports` 列表参数**：跨文件导入与依赖分析由 `dep_graph` 专职负责，保持工具 Schema 精简。
- **不做整文件全文倾倒**：本模块只做受预算约束的结构导航与定向代码体提取，整份顺序阅读交给文件读取工具。
- **不把 `method` 并入 `fn|func|function|def` 同义词**：保留单独筛选顶层函数与类/receiver 方法的能力；改以 `kinds` 过滤 0 匹配时列出 `available kinds: ...` 并在帮助/Schema 中明示 `method` 来消除跨语言困惑。

## 6. 技术约束（Constraints）

- **渲染模式互斥与按需降级**：`Auto`、`Standard`、`Names`、`Signatures`、`IncludeBody` 五种 `OutlineRenderMode` 严格互斥；签名降级层（`LazySignatureSource`）仅在预算吃紧时按需构造。
- **星型隔离**：仅 `agyrs-mcp`（及各 crate 的 `[dev-dependencies]`）允许链接 `agyrs-outline`，其余功能 crate 一律经 `agyrs_core::AstAnalyzer` 调用。
- **解析器线程本地池化**：Tree-sitter `Parser` 按语言在 `thread_local!` 池化复用，避免重复装载语法开销。
