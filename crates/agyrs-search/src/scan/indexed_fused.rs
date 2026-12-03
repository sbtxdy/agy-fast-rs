//! Single-pass fused in-memory scanner for multiple hot `TrigramQueryResult::All` queries
//! targeting the same workspace directory (e.g., short `<3B` patterns or broad regexes).

use super::discover::{TargetFile, map_walked_display_path, matches_text_file};
use super::engine::{
    CONTENT_OMITTED_PROBE_MAX_FILES, CONTENT_OMITTED_PROBE_TIMEOUT_MS, FileScanOutcome,
    QueryAccumulator, SCAN_BATCH_SIZE, ScanContext, finalize_text_or_regex_section,
    scan_decoded_content_with_seed, with_pooled_searcher,
};
use super::glob_filter::{ParsedGlobFilter, build_glob_path_mismatch_hint};
use super::indexed::{is_indexed_subdir_tracked, strip_sub_prefix, within_max_depth};
use super::matcher::{CompiledMatcher, FileTypeMatcher};
use crate::ast::ast_filter::{AstCaches, AstPostprocessStats};
use crate::parse::types::{
    DIR_PER_FILE_CAP, DIR_SEARCH_MAX_FILE_BYTES, EnclosingRole, ExecutedQuerySection, OutputMode,
    QueryBudget, SearchQuery, SkipTracker, TextSearchResult, abs_posix_display, relative_prefix,
};
use agyrs_core::AstAnalyzer;
use agyrs_core::encoding::RequestedEncoding;
use agyrs_core::workspace::{FileFingerprint, IndexedDecodeKind, RepoHandle};
use grep_matcher::Matcher;
use rayon::prelude::*;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(crate) struct PreparedFusedIndexedQuery {
    pub(crate) slot_idx: usize,
    pub(crate) header: String,
    pub(crate) query: SearchQuery,
    pub(crate) compiled: CompiledMatcher,
    pub(crate) type_matcher: FileTypeMatcher,
    pub(crate) glob_filter: Option<ParsedGlobFilter>,
}

struct FusedIndexedFile {
    mask: u32,
    decode_kind: IndexedDecodeKind,
    fingerprint: FileFingerprint,
    text: Option<Arc<str>>,
    rel_sub: String,
}

#[inline]
fn for_each_bit(mut mask: u32, mut f: impl FnMut(usize)) {
    while mask != 0 {
        let q = mask.trailing_zeros() as usize;
        mask &= mask - 1;
        f(q);
    }
}

pub(crate) struct FusedIndexedAllParams<'a> {
    pub(crate) repo: &'a RepoHandle,
    pub(crate) sub_prefix: &'a str,
    pub(crate) search_root: &'a Path,
    pub(crate) base_cwd: &'a Path,
    pub(crate) encoding: RequestedEncoding,
    pub(crate) budget: &'a QueryBudget,
    pub(crate) ast_analyzer: &'a dyn AstAnalyzer,
    pub(crate) ast_caches: &'a AstCaches,
}

