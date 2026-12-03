//! Public MCP tool schema definitions, single-source tool registry, and unified dispatch wiring.

use crate::edit_services::EditServices;
use crate::protocol::{RegisteredTool, ToolCallOverrides, extract_abs_targets_for_tool};
use agyrs_analyze::{
    MAX_CALLERS_PER_SYMBOL, MAX_DEP_GRAPH_DEPTH, MAX_DEP_GRAPH_PATHS, MAX_DIFF_IMPACT_PATHS,
    MIN_CALLERS_PER_SYMBOL, MIN_DEP_GRAPH_DEPTH, run_dep_graph, run_diff_impact,
};
use agyrs_core::limits::{
    DEFAULT_ANALYZE_MIN_MAX_CHARS, DEFAULT_OUTLINE_MIN_MAX_CHARS, DEFAULT_SEARCH_MIN_MAX_CHARS,
    DEFAULT_VERIFY_MAX_CHARS, DEFAULT_VERIFY_TIMEOUT_SEC, MCP_CALL_BUDGET_SEC,
    MIN_VERIFY_MAX_CHARS, compute_default_max_chars, compute_max_verify_chars_upper,
    resolve_inline_max_bytes,
};
use agyrs_core::paths::resolve_tool_cwd;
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
    extract_abs_targets_for_tool("batch_search", args)
}

fn extract_apply_edits_abs_targets(args: &Map<String, Value>) -> Option<Vec<PathBuf>> {
    extract_abs_targets_for_tool("apply_edits", args)
}

fn extract_quick_outline_abs_targets(args: &Map<String, Value>) -> Option<Vec<PathBuf>> {
    extract_abs_targets_for_tool("quick_outline", args)
}

