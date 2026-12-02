//! `quick_outline` domain request, parallel Rayon extraction, and budget packing.

use agyrs_core::encoding::{
    BoundedTextRead, RequestedEncoding, normalize_crlf_cow, read_text_file_bounded_auto_gb,
};
use agyrs_core::lang::detect_file_lang;
use agyrs_core::paths::{
    extract_common_base_dir, resolve_checked_path, to_display_rel_path, validate_existing_dir,
};
use agyrs_core::rayon_bridge::spawn_rayon;
use agyrs_core::workspace::{FileFingerprint, WorkspaceEngine};
use agyrs_core::{AstAnalyzer, OutlineSymbol, ToolOutput, ToolRuntimeConfig};
use rayon::prelude::*;
use serde_json::Value;
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::TreeSitterAstAnalyzer;
use crate::dir_scan::{OutlineTarget, expand_outline_paths, expand_outline_paths_with_cap};
use crate::lang::{count_source_lines, split_normalized_lines};
use crate::parse::missing_paths_error;
use crate::render::body::{build_body_blocks, render_full_body_section};
use crate::render::budget_pack::{
    LazySignatureSource, RenderedSection, assemble_budgeted_sections, format_symbol_line,
};
use crate::render::filter::{
    FlatSymbol, KindFilter, LineRange, SymbolFilter, collect_available_kinds_into, count_symbols,
    filter_and_flatten_symbols, format_available_kinds,
};
use crate::render::names::{assemble_names_sections, format_names_section};
use crate::render::signatures::format_signature_item;

pub use crate::parse::{
    EXAMPLE_QUICK_OUTLINE, MAX_OUTLINES, OutlineRenderMode, QuickOutlineRequest,
    parse_quick_outline_from_json,
};

struct OutlineExecutionOpts {
    base_cwd: PathBuf,
    paths: Vec<String>,
    encoding: RequestedEncoding,
    exported_only: Option<bool>,
    mode: OutlineRenderMode,
    precedence_note: Option<&'static str>,
    raw_filter: Option<String>,
    filter_matcher: Option<SymbolFilter>,
    raw_kinds: Option<String>,
    kind_filter: Option<KindFilter>,
    line_range: Option<LineRange>,
    max_chars: usize,
    max_bytes: usize,
    workspace_engine: Option<&'static WorkspaceEngine>,
    dir_file_cap_override: Option<usize>,
}

struct ParsedFileData {
    abs_path: PathBuf,
    rel_display: String,
    from_dir: bool,
    normalized: Arc<str>,
    symbols: Arc<Vec<OutlineSymbol>>,
    line_count: usize,
    total_detected: usize,
}

enum LoadedTarget {
    Parsed(ParsedFileData),
    Static { text: String, failed: bool },
}

fn load_single_target(target: OutlineTarget, opts: &OutlineExecutionOpts) -> LoadedTarget {
    match target {
        OutlineTarget::Invalid {
            header_label,
            error,
        } => LoadedTarget::Static {
            text: format!("## Outline: {header_label}\nERROR: {error}"),
            failed: true,
        },
        OutlineTarget::EmptyDir { display_path } => LoadedTarget::Static {
            text: format!("## Dir Outline: {display_path}\n(no supported source files found)"),
            failed: false,
        },
        OutlineTarget::File {
            abs_path,
            rel_display,
            from_dir,
        } => load_file_target(abs_path, rel_display, from_dir, opts),
    }
}

