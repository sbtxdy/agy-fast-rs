//! `dep_graph`: Zero-LSP static import/reverse-dependency graph and cycle detection.

mod cache;
mod format;
pub(crate) mod graph;
pub(crate) mod resolve;

use crate::workspace_io::{
    read_bounded_text, validate_checked_cwd, validate_request_paths, walk_repo_files,
};
use agyrs_core::args::{
    HOST_TOP_LEVEL_EXTRA_KEYS, PathListOptions, collect_unknown_key_errors,
    format_unknown_keys_error, parse_path_list, parse_strict_optional_bool,
    parse_strict_optional_usize, with_validation_example,
};
use agyrs_core::lang::{detect_file_lang, is_lockfile_path};
use agyrs_core::limits::{DEFAULT_ANALYZE_MIN_MAX_CHARS, compute_default_max_chars};
use agyrs_core::paths::{
    canonicalize_best_effort, find_git_root, get_home_dir, infer_common_existing_dir,
    is_filesystem_root, is_full_abs_path, is_same_dir, rel_posix_under, resolve_checked_path,
};
use agyrs_core::rayon_bridge::spawn_rayon;
use agyrs_core::{AstAnalyzer, ToolOutput, ToolRuntimeConfig};
use format::format_dep_graph_output;
use graph::{
    build_dependency_graph, collect_deps_within_depth, collect_relevant_nodes, detect_graph_cycles,
};
use resolve::ImportResolver;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const EXAMPLE_DEP_GRAPH: &str =
    r#"{"cwd":"C:\\path\\to\\repo","paths":["src/index.ts"],"direction":"both"}"#;
pub const MAX_DEP_GRAPH_PATHS: usize = 20;
pub const MIN_DEP_GRAPH_DEPTH: usize = 1;
pub const MAX_DEP_GRAPH_DEPTH: usize = 5;
pub const DEFAULT_DEP_GRAPH_DEPTH: usize = 1;

const MAX_FOCUS_FILES: usize = 60;
pub(super) const MAX_SCAN_FILES: usize = 10_000;
const MAX_KNOWN_FILES: usize = 20_000;
const MAX_ROOT_PROBE_BYTES: u64 = 512 * 1024;
const MAX_ROOT_PROBE_STEPS: usize = 16;
const MAX_JS_WORKSPACE_PROBE_STEPS: usize = 8;
const FALLBACK_ADVICE: &str =
    "fall back to `batch_search` regex import queries on the target files.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DepDirection {
    #[default]
    Both,
    Deps,
    Rdeps,
}

impl std::str::FromStr for DepDirection {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "both" => Ok(Self::Both),
            "deps" => Ok(Self::Deps),
            "rdeps" => Ok(Self::Rdeps),
            _ => Err(()),
        }
    }
}

impl DepDirection {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Both => "both",
            Self::Deps => "deps",
            Self::Rdeps => "rdeps",
        }
    }

    pub(super) fn include_deps(self) -> bool {
        matches!(self, Self::Both | Self::Deps)
    }

    pub(super) fn include_rdeps(self) -> bool {
        matches!(self, Self::Both | Self::Rdeps)
    }
}

#[derive(Debug, Clone)]
pub struct DepGraphRequest {
    pub paths: Vec<String>,
    pub direction: DepDirection,
    pub depth: usize,
    pub detect_cycles: bool,
    pub include_external: bool,
    pub max_chars: Option<usize>,
}

impl Default for DepGraphRequest {
    fn default() -> Self {
        Self {
            paths: Vec::new(),
            direction: DepDirection::Both,
            depth: DEFAULT_DEP_GRAPH_DEPTH,
            detect_cycles: true,
            include_external: false,
            max_chars: None,
        }
    }
}

