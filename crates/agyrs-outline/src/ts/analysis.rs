//! Tree-sitter AST analysis capabilities: syntax checking, noise span extraction, and import dispatch.

use agyrs_core::budget::slice_safe_chars;
use agyrs_core::{
    AstBundle, AstBundleRequest, ImportedModule, NoiseKind, NoiseSpan, SyntaxCheckReport,
    SyntaxIssue,
};
use std::path::Path;
use tree_sitter::{Language, Node};

use agyrs_core::lang::{FileLang, detect_file_lang};

use super::extract::{TsCtx, extract_code_symbols_from_root, parse_tree_for_lang};
use super::imports;
use super::markup_config::extract_markup_config_symbols_from_root;
use crate::lang::{count_source_lines, extract_outline_symbols_from_str};
use crate::lightweight::markup::{SfcSections, extract_sfc_script_blocks, extract_sfc_sections};

pub(crate) const MAX_AST_ANALYSIS_BYTES: usize = 2 * 1024 * 1024;
const MAX_SYNTAX_ISSUES: usize = 20;
const MAX_SNIPPET_CHARS: usize = 80;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WalkControl {
    Continue,
    SkipChildren,
    Stop,
}

/// Iterative pre-order AST traversal using `TreeCursor` (zero recursion).
pub(crate) fn walk_tree_preorder<'tree>(
    root: Node<'tree>,
    mut visit: impl FnMut(Node<'tree>) -> WalkControl,
) {
    let mut cursor = root.walk();
    let mut visited_children = false;
    loop {
        if !visited_children {
            match visit(cursor.node()) {
                WalkControl::Stop => break,
                WalkControl::Continue => {
                    if cursor.goto_first_child() {
                        continue;
                    }
                }
                WalkControl::SkipChildren => {}
            }
        }
        if cursor.goto_next_sibling() {
            visited_children = false;
        } else if cursor.goto_parent() {
            visited_children = true;
        } else {
            break;
        }
    }
}

/// Maps all 18 supported Tree-sitter languages to their compiled grammar.
pub(crate) fn tree_sitter_language(lang: FileLang) -> Option<Language> {
    let ts_lang = match lang {
        FileLang::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        FileLang::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
        FileLang::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
        FileLang::Rust => tree_sitter_rust::LANGUAGE.into(),
        FileLang::Python => tree_sitter_python::LANGUAGE.into(),
        FileLang::Go => tree_sitter_go::LANGUAGE.into(),
        FileLang::C => tree_sitter_c::LANGUAGE.into(),
        FileLang::Cpp => tree_sitter_cpp::LANGUAGE.into(),
        FileLang::Java => tree_sitter_java::LANGUAGE.into(),
        FileLang::CSharp => tree_sitter_c_sharp::LANGUAGE.into(),
        FileLang::Html => tree_sitter_html::LANGUAGE.into(),
        FileLang::Css => tree_sitter_css::LANGUAGE.into(),
        FileLang::Json => tree_sitter_json::LANGUAGE.into(),
        FileLang::Toml => tree_sitter_toml_ng::LANGUAGE.into(),
        FileLang::Yaml => tree_sitter_yaml::LANGUAGE.into(),
        FileLang::Bash => tree_sitter_bash::LANGUAGE.into(),
        FileLang::Php => tree_sitter_php::LANGUAGE_PHP.into(),
        FileLang::Ruby => tree_sitter_ruby::LANGUAGE.into(),
        _ => return None,
    };
    Some(ts_lang)
}

#[derive(Clone, Copy)]
struct LineByteSpan {
    start: usize,
    /// Exclusive end byte offset excluding trailing `\r` and `\n`.
    content_end: usize,
}

fn build_line_index(source: &str) -> Vec<LineByteSpan> {
    let bytes = source.as_bytes();
    let mut lines = Vec::new();
    let mut start = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            let content_end = if i > start && bytes[i - 1] == b'\r' {
                i - 1
            } else {
                i
            };
            lines.push(LineByteSpan { start, content_end });
            start = i + 1;
        }
    }
    let content_end = if bytes.len() > start && bytes[bytes.len() - 1] == b'\r' {
        bytes.len() - 1
    } else {
        bytes.len()
    };
    lines.push(LineByteSpan { start, content_end });
    lines
}

