//! Compact file:line locator demotion rendering.

use crate::parse::types::{TextCost, measure_cost};

pub const MAX_LOCATOR_LINES_PER_FILE: usize = 8;

pub struct DemotableFile<'a> {
    pub file: &'a str,
    pub match_lines: Vec<usize>,
}

pub fn format_file_locator(file: &str, match_lines: &[usize], max_lines: usize) -> String {
    if match_lines.is_empty() {
        return file.to_string();
    }
    if match_lines.len() <= max_lines {
        let nums: Vec<String> = match_lines.iter().map(usize::to_string).collect();
        return format!("{file}:{}", nums.join(","));
    }
    let head: Vec<String> = match_lines
        .iter()
        .take(max_lines)
        .map(usize::to_string)
        .collect();
    let more = match_lines.len() - max_lines;
    format!("{file}:{},+{more}", head.join(","))
}

fn full_more_files_footer(leftover: usize) -> String {
    let noun = if leftover == 1 { "file" } else { "files" };
    format!("\n... [+{leftover} more {noun}; use outputMode: \"files_with_matches\"]")
}

fn compact_more_files_footer(leftover: usize) -> String {
    let noun = if leftover == 1 { "file" } else { "files" };
    format!("\n... [+{leftover} more {noun}]")
}

pub fn fits_budget(text: &str, char_budget: usize, byte_budget: usize) -> bool {
    text.len() <= byte_budget && text.chars().count() <= char_budget
}

pub fn format_demoted_locators(
    unshown: &[DemotableFile<'_>],
    rem_chars: usize,
    rem_bytes: usize,
    max_lines_per_file: usize,
) -> String {
    if unshown.is_empty() || rem_chars == 0 || rem_bytes == 0 {
        return String::new();
    }

    let mut lines: Vec<String> = Vec::new();
    let mut used_chars = 0usize;
    let mut used_bytes = 0usize;

    for (idx, item) in unshown.iter().enumerate() {
        let loc_line = format!(
            "\n{}",
            format_file_locator(item.file, &item.match_lines, max_lines_per_file)
        );
        let loc_cost = measure_cost(&loc_line);
        let leftover = unshown.len() - (idx + 1);
        let reserve_cost = if leftover > 0 {
            measure_cost(&full_more_files_footer(leftover))
        } else {
            TextCost::default()
        };
        if used_chars + loc_cost.chars + reserve_cost.chars <= rem_chars
            && used_bytes + loc_cost.bytes + reserve_cost.bytes <= rem_bytes
        {
            lines.push(loc_line);
            used_chars += loc_cost.chars;
            used_bytes += loc_cost.bytes;
        } else {
            break;
        }
    }

    let leftover = unshown.len() - lines.len();
    if leftover == 0 {
        return lines.concat();
    }

    for footer in [
        full_more_files_footer(leftover),
        compact_more_files_footer(leftover),
    ] {
        let footer_cost = measure_cost(&footer);
        if used_chars + footer_cost.chars <= rem_chars
            && used_bytes + footer_cost.bytes <= rem_bytes
        {
            return format!("{}{footer}", lines.concat());
        }
    }

    String::new()
}
