//! Batch search orchestration across hot indexed repos, fused cold walks, and single queries.

use crate::ast::ast_filter::{AstCaches, annotate_enclosing_postpass};
use crate::parse::types::{ExecutedQuerySection, QueryBudget};
use crate::parse::{
    BatchSearchRequest, EXAMPLE_BATCH_SEARCH, GlobKind, MAX_QUERIES_PER_CALL, SearchQuery,
    SearchQueryType, format_parsed_query_header, format_query_header, parse_batch_queries,
    parse_single_query, validate_and_normalize_query,
};
use crate::render::batch_budget::format_batch_search_output;
use crate::render::format::format_text_or_regex_section;
use crate::scan::engine::{TextSearchParams, run_text_or_regex_search};
use crate::scan::fused::{
    BatchWalkCache, FusedGroupKey, FusedQueryItem, SharedWalkKey, run_fused_text_group,
};
use crate::scan::git::run_git_query;
use crate::scan::glob::run_glob_query;
use crate::scan::indexed::{
    IndexedTextSearchParams, eligible_repo_sub_prefix, try_run_indexed_glob,
    try_run_indexed_text_or_regex,
};
use agyrs_core::args::{
    HOST_TOP_LEVEL_EXTRA_KEYS, collect_unknown_key_errors, format_unknown_keys_error,
    parse_clamped_usize, parse_strict_optional_usize, with_validation_example,
};
use agyrs_core::encoding::RequestedEncoding;
use agyrs_core::paths::{resolve_checked_path, validate_existing_dir};
use agyrs_core::rayon_bridge::spawn_rayon;
use agyrs_core::workspace::{RepoHandle, WorkspaceEngine};
use agyrs_core::{AstAnalyzer, ToolOutput, ToolRuntimeConfig};
use rayon::prelude::*;
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub type SearchRuntimeConfig = agyrs_core::ToolRuntimeConfig;

enum PreparedQuery {
    Ready { header: String, query: SearchQuery },
    Failed { header: String, error: String },
}

struct ResolvedQueryParams {
    header: String,
    query: SearchQuery,
    search_root: PathBuf,
    target_meta: std::fs::Metadata,
    base_cwd: PathBuf,
    budget: QueryBudget,
    ast_analyzer: Arc<dyn AstAnalyzer>,
    ast_caches: AstCaches,
    walk_cache: BatchWalkCache,
}

fn resolve_search_path(raw: &str, base_cwd: &Path) -> Result<PathBuf, String> {
    let resolved = resolve_checked_path(raw, base_cwd)?;
    if resolved.as_os_str().is_empty() {
        Ok(PathBuf::from("."))
    } else {
        Ok(resolved)
    }
}

async fn execute_parsed_query(
    header: String,
    query: SearchQuery,
    base_cwd: PathBuf,
    budget: QueryBudget,
    ast_analyzer: Arc<dyn AstAnalyzer>,
    ast_caches: AstCaches,
    walk_cache: BatchWalkCache,
) -> ExecutedQuerySection {
    let search_root = match query.path.as_deref() {
        Some(p) => match resolve_search_path(p, &base_cwd) {
            Ok(path) => path,
            Err(msg) => return ExecutedQuerySection::err(header, &msg),
        },
        None => base_cwd.clone(),
    };

    let target_meta = match tokio::fs::metadata(&search_root).await {
        Ok(meta) => meta,
        Err(err) => {
            let display_target = query
                .path
                .clone()
                .unwrap_or_else(|| base_cwd.display().to_string());
            let message = if err.kind() == std::io::ErrorKind::NotFound {
                format!("Path does not exist: {display_target}")
            } else {
                format!("Cannot access path {display_target}: {err}")
            };
            return ExecutedQuerySection::err(header, &message);
        }
    };

    execute_resolved_query(ResolvedQueryParams {
        header,
        query,
        search_root,
        target_meta,
        base_cwd,
        budget,
        ast_analyzer,
        ast_caches,
        walk_cache,
    })
    .await
}

