//! Public MCP tool schema definitions, single-source tool registry, and unified dispatch wiring.

use crate::protocol::{RegisteredTool, ToolCallOverrides};
use agyrs_analyze::{
    MAX_CALLERS_PER_SYMBOL, MAX_DEP_GRAPH_DEPTH, MAX_DEP_GRAPH_PATHS, MAX_DIFF_IMPACT_PATHS,
    MIN_CALLERS_PER_SYMBOL, MIN_DEP_GRAPH_DEPTH, run_dep_graph, run_diff_impact,
};
use agyrs_core::args::{parse_maybe_json_array, parse_maybe_string_or_json_array};
use agyrs_core::limits::{
    DEFAULT_ANALYZE_MIN_MAX_CHARS, DEFAULT_OUTLINE_MIN_MAX_CHARS, DEFAULT_SEARCH_MIN_MAX_CHARS,
    DEFAULT_VERIFY_MAX_CHARS, DEFAULT_VERIFY_TIMEOUT_SEC, MCP_CALL_BUDGET_SEC,
    MIN_VERIFY_MAX_CHARS, compute_default_max_chars, compute_max_verify_chars_upper,
    resolve_inline_max_bytes,
};
use agyrs_core::paths::{normalize_abs_target, resolve_tool_cwd};
use agyrs_core::{AstAnalyzer, ToolOutput, ToolRuntimeConfig};
use agyrs_edits::{MAX_EDITS_PER_CALL, run_apply_edits_with_provider};
use agyrs_outline::{
    MAX_DIR_OUTLINE_FILES, MAX_OUTLINES, TreeSitterAstAnalyzer, run_quick_outline,
};
use agyrs_search::{
    DEFAULT_MAX_RESULTS, MAX_CONTEXT_LINES, MAX_MAX_DEPTH, MAX_MAX_LINE_CHARS, MAX_MAX_RESULTS,
    MAX_QUERIES_PER_CALL, MIN_MAX_DEPTH, MIN_MAX_LINE_CHARS, MIN_MAX_RESULTS, run_batch_search,
};
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

type ToolDispatchFuture = Pin<Box<dyn Future<Output = ToolOutput> + Send>>;
type ToolDispatchFn =
    fn(Value, PathBuf, ToolRuntimeConfig, Arc<dyn AstAnalyzer>) -> ToolDispatchFuture;

/// Single source of truth for registered MCP tools, their schema builders, and CLI mappings.
pub struct ToolSpec {
    pub name: &'static str,
    pub cli_subcommand: &'static str,
    pub read_only: bool,
    pub build_definition: fn(usize) -> Value,
    pub dispatch: ToolDispatchFn,
    pub extract_absolute_targets: fn(&Map<String, Value>) -> Option<Vec<PathBuf>>,
}

fn read_only_annotations() -> Value {
    json!({
        "readOnlyHint": true,
        "destructiveHint": false,
        "idempotentHint": true,
        "openWorldHint": false
    })
}

fn mutating_annotations() -> Value {
    json!({
        "readOnlyHint": false,
        "destructiveHint": true,
        "idempotentHint": false,
        "openWorldHint": false
    })
}

fn extract_batch_search_abs_targets(args: &Map<String, Value>) -> Option<Vec<PathBuf>> {
    let items = parse_maybe_json_array(args.get("queries")).ok()?;
    if items.is_empty() {
        return None;
    }
    items
        .iter()
        .map(|v| normalize_abs_target(v.as_object()?.get("path")))
        .collect()
}

fn extract_apply_edits_abs_targets(args: &Map<String, Value>) -> Option<Vec<PathBuf>> {
    let items = parse_maybe_json_array(args.get("edits")).ok()?;
    if items.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    for entry in &items {
        let obj = entry.as_object()?;
        out.push(normalize_abs_target(obj.get("path"))?);
        if let Some(ren) = obj.get("renameTo")
            && !ren.is_null()
        {
            out.push(normalize_abs_target(Some(ren))?);
        }
    }
    if args.get("dryRun") != Some(&Value::Bool(true))
        && let Some(verify) = args.get("verify")
    {
        match verify {
            Value::String(s) if !s.trim().is_empty() => return None,
            Value::Object(obj) => out.push(normalize_abs_target(obj.get("cwd"))?),
            Value::Null => {}
            _ => return None,
        }
    }
    Some(out)
}

