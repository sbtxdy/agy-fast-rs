//! Shared per-batch directory walk cache and fused single-pass multi-query text/regex scanner.

use super::decode::{DecodeSkip, decode_bytes_for_search};
use super::discover::{
    DIR_DISCOVERY_MAX_FILES, TargetFile, build_walk_options, map_walked_display_path,
};
use super::engine::{
    CONTENT_OMITTED_PROBE_MAX_FILES, CONTENT_OMITTED_PROBE_TIMEOUT_MS, FileScanOutcome,
    QueryAccumulator, RawReadResult, SCAN_BATCH_SIZE, ScanContext, TextSearchParams,
    read_file_bytes_bounded, run_text_or_regex_search, scan_decoded_content, with_pooled_searcher,
};
use super::glob_filter::{
    ParsedGlobFilter, build_glob_path_mismatch_hint, parse_glob_filter, resolve_unignored_dirs,
    should_skip_lockfile,
};
use super::matcher::{CompiledMatcher, FileTypeMatcher, compile_matcher};
use super::walk::{WalkOptions, WalkResult, walk_files};
use crate::ast::ast_filter::{AstBatchFilter, AstCaches, annotate_enclosing_postpass};
use crate::parse::types::{
    DIR_PER_FILE_CAP, DIR_SEARCH_MAX_FILE_BYTES, ExecutedQuerySection, GlobKind, OutputMode,
    QueryBudget, SearchQuery, SkipTracker, SortBy, abs_posix_display, relative_prefix,
    sort_by_mtime_desc,
};
use crate::render::format::format_text_or_regex_section;
use agyrs_core::AstAnalyzer;
use agyrs_core::encoding::RequestedEncoding;
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct SharedWalkKey {
    pub(crate) search_root: PathBuf,
    pub(crate) base_cwd: PathBuf,
    pub(crate) explicit_path: bool,
    pub(crate) include_ignored: bool,
    pub(crate) include_hidden: bool,
    pub(crate) max_depth: Option<usize>,
    pub(crate) kind: GlobKind,
}

#[derive(Clone, Default)]
pub(crate) struct BatchWalkCache {
    entries: Arc<Mutex<HashMap<SharedWalkKey, Arc<OnceLock<WalkResult>>>>>,
}

impl BatchWalkCache {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn get_or_walk(
        &self,
        key: SharedWalkKey,
        max_files: usize,
        budget: &QueryBudget,
    ) -> Arc<OnceLock<WalkResult>> {
        let cell = {
            let mut guard = self
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            Arc::clone(guard.entry(key.clone()).or_default())
        };
        let _ = cell.get_or_init(|| {
            let opts = WalkOptions {
                search_root: &key.search_root,
                base_cwd: &key.base_cwd,
                explicit_path: key.explicit_path,
                include_ignored: key.include_ignored,
                include_hidden: key.include_hidden,
                unignored_dirs: HashSet::new(),
                exclude_filters: Vec::new(),
                max_files: max_files.max(DIR_DISCOVERY_MAX_FILES),
                max_depth: key.max_depth,
                budget,
                kind: key.kind,
            };
            walk_files(&opts, |_, _| true)
        });
        cell
    }

    pub(crate) fn pre_register(&self, key: SharedWalkKey) {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.entry(key).or_default();
    }

