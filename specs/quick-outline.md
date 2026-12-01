# 模块规格：代码结构大纲与 AST 引擎（`quick_outline` / `agy-fast outline`）

> 状态：现状基准（v0.4.0）
> 负责目录：`crates/agy-outline/src/`

## 1. 解决什么问题（Problem）

为了找一个函数、看清公开接口或定位某个类的方法，把几千行源码整份读进上下文既慢又浪费额度。本模块提供零 LSP 依赖的多语言结构骨架提取（支持接口签名摘要与精准代码块摘取），同时作为共享的 `TreeSitterAstAnalyzer` 为搜索、改文件与影响分析提供语法检查、噪音区间和导入提取能力。

## 2. 可量化达标标准（Success Metrics）

- **多语言覆盖**：支持 **18 种 Tree-sitter 语法**（12 种代码：TS、TSX、JS、Rust、Python、Go、C、C++、Java、C#、PHP、Ruby；6 种标记/配置：HTML、CSS、JSON、TOML、YAML、Bash）与 **12 种轻量格式**（Markdown、Vue、Svelte、SQL、Diff、CSV、TSV、Makefile、Dockerfile、GDScript、Kotlin、Swift）。
- **批量与字节预算**：单次支持 `1..=40` 个文件（`MAX_OUTLINES = 40`），输出严守 `maxChars`（`1,000..=inline_max_bytes`，默认 `inline_max_bytes - 500 = 9300`）。
- **单次解析复用**：共享 `analyze_bundle` 一次 Tree-sitter 解析同时产出符号表、噪音区间与导入列表，并依托 `(len, mtime_ns)` 校验复用 `FileAstCache`。

## 3. 使用场景（User Stories）

- 接手大文件时，先看精确到行号范围的目录骨架（连同附属属性与装饰器一起算进起止行），后续精准读/改/删不会留下孤立的 `#[cfg(test)]` 或 `@Get(...)`。
- 审视模块对外契约时，开启 `exportedOnly: true` + `signatures: true` 直接拿文档摘要、函数签名与紧凑字段预览（兼容 ESM、CommonJS、Rust、Go、Python）。
- 只需看个别实现时，通过 `filter: "Parent::member"` + `includeBody: true` 直接拉取目标代码体，并在预算内尽可能多地打包能放下的代码块。

## 4. 验收标准（Acceptance Criteria）

- **全语法加载与轻量扫描行号准确**：18 种 Tree-sitter 语法均可正常加载解析；12 种轻量格式正确提取章节，Vue 等内嵌脚本（如 `<script lang="ts">`）的行号准确偏移到原文件行号；解析前统一规范化 UTF-8 BOM 与 CRLF。
  - 挂钩测试：`agy-outline::grammar_smoke_tests::all_tree_sitter_grammars_load_and_parse`、`agy-outline::tests::lightweight::extracts_lightweight_formats_and_vue_shifted_ts_lines`、`node tests/run-blackbox-stress.mjs`（`S3`）
- **属性、装饰器与 `decl_line` 精确性**：Rust 外层属性（`#[...]`）与 TS/JS 装饰器（`@...`）计入符号 `start_line`、以紧凑标签展示（最多显示 2 个其余折叠）、随 `includeBody` 一并输出、不破坏文档注释摘要提取，且 `decl_line` 始终指向真正声明行。
  - 挂钩测试：`agy-outline::tests::outline_enhancements::b3_and_nf3_rust_attributes_extend_span_render_detail_and_preserve_docs_and_body`、`agy-outline::tests::outline_enhancements::b3_and_nf3_ts_js_decorators_extend_spans_render_detail_and_include_body`、`agy-outline::tests::audit_regressions::rust_cfg_attr_before_long_doc_block_preserves_signature_and_doc_summary`、`agy-outline::tests::audit_regressions::decl_line_points_to_declaration_for_decorated_annotated_and_templated_symbols`、`node tests/run-blackbox-stress.mjs`（`S10`）
- **JS/TS 双遍导出识别与 Go/Python 顶层项**：`exportedOnly` 正确识别 `export { a, b as bee, C }`、`export type { ... }`、`export default <ident>`（标记原声明符号而不捏造 `[default] default` 假条目）及 CommonJS `module.exports`/`exports.x`；Go 提取包级 `var`（`[var]`），Python 提取模块级大写常量（`[const]`）与带类型标注变量（`[var]`）。
  - 挂钩测试：`agy-outline::tests::outline_enhancements::b8_ts_js_exported_only_covers_export_clauses_default_ident_and_commonjs`、`agy-outline::tests::outline_enhancements::b9_extracts_go_package_vars_and_python_module_constants`、`agy-outline::tests::audit_regressions::js_ts_destructured_exports_aliased_exports_bracket_cjs_and_cjs_class_kind`、`agy-outline::tests::audit_regressions::go_const_multi_name_blank_skip_and_generic_receiver_filter`、`node tests/run-blackbox-stress.mjs`（`S10`）