async fn execute_resolved_query(p: ResolvedQueryParams) -> ExecutedQuerySection {
    let ResolvedQueryParams {
        header,
        query,
        search_root,
        target_meta,
        base_cwd,
        budget,
        ast_analyzer,
        ast_caches,
        walk_cache,
    } = p;
    match query.query_type {
        SearchQueryType::Git => {
            let git_cwd = if target_meta.is_file() {
                search_root
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| base_cwd.clone())
            } else {
                search_root
            };
            match run_git_query(&query, &git_cwd, &budget).await {
                Ok(out) => ExecutedQuerySection::ok(header, &out),
                Err(msg) => ExecutedQuerySection::err(header, &msg),
            }
        }
        SearchQueryType::Glob => {
            let is_file = target_meta.is_file();
            match tokio::task::spawn_blocking(move || {
                run_glob_query(
                    &query,
                    &search_root,
                    &base_cwd,
                    is_file,
                    &budget,
                    Some(&walk_cache),
                )
            })
            .await
            {
                Ok(Ok(out)) => ExecutedQuerySection::ok(header, &out),
                Ok(Err(msg)) => ExecutedQuerySection::err(header, &msg),
                Err(err) => {
                    ExecutedQuerySection::err(header, &format!("search task failed: {err}"))
                }
            }
        }
        SearchQueryType::Text | SearchQueryType::Regex => {
            let err_header = header.clone();
            match tokio::task::spawn_blocking(move || {
                let (mut res, mut ast_stats) = run_text_or_regex_search(&TextSearchParams {
                    query: &query,
                    search_root: &search_root,
                    base_cwd: &base_cwd,
                    target_meta: &target_meta,
                    budget: &budget,
                    ast_analyzer: ast_analyzer.as_ref(),
                    ast_caches: &ast_caches,
                })?;
                if !query.has_ast_filters() {
                    ast_stats = annotate_enclosing_postpass(
                        &query,
                        &mut res,
                        ast_analyzer.as_ref(),
                        &ast_caches,
                    );
                }
                let suffix = ast_stats.format_header_suffix();
                let section_header = if suffix.is_empty() {
                    header
                } else {
                    format!("{header}{suffix}")
                };
                Ok::<ExecutedQuerySection, String>(format_text_or_regex_section(
                    &query,
                    section_header,
                    res,
                ))
            })
            .await
            {
                Ok(Ok(section)) => section,
                Ok(Err(msg)) => ExecutedQuerySection::err(err_header, &msg),
                Err(err) => {
                    ExecutedQuerySection::err(err_header, &format!("search task failed: {err}"))
                }
            }
        }
    }
}

type IndexedCandidate = (usize, String, SearchQuery, PathBuf, std::fs::Metadata);

