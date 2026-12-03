//! JSON argument parsing and strict schema validation for `quick_outline`.

use crate::render::filter::LineRange;
use agyrs_core::ToolOutput;
use agyrs_core::args::{
    PathListOptions, collect_unknown_key_errors, describe_value_type, format_unknown_keys_error,
    parse_path_list, parse_strict_optional_bool, parse_strict_optional_usize,
    with_validation_example,
};
use agyrs_core::encoding::{RequestedEncoding, normalize_requested_encoding};
use serde_json::Value;

pub use crate::render::filter::MAX_SYMBOLS_FILTER;
pub const MAX_OUTLINES: usize = 40;
pub const EXAMPLE_QUICK_OUTLINE: &str = r#"{"cwd":"C:\\path\\to\\repo","paths":["src/index.ts"]}"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutlineRenderMode {
    /// Adapts to input: `Standard` for explicit files, `Names` when any directory is given.
    #[default]
    Auto,
    Standard,
    Names,
    Signatures,
    IncludeBody,
}

#[derive(Debug, Clone)]
pub struct QuickOutlineRequest {
    pub paths: Vec<String>,
    pub filter: Option<String>,
    pub symbols: Option<Vec<String>>,
    pub kinds: Option<Vec<String>>,
    pub start_line: Option<usize>,
    pub end_line: Option<usize>,
    pub exported_only: Option<bool>,
    pub mode: OutlineRenderMode,
    pub precedence_note: Option<&'static str>,
    pub encoding: RequestedEncoding,
    pub max_chars: Option<usize>,
}

impl QuickOutlineRequest {
    /// Applies CLI mode flags onto a request (including one loaded from JSON) while strictly
    /// preserving `IncludeBody > Signatures > explicit View > Auto` precedence and notes.
    pub fn apply_mode_flags(
        &mut self,
        cli_include_body: bool,
        cli_signatures: bool,
        cli_view: Option<OutlineRenderMode>,
    ) {
        let base_body = self.mode == OutlineRenderMode::IncludeBody;
        let base_sigs = self.mode == OutlineRenderMode::Signatures
            || self
                .precedence_note
                .is_some_and(|n| n.contains("signatures"));
        let base_explicit_view = matches!(
            self.mode,
            OutlineRenderMode::Names | OutlineRenderMode::Standard
        ) || self.precedence_note.is_some_and(|n| n.contains("view"));

        let has_body = base_body || cli_include_body;
        let has_sigs = base_sigs || cli_signatures;
        let cli_explicit_view = matches!(
            cli_view,
            Some(OutlineRenderMode::Names | OutlineRenderMode::Standard)
        );
        let has_explicit_view = base_explicit_view || cli_explicit_view;

        self.precedence_note = compute_precedence_note(has_body, has_sigs, has_explicit_view);

        if has_body {
            self.mode = OutlineRenderMode::IncludeBody;
        } else if has_sigs {
            self.mode = OutlineRenderMode::Signatures;
        } else if let Some(v) = cli_view {
            self.mode = v;
        }
    }
}

const FALLBACK_ADVICE: &str =
    "immediately fall back to parallel built-in read_file(StartLine, EndLine) calls.";

const PATH_LIST_OPTIONS: PathListOptions<'static> = PathListOptions {
    tool_name: "quick_outline",
    example_json: EXAMPLE_QUICK_OUTLINE,
    fallback_advice: FALLBACK_ADVICE,
    max_items: MAX_OUTLINES,
    item_label: "file or directory path string",
};

pub(crate) fn missing_paths_error() -> ToolOutput {
    ToolOutput::err(with_validation_example(
        "Error: provide at least one file or directory path in 'paths'.",
        EXAMPLE_QUICK_OUTLINE,
    ))
}

fn parse_symbols_from_json(raw: Option<&Value>) -> Result<Option<Vec<String>>, ToolOutput> {
    match raw {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(arr)) => {
            if arr.is_empty() || arr.len() > MAX_SYMBOLS_FILTER {
                return Err(ToolOutput::err(format!(
                    "Error: 'symbols' must contain 1 to {MAX_SYMBOLS_FILTER} non-empty symbol names."
                )));
            }
            let mut items = Vec::with_capacity(arr.len());
            for elem in arr {
                let Some(s) = elem.as_str() else {
                    return Err(ToolOutput::err(format!(
                        "Error: 'symbols' entries must be strings (got {}).",
                        describe_value_type(Some(elem))
                    )));
                };
                let trimmed = s.trim();
                if trimmed.is_empty() {
                    return Err(ToolOutput::err(
                        "Error: 'symbols' entries must be non-empty symbol names.",
                    ));
                }
                items.push(trimmed.to_string());
            }
            Ok(Some(items))
        }
        Some(other) => Err(ToolOutput::err(format!(
            "Error: 'symbols' must be an array of symbol name strings (got {}).",
            describe_value_type(Some(other))
        ))),
    }
}