pub(super) struct DepGraphOpts {
    pub(super) root: PathBuf,
    pub(super) input_cwd: PathBuf,
    pub(super) raw_paths: Vec<String>,
    pub(super) direction: DepDirection,
    pub(super) depth: usize,
    pub(super) detect_cycles: bool,
    pub(super) include_external: bool,
    pub(super) max_chars: usize,
    pub(super) max_bytes: usize,
    pub(super) deadline: Instant,
}

fn has_cargo_workspace_manifest(dir: &Path) -> bool {
    read_bounded_text(&dir.join("Cargo.toml"), MAX_ROOT_PROBE_BYTES).is_some_and(|content| {
        content.lines().any(|line| {
            let trimmed = agyrs_core::toml::strip_toml_comment(line).trim();
            trimmed == "[workspace]" || trimmed.starts_with("[workspace.")
        })
    })
}

fn has_package_json_workspaces(dir: &Path) -> bool {
    read_bounded_text(&dir.join("package.json"), MAX_ROOT_PROBE_BYTES).is_some_and(|content| {
        serde_json::from_str::<Value>(&content)
            .ok()
            .is_some_and(|v| {
                matches!(
                    v.get("workspaces"),
                    Some(Value::Array(_) | Value::Object(_))
                )
            })
    })
}

fn is_workspace_root_dir(dir: &Path) -> bool {
    dir.join(".git").exists()
        || has_cargo_workspace_manifest(dir)
        || dir.join("pnpm-workspace.yaml").is_file()
        || has_package_json_workspaces(dir)
}

fn has_project_manifest(dir: &Path) -> bool {
    const MANIFESTS: &[&str] = &[
        "Cargo.toml",
        "package.json",
        "pnpm-workspace.yaml",
        "go.mod",
        "pyproject.toml",
        "tsconfig.json",
        "jsconfig.json",
    ];
    MANIFESTS.iter().any(|name| dir.join(name).is_file())
}

fn cargo_workspace_lists_member(
    workspace_dir: &Path,
    member_dir: &Path,
    members: &[String],
) -> bool {
    let Some(rel) = rel_posix_under(workspace_dir, member_dir) else {
        return false;
    };
    if rel.is_empty() {
        return false;
    }
    members.iter().any(|raw| {
        let pat = raw.trim().replace('\\', "/");
        let pat = pat.trim_start_matches("./").trim_matches('/');
        if pat.is_empty() {
            return false;
        }
        if pat == rel {
            return true;
        }
        globset::GlobBuilder::new(pat)
            .literal_separator(true)
            .build()
            .ok()
            .is_some_and(|g| g.compile_matcher().is_match(&rel))
    })
}

fn find_enclosing_cargo_workspace(
    canon_member: &Path,
    is_allowed_dir: &impl Fn(&Path) -> bool,
    all_targets_under: &impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let mut cur = canon_member.parent();
    let mut steps = 0usize;
    while let Some(dir) = cur {
        if steps >= MAX_ROOT_PROBE_STEPS || !is_allowed_dir(dir) {
            break;
        }
        steps += 1;
        let manifest_path = dir.join("Cargo.toml");
        if manifest_path.is_file()
            && let Some(content) = read_bounded_text(&manifest_path, MAX_ROOT_PROBE_BYTES)
        {
            let info = agyrs_core::toml::parse_cargo_toml_str(&content);
            if info.is_workspace
                && all_targets_under(dir)
                && cargo_workspace_lists_member(dir, canon_member, &info.workspace_members)
            {
                return Some(dir.to_path_buf());
            }
        }
        cur = dir.parent();
    }
    None
}

fn find_enclosing_js_workspace(
    canon_pkg: &Path,
    is_allowed_dir: &impl Fn(&Path) -> bool,
    all_targets_under: &impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let git_boundary = find_git_root(canon_pkg).map(|g| canonicalize_best_effort(&g));
    let max_steps = if git_boundary.is_some() {
        MAX_ROOT_PROBE_STEPS
    } else {
        MAX_JS_WORKSPACE_PROBE_STEPS
    };
    let mut cur = canon_pkg.parent();
    let mut steps = 0usize;
    while let Some(dir) = cur {
        if steps >= max_steps || !is_allowed_dir(dir) {
            break;
        }
        steps += 1;
        if (dir.join("pnpm-workspace.yaml").is_file() || has_package_json_workspaces(dir))
            && all_targets_under(dir)
        {
            return Some(dir.to_path_buf());
        }
        if git_boundary
            .as_ref()
            .is_some_and(|boundary| is_same_dir(dir, boundary))
        {
            break;
        }
        cur = dir.parent();
    }
    None
}

