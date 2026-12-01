//! Indentation detection and replacement re-indentation for `ignoreIndentation: true`.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileIndentStyle {
    pub(crate) uses_tabs: bool,
    pub(crate) step: usize,
}

pub(crate) fn get_leading_whitespace(line: &str) -> &str {
    let end = line
        .bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .count();
    &line[..end]
}

pub(crate) fn measure_indent_cols(ws: &str, tab_width: usize) -> usize {
    let mut cols = 0usize;
    for b in ws.bytes() {
        if b == b'\t' {
            cols += tab_width - (cols % tab_width);
        } else {
            cols += 1;
        }
    }
    cols
}

fn detect_space_indent_step(lines: &[&str], base_cols: usize, fallback_step: usize) -> usize {
    let mut min_positive_delta = usize::MAX;
    let mut prev_cols = base_cols;
    for &line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('*') {
            continue;
        }
        let ws = get_leading_whitespace(line);
        if ws.contains('\t') {
            continue;
        }
        let cols = ws.len();
        if let Some(d_base) = cols.checked_sub(base_cols)
            && d_base >= 2
            && d_base < min_positive_delta
        {
            min_positive_delta = d_base;
        }
        let d_prev = cols.abs_diff(prev_cols);
        if d_prev >= 2 && d_prev < min_positive_delta {
            min_positive_delta = d_prev;
        }
        prev_cols = cols;
    }
    if (2..=8).contains(&min_positive_delta) {
        min_positive_delta
    } else {
        fallback_step.max(1)
    }
}

pub(crate) fn detect_file_indent_step(
    normalized_content: &str,
    file_base_indent: &str,
) -> FileIndentStyle {
    if file_base_indent.contains('\t') {
        return FileIndentStyle {
            uses_tabs: true,
            step: 4,
        };
    }
    let mut tab_lines = 0usize;
    let mut space_lines = 0usize;
    let mut sample_lines: Vec<&str> = Vec::new();
    for line in normalized_content.split('\n') {
        if sample_lines.len() >= 120 {
            break;
        }
        if line.trim().is_empty() {
            continue;
        }
        let ws = get_leading_whitespace(line);
        if ws.is_empty() {
            continue;
        }
        if ws.contains('\t') {
            tab_lines += 1;
        } else {
            space_lines += 1;
        }
        sample_lines.push(line);
    }
    if file_base_indent.is_empty() && tab_lines > space_lines && tab_lines >= 2 {
        return FileIndentStyle {
            uses_tabs: true,
            step: 4,
        };
    }
    let base_step = if (2..=8).contains(&file_base_indent.len()) {
        file_base_indent.len()
    } else {
        2
    };
    let detected = detect_space_indent_step(&sample_lines, 0, base_step);
    FileIndentStyle {
        uses_tabs: false,
        step: detected,
    }
}

pub(crate) fn reindent_replacement(
    norm_replacement: &str,
    target_base_indent: &str,
    file_base_indent: &str,
    file_style: FileIndentStyle,
) -> String {
    let file_uses_tabs = file_style.uses_tabs;
    let file_step = file_style.step.max(1);
    let (body, had_trailing_nl) = match norm_replacement.strip_suffix('\n') {
        Some(stripped) => (stripped, true),
        None => (norm_replacement, false),
    };
    let raw_lines: Vec<&str> = body.split('\n').collect();

    let has_mixed_tabs_or_style_diff = (file_base_indent.contains('\t')
        && file_base_indent.contains(' '))
        || (target_base_indent.contains('\t') && target_base_indent.contains(' '))
        || (!file_base_indent.is_empty() && file_base_indent.contains('\t') != file_uses_tabs)
        || (!target_base_indent.is_empty() && target_base_indent.contains('\t') != file_uses_tabs)
        || raw_lines.iter().any(|&line| {
            if line.trim().is_empty() {
                return false;
            }
            let ws = get_leading_whitespace(line);
            (ws.contains('\t') && ws.contains(' '))
                || (!ws.is_empty() && ws.contains('\t') != file_uses_tabs)
        });

    let target_base_cols = measure_indent_cols(target_base_indent, 4);
    let file_base_cols = measure_indent_cols(file_base_indent, 4);
    let raw_uses_tabs = raw_lines
        .iter()
        .any(|&line| !line.trim().is_empty() && get_leading_whitespace(line).contains('\t'));
    let raw_uses_space_only = raw_lines.iter().any(|&line| {
        if line.trim().is_empty() {
            return false;
        }
        let ws = get_leading_whitespace(line);
        !ws.is_empty() && !ws.contains('\t')
    });
    let target_step =
        if target_base_indent.contains('\t') || (raw_uses_tabs && !raw_uses_space_only) {
            4
        } else {
            let fallback = if (2..=8).contains(&target_base_cols) {
                target_base_cols
            } else {
                file_step
            };
            detect_space_indent_step(&raw_lines, target_base_cols, fallback)
        };
    let needs_col_scaling =
        has_mixed_tabs_or_style_diff || (!file_uses_tabs && target_step != file_step);

    if target_base_indent == file_base_indent && !needs_col_scaling {
        return norm_replacement.to_string();
    }

    let same_style_unit = if file_uses_tabs { "\t" } else { " " };
    let mut lines: Vec<String> = Vec::with_capacity(raw_lines.len());
    for &line in &raw_lines {
        if line.trim().is_empty() {
            lines.push(String::new());
            continue;
        }
        let lead = get_leading_whitespace(line);
        let rest = &line[lead.len()..];

        if !needs_col_scaling {
            let signed_len = file_base_indent.len() as isize
                + (lead.len() as isize - target_base_indent.len() as isize);
            let out_len = signed_len.max(0) as usize;
            lines.push(format!("{}{rest}", same_style_unit.repeat(out_len)));
            continue;
        }

        let line_cols = measure_indent_cols(lead, 4);
        let rel_cols = line_cols as isize - target_base_cols as isize;
        if rel_cols == 0 {
            lines.push(format!("{file_base_indent}{rest}"));
            continue;
        }
        if rel_cols > 0 {
            let pos = rel_cols as usize;
            let levels = pos / target_step;
            let rem = pos % target_step;
            if file_uses_tabs {
                lines.push(format!(
                    "{file_base_indent}{}{}{rest}",
                    "\t".repeat(levels),
                    " ".repeat(rem)
                ));
            } else {
                lines.push(format!(
                    "{file_base_indent}{}{rest}",
                    " ".repeat(levels * file_step + rem)
                ));
            }
            continue;
        }

        let neg = rel_cols.unsigned_abs();
        let neg_levels = neg / target_step;
        let neg_rem = neg % target_step;
        if file_uses_tabs {
            let delta_cols = neg_levels * 4 + neg_rem;
            let target_cols = file_base_cols.saturating_sub(delta_cols);
            lines.push(format!(
                "{}{}{rest}",
                "\t".repeat(target_cols / 4),
                " ".repeat(target_cols % 4)
            ));
        } else {
            let delta_cols = neg_levels * file_step + neg_rem;
            let target_cols = file_base_cols.saturating_sub(delta_cols);
            lines.push(format!("{}{rest}", " ".repeat(target_cols)));
        }
    }

    let mut out = lines.join("\n");
    if had_trailing_nl {
        out.push('\n');
    }
    out
}
