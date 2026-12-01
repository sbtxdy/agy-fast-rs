//! Top-level symbol sampling, exported-first selection, and omission footers for `quick_outline`.

use super::budget_pack::FormattedOutlineItem;
use super::filter::FlatSymbol;
use std::collections::{BTreeMap, HashSet};

pub(super) struct TopPackContext<'a> {
    pub symbols: &'a [FlatSymbol],
    pub items: &'a [FormattedOutlineItem],
    pub top_indices: &'a [usize],
    pub nested_total_count: usize,
    pub header_chars: usize,
    pub header_bytes: usize,
    pub char_budget: usize,
    pub byte_budget: usize,
}

fn format_nested_omission_footer(omitted_nested: usize, compact: bool) -> String {
    if compact {
        format!("\n... (+{omitted_nested} nested)")
    } else {
        format!("\n... (+{omitted_nested} nested symbols omitted)")
    }
}

pub(super) fn fits_budget(s: &str, avail_chars: usize, avail_bytes: usize) -> bool {
    s.chars().count() <= avail_chars && s.len() <= avail_bytes
}

pub(super) fn pick_top_level_omission_footer(
    omitted_top: usize,
    min_start: usize,
    max_end: usize,
    nested_total_count: usize,
    avail_chars: usize,
    avail_bytes: usize,
) -> Option<String> {
    let nested_tag = if nested_total_count > 0 {
        ", plus nested"
    } else {
        ""
    };
    let full = format!(
        "\n... (+{omitted_top} more top-level symbols in L{min_start}-L{max_end} omitted{nested_tag}; use batch_search or read_file)"
    );
    let compact = if nested_total_count > 0 {
        format!(
            "\n... (+{omitted_top} more + {nested_total_count} nested, L{min_start}-L{max_end})"
        )
    } else {
        format!("\n... (+{omitted_top} more in L{min_start}-L{max_end})")
    };
    [full, compact, "\n...".to_string()]
        .into_iter()
        .find(|cand| fits_budget(cand, avail_chars, avail_bytes))
}

fn pick_exported_priority_footer(
    omitted_top: usize,
    min_start: usize,
    max_end: usize,
    nested_total_count: usize,
    only_private_omitted: bool,
    avail_chars: usize,
    avail_bytes: usize,
) -> Option<String> {
    let nested_tag = if nested_total_count > 0 {
        ", plus nested"
    } else {
        ""
    };
    let full = if only_private_omitted {
        format!(
            "\n... (+{omitted_top} non-exported top-level symbols omitted across L{min_start}-L{max_end}{nested_tag}; pass 'filter' to narrow)"
        )
    } else {
        format!(
            "\n... (+{omitted_top} top-level symbols omitted across L{min_start}-L{max_end}{nested_tag}; exported prioritized; pass 'filter' to narrow)"
        )
    };
    let compact = if only_private_omitted {
        format!("\n... (+{omitted_top} private omitted, L{min_start}-L{max_end})")
    } else {
        format!("\n... (+{omitted_top} omitted, exported prioritized, L{min_start}-L{max_end})")
    };
    [full, compact, format!("\n... (+{omitted_top} omitted)")]
        .into_iter()
        .find(|cand| fits_budget(cand, avail_chars, avail_bytes))
}

