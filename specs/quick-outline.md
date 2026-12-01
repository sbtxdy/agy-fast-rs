# Spec: Structural Outlines & AST Analyzer (`quick_outline` / `agy-fast outline`)

> Status: Active Baseline (v0.4.0)
> Domain: `crates/agy-outline/src/`

## 1. Problem Statement

Reading entire large source files (>800 lines) just to discover symbols, public APIs, or a single method body wastes context tokens and turns. `quick_outline` provides a zero-LSP, multi-language structural skeleton (plus optional API signatures and targeted body extraction) and supplies the shared `TreeSitterAstAnalyzer` backing `batch_search`, `apply_edits`, and `agy-analyze`.

## 2. Success Metrics

- **Language breadth**: Supports **18 Tree-sitter languages** (12 code: TS, TSX, JS, Rust, Python, Go, C, C++, Java, C#, PHP, Ruby; 6 markup/config: HTML, CSS, JSON, TOML, YAML, Bash) and **12 lightweight formats** (Markdown, Vue, Svelte, SQL, Diff, CSV, TSV, Makefile, Dockerfile, GDScript, Kotlin, Swift).
- **Batch & budget bounds**: Accepts `1..=40` paths per call (`MAX_OUTLINES = 40`) within `maxChars` (`1_000..=inline_max_bytes`, default `inline_max_bytes - 500 = 9300`).
- **Single-parse efficiency**: Shared `analyze_bundle` extracts symbols, noise spans, and imports in a single Tree-sitter parse; outline results reuse `FileAstCache` validated by `(len, mtime_ns)`.

## 3. User Stories

- As an agent onboarding onto a large file, I want exact symbol line ranges (including attached attributes/decorators) so subsequent edits or deletes never leave orphaned `#[cfg(test)]` or `@Get(...)` annotations behind.
- As an agent inspecting a module's public contract, I want `exportedOnly: true` + `signatures: true` to return doc summaries, signatures, and compact struct/class/interface fields across ESM, CommonJS, Rust, Go, and Python.
- As an agent fetching specific implementations, I want `filter: "Parent::member"` + `includeBody: true` to pull exact code bodies and pack as many fitting blocks as possible within budget.

## 4. Acceptance Criteria (Spec-Anchored)

- **Grammar & lightweight coverage**: All 18 Tree-sitter grammars load and parse cleanly; lightweight scanners extract sections and shift embedded script lines (e.g. Vue `<script lang="ts">`) to accurate file line numbers; UTF-8 BOM and CRLF are normalized before parsing.
  - Anchor: `agy-outline::grammar_smoke_tests::all_tree_sitter_grammars_load_and_parse`, `tests::lightweight::extracts_lightweight_formats_and_vue_shifted_ts_lines`, `S3`
- **Attributes, decorators & `decl_line` accuracy**: Rust outer attributes (`#[...]`) and TS/JS class/method decorators (`@...`) extend symbol `start_line`, appear as compact tags in symbol detail (up to 2 shown, remainder folded), stay included in `includeBody`, and preserve doc comment extraction while `decl_line` points to the actual declaration line.
  - Anchor: `agy-outline::tests::outline_enhancements::{b3_and_nf3_rust_attributes_extend_span_render_detail_and_preserve_docs_and_body, b3_and_nf3_ts_js_decorators_extend_spans_render_detail_and_include_body}`, `audit_regressions::{rust_cfg_attr_before_long_doc_block_preserves_signature_and_doc_summary, decl_line_points_to_declaration_for_decorated_annotated_and_templated_symbols}`, `S10` (`#3`, `NF3`)
- **Two-pass JS/TS exports & Go/Python top-level items**: `exportedOnly` recognizes `export { a, b as bee, C }`, `export type { ... }`, `export default <ident>` (marking the declared symbol without fabricating a fake `[default] default`), and CommonJS `module.exports` / `exports.x`. Go extracts package-level `var` (`[var]`); Python extracts module-level uppercase constants (`[const]`) and typed assignments (`[var]`).
  - Anchor: `agy-outline::tests::outline_enhancements::{b8_ts_js_exported_only_covers_export_clauses_default_ident_and_commonjs, b9_extracts_go_package_vars_and_python_module_constants}`, `audit_regressions::{js_ts_destructured_exports_aliased_exports_bracket_cjs_and_cjs_class_kind, go_const_multi_name_blank_skip_and_generic_receiver_filter}`, `S10` (`#8`, `#9`)
- **Filter matching & body budget packing**: `filter` matches `Parent.member` / `Parent::member` qualified names and `/regex/` patterns, while treating leading-`/` path literals as plain substrings. In `includeBody` mode, encountering an oversized block skips it and continues packing subsequent fitting blocks; the footer lists only truly unexpanded symbols.
  - Anchor: `agy-outline::tests::audit_regressions::filter_treats_path_literals_as_substring_and_slash_regex_as_regex`, `outline_enhancements::b13_include_body_skips_oversized_blocks_and_packs_subsequent_small_blocks`, `S9` (`B5`, `B7`, `U4`, `F3`, `F4`), `S10` (`#13`)
- **Shared `AstAnalyzer` contract (syntax, noise, imports)**:
  - `check_syntax` distinguishes clean, broken, and unsupported files and pinpoints unclosed delimiters past leading items.
  - `extract_noise_spans` classifies comments/strings/templates accurately under CRLF.
  - `extract_imports` extracts imports across supported languages and emits `kind: "path"` for Rust qualified paths while filtering `Self`/`std`/`core`/`alloc`/primitive false positives.
  - Anchor: `agy-outline::tests::ast_analysis::{check_syntax_reports_clean_broken_and_unsupported_paths, check_syntax_pinpoints_unclosed_delimiters_past_leading_items, extract_noise_spans_handles_comments_strings_templates_and_crlf, extract_imports_covers_ts_rust_python_go_c_java_csharp_php_ruby_and_vue, b2_extract_imports_captures_rust_qualified_paths_and_filters_false_positives}`, `audit_regressions::rust_leading_double_colon_stdlib_paths_are_filtered_from_imports`, `S10` (`#2`)
- **Path validation**: Rejects control characters (`\0`, `\r`, `\n`), Windows drive-relative paths, and Windows reserved device paths per section without aborting valid sibling paths.
  - Anchor: `S9`, `S10` (`#14`)

## 5. Non-Goals

- **No cross-file type inference or macro expansion**: Extraction is purely syntactic (zero LSP, zero compiler invocation).
- **No full file dumping**: `quick_outline` is a bounded navigation/targeted-body tool; full sequential reads belong to `read_file`.

## 6. Constraints

- **Mutual exclusion**: `signatures` and `includeBody` are distinct `OutlineRenderMode` variants (`Standard | Signatures | IncludeBody`); degraded signature tiers are built lazily (`LazySignatureSource`) only when budget pressure requires them.
- **Star-topology isolation**: Only `agy-mcp` (and `[dev-dependencies]`) may link `agy-outline`; all other feature crates consume AST analysis strictly through `agy_core::AstAnalyzer`.
- **Parser pooling**: Tree-sitter `Parser` instances are pooled per language in `thread_local!` to avoid repeated grammar setup costs.