fn parse_kinds_from_json(raw: Option<&Value>) -> Result<Option<Vec<String>>, ToolOutput> {
    match raw {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let items: Vec<String> = s
                .split(',')
                .map(|part| part.trim().to_string())
                .filter(|part| !part.is_empty())
                .collect();
            if items.is_empty() {
                return Err(ToolOutput::err(
                    "Error: 'kinds' must contain at least one symbol kind (e.g. 'struct,enum,fn,method').",
                ));
            }
            Ok(Some(items))
        }
        Some(Value::Array(arr)) => {
            let mut items = Vec::with_capacity(arr.len());
            for elem in arr {
                let Some(s) = elem.as_str() else {
                    return Err(ToolOutput::err(format!(
                        "Error: 'kinds' entries must be strings (got {}).",
                        describe_value_type(Some(elem))
                    )));
                };
                for part in s.split(',') {
                    let trimmed = part.trim();
                    if !trimmed.is_empty() {
                        items.push(trimmed.to_string());
                    }
                }
            }
            if items.is_empty() {
                return Err(ToolOutput::err(
                    "Error: 'kinds' must contain at least one symbol kind (e.g. 'struct,enum,fn,method').",
                ));
            }
            Ok(Some(items))
        }
        Some(other) => Err(ToolOutput::err(format!(
            "Error: 'kinds' must be a comma-separated string or array of strings (got {}).",
            describe_value_type(Some(other))
        ))),
    }
}

fn parse_view_from_json(raw: Option<&Value>) -> Result<Option<OutlineRenderMode>, ToolOutput> {
    match raw {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Some(OutlineRenderMode::Auto)),
            "names" => Ok(Some(OutlineRenderMode::Names)),
            "standard" => Ok(Some(OutlineRenderMode::Standard)),
            _ => {
                let quoted = serde_json::to_string(s).unwrap_or_else(|_| format!("\"{s}\""));
                Err(ToolOutput::err(format!(
                    "Error: unsupported view {quoted}. Supported: auto, names, standard."
                )))
            }
        },
        Some(other) => Err(ToolOutput::err(format!(
            "Error: 'view' must be a string (auto, names, standard; got {}).",
            describe_value_type(Some(other))
        ))),
    }
}

pub(crate) fn compute_precedence_note(
    has_body: bool,
    has_signatures: bool,
    has_explicit_view: bool,
) -> Option<&'static str> {
    match (has_body, has_signatures, has_explicit_view) {
        (true, true, true) => {
            Some("[note: includeBody takes precedence over signatures and view]\n")
        }
        (true, true, false) => Some("[note: includeBody takes precedence over signatures]\n"),
        (true, false, true) => Some("[note: includeBody takes precedence over view]\n"),
        (false, true, true) => Some("[note: signatures takes precedence over view]\n"),
        _ => None,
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
        "symbols",
        "kinds",
        "startLine",
        "endLine",
        "exportedOnly",
        "view",
        "signatures",
        "includeBody",
        "encoding",
        "maxChars",
    ];
    const EXTRA_ALLOWED: &[&str] = &["toolSummary", "outlines", "files"];
    const ALIAS_HINTS: &[(&str, &str)] = &[
        ("outlines", "paths"),
        ("files", "paths"),
        ("symbol", "symbols"),
        ("kind", "kinds"),
        ("type", "kinds"),
        ("types", "kinds"),
        ("start_line", "startLine"),
        ("end_line", "endLine"),
        ("fromLine", "startLine"),
        ("toLine", "endLine"),
        ("lines", "startLine"),
    ];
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
    let start_line =
        parse_strict_optional_usize(obj.get("startLine"), "startLine").map_err(ToolOutput::err)?;
    let end_line =
        parse_strict_optional_usize(obj.get("endLine"), "endLine").map_err(ToolOutput::err)?;
    LineRange::from_bounds(start_line, end_line)
        .map_err(|err| ToolOutput::err(format!("Error: {err}")))?;
    let exported_only = parse_strict_optional_bool(obj.get("exportedOnly"), "exportedOnly")
        .map_err(ToolOutput::err)?;
    let signatures = parse_strict_optional_bool(obj.get("signatures"), "signatures")
        .map_err(ToolOutput::err)?
        .unwrap_or(false);
    let include_body = parse_strict_optional_bool(obj.get("includeBody"), "includeBody")
        .map_err(ToolOutput::err)?
        .unwrap_or(false);
    let view = parse_view_from_json(obj.get("view"))?;
    let kinds = parse_kinds_from_json(obj.get("kinds"))?;

    let has_explicit_view = matches!(
        view,
        Some(OutlineRenderMode::Names | OutlineRenderMode::Standard)
    );
    let precedence_note = compute_precedence_note(include_body, signatures, has_explicit_view);

    let mode = if include_body {
        OutlineRenderMode::IncludeBody
    } else if signatures {
        OutlineRenderMode::Signatures
    } else {
        view.unwrap_or(OutlineRenderMode::Auto)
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

    let symbols = parse_symbols_from_json(obj.get("symbols"))?;
    if filter.is_some() && symbols.is_some() {
        return Err(ToolOutput::err(
            "Error: do not combine 'symbols' with 'filter'; use 'symbols' for exact multi-symbol selection or 'filter' for substring/regex matching.",
        ));
    }

    Ok(QuickOutlineRequest {
        paths,
        filter,
        symbols,
        kinds,
        start_line,
        end_line,
        exported_only,
        mode,
        precedence_note,
        encoding,
        max_chars,
    })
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