fn execute_indexed_batch(
    candidates: Vec<IndexedCandidate>,
    base_cwd: &Path,
    budget: &QueryBudget,
    ast_analyzer: &dyn AstAnalyzer,
    ast_caches: &AstCaches,
    engine: &WorkspaceEngine,
) -> (Vec<(usize, ExecutedQuerySection)>, Vec<IndexedCandidate>) {
    // Pre-sync each unique tracked repo ONCE before fanning out all queries in parallel.
    let mut repo_plan: HashMap<PathBuf, (Arc<RepoHandle>, bool)> = HashMap::new();
    for (_, _, query, search_root, _) in &candidates {
        let root_key = engine.resolve_tracked_root(search_root);
        if eligible_repo_sub_prefix(&root_key, search_root).is_none() {
            continue;
        }
        let needs_content = matches!(
            query.query_type,
            SearchQueryType::Text | SearchQueryType::Regex
        );
        let entry = repo_plan
            .entry(root_key)
            .or_insert_with(|| (engine.get_or_create_repo(search_root), false));
        entry.1 |= needs_content;
    }
    for (repo, want_content) in repo_plan.values() {
        repo.sync_if_needed(*want_content);
    }

    enum IndexedOutcome {
        Done(usize, Box<ExecutedQuerySection>),
        Fallback(Box<IndexedCandidate>),
    }

    let run_one =
        |(idx, header, query, search_root, target_meta): IndexedCandidate| -> IndexedOutcome {
            let root_key = engine.resolve_tracked_root(&search_root);
            let pre_repo = repo_plan.get(&root_key).map(|(r, _)| r);
            match query.query_type {
                SearchQueryType::Glob => {
                    match try_run_indexed_glob(
                        &query,
                        &search_root,
                        base_cwd,
                        budget,
                        engine,
                        pre_repo,
                    ) {
                        Some(Ok(out)) => IndexedOutcome::Done(
                            idx,
                            Box::new(ExecutedQuerySection::ok(header, &out)),
                        ),
                        Some(Err(msg)) => IndexedOutcome::Done(
                            idx,
                            Box::new(ExecutedQuerySection::err(header, &msg)),
                        ),
                        None => IndexedOutcome::Fallback(Box::new((
                            idx,
                            header,
                            query,
                            search_root,
                            target_meta,
                        ))),
                    }
                }
                SearchQueryType::Text | SearchQueryType::Regex => {
                    let res_opt = try_run_indexed_text_or_regex(&IndexedTextSearchParams {
                        query: &query,
                        search_root: &search_root,
                        base_cwd,
                        budget,
                        ast_analyzer,
                        ast_caches,
                        engine,
                        pre_synced_repo: pre_repo,
                    });
                    match res_opt {
                        Some(Ok((mut res, mut ast_stats))) => {
                            if !query.has_ast_filters() {
                                ast_stats = annotate_enclosing_postpass(
                                    &query,
                                    &mut res,
                                    ast_analyzer,
                                    ast_caches,
                                );
                            }
                            let suffix = ast_stats.format_header_suffix();
                            let section_header = if suffix.is_empty() {
                                header
                            } else {
                                format!("{header}{suffix}")
                            };
                            IndexedOutcome::Done(
                                idx,
                                Box::new(format_text_or_regex_section(&query, section_header, res)),
                            )
                        }
                        Some(Err(msg)) => IndexedOutcome::Done(
                            idx,
                            Box::new(ExecutedQuerySection::err(header, &msg)),
                        ),
                        None => IndexedOutcome::Fallback(Box::new((
                            idx,
                            header,
                            query,
                            search_root,
                            target_meta,
                        ))),
                    }
                }
                SearchQueryType::Git => IndexedOutcome::Fallback(Box::new((
                    idx,
                    header,
                    query,
                    search_root,
                    target_meta,
                ))),
            }
        };

    let results: Vec<IndexedOutcome> = if candidates.len() >= 2 {
        candidates.into_par_iter().map(run_one).collect()
    } else {
        candidates.into_iter().map(run_one).collect()
    };

    let mut completed = Vec::new();
    let mut fallbacks = Vec::new();
    for r in results {
        match r {
            IndexedOutcome::Done(idx, sec) => completed.push((idx, *sec)),
            IndexedOutcome::Fallback(fb) => fallbacks.push(*fb),
        }
    }
    (completed, fallbacks)
}

