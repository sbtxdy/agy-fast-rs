//! Omitted-directory summaries, skip-note formatting, and `outputMode: "summary"` rendering.

use super::format::format_empty_body;
use crate::parse::types::{
    DIR_PER_FILE_CAP, FileMatches, MAX_SKIP_SAMPLES, SearchQuery, SkipNotesInfo, TextCost,
    TextSearchResult, measure_cost,
};
use agyrs_core::paths::{extract_common_base_dir, parent_posix};
use std::collections::HashMap;

pub struct ResolvedBaseDisplay<'a> {
    pub base_label: Option<String>,
    pub stripped_sub: Option<String>,
    pub display_paths: Vec<&'a str>,
}

pub fn format_base_header(label: Option<&str>) -> String {
    label
        .map(|l| format!("[Base: \"{l}\"]\n"))
        .unwrap_or_default()
}

pub fn resolve_base_display<'a>(
    raw_paths: &[&'a str],
    external_base: Option<&str>,
) -> ResolvedBaseDisplay<'a> {
    match (external_base, extract_common_base_dir(raw_paths)) {
        (Some(ext), Some((sub, rels))) => {
            let combined = if ext.ends_with('/') {
                format!("{ext}{sub}")
            } else {
                format!("{ext}/{sub}")
            };
            ResolvedBaseDisplay {
                base_label: Some(combined),
                stripped_sub: Some(sub),
                display_paths: rels,
            }
        }
        (Some(ext), None) => ResolvedBaseDisplay {
            base_label: Some(ext.to_string()),
            stripped_sub: None,
            display_paths: raw_paths.to_vec(),
        },
        (None, Some((prefix, rels))) => ResolvedBaseDisplay {
            base_label: Some(prefix.clone()),
            stripped_sub: Some(prefix),
            display_paths: rels,
        },
        (None, None) => ResolvedBaseDisplay {
            base_label: None,
            stripped_sub: None,
            display_paths: raw_paths.to_vec(),
        },
    }
}

pub struct OmittedDirsSummary {
    pub label: String,
    pub buckets: Vec<String>,
}

impl OmittedDirsSummary {
    pub fn format_clause(&self) -> String {
        if self.buckets.is_empty() {
            String::new()
        } else {
            format!("; {}: {}", self.label, self.buckets.join(", "))
        }
    }
}

fn dir_segments(path: &str) -> Vec<&str> {
    let dir = path.strip_suffix('/').unwrap_or_else(|| parent_posix(path));
    dir.split('/').filter(|s| !s.is_empty()).collect()
}

fn bucket_dirs_adaptive(paths: &[&str], root_label: &str, max_dirs: usize) -> Vec<String> {
    if paths.is_empty() || max_dirs == 0 {
        return Vec::new();
    }
    let segs_list: Vec<Vec<&str>> = paths.iter().map(|p| dir_segments(p)).collect();
    let max_seg_len = segs_list.iter().map(Vec::len).max().unwrap_or(0);

    let mut depth = 1usize;
    let mut dir_counts: HashMap<String, usize> = HashMap::new();
    loop {
        dir_counts.clear();
        for segs in &segs_list {
            let bucket = if segs.is_empty() {
                root_label.to_string()
            } else {
                format!("{}/", segs[..depth.min(segs.len())].join("/"))
            };
            *dir_counts.entry(bucket).or_insert(0) += 1;
        }
        if dir_counts.len() > 1 || depth >= max_seg_len {
            break;
        }
        depth += 1;
    }

    let mut entries: Vec<(String, usize)> = dir_counts.into_iter().collect();
    entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    entries
        .into_iter()
        .take(max_dirs)
        .map(|(dir, cnt)| format!("{dir} ({cnt})"))
        .collect()
}

