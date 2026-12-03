//! Public MCP tool schema definitions, single-source tool registry, and unified dispatch wiring.

use crate::edit_services::EditServices;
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
use agyrs_edits::MAX_EDITS_PER_CALL;
use agyrs_outline::{
    MAX_DIR_OUTLINE_FILES, MAX_OUTLINES, MAX_SYMBOLS_FILTER, TreeSitterAstAnalyzer,
    run_quick_outline,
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
type ToolDispatchFn = fn(Value, PathBuf, ToolRuntimeConfig, DispatchContext) -> ToolDispatchFuture;

struct DispatchContext {
    analyzer: Arc<dyn AstAnalyzer>,
    edits: EditServices,
    call: ToolCallOverrides,
}

/// Single source of truth for registered MCP tools, their schema builders, and CLI mappings.
pub struct ToolSpec {
    pub name: &'static str,
    pub cli_subcommand: &'static str,
    pub read_only: bool,
    pub build_definition: fn(usize) -> Value,
    dispatch: ToolDispatchFn,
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
            Value::String(s) if !s.trim().is_empty() => {
                out.push(normalize_abs_target(args.get("verifyCwd"))?);
            }
            Value::Object(obj) => {
                let cwd_val = obj
                    .get("cwd")
                    .filter(|v| !v.is_null())
                    .or_else(|| args.get("verifyCwd"));
                out.push(normalize_abs_target(cwd_val)?);
            }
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
            $ast: DispatchContext,
        ) -> ToolDispatchFuture {
            Box::pin(async move { $body.await })
        }
    };
}

tool_dispatch!(dispatch_batch_search, |a, cwd, cfg, ast| run_batch_search(
    a,
    &cwd,
    cfg,
    ast.analyzer
));
tool_dispatch!(dispatch_apply_edits, |a, cwd, cfg, ctx| {
    ctx.edits.apply(a, &cwd, cfg, ctx.analyzer, ctx.call)
});
tool_dispatch!(dispatch_quick_outline, |a, cwd, cfg, _ast| {
    run_quick_outline(a, &cwd, cfg)
});
tool_dispatch!(dispatch_diff_impact, |a, cwd, cfg, ast| run_diff_impact(
    a,
    &cwd,
    cfg,
    ast.analyzer
));
tool_dispatch!(dispatch_dep_graph, |a, cwd, cfg, ast| run_dep_graph(
    a,
    &cwd,
    cfg,
    ast.analyzer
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
    let hunk_props = || {
        json!({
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
        })
    };
    let mut edit_item_props = hunk_props()
        .as_object()
        .cloned()
        .expect("hunk properties object");
    edit_item_props.insert("path".to_string(), json!({ "type": "string" }));
    edit_item_props.insert(
        "hunks".to_string(),
        json!({
            "type": "array",
            "items": {
                "type": "object",
                "properties": hunk_props(),
                "required": ["target", "replacement"]
            }
        }),
    );
    edit_item_props.insert("create".to_string(), json!({ "type": "string" }));
    edit_item_props.insert("overwrite".to_string(), json!({ "type": "boolean" }));
    edit_item_props.insert("delete".to_string(), json!({ "type": "boolean" }));
    edit_item_props.insert("renameTo".to_string(), json!({ "type": "string" }));
    json!({
        "name": "apply_edits",
        "description": format!(
            "Atomic CAS edits (UTF-16 BOM, 1-based). Single-hunk shorthand: {{path,target,replacement,...}} or multi-hunk hunks[]. Hunks match original text; regex refs use $1/\\1. endTarget=whole-line range; insert=before|after (whole-line); syntaxCheck=off|warn|strict; rollbackOnVerifyFail. verify/verifyCwd ({DEFAULT_VERIFY_TIMEOUT_SEC}s/{default_verify_chars}c); {inline_max_bytes}B max."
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
                        "properties": Value::Object(edit_item_props),
                        "required": ["path"]
                    }
                },
                "dryRun": { "type": "boolean" },
                "bestEffort": { "type": "boolean" },
                "showDiff": { "type": "boolean" },
                "syntaxCheck": { "type": "string", "enum": ["off", "warn", "strict"] },
                "rollbackOnVerifyFail": { "type": "boolean" },
                "verify": { "type": "string" },
                "verifyCwd": { "type": "string" },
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
            "AST outlines for files (>800L; 30 langs; max {MAX_OUTLINES}) & dirs (names, max {MAX_DIR_OUTLINE_FILES}). view (auto|names|standard), kinds (fn,method,...), filter or symbols[] (exact Parent.member/Parent::member), startLine/endLine, exportedOnly, signatures (compact type fields), includeBody, encoding. maxChars={default_outline_max_chars}/{inline_max_bytes}B; abs cwd."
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
                "symbols": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": MAX_SYMBOLS_FILTER,
                    "items": { "type": "string" }
                },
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
    edits: EditServices,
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
                let edits = edits.clone();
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
                    let context = DispatchContext {
                        analyzer,
                        edits,
                        call: overrides,
                    };
                    (spec.dispatch)(Value::Object(args), resolved, effective_config, context).await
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
    register_tools_with_services(filter, read_only, plugin_root, EditServices::default())
}

pub fn register_tools_with_services(
    filter: Option<&HashSet<String>>,
    read_only: bool,
    plugin_root: Option<PathBuf>,
    edits: EditServices,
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
                edits.clone(),
            )
        })
        .collect()
}

