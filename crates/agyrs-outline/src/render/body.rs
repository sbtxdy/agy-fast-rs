//! Merged source body extraction (`includeBody` mode) with strict char/byte budget packing.

use agyrs_core::budget::{slice_safe_chars, slice_utf8_bytes};
use std::cmp::Reverse;

use super::filter::FlatSymbol;

#[derive(Debug, Clone)]
pub(crate) struct SymbolHint {
    pub name: String,
    pub start_line: usize,
    pub end_line: usize,
}

impl SymbolHint {
    fn format_label(&self) -> String {
        if self.end_line > self.start_line {
            format!("{} (L{}-L{})", self.name, self.start_line, self.end_line)
        } else {
            format!("{} (L{})", self.name, self.start_line)
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct BodyBlock {
    pub start_line: usize,
    pub end_line: usize,
    pub header: String,
    pub lines: Vec<String>,
    pub hints: Vec<SymbolHint>,
    pub rendered: String,
}

struct MergedGroup<'a> {
    start_line: usize,
    end_line: usize,
    outer_symbols: Vec<&'a FlatSymbol>,
}

fn format_block_header(start_line: usize, end_line: usize, outer: &[&FlatSymbol]) -> String {
    let span = if end_line > start_line {
        format!("L{start_line}-L{end_line}")
    } else {
        format!("L{start_line}")
    };
    const MAX_LABELS: usize = 4;
    let mut parts: Vec<String> = outer
        .iter()
        .take(MAX_LABELS)
        .map(|s| format!("[{}] {}", s.kind, s.name))
        .collect();
    if outer.len() > MAX_LABELS {
        parts.push(format!("+{} more", outer.len() - MAX_LABELS));
    }
    format!("{span} {}", parts.join(", "))
}

pub(crate) fn build_body_blocks(lines: &[&str], symbols: &[FlatSymbol]) -> Vec<BodyBlock> {
    if lines.is_empty() || symbols.is_empty() {
        return Vec::new();
    }
    let total_lines = lines.len();
    let mut ordered: Vec<&FlatSymbol> = symbols.iter().collect();
    ordered.sort_by_key(|s| {
        let start = s.start_line.clamp(1, total_lines);
        let end = s.end_line.clamp(start, total_lines);
        (start, Reverse(end), s.depth)
    });

    let mut groups: Vec<MergedGroup<'_>> = Vec::new();
    for sym in ordered {
        let start = sym.start_line.clamp(1, total_lines);
        let end = sym.end_line.clamp(start, total_lines);
        if let Some(last) = groups.last_mut()
            && start <= last.end_line + 1
        {
            let is_nested = end <= last.end_line
                && last.outer_symbols.iter().any(|outer| {
                    let o_start = outer.start_line.clamp(1, total_lines);
                    let o_end = outer.end_line.clamp(o_start, total_lines);
                    o_start <= start && end <= o_end && outer.depth < sym.depth
                });
            if !is_nested {
                last.outer_symbols.push(sym);
            }
            last.end_line = last.end_line.max(end);
        } else {
            groups.push(MergedGroup {
                start_line: start,
                end_line: end,
                outer_symbols: vec![sym],
            });
        }
    }

    groups
        .into_iter()
        .map(|group| {
            let header =
                format_block_header(group.start_line, group.end_line, &group.outer_symbols);
            let mut body_lines = Vec::with_capacity(group.end_line - group.start_line + 1);
            for line_no in group.start_line..=group.end_line {
                body_lines.push(format!("L{line_no}: {}", lines[line_no - 1]));
            }
            let rendered = format!("{header}\n{}", body_lines.join("\n"));
            let hints = group
                .outer_symbols
                .iter()
                .map(|s| {
                    let s_start = s.start_line.clamp(1, total_lines);
                    let s_end = s.end_line.clamp(s_start, total_lines);
                    SymbolHint {
                        name: s.name.clone(),
                        start_line: s_start,
                        end_line: s_end,
                    }
                })
                .collect();
            BodyBlock {
                start_line: group.start_line,
                end_line: group.end_line,
                header,
                lines: body_lines,
                hints,
                rendered,
            }
        })
        .collect()
}

pub(crate) fn render_full_body_section(header: &str, blocks: &[BodyBlock]) -> String {
    if blocks.is_empty() {
        return header.to_string();
    }
    let body = blocks
        .iter()
        .map(|b| b.rendered.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    format!("{header}\n{body}")
}

fn fits(s: &str, avail_chars: usize, avail_bytes: usize) -> bool {
    s.chars().count() <= avail_chars && s.len() <= avail_bytes
}

fn pick_unexpanded_footer(
    hints: &[SymbolHint],
    avail_chars: usize,
    avail_bytes: usize,
) -> Option<String> {
    if hints.is_empty() {
        return Some(String::new());
    }
    let min_start = hints.iter().map(|h| h.start_line).min().unwrap_or(1);
    let max_end = hints.iter().map(|h| h.end_line).max().unwrap_or(min_start);
    let total = hints.len();

    let labels: Vec<String> = hints
        .iter()
        .take(total.min(12))
        .map(SymbolHint::format_label)
        .collect();
    for count in (1..=labels.len()).rev() {
        let listed = labels[..count].join(", ");
        let rem = total - count;
        let cand = if rem > 0 {
            format!(
                "\n... (unexpanded — use read_file: {listed}, +{rem} more in L{min_start}-L{max_end})"
            )
        } else {
            format!("\n... (unexpanded — use read_file: {listed})")
        };
        if fits(&cand, avail_chars, avail_bytes) {
            return Some(cand);
        }
    }

    let fallbacks = [
        format!("\n... (+{total} unexpanded in L{min_start}-L{max_end}; use read_file)"),
        "\n...".to_string(),
    ];
    fallbacks
        .into_iter()
        .find(|cand| fits(cand, avail_chars, avail_bytes))
}

fn collect_hints(blocks: &[BodyBlock]) -> Vec<SymbolHint> {
    blocks
        .iter()
        .flat_map(|block| block.hints.iter().cloned())
        .collect()
}

fn collect_unexpanded_hints(
    blocks: &[BodyBlock],
    omitted: &[usize],
    after_idx: usize,
) -> Vec<SymbolHint> {
    let mut hints = Vec::new();
    for &i in omitted {
        hints.extend(blocks[i].hints.iter().cloned());
    }
    for block in &blocks[after_idx..] {
        hints.extend(block.hints.iter().cloned());
    }
    hints
}

pub(crate) fn pack_body_blocks_to_budget(
    header: &str,
    blocks: &[BodyBlock],
    char_budget: usize,
    byte_budget: usize,
) -> String {
    if char_budget == 0 || byte_budget == 0 {
        return String::new();
    }
    let header_chars = header.chars().count();
    let header_bytes = header.len();
    if header_chars > char_budget || header_bytes > byte_budget {
        return slice_utf8_bytes(slice_safe_chars(header, char_budget), byte_budget).to_string();
    }
    if blocks.is_empty() {
        return header.to_string();
    }

    let mut out = header.to_string();
    let mut used_chars = header_chars;
    let mut used_bytes = header_bytes;
    let mut included = 0usize;
    let mut omitted_indices: Vec<usize> = Vec::new();
    let mut chosen_footer = String::new();

    for (idx, block) in blocks.iter().enumerate() {
        let sep = if included == 0 { "\n" } else { "\n\n" };
        let sep_len = sep.len();
        let block_chars = block.rendered.chars().count();
        let block_bytes = block.rendered.len();
        let cand_chars = used_chars + sep_len + block_chars;
        let cand_bytes = used_bytes + sep_len + block_bytes;
        if cand_chars > char_budget || cand_bytes > byte_budget {
            omitted_indices.push(idx);
            continue;
        }

        let unexpanded_hints = collect_unexpanded_hints(blocks, &omitted_indices, idx + 1);
        if let Some(footer) = pick_unexpanded_footer(
            &unexpanded_hints,
            char_budget - cand_chars,
            byte_budget - cand_bytes,
        ) {
            out.push_str(sep);
            out.push_str(&block.rendered);
            used_chars = cand_chars;
            used_bytes = cand_bytes;
            included += 1;
            chosen_footer = footer;
        } else {
            omitted_indices.push(idx);
        }
    }

    if included > 0 {
        out.push_str(&chosen_footer);
        return out;
    }

    // Even the first block did not fit completely: emit as many lines of block 0 as fit,
    // plus an unexpanded-range footer covering the rest of block 0 and all subsequent blocks.
    let first = &blocks[0];
    let b0_prefix = format!("\n{}", first.header);
    let b0_prefix_chars = b0_prefix.chars().count();
    let b0_prefix_bytes = b0_prefix.len();
    if header_chars + b0_prefix_chars <= char_budget
        && header_bytes + b0_prefix_bytes <= byte_budget
    {
        let mut partial = format!("{header}{b0_prefix}");
        let mut p_chars = header_chars + b0_prefix_chars;
        let mut p_bytes = header_bytes + b0_prefix_bytes;
        let mut shown_lines = 0usize;
        let mut partial_footer: Option<String> = None;
        let first_name = first.hints[0].name.as_str();
        let tail_hints = collect_hints(&blocks[1..]);

        for (line_idx, line_str) in first.lines.iter().enumerate() {
            let line_chars = 1 + line_str.chars().count();
            let line_bytes = 1 + line_str.len();
            let cand_chars = p_chars + line_chars;
            let cand_bytes = p_bytes + line_bytes;
            if cand_chars > char_budget || cand_bytes > byte_budget {
                break;
            }
            let next_line_no = first.start_line + line_idx + 1;
            let mut rem_hints = Vec::with_capacity(1 + tail_hints.len());
            if next_line_no <= first.end_line {
                rem_hints.push(SymbolHint {
                    name: first_name.to_string(),
                    start_line: next_line_no,
                    end_line: first.end_line,
                });
            }
            rem_hints.extend(tail_hints.iter().cloned());

            if let Some(footer) = pick_unexpanded_footer(
                &rem_hints,
                char_budget - cand_chars,
                byte_budget - cand_bytes,
            ) {
                partial.push('\n');
                partial.push_str(line_str);
                p_chars = cand_chars;
                p_bytes = cand_bytes;
                shown_lines = line_idx + 1;
                partial_footer = Some(footer);
            } else {
                break;
            }
        }

        if shown_lines > 0
            && let Some(footer) = partial_footer
        {
            partial.push_str(&footer);
            return partial;
        }
    }

    let all_hints = collect_hints(blocks);
    if let Some(footer) = pick_unexpanded_footer(
        &all_hints,
        char_budget.saturating_sub(header_chars),
        byte_budget.saturating_sub(header_bytes),
    ) {
        return format!("{header}{footer}");
    }
    header.to_string()
}