pub fn summarize_omitted_dirs_for_base(
    omitted_files: &[&str],
    external_base: Option<&str>,
    stripped_sub: Option<&str>,
    max_dirs: usize,
) -> OmittedDirsSummary {
    if omitted_files.is_empty() || max_dirs == 0 {
        return OmittedDirsSummary {
            label: "omitted dirs".to_string(),
            buckets: Vec::new(),
        };
    }

    if let Some(sub) = stripped_sub.filter(|s| !s.is_empty()) {
        let sub_with_slash = format!("{sub}/");
        let stripped: Option<Vec<&str>> = omitted_files
            .iter()
            .map(|p| p.strip_prefix(&sub_with_slash))
            .collect();
        if let Some(stripped) = stripped {
            return OmittedDirsSummary {
                label: "omitted dirs (under Base)".to_string(),
                buckets: bucket_dirs_adaptive(&stripped, "./", max_dirs),
            };
        }
        let label = match external_base {
            None => "omitted dirs (from cwd)".to_string(),
            Some(ext) => format!("omitted dirs (from {ext})"),
        };
        return OmittedDirsSummary {
            label,
            buckets: bucket_dirs_adaptive(omitted_files, "(root)", max_dirs),
        };
    }

    if external_base.is_some() {
        return OmittedDirsSummary {
            label: "omitted dirs (under Base)".to_string(),
            buckets: bucket_dirs_adaptive(omitted_files, "./", max_dirs),
        };
    }

    OmittedDirsSummary {
        label: "omitted dirs".to_string(),
        buckets: bucket_dirs_adaptive(omitted_files, "(root)", max_dirs),
    }
}

pub fn format_per_file_cap_note(per_file_cap_files: &[String]) -> String {
    if per_file_cap_files.is_empty() {
        return String::new();
    }
    let shown: Vec<&str> = per_file_cap_files
        .iter()
        .take(MAX_SKIP_SAMPLES)
        .map(String::as_str)
        .collect();
    let more = if per_file_cap_files.len() > MAX_SKIP_SAMPLES {
        format!(" (+{} more)", per_file_cap_files.len() - MAX_SKIP_SAMPLES)
    } else {
        String::new()
    };
    format!(
        "; per-file cap ({DIR_PER_FILE_CAP}) reached in: {}{more}",
        shown.join(", ")
    )
}

pub fn format_incomplete_scan_banner(
    budget_exceeded: bool,
    discovery_truncated: bool,
    skip_notes: &SkipNotesInfo,
) -> Option<String> {
    let mut reasons = Vec::new();
    if budget_exceeded {
        reasons.push("scan budget reached".to_string());
    }
    if discovery_truncated {
        reasons.push("file discovery capped".to_string());
    }
    if skip_notes.oversized_skipped > 0 {
        reasons.push(format!("{} oversized", skip_notes.oversized_skipped));
    }
    if skip_notes.skipped_errors > 0 {
        reasons.push(format!("{} unreadable", skip_notes.skipped_errors));
    }
    if skip_notes.encoding_skipped > 0 {
        reasons.push(format!("{} encoding-skipped", skip_notes.encoding_skipped));
    }
    (!reasons.is_empty()).then(|| {
        format!(
            "[incomplete scan: {}; matches are a lower bound]",
            reasons.join(", ")
        )
    })
}

fn format_skip_samples(samples: &[String], include_samples: bool) -> String {
    if !include_samples || samples.is_empty() {
        return String::new();
    }
    let shown: Vec<&str> = samples
        .iter()
        .take(MAX_SKIP_SAMPLES)
        .map(String::as_str)
        .collect();
    format!(": {}", shown.join(", "))
}

pub fn format_skip_notes(info: &SkipNotesInfo, include_samples: bool) -> String {
    let mut lines = Vec::new();
    if info.skipped_errors > 0 {
        let noun = if info.skipped_errors == 1 {
            "path"
        } else {
            "paths"
        };
        let sample_part = format_skip_samples(&info.skipped_samples, include_samples);
        lines.push(format!(
            "[note: skipped {} unreadable {noun}{sample_part}]",
            info.skipped_errors
        ));
    }
    if info.encoding_skipped > 0 {
        let noun = if info.encoding_skipped == 1 {
            "file"
        } else {
            "files"
        };
        let sample_part = format_skip_samples(&info.encoding_skipped_samples, include_samples);
        if let Some(enc) = info.encoding_skipped_for.as_deref() {
            lines.push(format!(
                "[note: skipped {} undecodable {noun} for encoding \"{enc}\"{sample_part}]",
                info.encoding_skipped
            ));
        } else {
            lines.push(format!(
                "[note: skipped {} non-UTF-8 {noun} (pass encoding: \"gb18030\" to search){sample_part}]",
                info.encoding_skipped
            ));
        }
    }
    if info.oversized_skipped > 0 {
        let noun = if info.oversized_skipped == 1 {
            "file"
        } else {
            "files"
        };
        let sample_part = format_skip_samples(&info.oversized_samples, include_samples);
        lines.push(format!(
            "[note: skipped {} oversized {noun} (>2 MiB){sample_part} — search directly with path: \"<file>\" (50 MiB cap)]",
            info.oversized_skipped
        ));
    }
    lines.join("\n")
}