- **过滤匹配、紧凑字段预览与代码体装箱**：`filter` 支持 `Parent.member`/`Parent::member` 限定名与 `/regex/` 正则，而以 `/` 开头的路径字面量按普通子串匹配；`signatures` 下紧凑字段预览优先于函数签名降级；`includeBody` 遇到超预算大块时跳过它并继续打包后续放得下的小块，页脚仅列出真正未展开的符号。
  - 挂钩测试：`agy-outline::tests::audit_regressions::filter_treats_path_literals_as_substring_and_slash_regex_as_regex`、`agy-outline::tests::outline_enhancements::b13_include_body_skips_oversized_blocks_and_packs_subsequent_small_blocks`、`agy-outline::tests::rich_filter_and_fields::f4_compact_field_previews_cover_languages_fold_overflow_and_degrade_before_fn_sigs`、`node tests/run-blackbox-stress.mjs`（`S9`、`S10`）
- **共享 `AstAnalyzer` 契约（语法检查、噪音区间、导入提取）**：
  - `check_syntax` 准确区分正常、语法错误与不支持语言，能越过前导合法项精确定位未闭合括号。
  - `extract_noise_spans` 在 CRLF 下准确划分注释、字符串与模板字面量区间。
  - `extract_imports` 覆盖主流语言，并为 Rust 限定路径产出 `kind: "path"` 同时过滤 `Self`/`std`/`core`/`alloc` 与基础类型误报。
  - 挂钩测试：`agy-outline::tests::ast_analysis::check_syntax_reports_clean_broken_and_unsupported_paths`、`agy-outline::tests::ast_analysis::check_syntax_pinpoints_unclosed_delimiters_past_leading_items`、`agy-outline::tests::ast_analysis::extract_noise_spans_handles_comments_strings_templates_and_crlf`、`agy-outline::tests::ast_analysis::extract_imports_covers_ts_rust_python_go_c_java_csharp_php_ruby_and_vue`、`agy-outline::tests::ast_analysis::b2_extract_imports_captures_rust_qualified_paths_and_filters_false_positives`、`agy-outline::tests::audit_regressions::rust_leading_double_colon_stdlib_paths_are_filtered_from_imports`、`node tests/run-blackbox-stress.mjs`（`S10`）
- **路径安全校验与多文件预算保护**：按段拒绝含控制字符（`\0`/`\r`/`\n`）、Windows 盘符相对路径和系统保留设备名的非法路径，不牵连同批合法兄弟文件；40 文件上限与 UTF-8 Emoji 截断安全；深层多文件自动提取公共父目录以节省预算。
  - 挂钩测试：`agy-outline::tests::tool_and_render::parse_quick_outline_from_json_validates_aliases_priority_and_unsafe_paths`、`agy-outline::tests::tool_and_render::quick_outline_enforces_40_file_budget_and_utf8_emoji_safety`、`agy-outline::tests::tool_and_render::quick_outline_extracts_common_base_dir_for_deep_multi_file_paths`、`agy-outline::tests::tool_and_render::run_quick_outline_request_executes_typed_request_and_enforces_limits`、`node tests/run-blackbox-stress.mjs`（`S9`、`S10`）
- **嵌套容器与 C/C++ 预处理块覆盖**：支持 Rust `mod`、TS `namespace`、Python 嵌套类以及 C/C++ 头文件守卫与条件编译分支内的符号提取，末尾换行不虚增 `end_line` 或输出幽灵空行。
  - 挂钩测试：`agy-outline::tests::audit_regressions::nested_containers_extract_items_in_rust_mod_ts_namespace_and_python_classes`、`agy-outline::tests::ts_symbols::b10_extracts_c_and_cpp_symbols_inside_header_guards_and_preproc_branches`、`agy-outline::tests::rich_filter_and_fields::b7_trailing_newline_does_not_inflate_symbol_end_line_or_emit_ghost_body_line`

## 5. 明确不做什么（Non-Goals）

- **不做跨文件类型推导或宏展开**：纯语法级提取，零 LSP、零编译器调用。
- **不做整文件全文倾倒**：本模块只做受预算约束的结构导航与定向代码体提取，整份顺序阅读交给文件读取工具。

## 6. 技术约束（Constraints）

- **渲染模式互斥与按需降级**：`Standard`、`Signatures`、`IncludeBody` 三种 `OutlineRenderMode` 严格互斥；签名降级层（`LazySignatureSource`）仅在预算吃紧时按需构造。
- **星型隔离**：仅 `agy-mcp`（及各 crate 的 `[dev-dependencies]`）允许链接 `agy-outline`，其余功能 crate 一律经 `agy_core::AstAnalyzer` 调用。
- **解析器线程本地池化**：Tree-sitter `Parser` 按语言在 `thread_local!` 池化复用，避免重复装载语法开销。