async fn run_prepared_queries(
    prepared: Vec<PreparedQuery>,
    base_cwd: &Path,
    max_chars: usize,
    config: ToolRuntimeConfig,
    ast_analyzer: Arc<dyn AstAnalyzer>,
) -> ToolOutput {
    let checked_cwd = match base_cwd.to_str() {
        Some(raw_cwd) => match resolve_search_path(raw_cwd, Path::new(".")) {
            Ok(path) => path,
            Err(err) => return ToolOutput::err(err),
        },
        None => base_cwd.to_path_buf(),
    };
    let validated_cwd = match validate_existing_dir(&checked_cwd, "cwd") {
        Ok(dir) => dir,
        Err(err) => return ToolOutput::err(err),
    };
    let inline_max_bytes = config.inline_max_bytes.max(1);
    let budget = QueryBudget::from_timeout_secs(config.call_timeout_secs);
    let workspace_engine = config.workspace_engine;
    let ast_caches = AstCaches::with_workspace_engine(workspace_engine);
    let walk_cache = BatchWalkCache::new();
    let total_slots = prepared.len();

    let mut executed: Vec<Option<ExecutedQuerySection>> = vec![None; total_slots];
    let mut single_tasks: Vec<(usize, tokio::task::JoinHandle<ExecutedQuerySection>)> = Vec::new();
    let mut fused_groups: HashMap<FusedGroupKey, Vec<FusedQueryItem>> = HashMap::new();
    let mut deferred_non_fused: Vec<IndexedCandidate> = Vec::new();
    let mut indexed_candidates: Vec<IndexedCandidate> = Vec::new();
    let mut meta_cache: HashMap<PathBuf, Result<std::fs::Metadata, std::io::ErrorKind>> =
        HashMap::new();

    for (idx, item) in prepared.into_iter().enumerate() {
        match item {
            PreparedQuery::Failed { header, error } => {
                executed[idx] = Some(ExecutedQuerySection::err(header, &error));
            }
            PreparedQuery::Ready { header, query } => {
                let search_root = match query.path.as_deref() {
                    Some(p) => match resolve_search_path(p, &validated_cwd) {
                        Ok(path) => path,
                        Err(msg) => {
                            executed[idx] = Some(ExecutedQuerySection::err(header, &msg));
                            continue;
                        }
                    },
                    None => validated_cwd.clone(),
                };
                if total_slots == 1 && workspace_engine.is_none() {
                    single_tasks.push((
                        idx,
                        tokio::spawn(execute_parsed_query(
                            header,
                            query,
                            validated_cwd.clone(),
                            budget,
                            Arc::clone(&ast_analyzer),
                            ast_caches.clone(),
                            walk_cache.clone(),
                        )),
                    ));
                    continue;
                }

                let meta_res = match meta_cache.get(&search_root) {
                    Some(Ok(m)) => Ok(m.clone()),
                    Some(Err(kind)) => Err(*kind),
                    None => match tokio::fs::metadata(&search_root).await {
                        Ok(m) => {
                            meta_cache.insert(search_root.clone(), Ok(m.clone()));
                            Ok(m)
                        }
                        Err(err) => {
                            let kind = err.kind();
                            meta_cache.insert(search_root.clone(), Err(kind));
                            Err(kind)
                        }
                    },
                };

                let target_meta = match meta_res {
                    Ok(meta) => meta,
                    Err(kind) => {
                        let display_target = query
                            .path
                            .clone()
                            .unwrap_or_else(|| validated_cwd.display().to_string());
                        let message = if kind == std::io::ErrorKind::NotFound {
                            format!("Path does not exist: {display_target}")
                        } else {
                            format!("Cannot access path {display_target}: {kind}")
                        };
                        executed[idx] = Some(ExecutedQuerySection::err(header, &message));
                        continue;
                    }
                };

                let maybe_indexed = workspace_engine.is_some()
                    && target_meta.is_dir()
                    && !query.include_ignored
                    && match query.query_type {
                        SearchQueryType::Glob => true,
                        SearchQueryType::Text | SearchQueryType::Regex => matches!(
                            query.encoding,
                            RequestedEncoding::Auto | RequestedEncoding::Utf8
                        ),
                        SearchQueryType::Git => false,
                    };

                if maybe_indexed {
                    indexed_candidates.push((idx, header, query, search_root, target_meta));
                } else if matches!(
                    query.query_type,
                    SearchQueryType::Text | SearchQueryType::Regex
                ) && target_meta.is_dir()
                {
                    let key = FusedGroupKey {
                        search_root,
                        explicit_path: query.path.is_some(),
                        include_ignored: query.include_ignored,
                        max_depth: query.max_depth,
                        sort_by: query.sort_by,
                        encoding: query.encoding,
                    };
                    fused_groups.entry(key).or_default().push(FusedQueryItem {
                        slot_idx: idx,
                        header,
                        query,
                        target_meta,
                    });
                } else {
                    deferred_non_fused.push((idx, header, query, search_root, target_meta));
                }
            }
        }
    }

    if !indexed_candidates.is_empty()
        && let Some(engine) = workspace_engine
    {
        let base_cwd_owned = validated_cwd.clone();
        let ast_owned = Arc::clone(&ast_analyzer);
        let caches_owned = ast_caches.clone();
        let (done_list, fallbacks) = spawn_rayon(move || {
            execute_indexed_batch(
                indexed_candidates,
                &base_cwd_owned,
                &budget,
                ast_owned.as_ref(),
                &caches_owned,
                engine,
            )
        })
        .await
        .unwrap_or_default();

        for (idx, section) in done_list {
            executed[idx] = Some(section);
        }
        for (idx, header, query, search_root, target_meta) in fallbacks {
            if matches!(
                query.query_type,
                SearchQueryType::Text | SearchQueryType::Regex
            ) && target_meta.is_dir()
            {
                let key = FusedGroupKey {
                    search_root,
                    explicit_path: query.path.is_some(),
                    include_ignored: query.include_ignored,
                    max_depth: query.max_depth,
                    sort_by: query.sort_by,
                    encoding: query.encoding,
                };
                fused_groups.entry(key).or_default().push(FusedQueryItem {
                    slot_idx: idx,
                    header,
                    query,
                    target_meta,
                });
            } else {
                deferred_non_fused.push((idx, header, query, search_root, target_meta));
            }
        }
    }

    let mut fused_tasks: Vec<tokio::task::JoinHandle<Vec<(usize, ExecutedQuerySection)>>> =
        Vec::new();
    for (group_key, mut group_items) in fused_groups {
        if group_items.len() >= 2 {
            walk_cache.pre_register(SharedWalkKey {
                search_root: group_key.search_root.clone(),
                base_cwd: validated_cwd.clone(),
                explicit_path: group_key.explicit_path,
                include_ignored: group_key.include_ignored,
                include_hidden: group_key.include_ignored,
                max_depth: group_key.max_depth,
                kind: GlobKind::File,
            });
            let base_cwd_owned = validated_cwd.clone();
            let ast_owned = Arc::clone(&ast_analyzer);
            let caches_owned = ast_caches.clone();
            let walk_owned = walk_cache.clone();
            fused_tasks.push(tokio::task::spawn_blocking(move || {
                run_fused_text_group(
                    group_key,
                    group_items,
                    &base_cwd_owned,
                    &budget,
                    ast_owned.as_ref(),
                    &caches_owned,
                    &walk_owned,
                )
            }));
        } else if let Some(item) = group_items.pop() {
            single_tasks.push((
                item.slot_idx,
                tokio::spawn(execute_resolved_query(ResolvedQueryParams {
                    header: item.header,
                    query: item.query,
                    search_root: group_key.search_root,
                    target_meta: item.target_meta,
                    base_cwd: validated_cwd.clone(),
                    budget,
                    ast_analyzer: Arc::clone(&ast_analyzer),
                    ast_caches: ast_caches.clone(),
                    walk_cache: walk_cache.clone(),
                })),
            ));
        }
    }

    for (idx, header, query, search_root, target_meta) in deferred_non_fused {
        single_tasks.push((
            idx,
            tokio::spawn(execute_resolved_query(ResolvedQueryParams {
                header,
                query,
                search_root,
                target_meta,
                base_cwd: validated_cwd.clone(),
                budget,
                ast_analyzer: Arc::clone(&ast_analyzer),
                ast_caches: ast_caches.clone(),
                walk_cache: walk_cache.clone(),
            })),
        ));
    }

    for task in fused_tasks {
        if let Ok(sections) = task.await {
            for (idx, section) in sections {
                executed[idx] = Some(section);
            }
        }
    }

    for (idx, handle) in single_tasks {
        match handle.await {
            Ok(section) => executed[idx] = Some(section),
            Err(err) => {
                executed[idx] = Some(ExecutedQuerySection::err(
                    format!("## Query {} [unknown]", idx + 1),
                    &format!("query task panicked: {err}"),
                ));
            }
        }
    }

    let final_executed: Vec<ExecutedQuerySection> = executed
        .into_iter()
        .enumerate()
        .map(|(idx, opt)| {
            opt.unwrap_or_else(|| {
                ExecutedQuerySection::err(
                    format!("## Query {} [unknown]", idx + 1),
                    "query task panicked",
                )
            })
        })
        .collect();

    let (text, all_failed) =
        format_batch_search_output(&final_executed, max_chars, inline_max_bytes);
    if all_failed {
        ToolOutput::err(text)
    } else {
        ToolOutput::ok(text)
    }
}