fn extract_paths_field_abs_targets(args: &Map<String, Value>) -> Option<Vec<PathBuf>> {
    extract_abs_targets_for_tool("diff_impact", args)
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
                "cwd": {
                    "type": "string",
                    "description": "Absolute workspace root (optional if all query paths are absolute)."
                },
                "queries": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": MAX_QUERIES_PER_CALL,
                    "description": "1-20 parallel queries.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "type": {
                                "type": "string",
                                "enum": ["text", "regex", "glob", "git"],
                                "description": "Literal text, regex, filename glob, or read-only git."
                            },
                            "pattern": {
                                "type": "string",
                                "description": "Text/regex, glob pattern, or read-only git args (e.g. 'log -n 5')."
                            },
                            "path": {
                                "type": "string",
                                "description": "Subdir or file scope (relative to cwd or absolute)."
                            },
                            "glob": {
                                "type": "string",
                                "description": "File filter glob (supports '!dir/' exclusions)."
                            },
                            "kind": {
                                "type": "string",
                                "enum": ["file", "directory", "all"],
                                "description": "Entry kind for glob queries (default file)."
                            },
                            "maxDepth": {
                                "type": "integer",
                                "minimum": MIN_MAX_DEPTH,
                                "maximum": MAX_MAX_DEPTH,
                                "description": "Max directory depth (1-32)."
                            },
                            "multiline": {
                                "type": "boolean",
                                "description": "Allow regex matches across newlines."
                            },
                            "outputMode": {
                                "type": "string",
                                "enum": ["content", "files_with_matches", "count", "summary"],
                                "description": "Output shape (default content); use summary/count for wide scans."
                            },
                            "fileType": {
                                "type": "string",
                                "description": "Language/extension filter (e.g. rs, ts, py)."
                            },
                            "sortBy": {
                                "type": "string",
                                "enum": ["path", "mtime"],
                                "description": "Ordering (default path; mtime sorts newest first)."
                            },
                            "caseSensitive": {
                                "type": "boolean",
                                "description": "Case sensitivity (text/regex default true; glob default false)."
                            },
                            "contextLines": {
                                "type": "integer",
                                "minimum": 0,
                                "maximum": MAX_CONTEXT_LINES,
                                "description": "Surrounding context lines (0-10, default 0)."
                            },
                            "maxResults": {
                                "type": "integer",
                                "minimum": MIN_MAX_RESULTS,
                                "maximum": MAX_MAX_RESULTS,
                                "description": "Max matches per query (1-200, default 40)."
                            },
                            "maxLineChars": {
                                "type": "integer",
                                "minimum": MIN_MAX_LINE_CHARS,
                                "maximum": MAX_MAX_LINE_CHARS,
                                "description": "Max chars per matched line (80-2000, default 240)."
                            },
                            "includeIgnored": {
                                "type": "boolean",
                                "description": "Include gitignored and hidden files."
                            },
                            "withStats": {
                                "type": "boolean",
                                "description": "Include file/match summary stats."
                            },
                            "encoding": {
                                "type": "string",
                                "description": "Decoder: auto (default), utf-8, utf-16le, utf-16be, gb18030, or gbk."
                            },
                            "wordBoundary": {
                                "type": "boolean",
                                "description": "Match whole ASCII identifier words only."
                            },
                            "enclosing": {
                                "type": "boolean",
                                "description": "Annotate matches with enclosing AST symbol."
                            },
                            "enclosingRole": {
                                "type": "string",
                                "enum": ["all", "def", "ref"],
                                "description": "Filter AST matches to all, def, or ref."
                            },
                            "excludeComments": {
                                "type": "boolean",
                                "description": "Skip matches inside comments."
                            },
                            "excludeStrings": {
                                "type": "boolean",
                                "description": "Skip matches inside string literals."
                            }
                        },
                        "required": ["type", "pattern"]
                    }
                },
                "maxChars": {
                    "type": "integer",
                    "minimum": min_max_chars,
                    "maximum": inline_max_bytes,
                    "description": format!("Total output char budget (default {default_search_max_chars}).")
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
    let hunk_props = |with_desc: bool| {
        if with_desc {
            json!({
                "target": { "type": "string", "description": "Exact text or regex to match in original file." },
                "endTarget": { "type": "string", "description": "Whole-line inclusive end anchor (target..endTarget)." },
                "replacement": { "type": "string", "description": "Replacement or inserted text (literal unless regex: true)." },
                "insert": { "type": "string", "enum": ["before", "after"], "description": "Insert whole line(s) before/after target without replacing it." },
                "startLine": { "type": "integer", "minimum": 1, "description": "1-based start line filter/disambiguator." },
                "endLine": { "type": "integer", "minimum": 1, "description": "1-based inclusive end line filter." },
                "replaceAll": { "type": "boolean", "description": "Replace all matches in range (default false, requires unique)." },
                "ignoreIndentation": { "type": "boolean", "description": "Ignore leading whitespace and re-indent replacement." },
                "regex": { "type": "boolean", "description": "Regex target ($1/\\1 refs; incompatible with ignoreIndentation)." },
                "regexFlags": { "type": "string", "description": "Regex flags (e.g. i, m, s)." }
            })
        } else {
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
        }
    };
    let mut edit_item_props = hunk_props(true)
        .as_object()
        .cloned()
        .expect("hunk properties object");
    edit_item_props.insert(
        "path".to_string(),
        json!({ "type": "string", "description": "File path (relative to cwd or absolute)." }),
    );
    edit_item_props.insert(
        "hunks".to_string(),
        json!({
            "type": "array",
            "description": "Multi-hunk edits against original text (exclusive with flat target/create/delete).",
            "items": {
                "type": "object",
                "properties": hunk_props(false),
                "required": ["target", "replacement"]
            }
        }),
    );
    edit_item_props.insert(
        "create".to_string(),
        json!({ "type": "string", "description": "Create file with full text (needs overwrite: true if exists)." }),
    );
    edit_item_props.insert(
        "overwrite".to_string(),
        json!({ "type": "boolean", "description": "Allow create to overwrite an existing file." }),
    );
    edit_item_props.insert(
        "delete".to_string(),
        json!({ "type": "boolean", "description": "Delete the file at path." }),
    );
    edit_item_props.insert(
        "renameTo".to_string(),
        json!({ "type": "string", "description": "Destination path to rename/move file (combinable with edits)." }),
    );
    json!({
        "name": "apply_edits",
        "description": format!(
            "Atomic CAS edits (UTF-16 BOM, 1-based). Single-hunk shorthand: {{path,target,replacement,...}} or multi-hunk hunks[]. Hunks match original text; regex refs use $1/\\1. endTarget=whole-line range; insert=before|after (whole-line); syntaxCheck=off|warn|strict; rollbackOnVerifyFail. verify/verifyCwd ({DEFAULT_VERIFY_TIMEOUT_SEC}s/{default_verify_chars}c); {inline_max_bytes}B max."
        ),
        "annotations": mutating_annotations(),
        "inputSchema": {
            "type": "object",
            "properties": {
                "cwd": {
                    "type": "string",
                    "description": "Absolute workspace root; writes outside cwd are rejected by default."
                },
                "edits": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": MAX_EDITS_PER_CALL,
                    "description": "1-50 file ops; flat target+replacement and hunks[] are mutually exclusive.",
                    "items": {
                        "type": "object",
                        "properties": Value::Object(edit_item_props),
                        "required": ["path"]
                    }
                },
                "dryRun": {
                    "type": "boolean",
                    "description": "Validate and preview without modifying disk (skips verify)."
                },
                "bestEffort": {
                    "type": "boolean",
                    "description": "Commit valid files even if others fail (default false, atomic)."
                },
                "showDiff": {
                    "type": "boolean",
                    "description": "Include unified diff in response."
                },
                "syntaxCheck": {
                    "type": "string",
                    "enum": ["off", "warn", "strict"],
                    "description": "Net-new Tree-sitter syntax gate (default warn)."
                },
                "rollbackOnVerifyFail": {
                    "type": "boolean",
                    "description": "Roll back committed edits if verify fails (default false)."
                },
                "verify": {
                    "type": "string",
                    "description": "Single post-commit check command (compact output; returns log_id if clipped)."
                },
                "verifyCwd": {
                    "type": "string",
                    "description": "Working directory for verify command (defaults to cwd)."
                },
                "verifyTimeoutSec": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": MCP_CALL_BUDGET_SEC,
                    "description": format!("Verify timeout seconds (default {DEFAULT_VERIFY_TIMEOUT_SEC}, max {MCP_CALL_BUDGET_SEC}).")
                },
                "maxVerifyChars": {
                    "type": "integer",
                    "minimum": min_verify_chars,
                    "maximum": max_verify_chars_upper,
                    "description": format!("Max verify output chars (default {default_verify_chars}).")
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
                "cwd": {
                    "type": "string",
                    "description": "Absolute workspace root (optional if all paths are absolute)."
                },
                "paths": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": MAX_OUTLINES,
                    "items": { "type": "string" },
                    "description": format!("1-{MAX_OUTLINES} file or directory paths (dirs expand up to {MAX_DIR_OUTLINE_FILES} files).")
                },
                "view": {
                    "type": "string",
                    "enum": ["auto", "names", "standard"],
                    "description": "Layout: auto (files=standard, dirs=names), names, or standard (line spans)."
                },
                "kinds": {
                    "type": "string",
                    "description": "Comma-separated kinds (e.g. struct,enum,fn,method; method is separate from fn)."
                },
                "filter": {
                    "type": "string",
                    "description": "Substring, /regex/, a|b, or Parent::member filter (exclusive with symbols)."
                },
                "symbols": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": MAX_SYMBOLS_FILTER,
                    "items": { "type": "string" },
                    "description": format!("Up to {MAX_SYMBOLS_FILTER} exact names or Parent::member paths (exclusive with filter).")
                },
                "startLine": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "1-based start line filter (files only; rejects directories)."
                },
                "endLine": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "1-based inclusive end line filter (files only)."
                },
                "exportedOnly": {
                    "type": "boolean",
                    "description": "Include only exported/public symbols."
                },
                "signatures": {
                    "type": "boolean",
                    "description": "Include doc summaries, signatures, and compact type fields."
                },
                "includeBody": {
                    "type": "boolean",
                    "description": "Include full source bodies for matched symbols within budget."
                },
                "encoding": {
                    "type": "string",
                    "description": "Decoder: auto (default), utf-8, utf-16le, utf-16be, gb18030, or gbk."
                },
                "maxChars": {
                    "type": "integer",
                    "minimum": min_max_chars,
                    "maximum": inline_max_bytes,
                    "description": format!("Output char budget (default {default_outline_max_chars}).")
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
                "cwd": {
                    "type": "string",
                    "description": "Absolute git repo root (optional if all paths are absolute)."
                },
                "base": {
                    "type": "string",
                    "description": "Diff range: ref, a..b, a...b, or main...WORKTREE (default HEAD..WORKTREE)."
                },
                "staged": {
                    "type": "boolean",
                    "description": "Analyze staged index diff only (incompatible with base range)."
                },
                "paths": {
                    "type": "array",
                    "maxItems": MAX_DIFF_IMPACT_PATHS,
                    "items": { "type": "string" },
                    "description": format!("Up to {MAX_DIFF_IMPACT_PATHS} path filters to scope analysis.")
                },
                "withCallers": {
                    "type": "boolean",
                    "description": "Scan cross-file callers for breaking changes (default true)."
                },
                "maxCallersPerSymbol": {
                    "type": "integer",
                    "minimum": MIN_CALLERS_PER_SYMBOL,
                    "maximum": MAX_CALLERS_PER_SYMBOL,
                    "description": "Max caller sites per symbol (1-30, default 8)."
                },
                "maxChars": {
                    "type": "integer",
                    "minimum": min_max_chars,
                    "maximum": inline_max_bytes,
                    "description": format!("Output char budget (default {default_max_chars}).")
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
                "cwd": {
                    "type": "string",
                    "description": "Absolute workspace root (optional if all paths are absolute)."
                },
                "paths": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": MAX_DEP_GRAPH_PATHS,
                    "items": { "type": "string" },
                    "description": format!("1-{MAX_DEP_GRAPH_PATHS} focus file or dir paths.")
                },
                "direction": {
                    "type": "string",
                    "enum": ["both", "deps", "rdeps"],
                    "description": "Graph direction: both (default), deps (outgoing), or rdeps (incoming)."
                },
                "depth": {
                    "type": "integer",
                    "minimum": MIN_DEP_GRAPH_DEPTH,
                    "maximum": MAX_DEP_GRAPH_DEPTH,
                    "description": "Traversal hop depth (1-5, default 1)."
                },
                "detectCycles": {
                    "type": "boolean",
                    "description": "Run focus-scoped Tarjan cycle detection (default true)."
                },
                "includeExternal": {
                    "type": "boolean",
                    "description": "Include external package dependencies."
                },
                "maxChars": {
                    "type": "integer",
                    "minimum": min_max_chars,
                    "maximum": inline_max_bytes,
                    "description": format!("Output char budget (default {default_max_chars}).")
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

#[cfg(test)]
mod tests {
    use super::*;
    use agyrs_core::paths::normalize_lexical;

    #[test]
    fn apply_edits_abs_targets_allow_omitted_verify_cwd() {
        let base = normalize_lexical(
            &std::env::temp_dir().join(format!("agyrs-verify-cwd-infer-{}", std::process::id())),
        );
        let pkg_a = base.join("pkg-a");
        let pkg_b = base.join("pkg-b");
        let plugin_dir = base.join("plugin-install");
        std::fs::create_dir_all(&pkg_a).expect("mkdir pkg_a");
        std::fs::create_dir_all(&pkg_b).expect("mkdir pkg_b");
        std::fs::create_dir_all(&plugin_dir).expect("mkdir plugin_dir");
        let file_a = pkg_a.join("a.rs");
        std::fs::write(&file_a, "fn a() {}\n").expect("write a.rs");

        // 1. String `verify` without `verifyCwd` returns edit paths and infers workspace cwd.
        let omitted = json!({
            "edits": [{ "path": file_a, "target": "a", "replacement": "b" }],
            "verify": "cargo test"
        });
        let omitted_map = omitted.as_object().expect("obj");
        assert_eq!(
            extract_apply_edits_abs_targets(omitted_map),
            Some(vec![file_a.clone()])
        );
        let inferred = resolve_tool_cwd(
            omitted_map,
            None,
            &plugin_dir,
            Some(&plugin_dir),
            extract_apply_edits_abs_targets,
        )
        .expect("omitted verifyCwd must infer cwd from edits");
        assert_eq!(inferred, pkg_a);

        // 2. String `verify` with explicit `verifyCwd: null` also returns edit paths.
        let null_cwd = json!({
            "edits": [{ "path": file_a, "target": "a", "replacement": "b" }],
            "verify": "cargo test",
            "verifyCwd": null
        });
        assert_eq!(
            extract_apply_edits_abs_targets(null_cwd.as_object().expect("obj")),
            Some(vec![file_a.clone()])
        );

        // 3. Object `verify: {"command": "..."}` omitting `cwd` (or `cwd: null`) returns edit paths.
        let obj_omitted = json!({
            "edits": [{ "path": file_a, "target": "a", "replacement": "b" }],
            "verify": { "command": "cargo test" }
        });
        assert_eq!(
            extract_apply_edits_abs_targets(obj_omitted.as_object().expect("obj")),
            Some(vec![file_a.clone()])
        );
        let obj_null = json!({
            "edits": [{ "path": file_a, "target": "a", "replacement": "b" }],
            "verify": { "command": "cargo test", "cwd": null },
            "verifyCwd": null
        });
        assert_eq!(
            extract_apply_edits_abs_targets(obj_null.as_object().expect("obj")),
            Some(vec![file_a.clone()])
        );

        // 4. Relative `verifyCwd` (string or object `verify.cwd`) still returns `None`.
        let rel_top = json!({
            "edits": [{ "path": file_a, "target": "a", "replacement": "b" }],
            "verify": "cargo test",
            "verifyCwd": "sub"
        });
        assert_eq!(
            extract_apply_edits_abs_targets(rel_top.as_object().expect("obj")),
            None
        );
        let rel_obj = json!({
            "edits": [{ "path": file_a, "target": "a", "replacement": "b" }],
            "verify": { "command": "cargo test", "cwd": "sub" }
        });
        assert_eq!(
            extract_apply_edits_abs_targets(rel_obj.as_object().expect("obj")),
            None
        );

        // 5. Explicit absolute `verifyCwd` (and object `verify.cwd`) is included in targets.
        let abs_top = json!({
            "edits": [{ "path": file_a, "target": "a", "replacement": "b" }],
            "verify": "cargo test",
            "verifyCwd": pkg_b
        });
        let abs_top_map = abs_top.as_object().expect("obj");
        assert_eq!(
            extract_apply_edits_abs_targets(abs_top_map),
            Some(vec![file_a.clone(), pkg_b.clone()])
        );
        let inferred_both = resolve_tool_cwd(
            abs_top_map,
            None,
            &plugin_dir,
            Some(&plugin_dir),
            extract_apply_edits_abs_targets,
        )
        .expect("absolute verifyCwd should infer common ancestor");
        assert_eq!(inferred_both, base);

        let abs_obj = json!({
            "edits": [{ "path": file_a, "target": "a", "replacement": "b" }],
            "verify": { "command": "cargo test", "cwd": pkg_b }
        });
        assert_eq!(
            extract_apply_edits_abs_targets(abs_obj.as_object().expect("obj")),
            Some(vec![file_a, pkg_b])
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