pub fn resolve_skip_note_suffix(
    skip_notes: &SkipNotesInfo,
    header_cost: TextCost,
    char_budget: usize,
    byte_budget: usize,
) -> String {
    if skip_notes.is_empty() {
        return String::new();
    }
    for (include_samples, margin) in [(true, 24usize), (false, 16usize)] {
        let text = format_skip_notes(skip_notes, include_samples);
        if text.is_empty() {
            continue;
        }
        let suffix = format!("\n{text}");
        let cost = measure_cost(&suffix);
        if header_cost.chars + cost.chars + margin <= char_budget
            && header_cost.bytes + cost.bytes + margin <= byte_budget
        {
            return suffix;
        }
    }
    String::new()
}

fn file_match_count(fm: &FileMatches) -> usize {
    if fm.count > 0 || fm.lines.is_empty() {
        fm.count
    } else {
        fm.lines.iter().filter(|l| l.is_match).count()
    }
}

pub fn format_summary_mode(query: &SearchQuery, res: &TextSearchResult) -> String {
    let incomplete_banner = format_incomplete_scan_banner(
        res.budget_exceeded,
        res.discovery_truncated,
        &res.skip_notes,
    );
    let skip_notes = format_skip_notes(&res.skip_notes, true);
    let skip_suffix = if skip_notes.is_empty() {
        String::new()
    } else {
        format!("\n{skip_notes}")
    };

    if res.files.is_empty() {
        let empty = format_empty_body(query, res);
        return match incomplete_banner {
            Some(banner) => format!("{banner}\n{empty}{skip_suffix}"),
            None => format!("{empty}{skip_suffix}"),
        };
    }

    let mut file_counts: Vec<(&str, usize)> = Vec::with_capacity(res.files.len());
    let mut dir_counts: HashMap<String, usize> = HashMap::new();
    let mut summed_matches = 0usize;

    for fm in &res.files {
        let count = file_match_count(fm);
        summed_matches += count;
        file_counts.push((fm.file.as_str(), count));
        let dir = match fm.file.rfind('/') {
            None => "./".to_string(),
            Some(slash) => format!("{}/", &fm.file[..slash]),
        };
        *dir_counts.entry(dir).or_insert(0) += count;
    }

    let total_matches = summed_matches.max(res.total_matches);
    let mut dir_entries: Vec<(String, usize)> = dir_counts.into_iter().collect();
    dir_entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let top_dirs: Vec<String> = dir_entries
        .into_iter()
        .take(8)
        .map(|(dir, cnt)| format!("{dir} ({cnt})"))
        .collect();

    file_counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    let top_files: Vec<String> = file_counts
        .into_iter()
        .take(5)
        .map(|(file, cnt)| format!("{file} ({cnt})"))
        .collect();

    let trunc_tag = if res.truncated { " (truncated)" } else { "" };
    let budget_tag = if res.budget_exceeded {
        " [scan budget reached]"
    } else {
        ""
    };
    let incomplete_tag = if incomplete_banner.is_some() {
        " (incomplete scan; lower bound)"
    } else {
        ""
    };
    let mut lines = Vec::with_capacity(5);
    if let Some(ext) = res.external_base.as_deref() {
        lines.push(format!("[Base: \"{ext}\"]"));
    }
    lines.push(format!(
        "Total: {total_matches} matches across {} files{trunc_tag}{budget_tag}{incomplete_tag}",
        res.files.len()
    ));
    lines.push(format!("Top dirs: {}", top_dirs.join(", ")));
    lines.push(format!("Top files: {}", top_files.join(", ")));
    if !skip_notes.is_empty() {
        lines.push(skip_notes);
    }
    lines.join("\n")
}