fn resolve_search_max_chars(
    inline_max_bytes: usize,
    explicit: Option<usize>,
    raw_value: Option<&Value>,
) -> usize {
    let cap = inline_max_bytes.max(1);
    let (min_max_chars, default_max_chars) = agyrs_core::limits::compute_default_max_chars(
        cap,
        agyrs_core::limits::DEFAULT_SEARCH_MIN_MAX_CHARS,
    );
    match explicit {
        Some(v) => v.clamp(min_max_chars, cap),
        None => parse_clamped_usize(raw_value, min_max_chars, cap, default_max_chars),
    }
}

pub async fn run_batch_search_request(
    request: BatchSearchRequest,
    base_cwd: &Path,
    config: ToolRuntimeConfig,
    ast_analyzer: Arc<dyn AstAnalyzer>,
) -> ToolOutput {
    if request.queries.is_empty() {
        return ToolOutput::err(with_validation_example(
            "Error: 'queries' must be a non-empty array of search queries.",
            EXAMPLE_BATCH_SEARCH,
        ));
    }
    if request.queries.len() > MAX_QUERIES_PER_CALL {
        return ToolOutput::err(format!(
            "Error: 'queries' supports at most {MAX_QUERIES_PER_CALL} queries per call."
        ));
    }
    let max_chars = resolve_search_max_chars(config.inline_max_bytes, request.max_chars, None);
    let prepared: Vec<PreparedQuery> = request
        .queries
        .into_iter()
        .enumerate()
        .map(|(idx, query)| {
            let header = format_parsed_query_header(idx, &query);
            match validate_and_normalize_query(query) {
                Ok(valid) => PreparedQuery::Ready {
                    header,
                    query: valid,
                },
                Err(error) => PreparedQuery::Failed { header, error },
            }
        })
        .collect();
    run_prepared_queries(prepared, base_cwd, max_chars, config, ast_analyzer).await
}