fn extract_abs_targets_from_raw(raw: Option<&Value>) -> Option<Vec<PathBuf>> {
    let items = parse_maybe_string_or_json_array(Some(raw?)).ok()?;
    if items.is_empty() {
        return None;
    }
    items
        .iter()
        .map(|v| normalize_abs_target(Some(v)))
        .collect()
}

fn extract_quick_outline_abs_targets(args: &Map<String, Value>) -> Option<Vec<PathBuf>> {
    extract_abs_targets_from_raw(
        args.get("paths")
            .or_else(|| args.get("outlines"))
            .or_else(|| args.get("files")),
    )
}

fn extract_paths_field_abs_targets(args: &Map<String, Value>) -> Option<Vec<PathBuf>> {
    extract_abs_targets_from_raw(args.get("paths"))
}

macro_rules! tool_dispatch {
    ($fn_name:ident, |$args:ident, $cwd:ident, $cfg:ident, $ast:ident| $body:expr) => {
        fn $fn_name(
            $args: Value,
            $cwd: PathBuf,
            $cfg: ToolRuntimeConfig,
            $ast: Arc<dyn AstAnalyzer>,
        ) -> ToolDispatchFuture {
            Box::pin(async move { $body.await })
        }
    };
}

tool_dispatch!(dispatch_batch_search, |a, cwd, cfg, ast| run_batch_search(
    a, &cwd, cfg, ast
));
tool_dispatch!(dispatch_apply_edits, |a, cwd, cfg, ast| {
    run_apply_edits_with_provider(a, &cwd, cfg, Some(ast))
});
tool_dispatch!(dispatch_quick_outline, |a, cwd, cfg, _ast| {
    run_quick_outline(a, &cwd, cfg)
});
tool_dispatch!(dispatch_diff_impact, |a, cwd, cfg, ast| run_diff_impact(
    a, &cwd, cfg, ast
));
tool_dispatch!(dispatch_dep_graph, |a, cwd, cfg, ast| run_dep_graph(
    a, &cwd, cfg, ast
));

pub const TOOL_SPECS: &[ToolSpec] = &[
    ToolSpec {
        name: "batch_search",
        cli_subcommand: "search",
        read_only: true,
        build_definition: build_batch_search_definition,
        dispatch: dispatch_batch_search,
        extract_absolute_targets: extract_batch_search_abs_targets,
    },
    ToolSpec {
        name: "apply_edits",
        cli_subcommand: "apply",
        read_only: false,
        build_definition: build_apply_edits_definition,
        dispatch: dispatch_apply_edits,
        extract_absolute_targets: extract_apply_edits_abs_targets,
    },
    ToolSpec {
        name: "quick_outline",
        cli_subcommand: "outline",
        read_only: true,
        build_definition: build_quick_outline_definition,
        dispatch: dispatch_quick_outline,
        extract_absolute_targets: extract_quick_outline_abs_targets,
    },
    ToolSpec {
        name: "diff_impact",
        cli_subcommand: "diff-impact",
        read_only: true,
        build_definition: build_diff_impact_definition,
        dispatch: dispatch_diff_impact,
        extract_absolute_targets: extract_paths_field_abs_targets,
    },
    ToolSpec {
        name: "dep_graph",
        cli_subcommand: "dep-graph",
        read_only: true,
        build_definition: build_dep_graph_definition,
        dispatch: dispatch_dep_graph,
        extract_absolute_targets: extract_paths_field_abs_targets,
    },
];

