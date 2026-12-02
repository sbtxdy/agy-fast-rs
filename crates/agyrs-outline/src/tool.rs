//! `quick_outline` domain request, JSON adapter, parallel Rayon extraction, and budget packing.

use agyrs_core::args::{
    PathListOptions, collect_unknown_key_errors, describe_value_type, format_unknown_keys_error,
    parse_optional_bool, parse_path_list, parse_strict_optional_bool, parse_strict_optional_usize,
    with_validation_example,
};
use agyrs_core::encoding::{
    BoundedTextRead, RequestedEncoding, normalize_crlf_cow, normalize_requested_encoding,
    read_text_file_bounded_auto_gb,
};
use agyrs_core::lang::detect_file_lang;
use agyrs_core::paths::{
    extract_common_base_dir, is_windows_reserved_device_path, resolve_checked_path,
    to_display_rel_path, validate_existing_dir,
};
use agyrs_core::rayon_bridge::spawn_rayon;
use agyrs_core::workspace::{FileFingerprint, WorkspaceEngine};
use agyrs_core::{AstAnalyzer, OutlineSymbol, ToolOutput, ToolRuntimeConfig};
use rayon::prelude::*;
use serde_json::Value;
use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::TreeSitterAstAnalyzer;
use crate::lang::{count_source_lines, split_normalized_lines};
use crate::render::body::{build_body_blocks, render_full_body_section};
use crate::render::budget_pack::{
    LazySignatureSource, RenderedSection, assemble_budgeted_sections, format_symbol_line,
};
use crate::render::filter::{FlatSymbol, SymbolFilter, count_symbols, filter_and_flatten_symbols};
use crate::render::signatures::format_signature_item;

pub const MAX_OUTLINES: usize = 40;
pub const EXAMPLE_QUICK_OUTLINE: &str = r#"{"cwd":"C:\\path\\to\\repo","paths":["src/index.ts"]}"#;

const FALLBACK_ADVICE: &str =
    "immediately fall back to parallel built-in read_file(StartLine, EndLine) calls.";

const PATH_LIST_OPTIONS: PathListOptions<'static> = PathListOptions {
    tool_name: "quick_outline",
    example_json: EXAMPLE_QUICK_OUTLINE,
    fallback_advice: FALLBACK_ADVICE,
    max_items: MAX_OUTLINES,
    item_label: "file path string",
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutlineRenderMode {
    #[default]
    Standard,
    Signatures,
    IncludeBody,
}

#[derive(Debug, Clone)]
pub struct QuickOutlineRequest {
    pub paths: Vec<String>,
    pub filter: Option<String>,
    pub exported_only: bool,
    pub mode: OutlineRenderMode,
    pub encoding: RequestedEncoding,
    pub max_chars: Option<usize>,
}

const INCLUDE_BODY_PRECEDENCE_NOTE: &str = "[note: includeBody takes precedence over signatures]\n";

struct OutlineExecutionOpts {
    base_cwd: PathBuf,
    paths: Vec<String>,
    encoding: RequestedEncoding,
    exported_only: bool,
    mode: OutlineRenderMode,
    note_include_body_precedence: bool,
    raw_filter: Option<String>,
    filter_matcher: Option<SymbolFilter>,
    max_chars: usize,
    max_bytes: usize,
    workspace_engine: Option<&'static WorkspaceEngine>,
}

struct SectionOutcome {
    section: RenderedSection,
    failed: bool,
}

fn missing_paths_error() -> ToolOutput {
    ToolOutput::err(with_validation_example(
        "Error: provide at least one file path in 'paths'.",
        EXAMPLE_QUICK_OUTLINE,
    ))
}

fn static_outcome(full_text: String, failed: bool) -> SectionOutcome {
    SectionOutcome {
        section: RenderedSection::Static { full_text },
        failed,
    }
}