pub async fn run_batch_search(
    args: Value,
    base_cwd: &Path,
    config: ToolRuntimeConfig,
    ast_analyzer: Arc<dyn AstAnalyzer>,
) -> ToolOutput {
    let Value::Object(args_obj) = args else {
        return ToolOutput::err(with_validation_example(
            "Error: 'queries' must be a non-empty array of search queries.",
            EXAMPLE_BATCH_SEARCH,
        ));
    };
    const TOP_LEVEL_KEYS: &[&str] = &["cwd", "queries", "maxChars"];
    let unknown = collect_unknown_key_errors(
        &args_obj,
        TOP_LEVEL_KEYS,
        HOST_TOP_LEVEL_EXTRA_KEYS,
        &[],
        "",
    );
    if !unknown.is_empty() {
        return ToolOutput::err(format_unknown_keys_error("batch_search", &unknown));
    }
    if let Err(msg) = parse_strict_optional_usize(args_obj.get("maxChars"), "maxChars") {
        return ToolOutput::err(msg);
    }
    let raw_queries = match parse_batch_queries(args_obj.get("queries")) {
        Ok(q) => q,
        Err(msg) => return ToolOutput::err(msg),
    };
    let max_chars =
        resolve_search_max_chars(config.inline_max_bytes, None, args_obj.get("maxChars"));
    let prepared: Vec<PreparedQuery> = raw_queries
        .into_iter()
        .enumerate()
        .map(|(idx, raw)| {
            let header = format_query_header(idx, &raw);
            match parse_single_query(&raw) {
                Ok(query) => PreparedQuery::Ready { header, query },
                Err(error) => PreparedQuery::Failed { header, error },
            }
        })
        .collect();
    run_prepared_queries(prepared, base_cwd, max_chars, config, ast_analyzer).await
}