pub fn build_batch_search_definition(inline_max_bytes: usize) -> Value {
    let (min_max_chars, default_search_max_chars) =
        compute_default_max_chars(inline_max_bytes, DEFAULT_SEARCH_MIN_MAX_CHARS);
    json!({
        "name": "batch_search",
        "description": format!(
            "Parallel text/regex/glob/git search; summary/kind/maxDepth/wordBoundary/enclosing/enclosingRole/excludeComments/excludeStrings/encoding/withStats. Default: content, maxResults={DEFAULT_MAX_RESULTS}, maxChars={default_search_max_chars}/{inline_max_bytes}B; abs cwd."
        ),
        "annotations": read_only_annotations(),
        "inputSchema": {
            "type": "object",
            "properties": {
                "cwd": { "type": "string" },
                "queries": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": MAX_QUERIES_PER_CALL,
                    "items": {
                        "type": "object",
                        "properties": {
                            "type": { "type": "string", "enum": ["text", "regex", "glob", "git"] },
                            "pattern": { "type": "string" },
                            "path": { "type": "string" },
                            "glob": { "type": "string" },
                            "kind": { "type": "string", "enum": ["file", "directory", "all"] },
                            "maxDepth": { "type": "integer", "minimum": MIN_MAX_DEPTH, "maximum": MAX_MAX_DEPTH },
                            "multiline": { "type": "boolean" },
                            "outputMode": {
                                "type": "string",
                                "enum": ["content", "files_with_matches", "count", "summary"]
                            },
                            "fileType": { "type": "string" },
                            "sortBy": { "type": "string", "enum": ["path", "mtime"] },
                            "caseSensitive": { "type": "boolean" },
                            "contextLines": { "type": "integer", "minimum": 0, "maximum": MAX_CONTEXT_LINES },
                            "maxResults": { "type": "integer", "minimum": MIN_MAX_RESULTS, "maximum": MAX_MAX_RESULTS },
                            "maxLineChars": { "type": "integer", "minimum": MIN_MAX_LINE_CHARS, "maximum": MAX_MAX_LINE_CHARS },
                            "includeIgnored": { "type": "boolean" },
                            "withStats": { "type": "boolean" },
                            "encoding": { "type": "string" },
                            "wordBoundary": { "type": "boolean" },
                            "enclosing": { "type": "boolean" },
                            "enclosingRole": { "type": "string", "enum": ["all", "def", "ref"] },
                            "excludeComments": { "type": "boolean" },
                            "excludeStrings": { "type": "boolean" }
                        },
                        "required": ["type", "pattern"]
                    }
                },
                "maxChars": {
                    "type": "integer",
                    "minimum": min_max_chars,
                    "maximum": inline_max_bytes
                }
            },
            "required": ["queries"]
        }
    })
}

pub fn build_apply_edits_definition(inline_max_bytes: usize) -> Value {
    let max_verify_chars_upper = compute_max_verify_chars_upper(inline_max_bytes);
    let min_verify_chars = MIN_VERIFY_MAX_CHARS.min(max_verify_chars_upper);
    let default_verify_chars = DEFAULT_VERIFY_MAX_CHARS.min(max_verify_chars_upper);
    json!({
        "name": "apply_edits",
        "description": format!(
            "Atomic CAS edits (UTF-16 BOM, 1-based). Hunks match original text; regex refs use $1/\\1. endTarget=whole-line range; insert=before|after (whole-line); syntaxCheck=off|warn|strict; rollbackOnVerifyFail. verify ({DEFAULT_VERIFY_TIMEOUT_SEC}s/{default_verify_chars}c); {inline_max_bytes}B max."
        ),
        "annotations": mutating_annotations(),
        "inputSchema": {
            "type": "object",
            "properties": {
                "cwd": { "type": "string" },
                "edits": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": MAX_EDITS_PER_CALL,
                    "items": {
                        "type": "object",
                        "properties": {
                            "path": { "type": "string" },
                            "hunks": {
                                "type": "array",
                                "items": {
                                    "type": "object",
                                    "properties": {
                                        "target": { "type": "string" },
                                        "endTarget": { "type": "string" },
                                        "replacement": { "type": "string" },
                                        "insert": { "type": "string", "enum": ["before", "after"] },
                                        "startLine": { "type": "integer", "minimum": 1 },
                                        "endLine": { "type": "integer", "minimum": 1 },
                                        "replaceAll": { "type": "boolean" },
                                        "ignoreIndentation": { "type": "boolean" },
                                        "regex": { "type": "boolean" },
                                        "regexFlags": { "type": "string" }
                                    },
                                    "required": ["target", "replacement"]
                                }
                            },
                            "create": { "type": "string" },
                            "overwrite": { "type": "boolean" },
                            "delete": { "type": "boolean" },
                            "renameTo": { "type": "string" }
                        },
                        "required": ["path"]
                    }
                },
                "dryRun": { "type": "boolean" },
                "bestEffort": { "type": "boolean" },
                "showDiff": { "type": "boolean" },
                "syntaxCheck": { "type": "string", "enum": ["off", "warn", "strict"] },
                "rollbackOnVerifyFail": { "type": "boolean" },
                "verify": {
                    "oneOf": [
                        { "type": "string" },
                        {
                            "type": "object",
                            "properties": {
                                "command": { "type": "string" },
                                "cwd": { "type": "string" },
                                "timeoutSec": {
                                    "type": "integer",
                                    "minimum": 1,
                                    "maximum": MCP_CALL_BUDGET_SEC
                                }
                            },
                            "required": ["command"],
                            "additionalProperties": false
                        }
                    ]
                },
                "verifyTimeoutSec": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": MCP_CALL_BUDGET_SEC
                },
                "maxVerifyChars": {
                    "type": "integer",
                    "minimum": min_verify_chars,
                    "maximum": max_verify_chars_upper
                }
            },
            "required": ["edits"]
        }
    })
}