/// Probes upward from `start_cwd` to locate the enclosing repository/workspace root when
/// `base_cwd` was narrowed to a leaf source directory (e.g. omitted `cwd` with absolute `paths`).
pub(crate) fn detect_dep_graph_root(start_cwd: &Path, resolved_targets: &[PathBuf]) -> PathBuf {
    let canon_start = canonicalize_best_effort(start_cwd);
    let all_targets_under = |cand: &Path| {
        resolved_targets
            .iter()
            .all(|t| rel_posix_under(cand, t).is_some())
    };

    if is_workspace_root_dir(&canon_start) && all_targets_under(&canon_start) {
        return canon_start;
    }

    let canon_temp = canonicalize_best_effort(&std::env::temp_dir());
    let in_temp = rel_posix_under(&canon_temp, &canon_start).is_some_and(|rel| !rel.is_empty());
    let canon_home = get_home_dir().map(|h| canonicalize_best_effort(&h));

    let is_allowed_dir = |dir: &Path| -> bool {
        if is_filesystem_root(dir) {
            return false;
        }
        if canon_home.as_ref().is_some_and(|h| is_same_dir(dir, h)) {
            return false;
        }
        if in_temp {
            return rel_posix_under(&canon_temp, dir).is_some_and(|rel| !rel.is_empty());
        }
        true
    };

    if has_project_manifest(&canon_start) && all_targets_under(&canon_start) {
        if canon_start.join("Cargo.toml").is_file()
            && let Some(ws_root) =
                find_enclosing_cargo_workspace(&canon_start, &is_allowed_dir, &all_targets_under)
        {
            return ws_root;
        }
        if (canon_start.join("package.json").is_file()
            || canon_start.join("tsconfig.json").is_file()
            || canon_start.join("jsconfig.json").is_file())
            && let Some(ws_root) =
                find_enclosing_js_workspace(&canon_start, &is_allowed_dir, &all_targets_under)
        {
            return ws_root;
        }
        return canon_start;
    }

    if let Some(git_root) = find_git_root(&canon_start) {
        let canon_git = canonicalize_best_effort(&git_root);
        if is_allowed_dir(&canon_git) && all_targets_under(&canon_git) {
            return canon_git;
        }
    }

    let mut workspace_candidate: Option<PathBuf> = None;
    let mut nearest_manifest: Option<PathBuf> = None;
    let mut cur = Some(canon_start.as_path());
    let mut steps = 0usize;
    while let Some(dir) = cur {
        if steps > MAX_ROOT_PROBE_STEPS || !is_allowed_dir(dir) {
            break;
        }
        steps += 1;
        if has_cargo_workspace_manifest(dir)
            || dir.join("pnpm-workspace.yaml").is_file()
            || has_package_json_workspaces(dir)
        {
            if all_targets_under(dir) {
                workspace_candidate = Some(dir.to_path_buf());
                break;
            }
        } else if nearest_manifest.is_none() && has_project_manifest(dir) && all_targets_under(dir)
        {
            nearest_manifest = Some(dir.to_path_buf());
        }
        cur = dir.parent();
    }

    workspace_candidate
        .or(nearest_manifest)
        .unwrap_or(canon_start)
}