fn load_file_target(
    abs_path: PathBuf,
    rel_display: String,
    from_dir: bool,
    opts: &OutlineExecutionOpts,
) -> LoadedTarget {
    const MAX_OUTLINE_FILE_BYTES: u64 = 10 * 1024 * 1024;
    let analyzer = TreeSitterAstAnalyzer;
    let supported = analyzer.is_supported_path(&abs_path);

    let _repo_lease = opts
        .workspace_engine
        .and_then(|engine| engine.sync_tracked_path(&abs_path));
    let mut cached_fp: Option<FileFingerprint> = None;
    let cached_hit = if opts.encoding == RequestedEncoding::Auto
        && supported
        && let Some(engine) = opts.workspace_engine
        && let Ok(meta) = std::fs::metadata(&abs_path)
        && meta.is_file()
        && meta.len() <= MAX_OUTLINE_FILE_BYTES
    {
        let fp = FileFingerprint::from_metadata(&meta);
        cached_fp = Some(fp);
        engine.ast_cache().get_outline(&abs_path, fp)
    } else {
        None
    };

    let (normalized_arc, symbols_arc): (Arc<str>, Arc<Vec<OutlineSymbol>>) = if let Some(hit) =
        cached_hit
    {
        (hit.source_text, hit.symbols)
    } else {
        let decoded = match read_text_file_bounded_auto_gb(
            &abs_path,
            MAX_OUTLINE_FILE_BYTES,
            opts.encoding,
            false,
        ) {
            Ok(BoundedTextRead::Ok(d)) => d,
            Ok(BoundedTextRead::TooLarge(len)) => {
                return LoadedTarget::Static {
                    text: format!(
                        "## Outline: {rel_display}\n(file exceeds 10 MiB outline limit ({:.1} MiB); use read_file with StartLine/EndLine directly)",
                        len as f64 / (1024.0 * 1024.0)
                    ),
                    failed: false,
                };
            }
            Ok(BoundedTextRead::NotRegularFile) => {
                return LoadedTarget::Static {
                    text: format!(
                        "## Outline: {rel_display}\nERROR: Path is not a regular file: {}",
                        abs_path.display()
                    ),
                    failed: true,
                };
            }
            Err(e) => {
                return LoadedTarget::Static {
                    text: format!("## Outline: {rel_display}\nERROR: {e}"),
                    failed: true,
                };
            }
        };

        let normalized_str: String = match normalize_crlf_cow(&decoded.raw_content) {
            Cow::Borrowed(_) => decoded.raw_content,
            Cow::Owned(s) => s,
        };

        if !supported {
            let line_count = count_source_lines(&normalized_str);
            let header = format!("## Outline: {rel_display} ({line_count} lines)");
            let type_label = abs_path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| format!(".{}", e.to_ascii_lowercase()))
                .unwrap_or_else(|| {
                    abs_path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| rel_display.clone())
                });
            return LoadedTarget::Static {
                text: format!(
                    "{header}\n(unsupported file type '{type_label}' for outline; use read_file directly)"
                ),
                failed: false,
            };
        }

        let symbols = Arc::new(analyzer.extract_symbols_from_str(&abs_path, &normalized_str));
        let source_arc: Arc<str> = Arc::from(normalized_str);
        if let Some(fp) = cached_fp
            && let Some(engine) = opts.workspace_engine
        {
            engine.ast_cache().put_outline(
                &abs_path,
                fp,
                Arc::clone(&source_arc),
                Arc::clone(&symbols),
            );
        }
        (source_arc, symbols)
    };

    let line_count = count_source_lines(&normalized_arc);
    let total_detected = count_symbols(&symbols_arc);
    LoadedTarget::Parsed(ParsedFileData {
        abs_path,
        rel_display,
        from_dir,
        normalized: normalized_arc,
        symbols: symbols_arc,
        line_count,
        total_detected,
    })
}