fn render_outline_section(
    raw_path: &str,
    display_path_override: Option<&str>,
    opts: &OutlineExecutionOpts,
) -> SectionOutcome {
    let analyzer = TreeSitterAstAnalyzer;
    if raw_path.contains(['\0', '\r', '\n']) {
        return static_outcome(
            format!(
                "## Outline: {raw_path:?}\nERROR: Path contains invalid control characters: {raw_path:?}"
            ),
            true,
        );
    }
    let abs_path = match resolve_checked_path(raw_path, &opts.base_cwd) {
        Ok(path) => path,
        Err(err) => {
            let msg = err.strip_prefix("Error: ").unwrap_or(&err);
            return static_outcome(format!("## Outline: {raw_path}\nERROR: {msg}"), true);
        }
    };
    let display_path: Cow<'_, str> = match display_path_override {
        Some(path) => Cow::Borrowed(path),
        None => Cow::Owned(to_display_rel_path(&opts.base_cwd, &abs_path)),
    };

    if is_windows_reserved_device_path(&abs_path.to_string_lossy()) {
        return static_outcome(
            format!(
                "## Outline: {display_path}\nERROR: Refusing to read Windows reserved device path: {display_path}"
            ),
            true,
        );
    }

    const MAX_OUTLINE_FILE_BYTES: u64 = 10 * 1024 * 1024;
    let supported = analyzer.is_supported_path(&abs_path);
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
                return static_outcome(
                    format!(
                        "## Outline: {display_path}\n(file exceeds 10 MiB outline limit ({:.1} MiB); use read_file with StartLine/EndLine directly)",
                        len as f64 / (1024.0 * 1024.0)
                    ),
                    false,
                );
            }
            Ok(BoundedTextRead::NotRegularFile) => {
                return static_outcome(
                    format!(
                        "## Outline: {display_path}\nERROR: Path is not a regular file: {}",
                        abs_path.display()
                    ),
                    true,
                );
            }
            Err(e) => {
                return static_outcome(format!("## Outline: {display_path}\nERROR: {e}"), true);
            }
        };

        let normalized_str: String = match normalize_crlf_cow(&decoded.raw_content) {
            Cow::Borrowed(_) => decoded.raw_content,
            Cow::Owned(s) => s,
        };

        if !supported {
            let line_count = count_source_lines(&normalized_str);
            let header = format!("## Outline: {display_path} ({line_count} lines)");
            let type_label = abs_path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| format!(".{}", e.to_ascii_lowercase()))
                .unwrap_or_else(|| {
                    abs_path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| display_path.into_owned())
                });
            return static_outcome(
                format!(
                    "{header}\n(unsupported file type '{type_label}' for outline; use read_file directly)"
                ),
                false,
            );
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

    let normalized: &str = &normalized_arc;
    let line_count = count_source_lines(normalized);
    let header = format!("## Outline: {display_path} ({line_count} lines)");

    let total_detected = count_symbols(&symbols_arc);
    let flat = filter_and_flatten_symbols(
        &symbols_arc,
        opts.exported_only,
        opts.filter_matcher.as_ref(),
    );

    if flat.is_empty() {
        let empty_note = if total_detected > 0 && (opts.raw_filter.is_some() || opts.exported_only)
        {
            let exp_part = if opts.exported_only {
                " exportedOnly"
            } else {
                ""
            };
            let filt_part = match opts.raw_filter.as_deref() {
                Some(f) => {
                    let quoted = serde_json::to_string(f).unwrap_or_else(|_| format!("\"{f}\""));
                    format!(" filter {quoted}")
                }
                None => String::new(),
            };
            format!("(0 of {total_detected} symbols matched{exp_part}{filt_part})")
        } else {
            "(no top-level symbols detected)".to_string()
        };
        return static_outcome(format!("{header}\n{empty_note}"), false);
    }

    let is_filtered = opts.raw_filter.is_some() || opts.exported_only;
    match opts.mode {
        OutlineRenderMode::Standard => {
            let body = flat
                .iter()
                .map(format_symbol_line)
                .collect::<Vec<_>>()
                .join("\n");
            let full_text = format!("{header}\n{body}");
            SectionOutcome {
                section: RenderedSection::Outline {
                    header,
                    symbols: flat,
                    formatted_items: None,
                    lazy_sigs: None,
                    full_text,
                    is_filtered,
                },
                failed: false,
            }
        }
        OutlineRenderMode::Signatures => {
            let lang = detect_file_lang(&abs_path);
            let has_name_filter = opts.filter_matcher.is_some();
            let formatted_items: Vec<String> = {
                let lines = split_normalized_lines(normalized);
                flat.iter()
                    .map(|sym| {
                        if has_name_filter && !sym.is_match {
                            format_symbol_line(sym)
                        } else {
                            format_signature_item(&lines, sym, lang, true)
                        }
                    })
                    .collect()
            };
            let full_text = format!("{header}\n{}", formatted_items.join("\n"));
            let lazy_sigs = Some(LazySignatureSource::new(
                Arc::clone(&normalized_arc),
                lang,
                has_name_filter,
            ));
            SectionOutcome {
                section: RenderedSection::Outline {
                    header,
                    symbols: flat,
                    formatted_items: Some(formatted_items),
                    lazy_sigs,
                    full_text,
                    is_filtered,
                },
                failed: false,
            }
        }
        OutlineRenderMode::IncludeBody => {
            let lines = split_normalized_lines(normalized);
            let body_targets: Vec<FlatSymbol> = flat.into_iter().filter(|s| s.is_match).collect();
            let blocks = build_body_blocks(&lines, &body_targets);
            let full_text = render_full_body_section(&header, &blocks);
            SectionOutcome {
                section: RenderedSection::Body {
                    header,
                    blocks,
                    full_text,
                },
                failed: false,
            }
        }
    }
}