fn is_safe_inferred_root(dir: &Path) -> bool {
    let canon = canonicalize_best_effort(dir);
    if is_filesystem_root(&canon) {
        return false;
    }
    let canon_temp = canonicalize_best_effort(&std::env::temp_dir());
    if is_same_dir(&canon, &canon_temp) {
        return false;
    }
    if get_home_dir()
        .map(|h| canonicalize_best_effort(&h))
        .is_some_and(|h| is_same_dir(&canon, &h))
    {
        return false;
    }
    true
}

fn targets_span_distinct_git_roots(targets: &[PathBuf]) -> bool {
    let mut first_root: Option<Option<PathBuf>> = None;
    for target in targets {
        let dir = if target.is_dir() {
            target.as_path()
        } else {
            target.parent().unwrap_or(target.as_path())
        };
        let current = find_git_root(dir).map(|r| canonicalize_best_effort(&r));
        match (&first_root, current) {
            (None, cur) => first_root = Some(cur),
            (Some(Some(first)), Some(cur)) if is_same_dir(first, &cur) => {}
            (Some(None), None) => {}
            _ => return true,
        }
    }
    false
}

fn is_dep_graph_source_path(path: &Path, ast_analyzer: &dyn AstAnalyzer) -> bool {
    !is_lockfile_path(path)
        && detect_file_lang(path).is_some_and(|lang| lang.dep_family().is_some())
        && ast_analyzer.is_supported_path(path)
}