pub(super) fn try_pack_all_top_and_backfill_nested(
    ctx: &TopPackContext<'_>,
    header: &str,
    top_depth: usize,
    by_depth: &BTreeMap<usize, Vec<usize>>,
    top_chars: usize,
    top_bytes: usize,
) -> Option<String> {
    let full_footer = format_nested_omission_footer(ctx.nested_total_count, false);
    let compact_footer = format_nested_omission_footer(ctx.nested_total_count, true);
    let fits_full = top_chars + full_footer.len() <= ctx.char_budget
        && top_bytes + full_footer.len() <= ctx.byte_budget;
    let fits_compact = !fits_full
        && top_chars + compact_footer.len() <= ctx.char_budget
        && top_bytes + compact_footer.len() <= ctx.byte_budget;
    if !fits_full && !fits_compact {
        return None;
    }

    let use_compact = !fits_full;
    let mut selected: HashSet<usize> = ctx.top_indices.iter().copied().collect();
    let mut used_chars = top_chars;
    let mut used_bytes = top_bytes;
    let mut omitted_nested = ctx.nested_total_count;
    let mut stopped = false;

    for (&depth, indices) in by_depth {
        if depth == top_depth || stopped {
            continue;
        }
        for &idx in indices {
            let item = &ctx.items[idx];
            let next_omitted = omitted_nested.saturating_sub(1);
            let next_footer_len = if next_omitted > 0 {
                format_nested_omission_footer(next_omitted, use_compact).len()
            } else {
                0
            };
            if used_chars + item.chars + next_footer_len <= ctx.char_budget
                && used_bytes + item.bytes + next_footer_len <= ctx.byte_budget
            {
                selected.insert(idx);
                used_chars += item.chars;
                used_bytes += item.bytes;
                omitted_nested = next_omitted;
            } else {
                stopped = true;
                break;
            }
        }
    }

    let mut ordered: Vec<usize> = selected.into_iter().collect();
    ordered.sort_unstable();
    let footer = if omitted_nested > 0 {
        format_nested_omission_footer(omitted_nested, use_compact)
    } else {
        String::new()
    };
    let body = ordered
        .iter()
        .map(|&idx| ctx.items[idx].line.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    Some(format!("{header}\n{body}{footer}"))
}

pub(super) fn build_top_suffix_line_bounds(
    symbols: &[FlatSymbol],
    top_indices: &[usize],
) -> (Vec<usize>, Vec<usize>) {
    let m = top_indices.len();
    let mut suffix_min_start = vec![0usize; m];
    let mut suffix_max_end = vec![0usize; m];
    for k in (0..m).rev() {
        let sym = &symbols[top_indices[k]];
        if k + 1 == m {
            suffix_min_start[k] = sym.start_line;
            suffix_max_end[k] = sym.end_line;
        } else {
            suffix_min_start[k] = sym.start_line.min(suffix_min_start[k + 1]);
            suffix_max_end[k] = sym.end_line.max(suffix_max_end[k + 1]);
        }
    }
    (suffix_min_start, suffix_max_end)
}

pub(super) fn try_pack_exported_priority_sample(
    ctx: &TopPackContext<'_>,
) -> Option<(Vec<usize>, String)> {
    const MIN_OMIT_FOOTER_LEN: usize = 28;
    let exported_top: Vec<usize> = ctx
        .top_indices
        .iter()
        .copied()
        .filter(|&idx| ctx.symbols[idx].is_public_api())
        .collect();
    if exported_top.is_empty() || exported_top.len() == ctx.top_indices.len() {
        return None;
    }
    let private_top: Vec<usize> = ctx
        .top_indices
        .iter()
        .copied()
        .filter(|&idx| !ctx.symbols[idx].is_public_api())
        .collect();

    let exp_chars: usize = ctx.header_chars
        + exported_top
            .iter()
            .map(|&idx| ctx.items[idx].chars)
            .sum::<usize>();
    let exp_bytes: usize = ctx.header_bytes
        + exported_top
            .iter()
            .map(|&idx| ctx.items[idx].bytes)
            .sum::<usize>();

    let mut picked_set: HashSet<usize> = HashSet::new();
    let only_private_omitted: bool;

    if exp_chars + MIN_OMIT_FOOTER_LEN <= ctx.char_budget
        && exp_bytes + MIN_OMIT_FOOTER_LEN <= ctx.byte_budget
    {
        picked_set.extend(exported_top.iter().copied());
        only_private_omitted = true;
        let (mut used_chars, mut used_bytes, mut rem_priv) = (exp_chars, exp_bytes, 0usize);
        for &idx in &private_top {
            let item = &ctx.items[idx];
            if used_chars + item.chars + 48 <= ctx.char_budget
                && used_bytes + item.bytes + 48 <= ctx.byte_budget
            {
                picked_set.insert(idx);
                used_chars += item.chars;
                used_bytes += item.bytes;
            } else {
                rem_priv += 1;
            }
        }
        if rem_priv == 0 {
            return None;
        }
    } else {
        let (mut used_chars, mut used_bytes) = (ctx.header_chars, ctx.header_bytes);
        for &idx in &exported_top {
            let item = &ctx.items[idx];
            if used_chars + item.chars + MIN_OMIT_FOOTER_LEN <= ctx.char_budget
                && used_bytes + item.bytes + MIN_OMIT_FOOTER_LEN <= ctx.byte_budget
            {
                picked_set.insert(idx);
                used_chars += item.chars;
                used_bytes += item.bytes;
            } else {
                break;
            }
        }
        if picked_set.is_empty() {
            return None;
        }
        only_private_omitted = false;
    }

    let mut picked = Vec::with_capacity(picked_set.len());
    let (mut used_chars, mut used_bytes, mut omitted_top) =
        (ctx.header_chars, ctx.header_bytes, 0usize);
    let (mut min_start, mut max_end) = (usize::MAX, 0usize);
    for &idx in ctx.top_indices {
        if picked_set.contains(&idx) {
            picked.push(idx);
            used_chars += ctx.items[idx].chars;
            used_bytes += ctx.items[idx].bytes;
        } else {
            omitted_top += 1;
            let sym = &ctx.symbols[idx];
            min_start = min_start.min(sym.start_line);
            max_end = max_end.max(sym.end_line);
        }
    }
    if omitted_top == 0 || picked.is_empty() {
        return None;
    }

    let footer = pick_exported_priority_footer(
        omitted_top,
        min_start,
        max_end,
        ctx.nested_total_count,
        only_private_omitted,
        ctx.char_budget.saturating_sub(used_chars),
        ctx.byte_budget.saturating_sub(used_bytes),
    )?;
    Some((picked, footer))
}

pub(super) fn try_pack_top_prefix(
    ctx: &TopPackContext<'_>,
    suffix_min_start: &[usize],
    suffix_max_end: &[usize],
) -> (usize, String) {
    let m = ctx.top_indices.len();
    let (mut used_chars, mut used_bytes, mut picked_count) =
        (ctx.header_chars, ctx.header_bytes, 0usize);
    let mut chosen_footer = String::new();

    for k in 0..m.saturating_sub(1) {
        let next_omitted = m - (k + 1);
        let item = &ctx.items[ctx.top_indices[k]];
        if used_chars + item.chars > ctx.char_budget || used_bytes + item.bytes > ctx.byte_budget {
            break;
        }
        if let Some(f) = pick_top_level_omission_footer(
            next_omitted,
            suffix_min_start[k + 1],
            suffix_max_end[k + 1],
            ctx.nested_total_count,
            ctx.char_budget - (used_chars + item.chars),
            ctx.byte_budget - (used_bytes + item.bytes),
        ) {
            used_chars += item.chars;
            used_bytes += item.bytes;
            picked_count = k + 1;
            chosen_footer = f;
        } else {
            break;
        }
    }
    (picked_count, chosen_footer)
}