fn format_empty_match_note(
    parsed: &ParsedFileData,
    exported_only: bool,
    allow_auto_fallback: bool,
    opts: &OutlineExecutionOpts,
) -> String {
    let total_detected = parsed.total_detected;
    let line_count = parsed.line_count;
    if let Some(range) = opts.line_range
        && total_detected == 0
    {
        return if range.start_bound() > line_count {
            format!(
                "(no symbols in {}; file has {line_count} lines)",
                range.format_label()
            )
        } else {
            "(no top-level symbols detected)".to_string()
        };
    }
    if total_detected > 0
        && (opts.raw_filter.is_some()
            || opts.raw_kinds.is_some()
            || opts.line_range.is_some()
            || exported_only)
    {
        let exp_part = if exported_only { " exportedOnly" } else { "" };
        let kinds_part = match opts.raw_kinds.as_deref() {
            Some(k) => format!(" kinds \"{k}\""),
            None => String::new(),
        };
        let filt_part = match opts.raw_filter.as_deref() {
            Some(f) => {
                let quoted = serde_json::to_string(f).unwrap_or_else(|_| format!("\"{f}\""));
                format!(" filter {quoted}")
            }
            None => String::new(),
        };
        let range_part = match opts.line_range {
            Some(range) => {
                let label = range.format_label();
                if range.start_bound() > line_count {
                    format!(" in {label}; file has {line_count} lines")
                } else {
                    format!(" in {label}")
                }
            }
            None => String::new(),
        };
        let avail_part = if opts.kind_filter.is_some() {
            let mut kinds = BTreeSet::new();
            collect_available_kinds_into(
                &parsed.symbols,
                exported_only,
                opts.filter_matcher.as_ref(),
                opts.line_range,
                &mut kinds,
            );
            if kinds.is_empty() && allow_auto_fallback && exported_only {
                collect_available_kinds_into(
                    &parsed.symbols,
                    false,
                    opts.filter_matcher.as_ref(),
                    opts.line_range,
                    &mut kinds,
                );
            }
            format_available_kinds(&kinds)
                .map(|list| format!("; available kinds: {list}"))
                .unwrap_or_default()
        } else {
            String::new()
        };
        format!(
            "(0 of {total_detected} symbols matched{exp_part}{kinds_part}{filt_part}{range_part}{avail_part})"
        )
    } else {
        "(no top-level symbols detected)".to_string()
    }
}

fn render_detailed_section(
    parsed: &ParsedFileData,
    display_path: &str,
    flat: Vec<FlatSymbol>,
    effective_mode: OutlineRenderMode,
    effective_exported_only: bool,
    allow_auto_fallback: bool,
    opts: &OutlineExecutionOpts,
) -> RenderedSection {
    let header = match opts.line_range {
        Some(range) => format!(
            "## Outline: {display_path} ({} lines, {})",
            parsed.line_count,
            range.format_label()
        ),
        None => format!("## Outline: {display_path} ({} lines)", parsed.line_count),
    };
    if flat.is_empty() {
        let empty_note =
            format_empty_match_note(parsed, effective_exported_only, allow_auto_fallback, opts);
        return RenderedSection::Static {
            full_text: format!("{header}\n{empty_note}"),
        };
    }

    let is_filtered = opts.raw_filter.is_some()
        || opts.kind_filter.is_some()
        || opts.line_range.is_some()
        || effective_exported_only;
    let has_match_filter =
        opts.filter_matcher.is_some() || opts.kind_filter.is_some() || opts.line_range.is_some();

    let current_start_line = opts.line_range.and_then(|r| r.start);

    match effective_mode {
        OutlineRenderMode::Standard | OutlineRenderMode::Auto | OutlineRenderMode::Names => {
            let body = flat
                .iter()
                .map(format_symbol_line)
                .collect::<Vec<_>>()
                .join("\n");
            let full_text = format!("{header}\n{body}");
            RenderedSection::Outline {
                header,
                symbols: flat,
                formatted_items: None,
                lazy_sigs: None,
                full_text,
                is_filtered,
                current_start_line,
            }
        }
        OutlineRenderMode::Signatures => {
            let lang = detect_file_lang(&parsed.abs_path);
            let formatted_items: Vec<String> = {
                let lines = split_normalized_lines(&parsed.normalized);
                flat.iter()
                    .map(|sym| {
                        if has_match_filter && !sym.is_match {
                            format_symbol_line(sym)
                        } else {
                            format_signature_item(&lines, sym, lang, true)
                        }
                    })
                    .collect()
            };
            let full_text = format!("{header}\n{}", formatted_items.join("\n"));
            let lazy_sigs = Some(LazySignatureSource::new(
                Arc::clone(&parsed.normalized),
                lang,
                has_match_filter,
            ));
            RenderedSection::Outline {
                header,
                symbols: flat,
                formatted_items: Some(formatted_items),
                lazy_sigs,
                full_text,
                is_filtered,
                current_start_line,
            }
        }
        OutlineRenderMode::IncludeBody => {
            let lines = split_normalized_lines(&parsed.normalized);
            let body_targets: Vec<FlatSymbol> = flat
                .iter()
                .filter(|s| {
                    s.is_match
                        && !opts
                            .line_range
                            .is_some_and(|r| s.has_children && !r.contains_line(s.decl_line))
                })
                .cloned()
                .collect();
            if body_targets.is_empty() {
                let anchors = flat
                    .iter()
                    .map(format_symbol_line)
                    .collect::<Vec<_>>()
                    .join("\n");
                let range_desc = opts
                    .line_range
                    .map(|r| format!(" in {}", r.format_label()))
                    .unwrap_or_default();
                return RenderedSection::Static {
                    full_text: format!(
                        "{header}\n{anchors}\n(no symbol declarations{range_desc}; enclosing container shown as outline anchor — use read_file for raw lines or widen startLine/endLine)"
                    ),
                };
            }
            let blocks = build_body_blocks(&lines, &body_targets);
            let full_text = render_full_body_section(&header, &blocks);
            RenderedSection::Body {
                header,
                blocks,
                full_text,
            }
        }
    }
}