fn line_snippet(source: &str, line_index: &[LineByteSpan], row: usize) -> String {
    let Some(span) = line_index.get(row) else {
        return String::new();
    };
    let trimmed = source[span.start..span.content_end].trim();
    slice_safe_chars(trimmed, MAX_SNIPPET_CHARS).to_string()
}

fn is_jsonc_path(path: &Path) -> bool {
    if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("jsonc"))
    {
        return true;
    }
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    if lower == "tsconfig.json"
        || lower == "jsconfig.json"
        || lower == "devcontainer.json"
        || ((lower.starts_with("tsconfig.") || lower.starts_with("jsconfig."))
            && lower.ends_with(".json"))
    {
        return true;
    }
    lower.ends_with(".json")
        && path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .is_some_and(|dir| dir.eq_ignore_ascii_case(".vscode"))
}

fn is_approximate_dialect_path(path: &Path) -> bool {
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        let lower = name.to_ascii_lowercase();
        if matches!(lower.as_str(), ".zshrc" | ".zprofile") {
            return true;
        }
    }
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "scss" | "less" | "pcss" | "h" | "zsh"
            )
        })
}

fn has_descendant_syntax_error(node: Node<'_>) -> bool {
    let mut found = false;
    let root_id = node.id();
    walk_tree_preorder(node, |cur| {
        if cur.id() == root_id {
            return WalkControl::Continue;
        }
        if cur.is_error() || cur.is_missing() {
            found = true;
            return WalkControl::Stop;
        }
        if !cur.has_error() {
            return WalkControl::SkipChildren;
        }
        WalkControl::Continue
    });
    found
}

fn supports_delimiter_refinement(lang: FileLang) -> bool {
    matches!(
        lang,
        FileLang::TypeScript
            | FileLang::Tsx
            | FileLang::JavaScript
            | FileLang::Rust
            | FileLang::Python
            | FileLang::Go
            | FileLang::C
            | FileLang::Cpp
            | FileLang::Java
            | FileLang::CSharp
            | FileLang::Css
            | FileLang::Json
            | FileLang::Toml
            | FileLang::Php
    )
}

fn is_complete_leading_item_kind(kind: &str) -> bool {
    matches!(
        kind,
        "use_declaration"
            | "import_statement"
            | "import_from_statement"
            | "import_declaration"
            | "export_statement"
            | "package_clause"
            | "using_directive"
            | "preproc_include"
            | "function_item"
            | "function_declaration"
            | "function_definition"
            | "struct_item"
            | "enum_item"
            | "impl_item"
            | "trait_item"
            | "mod_item"
            | "const_item"
            | "static_item"
            | "type_item"
            | "class_declaration"
            | "class_definition"
            | "interface_declaration"
            | "type_alias_declaration"
            | "lexical_declaration"
            | "variable_declaration"
            | "let_declaration"
            | "expression_statement"
            | "pair"
            | "line_comment"
            | "block_comment"
            | "comment"
            | "attribute_item"
            | "inner_attribute_item"
    )
}