fn execute_quick_outline_sync(opts: OutlineExecutionOpts) -> ToolOutput {
    let rel_paths: Vec<Option<String>> = opts
        .paths
        .iter()
        .map(|raw_path| {
            if raw_path.contains(['\0', '\r', '\n']) {
                return None;
            }
            let abs_path = resolve_checked_path(raw_path, &opts.base_cwd).ok()?;
            Some(to_display_rel_path(&opts.base_cwd, &abs_path))
        })
        .collect();

    let note_line = if opts.note_include_body_precedence
        && opts.max_chars > INCLUDE_BODY_PRECEDENCE_NOTE.chars().count() + 64
        && opts.max_bytes > INCLUDE_BODY_PRECEDENCE_NOTE.len() + 64
    {
        INCLUDE_BODY_PRECEDENCE_NOTE
    } else {
        ""
    };
    let rem_chars_after_note = opts.max_chars.saturating_sub(note_line.chars().count());
    let rem_bytes_after_note = opts.max_bytes.saturating_sub(note_line.len());

    let base_compact: Option<(String, Vec<&str>)> = if rel_paths.iter().all(Option::is_some) {
        let valid_rels: Vec<&str> = rel_paths.iter().filter_map(Option::as_deref).collect();
        extract_common_base_dir(&valid_rels).and_then(|(base_prefix, stripped)| {
            let candidate = format!("[Base: \"{base_prefix}\"]\n");
            (rem_chars_after_note > candidate.chars().count() + 64
                && rem_bytes_after_note > candidate.len() + 64)
                .then_some((candidate, stripped))
        })
    } else {
        None
    };

    let outcomes: Vec<SectionOutcome> = opts
        .paths
        .par_iter()
        .enumerate()
        .map(|(idx, raw_path)| {
            let display_override = match &base_compact {
                Some((_, shorts)) => Some(shorts[idx]),
                None => rel_paths[idx].as_deref(),
            };
            render_outline_section(raw_path, display_override, &opts)
        })
        .collect();

    let all_failed = !outcomes.is_empty() && outcomes.iter().all(|o| o.failed);
    let sections: Vec<RenderedSection> = outcomes.into_iter().map(|o| o.section).collect();
    let (body_max_chars, body_max_bytes) = match &base_compact {
        Some((base_line, _)) => (
            rem_chars_after_note.saturating_sub(base_line.chars().count()),
            rem_bytes_after_note.saturating_sub(base_line.len()),
        ),
        None => (rem_chars_after_note, rem_bytes_after_note),
    };
    let body =
        assemble_budgeted_sections(&sections, opts.paths.len(), body_max_chars, body_max_bytes);
    let emit_note = !note_line.is_empty() && !all_failed;
    let text = match (emit_note, base_compact) {
        (true, Some((base_line, _))) => format!("{note_line}{base_line}{body}"),
        (true, None) => format!("{note_line}{body}"),
        (false, Some((base_line, _))) => format!("{base_line}{body}"),
        (false, None) => body,
    };

    ToolOutput {
        text,
        is_error: all_failed,
    }
}