/// Runs `>= 2` `TrigramQueryResult::All` indexed queries over the same `(repo, search_root, encoding)`
/// in a single cache-friendly pass over `state.lex_order_indices` with zero sorting and deferred
/// `TargetFile` allocation.
pub(crate) fn run_fused_indexed_all_group(
    params: &FusedIndexedAllParams<'_>,
    items: Vec<PreparedFusedIndexedQuery>,
) -> Option<Vec<(usize, ExecutedQuerySection)>> {
    let FusedIndexedAllParams {
        repo,
        sub_prefix,
        search_root,
        base_cwd,
        encoding,
        budget,
        ast_analyzer,
        ast_caches,
    } = *params;
    debug_assert!(items.len() >= 2 && items.len() <= 32);

    let state = repo.read_state();
    if !state.initialized
        || state.has_symlinks
        || state.catalog_truncated
        || !state.content_loaded
        || state.content_partial
        || !is_indexed_subdir_tracked(&state, sub_prefix)
    {
        return None;
    }

    let rel_prefix = relative_prefix(base_cwd, search_root);
    let external_base = rel_prefix.is_none().then(|| abs_posix_display(search_root));
    let rel_prefix_non_empty = rel_prefix.as_deref().filter(|p| !p.is_empty());

    let query_count = items.len();
    let mut per_query_totals = vec![0usize; query_count];
    let mut any_file_under_root = false;
    let mut files: Vec<FusedIndexedFile> = Vec::with_capacity(state.files.len());

    // Iterate `state.lex_order_indices` directly so files are already in exact `rel.cmp` order
    // (zero sorting, zero duplicate PathBuf/String allocation across the Q queries).
    for &idx in &state.lex_order_indices {
        let f = &state.files[idx];
        let Some(rel_sub) = strip_sub_prefix(&f.rel_posix, sub_prefix) else {
            continue;
        };
        any_file_under_root = true;

        let mut mask = 0u32;
        for (q_idx, item) in items.iter().enumerate() {
            if within_max_depth(rel_sub, item.query.max_depth)
                && matches_text_file(
                    &item.query,
                    &item.type_matcher,
                    item.glob_filter.as_ref(),
                    rel_prefix_non_empty,
                    rel_sub,
                    false,
                )
            {
                mask |= 1u32 << q_idx;
                per_query_totals[q_idx] += 1;
            }
        }
        if mask != 0 {
            files.push(FusedIndexedFile {
                mask,
                decode_kind: f.decode_kind,
                fingerprint: f.fingerprint,
                text: f.text.clone(),
                rel_sub: rel_sub.to_string(),
            });
        }
    }
    drop(state);

    let mut scan_ctxs: Vec<ScanContext<'_>> = Vec::with_capacity(query_count);
    let mut accs: Vec<QueryAccumulator<'_>> = Vec::with_capacity(query_count);
    for (q_idx, item) in items.iter().enumerate() {
        let summary_like = item.query.output_mode.is_summary_like();
        let needs_count_enclosing =
            item.query.output_mode == OutputMode::Count && item.query.enclosing;
        let collect_lines = !summary_like || needs_count_enclosing;
        let post_per_file_cap = if summary_like {
            usize::MAX
        } else {
            DIR_PER_FILE_CAP
        };
        let run_enclosing = item.query.enclosing || item.query.enclosing_role != EnclosingRole::All;
        scan_ctxs.push(ScanContext {
            query: &item.query,
            compiled: &item.compiled,
            max_file_bytes: DIR_SEARCH_MAX_FILE_BYTES,
            per_file_cap: post_per_file_cap,
            raw_multiline_limit: if summary_like {
                usize::MAX
            } else {
                item.query.max_results.saturating_add(1)
            },
            collect_lines,
            keep_summary_lines: needs_count_enclosing,
            probe_files_only: false,
            ast_analyzer,
            ast_caches,
            ast_filter: None,
            budget,
        });
        let mut acc = QueryAccumulator::new(
            &item.query,
            false,
            post_per_file_cap,
            run_enclosing,
            SkipTracker::new(item.query.encoding_label.as_deref()),
        );
        acc.next_unscanned_offset = per_query_totals[q_idx];
        accs.push(acc);
    }

    let mut active_mask: u32 = 0;
    for (q_idx, &total) in per_query_totals.iter().enumerate() {
        if total > 0 {
            active_mask |= 1u32 << q_idx;
        }
    }
    let mut probe_mask: u32 = 0;
    let mut probe_remaining = vec![0usize; query_count];
    let mut probe_deadlines = vec![budget.deadline; query_count];
    let mut probe_budgets = vec![*budget; query_count];
    let mut seen_per_query = vec![0usize; query_count];

    let search_root_owned: PathBuf = search_root.to_path_buf();
    let rel_prefix_ref = rel_prefix.as_deref();

    for chunk in files.chunks(SCAN_BATCH_SIZE) {
        if active_mask == 0 && probe_mask == 0 {
            break;
        }
        if budget.is_expired() {
            for_each_bit(active_mask, |q_idx| {
                accs[q_idx].next_unscanned_offset = seen_per_query[q_idx];
                accs[q_idx].scan_timed_out = true;
                accs[q_idx].truncated = true;
            });
            break;
        }

        let now = Instant::now();
        let mut expired_probes = 0u32;
        for_each_bit(probe_mask, |q_idx| {
            if now >= probe_deadlines[q_idx] || probe_remaining[q_idx] == 0 {
                if probe_remaining[q_idx] > 0 {
                    accs[q_idx].probe_incomplete = true;
                }
                expired_probes |= 1u32 << q_idx;
            }
        });
        probe_mask &= !expired_probes;
        if active_mask == 0 && probe_mask == 0 {
            break;
        }

        for_each_bit(probe_mask, |q_idx| {
            probe_budgets[q_idx].deadline = probe_deadlines[q_idx];
        });
        let probe_ctx_refs: Vec<Option<ScanContext<'_>>> = (0..query_count)
            .map(|q_idx| {
                if (probe_mask & (1u32 << q_idx)) != 0 {
                    Some(scan_ctxs[q_idx].for_probe(&probe_budgets[q_idx]))
                } else {
                    None
                }
            })
            .collect();

        let cur_active = active_mask;
        let cur_probe = probe_mask;
        let strict_utf8 = encoding == RequestedEncoding::Utf8;

        let scan_file = |f: &FusedIndexedFile| -> Vec<(usize, bool, FileScanOutcome)> {
            let a_mask = f.mask & cur_active;
            let p_mask = f.mask & cur_probe;
            if a_mask == 0 && p_mask == 0 {
                return Vec::new();
            }
            if Instant::now() >= budget.deadline {
                let mut out = Vec::new();
                for_each_bit(a_mask, |q| out.push((q, false, FileScanOutcome::TimedOut)));
                return out;
            }
            let make_display =
                || map_walked_display_path(&search_root_owned, rel_prefix_ref, &f.rel_sub).0;
            match f.decode_kind {
                IndexedDecodeKind::TooLarge => {
                    let disp = make_display();
                    let mut out = Vec::new();
                    for_each_bit(a_mask, |q| {
                        out.push((q, false, FileScanOutcome::Oversized(disp.clone())));
                    });
                    for_each_bit(p_mask, |q| {
                        out.push((q, true, FileScanOutcome::Oversized(disp.clone())));
                    });
                    return out;
                }
                _ if f.fingerprint.len > DIR_SEARCH_MAX_FILE_BYTES as u64 => {
                    let disp = make_display();
                    let mut out = Vec::new();
                    for_each_bit(a_mask, |q| {
                        out.push((q, false, FileScanOutcome::Oversized(disp.clone())));
                    });
                    for_each_bit(p_mask, |q| {
                        out.push((q, true, FileScanOutcome::Oversized(disp.clone())));
                    });
                    return out;
                }
                IndexedDecodeKind::Binary => return Vec::new(),
                IndexedDecodeKind::Unreadable | IndexedDecodeKind::Unloaded => {
                    let disp = make_display();
                    let mut out = Vec::new();
                    for_each_bit(a_mask, |q| {
                        out.push((q, false, FileScanOutcome::Unreadable(disp.clone())));
                    });
                    for_each_bit(p_mask, |q| {
                        out.push((q, true, FileScanOutcome::Unreadable(disp.clone())));
                    });
                    return out;
                }
                IndexedDecodeKind::NonUtf8Auto if strict_utf8 => {
                    let disp = make_display();
                    let mut out = Vec::new();
                    for_each_bit(a_mask, |q| {
                        out.push((q, false, FileScanOutcome::EncodingSkip(disp.clone())));
                    });
                    for_each_bit(p_mask, |q| {
                        out.push((q, true, FileScanOutcome::EncodingSkip(disp.clone())));
                    });
                    return out;
                }
                IndexedDecodeKind::Utf8
                | IndexedDecodeKind::Utf16Bom
                | IndexedDecodeKind::NonUtf8Auto => {}
            }

            let Some(ref text) = f.text else {
                return Vec::new();
            };

            let mut target_opt: Option<TargetFile> = None;
            let mut out: Vec<(usize, bool, FileScanOutcome)> = Vec::new();

            for_each_bit(a_mask, |q_idx| {
                let s_ctx = &scan_ctxs[q_idx];
                // Fast pre-check before allocating `TargetFile` (95%+ of files don't match!).
                if let super::matcher::CompiledMatcher::SingleLine { matcher, .. } = s_ctx.compiled
                    && let Ok(false) = matcher.is_match(text.as_bytes())
                {
                    return;
                }
                let target = target_opt.get_or_insert_with(|| {
                    let (rel, abs) =
                        map_walked_display_path(&search_root_owned, rel_prefix_ref, &f.rel_sub);
                    TargetFile { rel, abs }
                });
                let outcome = with_pooled_searcher(
                    s_ctx.query.context_lines,
                    s_ctx.query.output_mode,
                    |searcher| {
                        scan_decoded_content_with_seed(
                            target,
                            text,
                            Some((f.fingerprint, text)),
                            s_ctx,
                            searcher,
                        )
                    },
                );
                if !matches!(outcome, FileScanOutcome::NoMatch) {
                    out.push((q_idx, false, outcome));
                }
            });

            for_each_bit(p_mask, |q_idx| {
                let Some(ref p_ctx) = probe_ctx_refs[q_idx] else {
                    return;
                };
                if let super::matcher::CompiledMatcher::SingleLine { matcher, .. } = p_ctx.compiled
                    && let Ok(false) = matcher.is_match(text.as_bytes())
                {
                    return;
                }
                let target = target_opt.get_or_insert_with(|| {
                    let (rel, abs) =
                        map_walked_display_path(&search_root_owned, rel_prefix_ref, &f.rel_sub);
                    TargetFile { rel, abs }
                });
                let outcome = with_pooled_searcher(0, OutputMode::FilesWithMatches, |searcher| {
                    scan_decoded_content_with_seed(target, text, None, p_ctx, searcher)
                });
                if !matches!(outcome, FileScanOutcome::NoMatch) {
                    out.push((q_idx, true, outcome));
                }
            });

            out
        };

        let chunk_results: Vec<Vec<(usize, bool, FileScanOutcome)>> = if chunk.len() >= 16 {
            chunk.par_iter().map(scan_file).collect()
        } else {
            chunk.iter().map(scan_file).collect()
        };

        for (file_item, outcomes) in chunk.iter().zip(chunk_results) {
            for_each_bit(file_item.mask, |q_idx| {
                seen_per_query[q_idx] += 1;
            });
            for (q_idx, is_probe, outcome) in outcomes {
                if is_probe {
                    if (probe_mask & (1u32 << q_idx)) != 0 {
                        if probe_remaining[q_idx] == 0 {
                            accs[q_idx].probe_incomplete = true;
                            probe_mask &= !(1u32 << q_idx);
                        } else {
                            accs[q_idx].fold_probe_outcome(outcome);
                            probe_remaining[q_idx] -= 1;
                            if probe_remaining[q_idx] == 0 {
                                probe_mask &= !(1u32 << q_idx);
                            }
                        }
                    }
                } else if (active_mask & (1u32 << q_idx)) != 0 {
                    let broke_timeout = accs[q_idx].fold_outcome(outcome, seen_per_query[q_idx]);
                    if broke_timeout || accs[q_idx].truncated {
                        active_mask &= !(1u32 << q_idx);
                        if !accs[q_idx].summary_like
                            && accs[q_idx].truncated
                            && !accs[q_idx].scan_timed_out
                        {
                            let remaining =
                                per_query_totals[q_idx].saturating_sub(seen_per_query[q_idx]);
                            if remaining > 0 {
                                let limit = remaining.min(CONTENT_OMITTED_PROBE_MAX_FILES);
                                if limit < remaining {
                                    accs[q_idx].probe_incomplete = true;
                                }
                                probe_remaining[q_idx] = limit;
                                probe_deadlines[q_idx] = budget.deadline.min(
                                    Instant::now()
                                        + Duration::from_millis(CONTENT_OMITTED_PROBE_TIMEOUT_MS),
                                );
                                probe_mask |= 1u32 << q_idx;
                            }
                        }
                    }
                }
            }
            // Count probed files that did not emit a match outcome against `probe_remaining`.
            let probe_files = file_item.mask & cur_probe & probe_mask;
            for_each_bit(probe_files, |q_idx| {
                if probe_remaining[q_idx] > 0 {
                    probe_remaining[q_idx] -= 1;
                    if probe_remaining[q_idx] == 0 {
                        probe_mask &= !(1u32 << q_idx);
                    }
                }
            });
        }
    }

    let mut out_sections = Vec::with_capacity(query_count);
    for (q_idx, (item, acc)) in items.iter().zip(accs).enumerate() {
        let total = per_query_totals[q_idx];
        let (res, ast_stats) = if total == 0 {
            let empty_hint = if item.query.glob.is_some() && any_file_under_root {
                build_glob_path_mismatch_hint(
                    base_cwd,
                    search_root,
                    rel_prefix_non_empty,
                    item.query.glob.as_deref(),
                    item.glob_filter.as_ref(),
                )
            } else {
                None
            };
            (
                TextSearchResult {
                    external_base: external_base.clone(),
                    empty_hint,
                    ..TextSearchResult::default()
                },
                AstPostprocessStats::default(),
            )
        } else {
            acc.finish(total, false, false, external_base.clone(), None)
        };
        let section = finalize_text_or_regex_section(
            &item.query,
            item.header.clone(),
            res,
            ast_stats,
            ast_analyzer,
            ast_caches,
        );
        out_sections.push((item.slot_idx, section));
    }

    Some(out_sections)
}