#[cfg(test)]
mod api_impact_tests {
    use super::*;
    use agyrs_core::ToolRuntimeConfig;
    use agyrs_edits::run_apply_edits_with_provider;

    #[tokio::test]
    async fn apply_edits_reports_exported_signature_changes_without_false_positives_on_body_edits()
    {
        let dir = std::env::temp_dir().join(format!(
            "agyrs-api-impact-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("lib.rs");
        std::fs::write(
            &file,
            "pub fn calc(a: i32) -> i32 {\n    a + 1\n}\npub fn legacy() -> i32 { 0 }\n",
        )
        .unwrap();

        let analyzer: Arc<dyn AstAnalyzer> = Arc::new(TreeSitterAstAnalyzer);
        let cfg = ToolRuntimeConfig::default();

        // 1. Body-only edit via flat single-hunk shorthand must NOT emit [api-impact: ...].
        let body_out = run_apply_edits_with_provider(
            json!({
                "edits": [{
                    "path": "lib.rs",
                    "target": "a + 1",
                    "replacement": "a + 2"
                }]
            }),
            &dir,
            cfg,
            Some(Arc::clone(&analyzer)),
        )
        .await;
        assert!(!body_out.is_error, "{}", body_out.text);
        assert!(
            !body_out.text.contains("[api-impact:"),
            "body-only edit should not emit api-impact hint: {}",
            body_out.text
        );

        // 2. Signature change + exported symbol removal must emit compact [api-impact: ...] hint.
        let sig_out = run_apply_edits_with_provider(
            json!({
                "edits": [{
                    "path": "lib.rs",
                    "target": "pub fn calc(a: i32) -> i32 {\n    a + 2\n}\npub fn legacy() -> i32 { 0 }",
                    "replacement": "pub fn calc(a: i32, b: i32) -> i32 {\n    a + b\n}"
                }]
            }),
            &dir,
            cfg,
            Some(Arc::clone(&analyzer)),
        )
        .await;
        assert!(!sig_out.is_error, "{}", sig_out.text);
        assert!(
            sig_out
                .text
                .contains("[api-impact: 2 exported symbol(s) changed/removed:")
                && sig_out.text.contains("lib.rs:calc [sig changed]")
                && sig_out.text.contains("lib.rs:legacy [removed]")
                && sig_out.text.contains("diff_impact"),
            "unexpected api-impact output: {}",
            sig_out.text
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