/// Refines a leaf-most `ERROR` node when Tree-sitter recovery wraps leading valid items or
/// unclosed delimiters (e.g., an unclosed `{` causing a file-wide `ERROR` anchored at `1:1`).
fn refine_error_node(
    error_node: Node<'_>,
    lang: FileLang,
    source: &str,
    line_index: &[LineByteSpan],
) -> SyntaxIssue {
    let default_pos = error_node.start_position();
    if default_pos.row < error_node.end_position().row && error_node.child_count() > 0 {
        let mut cursor = error_node.walk();
        let children: Vec<Node<'_>> = error_node.children(&mut cursor).collect();

        // 1. Check unreduced delimiter tokens directly under `ERROR` (valid named subtrees are
        //    already balanced by the grammar, so unmatched `{`/`(`/`[` stay as direct leaf tokens).
        if supports_delimiter_refinement(lang) {
            let mut delim_stack: Vec<(char, tree_sitter::Point)> = Vec::new();
            for &ch in &children {
                if ch.is_named() || ch.child_count() > 0 {
                    continue;
                }
                let Some(tok) = source.get(ch.start_byte()..ch.end_byte()) else {
                    continue;
                };
                match tok {
                    "{" | "(" | "[" => {
                        if let Some(open) = tok.chars().next() {
                            delim_stack.push((open, ch.start_position()));
                        }
                    }
                    "}" | ")" | "]" => {
                        let expected = match tok {
                            "}" => '{',
                            ")" => '(',
                            "]" => '[',
                            _ => unreachable!(),
                        };
                        if delim_stack.last().is_some_and(|&(o, _)| o == expected) {
                            delim_stack.pop();
                        } else if delim_stack.iter().any(|&(o, _)| o == expected)
                            && let Some(&(unclosed_ch, pos)) = delim_stack.last()
                        {
                            // Report the innermost unclosed delimiter above the matched outer one.
                            return SyntaxIssue {
                                line: pos.row + 1,
                                column: pos.column + 1,
                                kind: format!("unclosed {unclosed_ch}"),
                                snippet: line_snippet(source, line_index, pos.row),
                            };
                        }
                    }
                    _ => {}
                }
            }
            if let Some(&(unclosed_ch, pos)) = delim_stack.last() {
                return SyntaxIssue {
                    line: pos.row + 1,
                    column: pos.column + 1,
                    kind: format!("unclosed {unclosed_ch}"),
                    snippet: line_snippet(source, line_index, pos.row),
                };
            }
        }

        // 2. Skip leading complete, valid declarations/statements on earlier lines swallowed into
        //    an outer fallback `ERROR` span.
        let mut idx = 0usize;
        while idx + 1 < children.len() {
            let ch = children[idx];
            let next = children[idx + 1];
            if ch.is_named()
                && !ch.has_error()
                && is_complete_leading_item_kind(ch.kind())
                && ch.end_position().row < next.start_position().row
            {
                idx += 1;
            } else {
                break;
            }
        }
        if idx > 0 {
            let pos = children[idx].start_position();
            return SyntaxIssue {
                line: pos.row + 1,
                column: pos.column + 1,
                kind: "syntax_error".to_string(),
                snippet: line_snippet(source, line_index, pos.row),
            };
        }
    }

    SyntaxIssue {
        line: default_pos.row + 1,
        column: default_pos.column + 1,
        kind: "syntax_error".to_string(),
        snippet: line_snippet(source, line_index, default_pos.row),
    }
}

fn strip_utf8_bom(source: &str) -> (&str, usize) {
    match source.strip_prefix('\u{FEFF}') {
        Some(rest) => (rest, '\u{FEFF}'.len_utf8()),
        None => (source, 0),
    }
}

fn collect_syntax_issues(
    root: Node<'_>,
    lang: FileLang,
    source: &str,
    line_index: &[LineByteSpan],
    max_issues: usize,
    issues: &mut Vec<SyntaxIssue>,
) {
    walk_tree_preorder(root, |node| {
        if issues.len() >= max_issues {
            return WalkControl::Stop;
        }
        if node.is_error() {
            if has_descendant_syntax_error(node) {
                return WalkControl::Continue;
            }
            issues.push(refine_error_node(node, lang, source, line_index));
            return if issues.len() >= max_issues {
                WalkControl::Stop
            } else {
                WalkControl::SkipChildren
            };
        }
        if node.is_missing() {
            let pos = node.start_position();
            let display_kind = match node.kind() {
                "\n" | "\r\n" => "newline",
                "" => "token",
                other => other,
            };
            issues.push(SyntaxIssue {
                line: pos.row + 1,
                column: pos.column + 1,
                kind: format!("missing {display_kind}"),
                snippet: line_snippet(source, line_index, pos.row),
            });
            return if issues.len() >= max_issues {
                WalkControl::Stop
            } else {
                WalkControl::SkipChildren
            };
        }
        if !node.has_error() {
            return WalkControl::SkipChildren;
        }
        WalkControl::Continue
    });
}