pub fn build_quick_outline_definition(inline_max_bytes: usize) -> Value {
    let (min_max_chars, default_outline_max_chars) =
        compute_default_max_chars(inline_max_bytes, DEFAULT_OUTLINE_MIN_MAX_CHARS);
    json!({
        "name": "quick_outline",
        "description": format!(
            "AST outlines for files (>800L; 30 langs; max {MAX_OUTLINES}) & dirs (names, max {MAX_DIR_OUTLINE_FILES}). view (auto|names|standard), kinds, filter (Parent.member/Parent::member), startLine/endLine, exportedOnly, signatures (compact type fields), includeBody, encoding. maxChars={default_outline_max_chars}/{inline_max_bytes}B; abs cwd."
        ),
        "annotations": read_only_annotations(),
        "inputSchema": {
            "type": "object",
            "properties": {
                "cwd": { "type": "string" },
                "paths": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": MAX_OUTLINES,
                    "items": { "type": "string" }
                },
                "view": { "type": "string", "enum": ["auto", "names", "standard"] },
                "kinds": { "type": "string" },
                "filter": { "type": "string" },
                "startLine": { "type": "integer", "minimum": 1 },
                "endLine": { "type": "integer", "minimum": 1 },
                "exportedOnly": { "type": "boolean" },
                "signatures": { "type": "boolean" },
                "includeBody": { "type": "boolean" },
                "encoding": { "type": "string" },
                "maxChars": {
                    "type": "integer",
                    "minimum": min_max_chars,
                    "maximum": inline_max_bytes
                }
            },
            "required": ["paths"]
        }
    })
}

pub fn build_diff_impact_definition(inline_max_bytes: usize) -> Value {
    let (min_max_chars, default_max_chars) =
        compute_default_max_chars(inline_max_bytes, DEFAULT_ANALYZE_MIN_MAX_CHARS);
    json!({
        "name": "diff_impact",
        "description": format!(
            "AST-level git diff summary (added/removed/modified symbols, [SIG CHANGED]) and cross-file caller blast radius. base: ref, a..b, a...b, or main...WORKTREE. Default: HEAD..WORKTREE, withCallers=true, maxChars={default_max_chars}/{inline_max_bytes}B; abs cwd."
        ),
        "annotations": read_only_annotations(),
        "inputSchema": {
            "type": "object",
            "properties": {
                "cwd": { "type": "string" },
                "base": { "type": "string" },
                "staged": { "type": "boolean" },
                "paths": {
                    "type": "array",
                    "maxItems": MAX_DIFF_IMPACT_PATHS,
                    "items": { "type": "string" }
                },
                "withCallers": { "type": "boolean" },
                "maxCallersPerSymbol": {
                    "type": "integer",
                    "minimum": MIN_CALLERS_PER_SYMBOL,
                    "maximum": MAX_CALLERS_PER_SYMBOL
                },
                "maxChars": {
                    "type": "integer",
                    "minimum": min_max_chars,
                    "maximum": inline_max_bytes
                }
            }
        }
    })
}