fn is_rel_under_dir(rel: &str, dir_rel: &str) -> bool {
    dir_rel.is_empty()
        || rel
            .strip_prefix(dir_rel)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn execute_dep_graph_sync(opts: DepGraphOpts, ast_analyzer: Arc<dyn AstAnalyzer>) -> ToolOutput {
    // Step 1: Collect repository file index (filenames only — fast metadata pass).
    let walked = walk_repo_files(
        &opts.root,
        &opts.root,
        MAX_KNOWN_FILES,
        opts.deadline,
        |_, _| true,
    );

    let walked_truncated = walked.truncated;
    let mut known_files: HashSet<String> = HashSet::with_capacity(walked.files.len());
    let mut supported_abs_map: HashMap<String, PathBuf> = HashMap::new();
    let mut step1_supported_rels: Vec<String> = Vec::new();
    let mut supported_list: Vec<(String, PathBuf)> = Vec::new();
    let mut scan_truncated = walked_truncated;

    for wf in walked.files {
        known_files.insert(wf.rel_path.clone());
        if is_dep_graph_source_path(&wf.abs_path, ast_analyzer.as_ref()) {
            if opts.direction != DepDirection::Deps {
                if supported_list.len() < MAX_SCAN_FILES {
                    supported_list.push((wf.rel_path.clone(), wf.abs_path.clone()));
                } else {
                    scan_truncated = true;
                }
            }
            supported_abs_map.insert(wf.rel_path.clone(), wf.abs_path);
            step1_supported_rels.push(wf.rel_path);
        }
    }

    // Step 2: Validate and expand focus paths.
    let mut focus_files: Vec<String> = Vec::new();
    let mut focus_seen: HashSet<String> = HashSet::new();
    let mut focus_truncated = false;

    for raw in &opts.raw_paths {
        let abs = match resolve_checked_path(raw, &opts.input_cwd) {
            Ok(p) => p,
            Err(err) => return ToolOutput::err(err),
        };
        let meta = match std::fs::metadata(&abs) {
            Ok(m) => m,
            Err(_) => {
                return ToolOutput::err(format!("Error: path does not exist: {raw}"));
            }
        };
        let canon = canonicalize_best_effort(&abs);
        if meta.is_file() {
            let Some(rel) = rel_posix_under(&opts.root, &canon) else {
                return ToolOutput::err(format!(
                    "Error: path '{raw}' is outside workspace root ({}). Pass 'cwd' pointing to the target repository root.",
                    opts.root.display()
                ));
            };
            if rel.is_empty() || !is_dep_graph_source_path(&canon, ast_analyzer.as_ref()) {
                continue;
            }
            known_files.insert(rel.clone());
            supported_abs_map.entry(rel.clone()).or_insert(canon);
            if focus_seen.insert(rel.clone()) {
                if focus_files.len() >= MAX_FOCUS_FILES {
                    focus_truncated = true;
                } else {
                    focus_files.push(rel);
                }
            }
        } else if meta.is_dir() {
            let Some(dir_rel) = rel_posix_under(&opts.root, &canon) else {
                return ToolOutput::err(format!(
                    "Error: directory '{raw}' is outside workspace root ({}). Pass 'cwd' pointing to the target repository root.",
                    opts.root.display()
                ));
            };
            let mut dir_matches: Vec<String> = step1_supported_rels
                .iter()
                .filter(|rel| is_rel_under_dir(rel, &dir_rel))
                .cloned()
                .collect();
            // Re-walk the target directory when Step 1 was truncated (large repo / deadline)
            // or when an explicit hidden/ignored subdirectory was skipped by the root walk.
            if walked_truncated || (dir_matches.is_empty() && !dir_rel.is_empty()) {
                let dir_walk = walk_repo_files(
                    &canon,
                    &opts.root,
                    MAX_KNOWN_FILES,
                    opts.deadline,
                    |p, _| is_dep_graph_source_path(p, ast_analyzer.as_ref()),
                );
                for wf in dir_walk.files {
                    known_files.insert(wf.rel_path.clone());
                    supported_abs_map
                        .entry(wf.rel_path.clone())
                        .or_insert(wf.abs_path);
                    dir_matches.push(wf.rel_path);
                }
                if dir_walk.truncated {
                    focus_truncated = true;
                }
            }
            dir_matches.sort_unstable();
            dir_matches.dedup();
            if dir_matches.len() > MAX_FOCUS_FILES {
                focus_truncated = true;
            }
            for rel in dir_matches {
                if focus_seen.insert(rel.clone()) {
                    if focus_files.len() >= MAX_FOCUS_FILES {
                        focus_truncated = true;
                        break;
                    }
                    focus_files.push(rel);
                }
            }
        } else {
            return ToolOutput::err(format!(
                "Error: path is not a regular file or directory: {raw}"
            ));
        }
    }

    if focus_files.is_empty() {
        return ToolOutput::ok("No supported source files found under the provided path(s).");
    }

    let focus_set: HashSet<String> = focus_files.iter().cloned().collect();
    let resolver = ImportResolver::build(&opts.root, known_files);

    // Step 3: Build forward/reverse edges and detect cycles.
    let built = build_dependency_graph(
        &opts,
        &focus_files,
        &focus_set,
        supported_list,
        &supported_abs_map,
        ast_analyzer.as_ref(),
        &resolver,
    );
    scan_truncated |= built.scan_truncated;

    let view = built.as_view();
    let cycles = if opts.detect_cycles {
        let relevant_nodes = collect_relevant_nodes(&focus_files, opts.direction, view);
        let deps_within_depth =
            collect_deps_within_depth(&focus_files, opts.direction, opts.depth, view);
        detect_graph_cycles(
            view.cycle_forward_edges,
            &focus_set,
            &relevant_nodes,
            &deps_within_depth,
        )
    } else {
        Vec::new()
    };

    // Step 4: Render high-density budgeted report.
    let output = format_dep_graph_output(
        &opts,
        &focus_files,
        focus_truncated,
        scan_truncated,
        view,
        &cycles,
    );
    ToolOutput::ok(output)
}

pub fn parse_dep_graph_from_json(args: &Value) -> Result<DepGraphRequest, ToolOutput> {
    let Some(obj) = args.as_object() else {
        return Err(ToolOutput::err(with_validation_example(
            "Error: provide 1-20 file or directory paths in 'paths'.",
            EXAMPLE_DEP_GRAPH,
        )));
    };

    const TOP_LEVEL_KEYS: &[&str] = &[
        "cwd",
        "paths",
        "direction",
        "depth",
        "detectCycles",
        "includeExternal",
        "maxChars",
    ];
    let unknown =
        collect_unknown_key_errors(obj, TOP_LEVEL_KEYS, HOST_TOP_LEVEL_EXTRA_KEYS, &[], "");
    if !unknown.is_empty() {
        return Err(ToolOutput::err(format_unknown_keys_error(
            "dep_graph",
            &unknown,
        )));
    }

    let Some(raw_paths_val) = obj.get("paths") else {
        return Err(ToolOutput::err(with_validation_example(
            "Error: provide 1-20 file or directory paths in 'paths'.",
            EXAMPLE_DEP_GRAPH,
        )));
    };

    let path_opts = PathListOptions {
        tool_name: "dep_graph",
        example_json: EXAMPLE_DEP_GRAPH,
        fallback_advice: FALLBACK_ADVICE,
        max_items: MAX_DEP_GRAPH_PATHS,
        item_label: "path string",
    };
    let paths = match parse_path_list(raw_paths_val, &path_opts) {
        Ok(p) if !p.is_empty() => p,
        Ok(_) => {
            return Err(ToolOutput::err(with_validation_example(
                "Error: provide at least one file or directory path in 'paths'.",
                EXAMPLE_DEP_GRAPH,
            )));
        }
        Err(err) => return Err(ToolOutput::err(err)),
    };

    let direction = match obj.get("direction") {
        None | Some(Value::Null) => DepDirection::Both,
        Some(Value::String(s)) if s.trim().is_empty() => DepDirection::Both,
        Some(Value::String(s)) => s.parse::<DepDirection>().map_err(|()| {
            ToolOutput::err(with_validation_example(
                &format!(
                    "Error: invalid direction '{}'. Expected 'both', 'deps', or 'rdeps'.",
                    s.trim().to_ascii_lowercase()
                ),
                EXAMPLE_DEP_GRAPH,
            ))
        })?,
        Some(_) => {
            return Err(ToolOutput::err(with_validation_example(
                "Error: 'direction' must be 'both', 'deps', or 'rdeps'.",
                EXAMPLE_DEP_GRAPH,
            )));
        }
    };

    let depth = parse_strict_optional_usize(obj.get("depth"), "depth")
        .map_err(ToolOutput::err)?
        .unwrap_or(DEFAULT_DEP_GRAPH_DEPTH);
    let detect_cycles = parse_strict_optional_bool(obj.get("detectCycles"), "detectCycles")
        .map_err(ToolOutput::err)?
        .unwrap_or(true);
    let include_external =
        parse_strict_optional_bool(obj.get("includeExternal"), "includeExternal")
            .map_err(ToolOutput::err)?
            .unwrap_or(false);
    let max_chars =
        parse_strict_optional_usize(obj.get("maxChars"), "maxChars").map_err(ToolOutput::err)?;

    Ok(DepGraphRequest {
        paths,
        direction,
        depth,
        detect_cycles,
        include_external,
        max_chars,
    })
}

pub async fn run_dep_graph_request(
    request: DepGraphRequest,
    base_cwd: &Path,
    config: ToolRuntimeConfig,
    ast_analyzer: Arc<dyn AstAnalyzer>,
) -> ToolOutput {
    let raw_paths = match validate_request_paths(
        &request.paths,
        MAX_DEP_GRAPH_PATHS,
        EXAMPLE_DEP_GRAPH,
        true,
    ) {
        Ok(p) => p,
        Err(err) => return err,
    };

    let depth = request
        .depth
        .clamp(MIN_DEP_GRAPH_DEPTH, MAX_DEP_GRAPH_DEPTH);

    let max_bytes = config.inline_max_bytes.max(1);
    let (min_chars, default_chars) =
        compute_default_max_chars(max_bytes, DEFAULT_ANALYZE_MIN_MAX_CHARS);
    let max_chars = request
        .max_chars
        .map(|v| v.clamp(min_chars, max_bytes))
        .unwrap_or(default_chars);

    let validated_cwd = match validate_checked_cwd(base_cwd) {
        Ok(dir) => dir,
        Err(err) => return err,
    };
    let mut resolved_targets: Vec<PathBuf> = Vec::with_capacity(raw_paths.len());
    for raw in &raw_paths {
        let resolved = match resolve_checked_path(raw, &validated_cwd) {
            Ok(p) => p,
            Err(err) => return ToolOutput::err(err),
        };
        resolved_targets.push(canonicalize_best_effort(&resolved));
    }
    let all_abs_paths = !raw_paths.is_empty() && raw_paths.iter().all(|p| is_full_abs_path(p));
    let probe_start = if all_abs_paths
        && resolved_targets
            .iter()
            .any(|t| rel_posix_under(&validated_cwd, t).is_none())
        && !targets_span_distinct_git_roots(&resolved_targets)
    {
        infer_common_existing_dir(&resolved_targets, None)
            .filter(|dir| is_safe_inferred_root(dir))
            .unwrap_or_else(|| validated_cwd.clone())
    } else {
        validated_cwd.clone()
    };
    let root = detect_dep_graph_root(&probe_start, &resolved_targets);

    let budget_secs = config.call_timeout_secs.clamp(5, 300);
    let deadline = Instant::now() + Duration::from_secs(budget_secs);

    let opts = DepGraphOpts {
        root,
        input_cwd: validated_cwd,
        raw_paths,
        direction: request.direction,
        depth,
        detect_cycles: request.detect_cycles,
        include_external: request.include_external,
        max_chars,
        max_bytes,
        deadline,
    };

    let workspace_engine = config.workspace_engine;
    spawn_rayon(move || {
        if let Some(engine) = workspace_engine
            && let Some(cached_out) =
                cache::try_execute_dep_graph_cached(&opts, ast_analyzer.as_ref(), engine)
        {
            return cached_out;
        }
        execute_dep_graph_sync(opts, ast_analyzer)
    })
    .await
    .unwrap_or_else(|| ToolOutput::err("Internal error: dep_graph worker panicked."))
}

pub async fn run_dep_graph(
    args: Value,
    base_cwd: &Path,
    config: ToolRuntimeConfig,
    ast_analyzer: Arc<dyn AstAnalyzer>,
) -> ToolOutput {
    let request = match parse_dep_graph_from_json(&args) {
        Ok(req) => req,
        Err(err) => return err,
    };
    run_dep_graph_request(request, base_cwd, config, ast_analyzer).await
}

#[cfg(test)]
mod strict_arg_tests {
    use super::parse_dep_graph_from_json;
    use serde_json::json;

    #[test]
    fn dep_graph_rejects_unknown_keys_and_bad_types() {
        let ok = parse_dep_graph_from_json(&json!({
            "paths": ["src/lib.rs"],
            "toolSummary": "Trace deps"
        }));
        assert!(ok.is_ok());

        let typo = parse_dep_graph_from_json(&json!({
            "paths": ["src/lib.rs"],
            "detect_cycles": false
        }))
        .unwrap_err();
        assert!(
            typo.text.contains("did you mean 'detectCycles'"),
            "{}",
            typo.text
        );

        let bad_depth = parse_dep_graph_from_json(&json!({
            "paths": ["src/lib.rs"],
            "depth": "deep"
        }))
        .unwrap_err();
        assert!(bad_depth.text.contains("'depth'"), "{}", bad_depth.text);
    }
}

#[cfg(test)]
mod tests {
    use super::{DepDirection, DepGraphOpts, MAX_FOCUS_FILES, execute_dep_graph_sync};
    use agyrs_core::AstAnalyzer;
    use agyrs_core::paths::canonicalize_best_effort;
    use agyrs_outline::TreeSitterAstAnalyzer;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    struct TempDirCleanup(PathBuf);

    impl Drop for TempDirCleanup {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn extract_focus_headings(output: &str) -> Vec<String> {
        output
            .lines()
            .filter(|line| line.starts_with("### "))
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn dep_graph_cold_directory_focus_is_deterministic_beyond_60_files() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "agyrs-depgraph-cold-dir-{}-{nanos}",
            std::process::id()
        ));
        let _cleanup = TempDirCleanup(root.clone());
        let sub_dir = root.join("sub");
        let sibling_dir = root.join("sub2");
        fs::create_dir_all(&sub_dir).expect("create sub dir");
        fs::create_dir_all(&sibling_dir).expect("create sibling dir");

        for i in 0..75 {
            fs::write(
                sub_dir.join(format!("f_{i:02}.ts")),
                format!("export const v{i} = {i};\n"),
            )
            .expect("write ts fixture");
        }
        // Sibling directory sharing the `sub` prefix must not match `paths: ["sub"]`.
        fs::write(sibling_dir.join("z_other.ts"), "export const other = 1;\n")
            .expect("write sibling fixture");

        let canon_root = canonicalize_best_effort(&root);
        let analyzer: Arc<dyn AstAnalyzer> = Arc::new(TreeSitterAstAnalyzer);
        let expected_headings: Vec<String> = (0..MAX_FOCUS_FILES)
            .map(|i| format!("### sub/f_{i:02}.ts"))
            .collect();

        // Verify both `Both` and `Deps` directions on a >60-file subdirectory across repeated runs.
        for direction in [DepDirection::Both, DepDirection::Deps] {
            let mut baseline: Option<String> = None;
            for _ in 0..5 {
                let opts = DepGraphOpts {
                    root: canon_root.clone(),
                    input_cwd: canon_root.clone(),
                    raw_paths: vec!["sub".to_string()],
                    direction,
                    depth: 1,
                    detect_cycles: false,
                    include_external: false,
                    max_chars: 16_000,
                    max_bytes: 16_000,
                    deadline: Instant::now() + Duration::from_secs(10),
                };
                let out = execute_dep_graph_sync(opts, Arc::clone(&analyzer));
                assert!(!out.is_error, "unexpected error: {}", out.text);
                assert!(
                    out.text.contains("focus capped at 60"),
                    "expected truncation note in output:\n{}",
                    out.text
                );
                assert_eq!(extract_focus_headings(&out.text), expected_headings);
                for i in MAX_FOCUS_FILES..75 {
                    assert!(
                        !out.text.contains(&format!("f_{i:02}.ts")),
                        "unexpected truncated file f_{i:02}.ts in output"
                    );
                }
                assert!(
                    !out.text.contains("z_other.ts"),
                    "sibling prefix directory file must not be included"
                );
                match &baseline {
                    Some(first) => assert_eq!(&out.text, first),
                    None => baseline = Some(out.text),
                }
            }
        }

        // Verify repo-root directory (`.`, where `dir_rel` is empty) is also deterministic.
        let mut root_baseline: Option<String> = None;
        for _ in 0..3 {
            let opts = DepGraphOpts {
                root: canon_root.clone(),
                input_cwd: canon_root.clone(),
                raw_paths: vec![".".to_string()],
                direction: DepDirection::Deps,
                depth: 1,
                detect_cycles: false,
                include_external: false,
                max_chars: 16_000,
                max_bytes: 16_000,
                deadline: Instant::now() + Duration::from_secs(10),
            };
            let out = execute_dep_graph_sync(opts, Arc::clone(&analyzer));
            assert!(!out.is_error, "unexpected error: {}", out.text);
            assert!(
                out.text.contains("focus capped at 60"),
                "expected truncation note in root output:\n{}",
                out.text
            );
            assert_eq!(extract_focus_headings(&out.text), expected_headings);
            for i in MAX_FOCUS_FILES..75 {
                assert!(!out.text.contains(&format!("f_{i:02}.ts")));
            }
            assert!(!out.text.contains("z_other.ts"));
            match &root_baseline {
                Some(first) => assert_eq!(&out.text, first),
                None => root_baseline = Some(out.text),
            }
        }
    }
}