    pub(crate) fn get_or_walk_if_registered(
        &self,
        key: &SharedWalkKey,
        max_files: usize,
        budget: &QueryBudget,
    ) -> Option<Arc<OnceLock<WalkResult>>> {
        let cell = {
            let guard = self
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.get(key).cloned()
        }?;
        let _ = cell.get_or_init(|| {
            let opts = WalkOptions {
                search_root: &key.search_root,
                base_cwd: &key.base_cwd,
                explicit_path: key.explicit_path,
                include_ignored: key.include_ignored,
                include_hidden: key.include_hidden,
                unignored_dirs: HashSet::new(),
                exclude_filters: Vec::new(),
                max_files: max_files.max(DIR_DISCOVERY_MAX_FILES),
                max_depth: key.max_depth,
                budget,
                kind: key.kind,
            };
            walk_files(&opts, |_, _| true)
        });
        Some(cell)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct FusedGroupKey {
    pub(crate) search_root: PathBuf,
    pub(crate) explicit_path: bool,
    pub(crate) include_ignored: bool,
    pub(crate) max_depth: Option<usize>,
    pub(crate) sort_by: SortBy,
    pub(crate) encoding: RequestedEncoding,
}

pub(crate) struct FusedQueryItem {
    pub(crate) slot_idx: usize,
    pub(crate) header: String,
    pub(crate) query: SearchQuery,
    pub(crate) target_meta: Metadata,
}

struct PreparedFusedQuery {
    slot_idx: usize,
    header: String,
    query: SearchQuery,
    target_meta: Metadata,
    compiled: CompiledMatcher,
    type_matcher: FileTypeMatcher,
    glob_filter: Option<ParsedGlobFilter>,
}

fn run_single_fallback(
    item: &PreparedFusedQuery,
    search_root: &Path,
    base_cwd: &Path,
    budget: &QueryBudget,
    ast_analyzer: &dyn AstAnalyzer,
    ast_caches: &AstCaches,
) -> ExecutedQuerySection {
    match run_text_or_regex_search(&TextSearchParams {
        query: &item.query,
        search_root,
        base_cwd,
        target_meta: &item.target_meta,
        budget,
        ast_analyzer,
        ast_caches,
    }) {
        Ok((mut res, mut ast_stats)) => {
            if !item.query.has_ast_filters() {
                ast_stats =
                    annotate_enclosing_postpass(&item.query, &mut res, ast_analyzer, ast_caches);
            }
            let suffix = ast_stats.format_header_suffix();
            let header = if suffix.is_empty() {
                item.header.clone()
            } else {
                format!("{}{suffix}", item.header)
            };
            format_text_or_regex_section(&item.query, header, res)
        }
        Err(msg) => ExecutedQuerySection::err(item.header.clone(), &msg),
    }
}

pub(crate) fn run_fused_text_group(
    group_key: FusedGroupKey,
    items: Vec<FusedQueryItem>,
    base_cwd: &Path,
    budget: &QueryBudget,
    ast_analyzer: &dyn AstAnalyzer,
    ast_caches: &AstCaches,
    walk_cache: &BatchWalkCache,
) -> Vec<(usize, ExecutedQuerySection)> {
    let mut results: Vec<(usize, ExecutedQuerySection)> = Vec::with_capacity(items.len());
    let mut active_items: Vec<PreparedFusedQuery> = Vec::with_capacity(items.len());
    let mut standalone_items: Vec<PreparedFusedQuery> = Vec::new();

    for item in items {
        let compiled = match compile_matcher(&item.query) {
            Ok(c) => c,
            Err(msg) => {
                results.push((item.slot_idx, ExecutedQuerySection::err(item.header, &msg)));
                continue;
            }
        };
        let type_matcher = match FileTypeMatcher::build(item.query.file_type.as_deref()) {
            Ok(m) => m,
            Err(msg) => {
                results.push((item.slot_idx, ExecutedQuerySection::err(item.header, &msg)));
                continue;
            }
        };
        let glob_filter = match parse_glob_filter(item.query.glob.as_deref(), false) {
            Ok(g) => g,
            Err(msg) => {
                results.push((item.slot_idx, ExecutedQuerySection::err(item.header, &msg)));
                continue;
            }
        };
        let unignored = resolve_unignored_dirs(item.query.include_ignored, &[glob_filter.as_ref()]);
        let targets_hidden = glob_filter.as_ref().is_some_and(|gf| gf.targets_hidden);
        let prepared = PreparedFusedQuery {
            slot_idx: item.slot_idx,
            header: item.header,
            query: item.query,
            target_meta: item.target_meta,
            compiled,
            type_matcher,
            glob_filter,
        };
        if !unignored.is_empty() || (targets_hidden && !group_key.include_ignored) {
            standalone_items.push(prepared);
        } else {
            active_items.push(prepared);
        }
    }

    if active_items.len() < 2 {
        standalone_items.extend(active_items);
        for item in &standalone_items {
            let section = run_single_fallback(
                item,
                &group_key.search_root,
                base_cwd,
                budget,
                ast_analyzer,
                ast_caches,
            );
            results.push((item.slot_idx, section));
        }
        return results;
    }

    let walk_key = SharedWalkKey {
        search_root: group_key.search_root.clone(),
        base_cwd: base_cwd.to_path_buf(),
        explicit_path: group_key.explicit_path,
        include_ignored: group_key.include_ignored,
        include_hidden: group_key.include_ignored,
        max_depth: group_key.max_depth,
        kind: GlobKind::File,
    };
    let shared_cell = walk_cache.get_or_walk(walk_key, DIR_DISCOVERY_MAX_FILES, budget);
    let walked = shared_cell.get().expect("walk cache initialized");

    if walked.truncated {
        let mut kept = Vec::with_capacity(active_items.len());
        for item in active_items {
            if item.query.file_type.is_some() || item.query.glob.is_some() {
                standalone_items.push(item);
            } else {
                kept.push(item);
            }
        }
        active_items = kept;
    }

    for item in &standalone_items {
        let section = run_single_fallback(
            item,
            &group_key.search_root,
            base_cwd,
            budget,
            ast_analyzer,
            ast_caches,
        );
        results.push((item.slot_idx, section));
    }

    if active_items.is_empty() {
        return results;
    }

    let rel_prefix = relative_prefix(base_cwd, &group_key.search_root);
    let display_prefix = rel_prefix.as_deref().filter(|s| !s.is_empty());
    let external_base = rel_prefix
        .is_none()
        .then(|| abs_posix_display(&group_key.search_root));

    let mut master_entries: Vec<(String, TargetFile)> = walked
        .files
        .iter()
        .map(|rel| {
            let (display_rel, abs) =
                map_walked_display_path(&group_key.search_root, rel_prefix.as_deref(), rel);
            (
                rel.clone(),
                TargetFile {
                    abs,
                    rel: display_rel,
                },
            )
        })
        .collect();

    if group_key.sort_by == SortBy::Mtime {
        sort_by_mtime_desc(
            &mut master_entries,
            |(_, t)| t.abs.clone(),
            |(_, t)| t.rel.as_str(),
        );
    } else {
        master_entries.sort_by(|a, b| a.1.rel.cmp(&b.1.rel));
    }

    let query_count = active_items.len();
    let mut per_query_totals = vec![0usize; query_count];
    let mut file_masks: Vec<u32> = Vec::with_capacity(master_entries.len());
    let mut target_files: Vec<TargetFile> = Vec::with_capacity(master_entries.len());

    for (raw_rel, target) in master_entries {
        let mut mask = 0u32;
        for (q_idx, item) in active_items.iter().enumerate() {
            if should_skip_lockfile(&item.query, &raw_rel) {
                continue;
            }
            if !item.type_matcher.matches(&raw_rel) {
                continue;
            }
            if let Some(ref gf) = item.glob_filter {
                let display_rel = display_prefix.map(|prefix| format!("{prefix}/{raw_rel}"));
                if !gf.matches_paths(&raw_rel, display_rel.as_deref(), false) {
                    continue;
                }
            }
            mask |= 1u32 << q_idx;
            per_query_totals[q_idx] += 1;
        }
        if mask != 0 {
            file_masks.push(mask);
            target_files.push(target);
        }
    }

    let ast_filters: Vec<Option<AstBatchFilter<'_>>> = active_items
        .iter()
        .map(|item| {
            item.query
                .has_ast_filters()
                .then(|| AstBatchFilter::new(&item.query, ast_analyzer, ast_caches))
        })
        .collect();

    let scan_ctxs: Vec<ScanContext<'_>> = active_items
        .iter()
        .enumerate()
        .map(|(q_idx, item)| {
            let has_ast_filters = item.query.has_ast_filters();
            let needs_count_enclosing =
                item.query.output_mode == OutputMode::Count && item.query.enclosing;
            let collect_lines = item.query.output_mode == OutputMode::Content
                || has_ast_filters
                || needs_count_enclosing;
            let post_per_file_cap = item.query.max_results.min(DIR_PER_FILE_CAP);
            let per_file_cap = if has_ast_filters || needs_count_enclosing {
                usize::MAX
            } else {
                post_per_file_cap
            };
            let raw_multiline_limit =
                if item.query.output_mode == OutputMode::Content && !has_ast_filters {
                    item.query.max_results
                } else {
                    usize::MAX
                };
            ScanContext {
                query: &item.query,
                compiled: &item.compiled,
                max_file_bytes: DIR_SEARCH_MAX_FILE_BYTES,
                per_file_cap,
                raw_multiline_limit,
                collect_lines,
                keep_summary_lines: needs_count_enclosing,
                probe_files_only: false,
                ast_analyzer,
                ast_caches,
                ast_filter: ast_filters[q_idx].as_ref(),
                budget,
            }
        })
        .collect();

    let probe_ctxs: Vec<ScanContext<'_>> = active_items
        .iter()
        .map(|item| ScanContext {
            query: &item.query,
            compiled: &item.compiled,
            max_file_bytes: DIR_SEARCH_MAX_FILE_BYTES,
            per_file_cap: 1,
            raw_multiline_limit: 1,
            collect_lines: false,
            keep_summary_lines: false,
            probe_files_only: true,
            ast_analyzer,
            ast_caches,
            ast_filter: None,
            budget,
        })
        .collect();

    let mut accumulators: Vec<QueryAccumulator<'_>> = active_items
        .iter()
        .enumerate()
        .map(|(q_idx, item)| {
            let mut skips = SkipTracker::new(item.query.encoding_label.as_deref());
            skips.merge_unreadable(walked.skipped_errors, &walked.skipped_samples);
            let post_per_file_cap = item.query.max_results.min(DIR_PER_FILE_CAP);
            let run_enclosing = ast_filters[q_idx]
                .as_ref()
                .is_some_and(AstBatchFilter::run_enclosing);
            let mut acc =
                QueryAccumulator::new(&item.query, false, post_per_file_cap, run_enclosing, skips);
            acc.next_unscanned_offset = per_query_totals[q_idx];
            acc
        })
        .collect();

    let mut active_mask: u32 = if query_count == 32 {
        u32::MAX
    } else {
        (1u32 << query_count) - 1
    };
    let mut probe_mask: u32 = 0;
    let mut filtered_seen = vec![0usize; query_count];
    let mut probe_remaining = vec![0usize; query_count];
    let mut probe_deadlines: Vec<Option<Instant>> = vec![None; query_count];
    let mut timed_out_in_chunk = vec![false; query_count];

    let indexed_files: Vec<(&TargetFile, u32)> = target_files
        .iter()
        .zip(file_masks.iter().copied())
        .collect();

    for chunk in indexed_files.chunks(SCAN_BATCH_SIZE) {
        if (active_mask | probe_mask) == 0 {
            break;
        }
        if budget.is_expired() {
            for (q_idx, acc) in accumulators.iter_mut().enumerate() {
                if (active_mask & (1u32 << q_idx)) != 0 {
                    acc.next_unscanned_offset = filtered_seen[q_idx];
                    acc.scan_timed_out = true;
                    acc.truncated = true;
                } else if (probe_mask & (1u32 << q_idx)) != 0 {
                    acc.probe_incomplete = true;
                }
            }
            break;
        }

        let cur_active = active_mask;
        let cur_probe = probe_mask;
        let cur_deadlines = &probe_deadlines;

        let chunk_outcomes: Vec<Vec<(usize, bool, FileScanOutcome)>> = chunk
            .par_iter()
            .map(|(target, file_mask)| {
                let want_active = file_mask & cur_active;
                let want_probe = file_mask & cur_probe;
                if (want_active | want_probe) == 0 {
                    return Vec::new();
                }

                let mut out = Vec::with_capacity((want_active | want_probe).count_ones() as usize);
                if budget.is_expired() {
                    let mut m = want_active;
                    while m != 0 {
                        let q = m.trailing_zeros() as usize;
                        m &= m - 1;
                        out.push((q, false, FileScanOutcome::TimedOut));
                    }
                    let mut pm = want_probe;
                    while pm != 0 {
                        let q = pm.trailing_zeros() as usize;
                        pm &= pm - 1;
                        out.push((q, true, FileScanOutcome::TimedOut));
                    }
                    return out;
                }

                let raw_bytes = match read_file_bytes_bounded(
                    &target.abs,
                    &target.rel,
                    DIR_SEARCH_MAX_FILE_BYTES,
                ) {
                    RawReadResult::Bytes(b) => b,
                    RawReadResult::NoMatch => return out,
                    RawReadResult::Oversized(rel) => {
                        let mut m = want_active;
                        while m != 0 {
                            let q = m.trailing_zeros() as usize;
                            m &= m - 1;
                            out.push((q, false, FileScanOutcome::Oversized(rel.clone())));
                        }
                        let mut pm = want_probe;
                        while pm != 0 {
                            let q = pm.trailing_zeros() as usize;
                            pm &= pm - 1;
                            out.push((q, true, FileScanOutcome::Oversized(rel.clone())));
                        }
                        return out;
                    }
                    RawReadResult::Unreadable(s) => {
                        let mut m = want_active;
                        while m != 0 {
                            let q = m.trailing_zeros() as usize;
                            m &= m - 1;
                            out.push((q, false, FileScanOutcome::Unreadable(s.clone())));
                        }
                        let mut pm = want_probe;
                        while pm != 0 {
                            let q = pm.trailing_zeros() as usize;
                            pm &= pm - 1;
                            out.push((q, true, FileScanOutcome::Unreadable(s.clone())));
                        }
                        return out;
                    }
                };

                let content =
                    match decode_bytes_for_search(&raw_bytes, &target.rel, group_key.encoding) {
                        Ok(Some(text)) => text,
                        Ok(None) => return out,
                        Err(DecodeSkip::Encoding(s)) => {
                            let mut m = want_active;
                            while m != 0 {
                                let q = m.trailing_zeros() as usize;
                                m &= m - 1;
                                out.push((q, false, FileScanOutcome::EncodingSkip(s.clone())));
                            }
                            let mut pm = want_probe;
                            while pm != 0 {
                                let q = pm.trailing_zeros() as usize;
                                pm &= pm - 1;
                                out.push((q, true, FileScanOutcome::EncodingSkip(s.clone())));
                            }
                            return out;
                        }
                        Err(DecodeSkip::Unreadable(s)) => {
                            let mut m = want_active;
                            while m != 0 {
                                let q = m.trailing_zeros() as usize;
                                m &= m - 1;
                                out.push((q, false, FileScanOutcome::Unreadable(s.clone())));
                            }
                            let mut pm = want_probe;
                            while pm != 0 {
                                let q = pm.trailing_zeros() as usize;
                                pm &= pm - 1;
                                out.push((q, true, FileScanOutcome::Unreadable(s.clone())));
                            }
                            return out;
                        }
                    };

                if content.is_empty() {
                    return out;
                }

                let mut m = want_active;
                while m != 0 {
                    let q = m.trailing_zeros() as usize;
                    m &= m - 1;
                    let ctx = &scan_ctxs[q];
                    let outcome = with_pooled_searcher(
                        ctx.query.context_lines,
                        ctx.query.output_mode,
                        |searcher| scan_decoded_content(target, &content, ctx, searcher),
                    );
                    if !matches!(outcome, FileScanOutcome::NoMatch) {
                        out.push((q, false, outcome));
                    }
                }

                let mut pm = want_probe;
                while pm != 0 {
                    let q = pm.trailing_zeros() as usize;
                    pm &= pm - 1;
                    if cur_deadlines[q].is_some_and(|dl| Instant::now() >= dl) {
                        out.push((q, true, FileScanOutcome::TimedOut));
                        continue;
                    }
                    let ctx = &probe_ctxs[q];
                    let outcome =
                        with_pooled_searcher(0, OutputMode::FilesWithMatches, |searcher| {
                            scan_decoded_content(target, &content, ctx, searcher)
                        });
                    if !matches!(outcome, FileScanOutcome::NoMatch) {
                        out.push((q, true, outcome));
                    }
                }
                out
            })
            .collect();

        timed_out_in_chunk.fill(false);

        for ((_, file_mask), file_outcomes) in chunk.iter().zip(chunk_outcomes) {
            let mut active_m = file_mask & cur_active;
            while active_m != 0 {
                let q = active_m.trailing_zeros() as usize;
                active_m &= active_m - 1;
                filtered_seen[q] += 1;
            }
            let mut probe_allowed = 0u32;
            let mut probe_m = file_mask & cur_probe;
            while probe_m != 0 {
                let q = probe_m.trailing_zeros() as usize;
                probe_m &= probe_m - 1;
                let bit = 1u32 << q;
                if (probe_mask & bit) != 0 {
                    if probe_remaining[q] == 0 {
                        accumulators[q].probe_incomplete = true;
                        probe_mask &= !bit;
                    } else {
                        probe_remaining[q] -= 1;
                        probe_allowed |= bit;
                    }
                }
            }

            for (q, is_probe, outcome) in file_outcomes {
                if is_probe {
                    let bit = 1u32 << q;
                    if (probe_allowed & bit) != 0 {
                        if matches!(outcome, FileScanOutcome::TimedOut) {
                            accumulators[q].probe_incomplete = true;
                            probe_mask &= !bit;
                        } else {
                            accumulators[q].fold_probe_outcome(outcome);
                        }
                    }
                } else if !timed_out_in_chunk[q]
                    && accumulators[q].fold_outcome(outcome, filtered_seen[q])
                {
                    timed_out_in_chunk[q] = true;
                }
            }
        }

        for q in 0..query_count {
            let bit = 1u32 << q;
            if (active_mask & bit) != 0 && accumulators[q].truncated {
                active_mask &= !bit;
                accumulators[q].next_unscanned_offset = filtered_seen[q];
                let remaining_for_q = per_query_totals[q].saturating_sub(filtered_seen[q]);
                if !accumulators[q].summary_like
                    && !accumulators[q].scan_timed_out
                    && remaining_for_q > 0
                {
                    if accumulators[q].has_ast_filters {
                        accumulators[q].probe_incomplete = true;
                    } else {
                        probe_mask |= bit;
                        probe_remaining[q] = CONTENT_OMITTED_PROBE_MAX_FILES;
                        probe_deadlines[q] = Some(
                            (Instant::now()
                                + Duration::from_millis(CONTENT_OMITTED_PROBE_TIMEOUT_MS))
                            .min(budget.deadline),
                        );
                    }
                }
            } else if (probe_mask & bit) != 0 {
                let expired = probe_deadlines[q].is_some_and(|dl| Instant::now() >= dl);
                if expired {
                    accumulators[q].probe_incomplete = true;
                    probe_mask &= !bit;
                } else if probe_remaining[q] == 0 {
                    let remaining_for_q = per_query_totals[q].saturating_sub(
                        accumulators[q].next_unscanned_offset + CONTENT_OMITTED_PROBE_MAX_FILES,
                    );
                    if remaining_for_q > 0 {
                        accumulators[q].probe_incomplete = true;
                    }
                    probe_mask &= !bit;
                }
            }
        }
    }

    drop(scan_ctxs);
    drop(probe_ctxs);
    drop(ast_filters);

    for (q_idx, (item, acc)) in active_items.iter().zip(accumulators).enumerate() {
        let empty_hint = if per_query_totals[q_idx] == 0
            && !walked.truncated
            && !walked.timed_out
            && !walked.dirs_truncated
        {
            build_glob_path_mismatch_hint(
                base_cwd,
                &group_key.search_root,
                rel_prefix.as_deref(),
                item.query.glob.as_deref(),
                item.glob_filter.as_ref(),
            )
        } else {
            None
        };
        let (mut res, mut ast_stats) = acc.finish(
            per_query_totals[q_idx],
            walked.truncated,
            walked.timed_out || walked.dirs_truncated,
            external_base.clone(),
            empty_hint,
        );
        if !item.query.has_ast_filters() {
            ast_stats =
                annotate_enclosing_postpass(&item.query, &mut res, ast_analyzer, ast_caches);
        }
        let suffix = ast_stats.format_header_suffix();
        let section_header = if suffix.is_empty() {
            item.header.clone()
        } else {
            format!("{}{suffix}", item.header)
        };
        results.push((
            item.slot_idx,
            format_text_or_regex_section(&item.query, section_header, res),
        ));
    }

    results
}

pub(crate) fn filter_shared_walk_for_glob(
    walked: &WalkResult,
    scan_limit: usize,
    matches_entry: impl Fn(&str, bool) -> bool,
) -> WalkResult {
    let mut files = Vec::new();
    let mut truncated = walked.truncated;
    for rel in &walked.files {
        let is_dir = rel.ends_with('/');
        let check = rel.trim_end_matches('/');
        if !matches_entry(check, is_dir) {
            continue;
        }
        if files.len() >= scan_limit {
            truncated = true;
            break;
        }
        files.push(rel.clone());
    }
    WalkResult {
        files,
        truncated,
        timed_out: walked.timed_out,
        dirs_truncated: walked.dirs_truncated,
        skipped_errors: walked.skipped_errors,
        skipped_samples: walked.skipped_samples.clone(),
    }
}

pub(crate) fn shared_walk_key_for_glob(
    query: &SearchQuery,
    search_root: &Path,
    base_cwd: &Path,
    filters: &[Option<&ParsedGlobFilter>],
) -> Option<SharedWalkKey> {
    let dummy_budget = QueryBudget::from_timeout_secs(1);
    let opts = build_walk_options(
        query,
        search_root,
        base_cwd,
        filters,
        DIR_DISCOVERY_MAX_FILES,
        query.kind,
        &dummy_budget,
    );
    if !opts.unignored_dirs.is_empty() {
        return None;
    }
    Some(SharedWalkKey {
        search_root: search_root.to_path_buf(),
        base_cwd: base_cwd.to_path_buf(),
        explicit_path: opts.explicit_path,
        include_ignored: opts.include_ignored,
        include_hidden: opts.include_hidden,
        max_depth: opts.max_depth,
        kind: opts.kind,
    })
}