pub fn build_dep_graph_definition(inline_max_bytes: usize) -> Value {
    let (min_max_chars, default_max_chars) =
        compute_default_max_chars(inline_max_bytes, DEFAULT_ANALYZE_MIN_MAX_CHARS);
    json!({
        "name": "dep_graph",
        "description": format!(
            "Zero-LSP static module dependency & reverse-dependency graph with cycle detection (TS/JS/Rust/Python/Go/C/C++/Vue/Svelte). Default: direction=both, depth=1, detectCycles=true, maxChars={default_max_chars}/{inline_max_bytes}B; abs cwd."
        ),
        "annotations": read_only_annotations(),
        "inputSchema": {
            "type": "object",
            "properties": {
                "cwd": { "type": "string" },
                "paths": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": MAX_DEP_GRAPH_PATHS,
                    "items": { "type": "string" }
                },
                "direction": { "type": "string", "enum": ["both", "deps", "rdeps"] },
                "depth": {
                    "type": "integer",
                    "minimum": MIN_DEP_GRAPH_DEPTH,
                    "maximum": MAX_DEP_GRAPH_DEPTH
                },
                "detectCycles": { "type": "boolean" },
                "includeExternal": { "type": "boolean" },
                "maxChars": {
                    "type": "integer",
                    "minimum": min_max_chars,
                    "maximum": inline_max_bytes
                }
            },
            "required": ["paths"]
        }
    })
}

fn register_tool(
    spec: &'static ToolSpec,
    inline_max_bytes: usize,
    analyzer: Arc<dyn AstAnalyzer>,
    workspace_engine: &'static agyrs_core::workspace::WorkspaceEngine,
    plugin_root: Arc<Option<PathBuf>>,
) -> RegisteredTool {
    let config = ToolRuntimeConfig {
        inline_max_bytes,
        call_timeout_secs: MCP_CALL_BUDGET_SEC,
        workspace_engine: Some(workspace_engine),
    };
    RegisteredTool {
        name: spec.name.to_string(),
        definition: (spec.build_definition)(inline_max_bytes),
        handler: Arc::new(
            move |args: Map<String, Value>, default_root, overrides: ToolCallOverrides| {
                let analyzer = Arc::clone(&analyzer);
                let pr = Arc::clone(&plugin_root);
                let effective_config = ToolRuntimeConfig {
                    inline_max_bytes: overrides
                        .inline_max_bytes
                        .unwrap_or(config.inline_max_bytes),
                    call_timeout_secs: overrides
                        .call_timeout_secs
                        .unwrap_or(config.call_timeout_secs),
                    workspace_engine: config.workspace_engine,
                };
                Box::pin(async move {
                    let proc_cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
                    let resolved = match resolve_tool_cwd(
                        &args,
                        default_root.as_deref(),
                        &proc_cwd,
                        pr.as_deref(),
                        spec.extract_absolute_targets,
                    ) {
                        Ok(p) => p,
                        Err(e) => return ToolOutput::err(e),
                    };
                    (spec.dispatch)(Value::Object(args), resolved, effective_config, analyzer).await
                })
            },
        ),
    }
}

#[cfg(test)]
pub fn register_default_tools(
    filter: Option<&HashSet<String>>,
    plugin_root: Option<PathBuf>,
) -> Vec<RegisteredTool> {
    register_tools_with_mode(filter, false, plugin_root)
}

pub fn register_tools_with_mode(
    filter: Option<&HashSet<String>>,
    read_only: bool,
    plugin_root: Option<PathBuf>,
) -> Vec<RegisteredTool> {
    let inline_max_bytes = resolve_inline_max_bytes(None);
    let analyzer: Arc<dyn AstAnalyzer> = Arc::new(TreeSitterAstAnalyzer);
    let workspace_engine = agyrs_core::workspace::WorkspaceEngine::global();
    let plugin_root = Arc::new(plugin_root);

    TOOL_SPECS
        .iter()
        .filter(|spec| {
            (!read_only || spec.read_only) && filter.is_none_or(|set| set.contains(spec.name))
        })
        .map(|spec| {
            register_tool(
                spec,
                inline_max_bytes,
                Arc::clone(&analyzer),
                workspace_engine,
                Arc::clone(&plugin_root),
            )
        })
        .collect()
}