pub(crate) fn check_syntax(path: &Path, source: &str) -> SyntaxCheckReport {
    let (clean, _) = strip_utf8_bom(source);
    if clean.len() > MAX_AST_ANALYSIS_BYTES
        || is_jsonc_path(path)
        || is_approximate_dialect_path(path)
    {
        return SyntaxCheckReport::unsupported();
    }
    let Some(lang) = detect_file_lang(path) else {
        return SyntaxCheckReport::unsupported();
    };
    if matches!(lang, FileLang::Vue | FileLang::Svelte) {
        let full_line_index = build_line_index(clean);
        let mut issues = Vec::new();
        for block in extract_sfc_script_blocks(clean) {
            if issues.len() >= MAX_SYNTAX_ISSUES {
                break;
            }
            let Some(tree) = parse_tree_for_lang(block.lang, block.content) else {
                continue;
            };
            let root = tree.root_node();
            if !root.has_error() {
                continue;
            }
            let block_line_index = build_line_index(block.content);
            let before = issues.len();
            collect_syntax_issues(
                root,
                block.lang,
                block.content,
                &block_line_index,
                MAX_SYNTAX_ISSUES,
                &mut issues,
            );
            let first_line_col_shift = full_line_index
                .get(block.line_offset)
                .map_or(0, |l| block.byte_offset.saturating_sub(l.start));
            for issue in &mut issues[before..] {
                if issue.line == 1 {
                    issue.column += first_line_col_shift;
                }
                issue.line += block.line_offset;
                if let Some(orig_row) = issue.line.checked_sub(1) {
                    let full_snip = line_snippet(clean, &full_line_index, orig_row);
                    if !full_snip.is_empty() {
                        issue.snippet = full_snip;
                    }
                }
            }
        }
        return SyntaxCheckReport {
            supported: true,
            issues,
        };
    }

    let Some(tree) = parse_tree_for_lang(lang, clean) else {
        return SyntaxCheckReport::unsupported();
    };
    let root = tree.root_node();
    if !root.has_error() {
        return SyntaxCheckReport::clean();
    }

    let line_index = build_line_index(clean);
    let mut issues = Vec::new();
    collect_syntax_issues(
        root,
        lang,
        clean,
        &line_index,
        MAX_SYNTAX_ISSUES,
        &mut issues,
    );

    SyntaxCheckReport {
        supported: true,
        issues,
    }
}

fn is_comment_node(node: Node<'_>) -> bool {
    if !node.is_named() {
        return false;
    }
    let kind = node.kind();
    kind.contains("comment") || kind.contains("shebang") || kind == "hash_bang_line"
}

fn is_always_plain_string_kind(kind: &str) -> bool {
    matches!(
        kind,
        "raw_string_literal"
            | "interpreted_string_literal"
            | "verbatim_string_literal"
            | "char_literal"
            | "character_literal"
            | "rune_literal"
            | "character"
            | "raw_string"
            | "ansi_c_string"
            | "nowdoc_string"
            | "string_value"
            | "double_quote_scalar"
            | "single_quote_scalar"
            | "block_scalar"
    )
}

fn is_interpolatable_string_kind(kind: &str) -> bool {
    matches!(
        kind,
        "string"
            | "template_string"
            | "template_literal_type"
            | "string_literal"
            | "interpolated_string_expression"
            | "encapsed_string"
            | "heredoc_body"
            | "bare_string"
    )
}

fn is_string_leaf_fragment_kind(kind: &str) -> bool {
    matches!(
        kind,
        "string_fragment"
            | "string_content"
            | "multiline_string_fragment"
            | "raw_string_content"
            | "heredoc_content"
            | "escape_sequence"
            | "escape_interpolation"
            | "string_start"
            | "string_end"
            | "interpolation_start"
            | "interpolation_quote"
    )
}