pub fn parse_quick_outline_from_json(args: &Value) -> Result<QuickOutlineRequest, ToolOutput> {
    let Some(obj) = args.as_object() else {
        return Err(missing_paths_error());
    };

    const TOP_LEVEL_KEYS: &[&str] = &[
        "cwd",
        "paths",
        "filter",
        "exportedOnly",
        "signatures",
        "includeBody",
        "encoding",
        "maxChars",
    ];
    const EXTRA_ALLOWED: &[&str] = &["toolSummary", "outlines", "files"];
    const ALIAS_HINTS: &[(&str, &str)] = &[("outlines", "paths"), ("files", "paths")];
    let unknown = collect_unknown_key_errors(obj, TOP_LEVEL_KEYS, EXTRA_ALLOWED, ALIAS_HINTS, "");
    if !unknown.is_empty() {
        return Err(ToolOutput::err(format_unknown_keys_error(
            "quick_outline",
            &unknown,
        )));
    }

    let raw_paths = obj
        .get("paths")
        .or_else(|| obj.get("outlines"))
        .or_else(|| obj.get("files"));
    let Some(raw_paths) = raw_paths else {
        return Err(missing_paths_error());
    };

    let paths = parse_path_list(raw_paths, &PATH_LIST_OPTIONS).map_err(ToolOutput::err)?;
    if paths.is_empty() {
        return Err(missing_paths_error());
    }

    let encoding = match obj.get("encoding") {
        None | Some(Value::Null) => RequestedEncoding::Auto,
        Some(Value::String(s)) => match normalize_requested_encoding(s) {
            Some(enc) => enc,
            None => {
                let quoted = serde_json::to_string(s).unwrap_or_else(|_| format!("\"{s}\""));
                return Err(ToolOutput::err(format!(
                    "Error: unsupported encoding {quoted}. Supported: auto, utf-8, utf-16le, utf-16be, gb18030, gbk."
                )));
            }
        },
        Some(other) => {
            return Err(ToolOutput::err(format!(
                "Error: unsupported encoding {other}. Supported: auto, utf-8, utf-16le, utf-16be, gb18030, gbk."
            )));
        }
    };

    let max_chars =
        parse_strict_optional_usize(obj.get("maxChars"), "maxChars").map_err(ToolOutput::err)?;
    let exported_only = parse_strict_optional_bool(obj.get("exportedOnly"), "exportedOnly")
        .map_err(ToolOutput::err)?
        .unwrap_or(false);
    let signatures = parse_strict_optional_bool(obj.get("signatures"), "signatures")
        .map_err(ToolOutput::err)?
        .unwrap_or(false);
    let include_body = parse_strict_optional_bool(obj.get("includeBody"), "includeBody")
        .map_err(ToolOutput::err)?
        .unwrap_or(false);
    let mode = if include_body {
        OutlineRenderMode::IncludeBody
    } else if signatures {
        OutlineRenderMode::Signatures
    } else {
        OutlineRenderMode::Standard
    };
    let filter = match obj.get("filter") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        Some(other) => {
            return Err(ToolOutput::err(format!(
                "Error: 'filter' must be a string (got {}).",
                describe_value_type(Some(other))
            )));
        }
    };

    Ok(QuickOutlineRequest {
        paths,
        filter,
        exported_only,
        mode,
        encoding,
        max_chars,
    })
}

async fn run_quick_outline_request_inner(
    request: QuickOutlineRequest,
    base_cwd: &Path,
    config: ToolRuntimeConfig,
    note_include_body_precedence: bool,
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

    let opts = OutlineExecutionOpts {
        base_cwd: validated_cwd,
        paths: request.paths,
        encoding: request.encoding,
        exported_only: request.exported_only,
        mode: request.mode,
        note_include_body_precedence,
        raw_filter,
        filter_matcher,
        max_chars,
        max_bytes,
        workspace_engine: config.workspace_engine,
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
    run_quick_outline_request_inner(request, base_cwd, config, false).await
}

pub async fn run_quick_outline(
    args: Value,
    base_cwd: &Path,
    config: ToolRuntimeConfig,
) -> ToolOutput {
    let both_sigs_and_body = args.as_object().is_some_and(|obj| {
        parse_optional_bool(obj.get("signatures")).unwrap_or(false)
            && parse_optional_bool(obj.get("includeBody")).unwrap_or(false)
    });
    let request = match parse_quick_outline_from_json(&args) {
        Ok(req) => req,
        Err(err) => return err,
    };
    run_quick_outline_request_inner(request, base_cwd, config, both_sigs_and_body).await
}

#[cfg(test)]
mod strict_arg_tests {
    use super::parse_quick_outline_from_json;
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
}