fn push_prefix_line(
    prefix: &mut String,
    rem_chars: &mut usize,
    rem_bytes: &mut usize,
    line: &str,
) -> bool {
    let lc = line.chars().count();
    let lb = line.len();
    if *rem_chars > lc + 64 && *rem_bytes > lb + 64 {
        prefix.push_str(line);
        *rem_chars -= lc;
        *rem_bytes -= lb;
        true
    } else {
        false
    }
}

fn find_directory_path_for_line_range(paths: &[String], base_cwd: &Path) -> Option<String> {
    for raw_path in paths {
        if raw_path.contains(['\0', '\r', '\n']) {
            continue;
        }
        let Ok(abs_path) = resolve_checked_path(raw_path, base_cwd) else {
            continue;
        };
        if std::fs::metadata(&abs_path).is_ok_and(|meta| meta.is_dir()) {
            return Some(to_display_rel_path(base_cwd, &abs_path));
        }
    }
    None
}

fn execute_quick_outline_sync(opts: OutlineExecutionOpts) -> ToolOutput {
    if opts.line_range.is_some()
        && let Some(dir_display) = find_directory_path_for_line_range(&opts.paths, &opts.base_cwd)
    {
        return ToolOutput::err(format!(
            "Error: 'startLine'/'endLine' only supports file paths, not directory '{dir_display}'. Pass specific file paths or omit startLine/endLine."
        ));
    }

    let analyzer = TreeSitterAstAnalyzer;
    let expanded = match opts.dir_file_cap_override {
        Some(cap) => expand_outline_paths_with_cap(&opts.paths, &opts.base_cwd, &analyzer, cap),
        None => expand_outline_paths(&opts.paths, &opts.base_cwd, &analyzer),
    };

    let effective_mode = match opts.mode {
        OutlineRenderMode::Auto => {
            if expanded.has_dir {
                OutlineRenderMode::Names
            } else {
                OutlineRenderMode::Standard
            }
        }
        other => other,
    };

    let (mut effective_exported_only, allow_auto_fallback) = match opts.exported_only {
        Some(explicit) => (explicit, false),
        None if expanded.has_dir && effective_mode == OutlineRenderMode::Names => (true, true),
        None => (false, false),
    };

    let target_count = expanded.targets.len();
    let loaded: Vec<LoadedTarget> = expanded
        .targets
        .into_par_iter()
        .map(|target| load_single_target(target, &opts))
        .collect();

    let all_failed = !loaded.is_empty()
        && loaded
            .iter()
            .all(|t| matches!(t, LoadedTarget::Static { failed: true, .. }));

    // Filter symbols in memory; for directory auto-exported mode, gracefully fall back to all
    // symbols ONLY when relaxing `exported_only` actually surfaces at least one matching symbol.
    let mut filtered: Vec<Option<Vec<FlatSymbol>>> = loaded
        .iter()
        .map(|item| match item {
            LoadedTarget::Parsed(p) => Some(filter_and_flatten_symbols(
                &p.symbols,
                effective_exported_only,
                opts.filter_matcher.as_ref(),
                opts.kind_filter.as_ref(),
                opts.line_range,
            )),
            LoadedTarget::Static { .. } => None,
        })
        .collect();

    let mut used_auto_fallback = false;
    if allow_auto_fallback {
        let any_matched = filtered
            .iter()
            .any(|opt| opt.as_ref().is_some_and(|v| v.iter().any(|s| s.is_match)));
        let any_detected = loaded
            .iter()
            .any(|item| matches!(item, LoadedTarget::Parsed(p) if p.total_detected > 0));
        if !any_matched && any_detected {
            let fallback_filtered: Vec<Option<Vec<FlatSymbol>>> = loaded
                .iter()
                .map(|item| match item {
                    LoadedTarget::Parsed(p) => Some(filter_and_flatten_symbols(
                        &p.symbols,
                        false,
                        opts.filter_matcher.as_ref(),
                        opts.kind_filter.as_ref(),
                        opts.line_range,
                    )),
                    LoadedTarget::Static { .. } => None,
                })
                .collect();
            let fallback_matched = fallback_filtered
                .iter()
                .any(|opt| opt.as_ref().is_some_and(|v| v.iter().any(|s| s.is_match)));
            if fallback_matched {
                effective_exported_only = false;
                used_auto_fallback = true;
                filtered = fallback_filtered;
            }
        }
    }

    let mut prefix = String::new();
    let mut rem_chars = opts.max_chars;
    let mut rem_bytes = opts.max_bytes;

    if !all_failed && let Some(note) = opts.precedence_note {
        push_prefix_line(&mut prefix, &mut rem_chars, &mut rem_bytes, note);
    }
    if !expanded.incomplete_reasons.is_empty() {
        let banner = format!(
            "[incomplete dir scan: {}; narrow 'paths' to inspect the rest]\n",
            expanded.incomplete_reasons.join("; ")
        );
        push_prefix_line(&mut prefix, &mut rem_chars, &mut rem_bytes, &banner);
    }
    if used_auto_fallback {
        push_prefix_line(
            &mut prefix,
            &mut rem_chars,
            &mut rem_bytes,
            "[note: no exported symbols matched in directory; showing all symbols]\n",
        );
    }

    let mut parsed_indices: Vec<usize> = Vec::new();
    let mut parsed_rels: Vec<&str> = Vec::new();
    for (idx, item) in loaded.iter().enumerate() {
        if let LoadedTarget::Parsed(p) = item {
            parsed_indices.push(idx);
            parsed_rels.push(p.rel_display.as_str());
        }
    }
    let short_display: Option<Vec<Option<String>>> = if parsed_rels.len() >= 2 {
        extract_common_base_dir(&parsed_rels).and_then(|(base_prefix, stripped)| {
            let base_line = format!("[Base: \"{base_prefix}\"]\n");
            if !push_prefix_line(&mut prefix, &mut rem_chars, &mut rem_bytes, &base_line) {
                return None;
            }
            let mut mapped: Vec<Option<String>> = vec![None; loaded.len()];
            for (orig_idx, short_rel) in parsed_indices.into_iter().zip(stripped) {
                mapped[orig_idx] = Some(short_rel.to_string());
            }
            Some(mapped)
        })
    } else {
        None
    };

    let dir_kinds_hint_exported_only = if allow_auto_fallback {
        false
    } else {
        effective_exported_only
    };

    let body = if effective_mode == OutlineRenderMode::Names {
        let include_nested_matches = opts.filter_matcher.is_some()
            || opts.kind_filter.is_some()
            || opts.line_range.is_some();
        let range_label = opts.line_range.map(LineRange::format_label);
        let mut sections: Vec<String> = Vec::with_capacity(loaded.len());
        let mut matched_dir_files = 0usize;
        let mut omitted_dir_files = 0usize;
        let mut omitted_dir_kinds: BTreeSet<String> = BTreeSet::new();

        for (idx, (item, flat_opt)) in loaded.into_iter().zip(filtered).enumerate() {
            match item {
                LoadedTarget::Static { text, .. } => sections.push(text),
                LoadedTarget::Parsed(p) => {
                    let display = short_display
                        .as_ref()
                        .and_then(|v| v.get(idx))
                        .and_then(Option::as_deref)
                        .unwrap_or(p.rel_display.as_str());
                    let flat = flat_opt.unwrap_or_default();
                    if let Some(sec) = format_names_section(
                        display,
                        p.line_count,
                        range_label.as_deref(),
                        &flat,
                        include_nested_matches,
                    ) {
                        if p.from_dir {
                            matched_dir_files += 1;
                        }
                        sections.push(sec);
                    } else if p.from_dir {
                        omitted_dir_files += 1;
                        if matched_dir_files == 0 && opts.kind_filter.is_some() {
                            collect_available_kinds_into(
                                &p.symbols,
                                dir_kinds_hint_exported_only,
                                opts.filter_matcher.as_ref(),
                                opts.line_range,
                                &mut omitted_dir_kinds,
                            );
                        }
                    } else {
                        let empty_note = format_empty_match_note(
                            &p,
                            effective_exported_only,
                            allow_auto_fallback,
                            &opts,
                        );
                        let header = match range_label.as_deref() {
                            Some(label) => format!("## {display} ({}L, {label})", p.line_count),
                            None => format!("## {display} ({}L)", p.line_count),
                        };
                        sections.push(format!("{header}\n{empty_note}"));
                    }
                }
            }
        }

        let dir_avail_part = if matched_dir_files == 0 && opts.kind_filter.is_some() {
            format_available_kinds(&omitted_dir_kinds)
                .map(|list| format!("; available kinds: {list}"))
                .unwrap_or_default()
        } else {
            String::new()
        };
        let trailing_note = if sections.is_empty() && omitted_dir_files > 0 {
            if effective_exported_only && opts.raw_filter.is_none() && opts.kind_filter.is_none() {
                Some(format!(
                    "(0 exported symbols across {omitted_dir_files} files in directory; pass exportedOnly=false to include private symbols)"
                ))
            } else {
                Some(format!(
                    "(0 matching symbols across {omitted_dir_files} files in directory{dir_avail_part})"
                ))
            }
        } else if omitted_dir_files > 0 {
            if effective_exported_only && opts.raw_filter.is_none() && opts.kind_filter.is_none() {
                Some(format!(
                    "({omitted_dir_files} files with no exported symbols omitted; pass exportedOnly=false to include)"
                ))
            } else {
                Some(format!(
                    "({omitted_dir_files} files had 0 matching symbols{dir_avail_part})"
                ))
            }
        } else {
            None
        };

        assemble_names_sections(&sections, trailing_note.as_deref(), rem_chars, rem_bytes)
    } else {
        let is_filtered = opts.raw_filter.is_some()
            || opts.kind_filter.is_some()
            || opts.line_range.is_some()
            || effective_exported_only;
        let mut sections: Vec<RenderedSection> = Vec::with_capacity(loaded.len());
        let mut matched_dir_files = 0usize;
        let mut omitted_dir_files = 0usize;
        let mut omitted_dir_kinds: BTreeSet<String> = BTreeSet::new();

        for (idx, (item, flat_opt)) in loaded.into_iter().zip(filtered).enumerate() {
            match item {
                LoadedTarget::Static { text, .. } => {
                    sections.push(RenderedSection::Static { full_text: text });
                }
                LoadedTarget::Parsed(p) => {
                    let display = short_display
                        .as_ref()
                        .and_then(|v| v.get(idx))
                        .and_then(Option::as_deref)
                        .unwrap_or(p.rel_display.as_str());
                    let flat = flat_opt.unwrap_or_default();
                    if p.from_dir && is_filtered && flat.is_empty() {
                        omitted_dir_files += 1;
                        if matched_dir_files == 0 && opts.kind_filter.is_some() {
                            collect_available_kinds_into(
                                &p.symbols,
                                dir_kinds_hint_exported_only,
                                opts.filter_matcher.as_ref(),
                                opts.line_range,
                                &mut omitted_dir_kinds,
                            );
                        }
                        continue;
                    }
                    if p.from_dir && !flat.is_empty() {
                        matched_dir_files += 1;
                    }
                    sections.push(render_detailed_section(
                        &p,
                        display,
                        flat,
                        effective_mode,
                        effective_exported_only,
                        allow_auto_fallback,
                        &opts,
                    ));
                }
            }
        }

        if omitted_dir_files > 0 {
            let dir_avail_part = if matched_dir_files == 0 && opts.kind_filter.is_some() {
                format_available_kinds(&omitted_dir_kinds)
                    .map(|list| format!("; available kinds: {list}"))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let note = if sections.is_empty() {
                format!(
                    "(0 matching symbols across {omitted_dir_files} files in directory{dir_avail_part})"
                )
            } else {
                format!("({omitted_dir_files} files had 0 matching symbols{dir_avail_part})")
            };
            sections.push(RenderedSection::Static { full_text: note });
        }

        let batch_tip_count = if expanded.has_dir { 0 } else { target_count };
        assemble_budgeted_sections(&sections, batch_tip_count, rem_chars, rem_bytes)
    };

    ToolOutput {
        text: format!("{prefix}{body}"),
        is_error: all_failed,
        structured_content: None,
    }
}

async fn run_quick_outline_request_inner(
    request: QuickOutlineRequest,
    base_cwd: &Path,
    config: ToolRuntimeConfig,
    dir_file_cap_override: Option<usize>,
) -> ToolOutput {
    if request.paths.is_empty() {
        return missing_paths_error();
    }
    if request.paths.len() > MAX_OUTLINES {
        return ToolOutput::err(format!(
            "Error: limit exceeded (max {MAX_OUTLINES} paths per call)."
        ));
    }

    let validated_cwd = match validate_existing_dir(base_cwd, "cwd") {
        Ok(dir) => dir,
        Err(err) => return ToolOutput::err(err),
    };

    let max_bytes = config.inline_max_bytes.max(1);
    let (min_chars, default_chars) = agyrs_core::limits::compute_default_max_chars(
        max_bytes,
        agyrs_core::limits::DEFAULT_OUTLINE_MIN_MAX_CHARS,
    );
    let max_chars = request
        .max_chars
        .map(|v| v.clamp(min_chars, max_bytes))
        .unwrap_or(default_chars);

    let raw_filter = request
        .filter
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let filter_matcher = match SymbolFilter::compile(raw_filter.as_deref()) {
        Ok(matcher) => matcher,
        Err(err) => return ToolOutput::err(format!("Error: {err}")),
    };

    let raw_kinds = request
        .kinds
        .as_deref()
        .map(|ks| ks.join(","))
        .filter(|s| !s.trim().is_empty());
    let kind_filter = match KindFilter::compile(request.kinds.as_deref()) {
        Ok(kf) => kf,
        Err(err) => return ToolOutput::err(format!("Error: {err}")),
    };
    let line_range = match LineRange::from_bounds(request.start_line, request.end_line) {
        Ok(lr) => lr,
        Err(err) => return ToolOutput::err(format!("Error: {err}")),
    };

    let opts = OutlineExecutionOpts {
        base_cwd: validated_cwd,
        paths: request.paths,
        encoding: request.encoding,
        exported_only: request.exported_only,
        mode: request.mode,
        precedence_note: request.precedence_note,
        raw_filter,
        filter_matcher,
        raw_kinds,
        kind_filter,
        line_range,
        max_chars,
        max_bytes,
        workspace_engine: config.workspace_engine,
        dir_file_cap_override,
    };

    spawn_rayon(move || execute_quick_outline_sync(opts))
        .await
        .unwrap_or_else(|| ToolOutput::err("Internal error: quick_outline worker panicked"))
}

pub async fn run_quick_outline_request(
    request: QuickOutlineRequest,
    base_cwd: &Path,
    config: ToolRuntimeConfig,
) -> ToolOutput {
    run_quick_outline_request_inner(request, base_cwd, config, None).await
}

#[cfg(test)]
pub(crate) async fn run_quick_outline_with_dir_cap(
    request: QuickOutlineRequest,
    base_cwd: &Path,
    config: ToolRuntimeConfig,
    dir_file_cap: usize,
) -> ToolOutput {
    run_quick_outline_request_inner(request, base_cwd, config, Some(dir_file_cap)).await
}

pub async fn run_quick_outline(
    args: Value,
    base_cwd: &Path,
    config: ToolRuntimeConfig,
) -> ToolOutput {
    let request = match parse_quick_outline_from_json(&args) {
        Ok(req) => req,
        Err(err) => return err,
    };
    run_quick_outline_request_inner(request, base_cwd, config, None).await
}

#[cfg(test)]
mod strict_arg_tests {
    use super::{OutlineRenderMode, parse_quick_outline_from_json};
    use serde_json::json;

    #[test]
    fn quick_outline_rejects_unknown_keys_and_bad_types_but_allows_aliases_and_tool_summary() {
        let ok = parse_quick_outline_from_json(&json!({
            "files": ["a.rs"],
            "toolSummary": "Outline a.rs",
            "signatures": true
        }));
        assert!(ok.is_ok(), "legacy alias + toolSummary should pass");

        let typo = parse_quick_outline_from_json(&json!({
            "paths": ["a.rs"],
            "exported_only": true
        }))
        .unwrap_err();
        assert!(
            typo.text.contains("did you mean 'exportedOnly'"),
            "{}",
            typo.text
        );

        let bad_type = parse_quick_outline_from_json(&json!({
            "paths": ["a.rs"],
            "maxChars": "not-a-number"
        }))
        .unwrap_err();
        assert!(bad_type.text.contains("'maxChars'"), "{}", bad_type.text);
    }

    #[test]
    fn quick_outline_validates_view_and_kinds_parameters() {
        let csv = parse_quick_outline_from_json(&json!({
            "paths": ["src"],
            "view": "names",
            "kinds": "struct, enum, fn"
        }))
        .expect("csv kinds + view names");
        assert_eq!(csv.mode, OutlineRenderMode::Names);
        assert_eq!(
            csv.kinds,
            Some(vec![
                "struct".to_string(),
                "enum".to_string(),
                "fn".to_string()
            ])
        );
        assert_eq!(csv.exported_only, None);

        let arr = parse_quick_outline_from_json(&json!({
            "paths": ["src"],
            "view": "STANDARD",
            "kinds": ["interface", "function"],
            "exportedOnly": false
        }))
        .expect("array kinds + standard view");
        assert_eq!(arr.mode, OutlineRenderMode::Standard);
        assert_eq!(arr.exported_only, Some(false));
        assert_eq!(
            arr.kinds,
            Some(vec!["interface".to_string(), "function".to_string()])
        );

        let bad_view = parse_quick_outline_from_json(&json!({
            "paths": ["src"],
            "view": "compact"
        }))
        .unwrap_err();
        assert!(
            bad_view.text.contains("unsupported view"),
            "{}",
            bad_view.text
        );

        let bad_kinds_empty = parse_quick_outline_from_json(&json!({
            "paths": ["src"],
            "kinds": " , "
        }))
        .unwrap_err();
        assert!(
            bad_kinds_empty.text.contains("at least one symbol kind"),
            "{}",
            bad_kinds_empty.text
        );

        let bad_kinds_type = parse_quick_outline_from_json(&json!({
            "paths": ["src"],
            "kinds": 42
        }))
        .unwrap_err();
        assert!(
            bad_kinds_type.text.contains("'kinds' must be"),
            "{}",
            bad_kinds_type.text
        );

        let kind_alias_hint = parse_quick_outline_from_json(&json!({
            "paths": ["src"],
            "type": "struct"
        }))
        .unwrap_err();
        assert!(
            kind_alias_hint.text.contains("did you mean 'kinds'"),
            "{}",
            kind_alias_hint.text
        );
    }
}