pub(crate) fn has_interpolation_child(node: Node<'_>, lang: FileLang) -> bool {
    let mut cursor = node.walk();
    if lang == FileLang::Php && matches!(node.kind(), "encapsed_string" | "heredoc_body") {
        return node
            .named_children(&mut cursor)
            .any(|ch| !matches!(ch.kind(), "string_content" | "escape_sequence"));
    }
    node.named_children(&mut cursor).any(|ch| {
        matches!(
            ch.kind(),
            "template_substitution"
                | "template_type"
                | "interpolation"
                | "string_interpolation"
                | "expansion"
                | "simple_expansion"
                | "command_substitution"
                | "arithmetic_expansion"
        )
    })
}

enum StringAction {
    NotString,
    EmitWhole,
    Descend,
}

fn classify_string_node(node: Node<'_>, lang: FileLang) -> StringAction {
    if !node.is_named() {
        return StringAction::NotString;
    }
    let kind = node.kind();
    if is_always_plain_string_kind(kind) {
        return StringAction::EmitWhole;
    }
    if is_interpolatable_string_kind(kind) {
        if has_interpolation_child(node, lang) {
            return StringAction::Descend;
        }
        return StringAction::EmitWhole;
    }
    if is_string_leaf_fragment_kind(kind)
        && node
            .parent()
            .is_some_and(|p| is_interpolatable_string_kind(p.kind()))
    {
        return StringAction::EmitWhole;
    }
    StringAction::NotString
}

fn push_byte_range_as_line_spans(
    abs_start: usize,
    abs_end: usize,
    kind: NoiseKind,
    line_index: &[LineByteSpan],
    out: &mut Vec<NoiseSpan>,
) {
    if abs_start >= abs_end || line_index.is_empty() {
        return;
    }
    let start_row = line_index
        .partition_point(|line| line.start <= abs_start)
        .saturating_sub(1);
    let end_row = line_index
        .partition_point(|line| line.start < abs_end)
        .saturating_sub(1);
    let last_row = end_row.min(line_index.len() - 1);

    for (row, line) in line_index
        .iter()
        .enumerate()
        .take(last_row + 1)
        .skip(start_row)
    {
        let seg_start = abs_start.max(line.start);
        let seg_end = abs_end.min(line.content_end);
        if seg_start < seg_end {
            out.push(NoiseSpan {
                line: row + 1,
                start_byte: seg_start - line.start,
                end_byte: seg_end - line.start,
                kind,
            });
        }
    }
}

fn collect_noise_spans_from_root(
    root: Node<'_>,
    lang: FileLang,
    base_byte_offset: usize,
    line_index: &[LineByteSpan],
    out: &mut Vec<NoiseSpan>,
) {
    walk_tree_preorder(root, |node| {
        if is_comment_node(node) {
            push_byte_range_as_line_spans(
                base_byte_offset + node.start_byte(),
                base_byte_offset + node.end_byte(),
                NoiseKind::Comment,
                line_index,
                out,
            );
            return WalkControl::SkipChildren;
        }
        match classify_string_node(node, lang) {
            StringAction::EmitWhole => {
                push_byte_range_as_line_spans(
                    base_byte_offset + node.start_byte(),
                    base_byte_offset + node.end_byte(),
                    NoiseKind::StringLiteral,
                    line_index,
                    out,
                );
                WalkControl::SkipChildren
            }
            StringAction::Descend | StringAction::NotString => WalkControl::Continue,
        }
    });
}

fn finalize_noise_spans(mut spans: Vec<NoiseSpan>) -> Vec<NoiseSpan> {
    spans.sort_unstable_by_key(|s| (s.line, s.start_byte, s.end_byte));
    let mut merged: Vec<NoiseSpan> = Vec::with_capacity(spans.len());
    for span in spans {
        if let Some(last) = merged.last_mut()
            && last.line == span.line
            && last.kind == span.kind
            && span.start_byte <= last.end_byte
        {
            last.end_byte = last.end_byte.max(span.end_byte);
            continue;
        }
        merged.push(span);
    }
    merged
}

