//! Tree-sitter AST analysis orchestration, shared traversal primitives, and bundle dispatch.

use agyrs_core::lang::{FileLang, detect_file_lang};
use agyrs_core::{AstBundle, AstBundleRequest, ImportedModule};
use std::path::Path;
use tree_sitter::{Language, Node};

use super::extract::{TsCtx, extract_code_symbols_from_root, parse_tree_for_lang};
use super::imports;
use super::markup_config::extract_markup_config_symbols_from_root;
use super::noise::{
    collect_noise_spans_from_root, collect_sfc_non_script_noise, finalize_noise_spans,
};
use crate::lang::{count_source_lines, extract_outline_symbols_from_str};
use crate::sfc::extract_sfc_sections;

pub(crate) use super::noise::{extract_noise_spans, has_interpolation_child};
pub(crate) use super::syntax::check_syntax;

pub(crate) const MAX_AST_ANALYSIS_BYTES: usize = 2 * 1024 * 1024;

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
pub(crate) struct LineByteSpan {
    pub(crate) start: usize,
    /// Exclusive end byte offset excluding trailing `\r` and `\n`.
    pub(crate) content_end: usize,
}

pub(crate) fn build_line_index(source: &str) -> Vec<LineByteSpan> {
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

pub(crate) fn strip_utf8_bom(source: &str) -> (&str, usize) {
    match source.strip_prefix('\u{FEFF}') {
        Some(rest) => (rest, '\u{FEFF}'.len_utf8()),
        None => (source, 0),
    }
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