fn scan_css_noise_spans(
    content: &str,
    allow_line_comment: bool,
    base_byte_offset: usize,
    line_index: &[LineByteSpan],
    out: &mut Vec<NoiseSpan>,
) {
    let bytes = content.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let start = i;
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            let end = if i + 1 < bytes.len() {
                i += 2;
                i
            } else {
                i = bytes.len();
                bytes.len()
            };
            push_byte_range_as_line_spans(
                base_byte_offset + start,
                base_byte_offset + end,
                NoiseKind::Comment,
                line_index,
                out,
            );
            continue;
        }
        if allow_line_comment && b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            let after_colon = i > 0 && bytes[i - 1] == b':';
            if !after_colon {
                let start = i;
                while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                    i += 1;
                }
                push_byte_range_as_line_spans(
                    base_byte_offset + start,
                    base_byte_offset + i,
                    NoiseKind::Comment,
                    line_index,
                    out,
                );
                continue;
            }
        }
        if b == b'"' || b == b'\'' {
            let quote = b;
            let start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(bytes.len());
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                if bytes[i] == b'\n' {
                    break;
                }
                i += 1;
            }
            push_byte_range_as_line_spans(
                base_byte_offset + start,
                base_byte_offset + i,
                NoiseKind::StringLiteral,
                line_index,
                out,
            );
            continue;
        }
        i += 1;
    }
}

fn scan_html_comments(
    content: &str,
    base_byte_offset: usize,
    line_index: &[LineByteSpan],
    out: &mut Vec<NoiseSpan>,
) {
    let bytes = content.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let Some(rel_lt) = content[i..].find('<') else {
            break;
        };
        i += rel_lt;
        if content[i..].starts_with("<!--") {
            let start = i;
            let end = match content[i + 4..].find("-->") {
                Some(rel_end) => i + 4 + rel_end + 3,
                None => bytes.len(),
            };
            push_byte_range_as_line_spans(
                base_byte_offset + start,
                base_byte_offset + end,
                NoiseKind::Comment,
                line_index,
                out,
            );
            i = end;
            continue;
        }
        if bytes
            .get(i + 1)
            .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'/')
        {
            let mut j = i + 2;
            let mut quote: Option<u8> = None;
            while j < bytes.len() {
                let b = bytes[j];
                if let Some(q) = quote {
                    if b == q {
                        quote = None;
                    }
                } else if b == b'"' || b == b'\'' {
                    quote = Some(b);
                } else if b == b'>' {
                    i = j + 1;
                    break;
                }
                j += 1;
            }
            if j >= bytes.len() {
                i += 1;
            }
            continue;
        }
        i += 1;
    }
}

fn collect_sfc_non_script_noise(
    clean: &str,
    sections: &SfcSections<'_>,
    bom_bytes: usize,
    line_index: &[LineByteSpan],
    out: &mut Vec<NoiseSpan>,
) {
    for style in &sections.styles {
        scan_css_noise_spans(
            style.content,
            style.allow_line_comment,
            bom_bytes + style.byte_offset,
            line_index,
            out,
        );
    }
    for &(start, end) in &sections.markup_ranges {
        scan_html_comments(&clean[start..end], bom_bytes + start, line_index, out);
    }
}

pub(crate) fn extract_noise_spans(path: &Path, source: &str) -> Vec<NoiseSpan> {
    let (clean, bom_bytes) = strip_utf8_bom(source);
    if clean.is_empty() || clean.len() > MAX_AST_ANALYSIS_BYTES {
        return Vec::new();
    }
    let Some(lang) = detect_file_lang(path) else {
        return Vec::new();
    };

    let line_index = build_line_index(source);
    let mut spans = Vec::new();

    if matches!(lang, FileLang::Vue | FileLang::Svelte) {
        let sections = extract_sfc_sections(clean);
        for block in &sections.scripts {
            if let Some(tree) = parse_tree_for_lang(block.lang, block.content) {
                collect_noise_spans_from_root(
                    tree.root_node(),
                    block.lang,
                    bom_bytes + block.byte_offset,
                    &line_index,
                    &mut spans,
                );
            }
        }
        collect_sfc_non_script_noise(clean, &sections, bom_bytes, &line_index, &mut spans);
    } else if let Some(tree) = parse_tree_for_lang(lang, clean) {
        collect_noise_spans_from_root(tree.root_node(), lang, bom_bytes, &line_index, &mut spans);
    }

    finalize_noise_spans(spans)
}

pub(crate) fn extract_imports(path: &Path, source: &str) -> Vec<ImportedModule> {
    imports::extract_imports(path, source)
}

pub(crate) fn analyze_bundle(path: &Path, source: &str, req: AstBundleRequest) -> AstBundle {
    let (clean, bom_bytes) = strip_utf8_bom(source);
    if clean.is_empty() || (!req.symbols && !req.noise_spans && !req.imports) {
        return AstBundle::default();
    }
    let Some(lang) = detect_file_lang(path) else {
        return AstBundle::default();
    };
    let within_ast_limit = clean.len() <= MAX_AST_ANALYSIS_BYTES;
    let want_noise = req.noise_spans && within_ast_limit;
    let want_imports = req.imports && within_ast_limit;

    if matches!(lang, FileLang::Vue | FileLang::Svelte) {
        let symbols = if req.symbols {
            extract_outline_symbols_from_str(path, clean)
        } else {
            Vec::new()
        };
        let mut raw_noise = Vec::new();
        let mut imp_out = Vec::new();
        if want_noise || want_imports {
            let line_index = want_noise.then(|| build_line_index(source));
            let sections = extract_sfc_sections(clean);
            for block in &sections.scripts {
                if let Some(tree) = parse_tree_for_lang(block.lang, block.content) {
                    let root = tree.root_node();
                    if let Some(ref idx) = line_index {
                        collect_noise_spans_from_root(
                            root,
                            block.lang,
                            bom_bytes + block.byte_offset,
                            idx,
                            &mut raw_noise,
                        );
                    }
                    if want_imports {
                        imports::collect_ts_js_imports(
                            root,
                            block.content.as_bytes(),
                            block.lang,
                            block.line_offset,
                            &mut imp_out,
                        );
                    }
                }
            }
            if let Some(ref idx) = line_index {
                collect_sfc_non_script_noise(clean, &sections, bom_bytes, idx, &mut raw_noise);
            }
        }
        return AstBundle {
            symbols,
            noise_spans: finalize_noise_spans(raw_noise),
            imports: imp_out,
        };
    }

    if tree_sitter_language(lang).is_none() {
        return AstBundle {
            symbols: if req.symbols {
                extract_outline_symbols_from_str(path, clean)
            } else {
                Vec::new()
            },
            noise_spans: Vec::new(),
            imports: Vec::new(),
        };
    }

    if !req.symbols && !want_noise && !want_imports {
        return AstBundle::default();
    }

    let Some(tree) = parse_tree_for_lang(lang, clean) else {
        return AstBundle::default();
    };
    let root = tree.root_node();

    let symbols = if req.symbols {
        let ctx = TsCtx::new(clean, count_source_lines(clean));
        match lang {
            FileLang::Html
            | FileLang::Css
            | FileLang::Json
            | FileLang::Toml
            | FileLang::Yaml
            | FileLang::Bash => extract_markup_config_symbols_from_root(lang, root, &ctx),
            _ => extract_code_symbols_from_root(lang, root, &ctx),
        }
    } else {
        Vec::new()
    };

    let noise_spans = if want_noise {
        let line_index = build_line_index(source);
        let mut raw = Vec::new();
        collect_noise_spans_from_root(root, lang, bom_bytes, &line_index, &mut raw);
        finalize_noise_spans(raw)
    } else {
        Vec::new()
    };

    let imp_out = if want_imports {
        imports::collect_imports_from_root(lang, root, clean.as_bytes())
    } else {
        Vec::new()
    };

    AstBundle {
        symbols,
        noise_spans,
        imports: imp_out,
    }
}
