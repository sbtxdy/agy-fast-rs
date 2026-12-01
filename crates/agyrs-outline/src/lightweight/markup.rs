//! Lightweight scanners for Markdown/MDX and Vue/Svelte SFC.

use agyrs_core::OutlineSymbol;

use agyrs_core::lang::FileLang;

use crate::ts::extract::{clean_name, extract_ts_js_from_str, make_symbol, shift_symbol_lines};
use crate::ts::markup_config::extract_css_from_str;

// ---------- Markdown / MDX ----------

fn find_yaml_frontmatter_end(lines: &[&str]) -> Option<usize> {
    if lines.len() < 2 || lines[0].trim() != "---" {
        return None;
    }
    let mut has_yaml_key = false;
    let mut has_non_empty = false;
    for (j, line) in lines.iter().enumerate().skip(1) {
        let trimmed = line.trim();
        if trimmed == "---" || trimmed == "..." {
            return (!has_non_empty || has_yaml_key).then_some(j);
        }
        if trimmed.is_empty() {
            continue;
        }
        has_non_empty = true;
        if trimmed.starts_with('#') && trimmed.trim_start_matches('#').starts_with(' ') {
            return None;
        }
        if let Some((key, _)) = trimmed.split_once(':')
            && !key.is_empty()
            && key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        {
            has_yaml_key = true;
        }
    }
    None
}

fn is_setext_heading_candidate(line: &str) -> bool {
    if line.is_empty() || line.starts_with('\t') || line.starts_with("    ") {
        return false;
    }
    let trimmed = line.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('>')
        || trimmed.starts_with('|')
        || trimmed.starts_with("<!--")
    {
        return false;
    }
    if (trimmed.starts_with("- ") || trimmed.starts_with("* ") || trimmed.starts_with("+ "))
        || is_ordered_list_prefix(trimmed)
        || is_thematic_break(trimmed)
    {
        return false;
    }
    true
}

fn is_ordered_list_prefix(trimmed: &str) -> bool {
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return false;
    }
    let rest = &trimmed[digits..];
    rest.starts_with(". ") || rest.starts_with(") ")
}

fn is_thematic_break(trimmed: &str) -> bool {
    let mut marker: Option<u8> = None;
    let mut count = 0usize;
    for b in trimmed.bytes() {
        if b == b' ' || b == b'\t' {
            continue;
        }
        if matches!(b, b'-' | b'*' | b'_') {
            if let Some(m) = marker {
                if m != b {
                    return false;
                }
            } else {
                marker = Some(b);
            }
            count += 1;
        } else {
            return false;
        }
    }
    count >= 3
}

fn parse_fence_line(line: &str) -> Option<(u8, usize, &str)> {
    let spaces = line.bytes().take_while(|&b| b == b' ').count();
    if spaces > 3 {
        return None;
    }
    let rest = &line[spaces..];
    let first = *rest.as_bytes().first()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let run = rest.bytes().take_while(|&b| b == first).count();
    if run < 3 {
        return None;
    }
    Some((first, run, &rest[run..]))
}

fn parse_atx_heading(line: &str) -> Option<(usize, String)> {
    let spaces = line.bytes().take_while(|&b| b == b' ').count();
    if spaces > 3 {
        return None;
    }
    let rest = &line[spaces..];
    let hashes = rest.bytes().take_while(|&b| b == b'#').count();
    if hashes == 0 || hashes > 6 {
        return None;
    }
    let after = &rest[hashes..];
    if !after.starts_with(' ') && !after.starts_with('\t') {
        return None;
    }
    let mut title = after.trim();
    if let Some(stripped) = title.strip_suffix('#') {
        let without_hashes = stripped.trim_end_matches('#');
        if without_hashes.is_empty()
            || without_hashes.ends_with(' ')
            || without_hashes.ends_with('\t')
        {
            title = without_hashes.trim_end();
        }
    }
    let cleaned = title.trim();
    (!cleaned.is_empty()).then(|| (hashes, cleaned.to_string()))
}

fn parse_setext_underline(line: &str) -> Option<usize> {
    let spaces = line.bytes().take_while(|&b| b == b' ').count();
    if spaces > 3 {
        return None;
    }
    let trimmed = line[spaces..].trim_end();
    if trimmed.len() < 3 {
        return None;
    }
    if trimmed.bytes().all(|b| b == b'=') {
        Some(1)
    } else if trimmed.bytes().all(|b| b == b'-') {
        Some(2)
    } else {
        None
    }
}

pub(crate) fn extract_markdown_symbols(lines: &[&str]) -> Vec<OutlineSymbol> {
    let mut raw: Vec<(usize, String, usize)> = Vec::new();
    let mut fence: Option<(u8, usize)> = None;
    let start_idx = find_yaml_frontmatter_end(lines).map_or(0, |end| end + 1);

    let mut i = start_idx;
    while i < lines.len() {
        let line = lines[i];
        if let Some((ch, run, tail)) = parse_fence_line(line) {
            match fence {
                None => {
                    if ch != b'`' || !tail.contains('`') {
                        fence = Some((ch, run));
                    }
                }
                Some((fch, flen)) => {
                    if ch == fch && run >= flen && tail.trim().is_empty() {
                        fence = None;
                    }
                }
            }
            i += 1;
            continue;
        }
        if fence.is_some() {
            i += 1;
            continue;
        }

        if let Some((level, name)) = parse_atx_heading(line) {
            raw.push((level, name, i + 1));
            i += 1;
            continue;
        }

        if i + 1 < lines.len()
            && is_setext_heading_candidate(line)
            && let Some(level) = parse_setext_underline(lines[i + 1])
        {
            raw.push((level, line.trim().to_string(), i + 1));
            i += 2;
            continue;
        }
        i += 1;
    }

    let mut roots: Vec<OutlineSymbol> = Vec::new();
    let mut stack: Vec<(usize, OutlineSymbol)> = Vec::new();

    for (idx, (level, name, start_line)) in raw.iter().enumerate() {
        let mut end_line = lines.len();
        for (next_level, _, next_start) in raw.iter().skip(idx + 1) {
            if *next_level <= *level {
                end_line = next_start.saturating_sub(1);
                break;
            }
        }
        let sym = make_symbol(
            format!("h{level}"),
            name.clone(),
            (*start_line, end_line.max(*start_line)),
            true,
            None,
            Vec::new(),
        );
        while stack
            .last()
            .is_some_and(|(top_level, _)| *top_level >= *level)
        {
            if let Some((_, finished)) = stack.pop() {
                if let Some((_, parent)) = stack.last_mut() {
                    parent.children.push(finished);
                } else {
                    roots.push(finished);
                }
            }
        }
        stack.push((*level, sym));
    }

    while let Some((_, finished)) = stack.pop() {
        if let Some((_, parent)) = stack.last_mut() {
            parent.children.push(finished);
        } else {
            roots.push(finished);
        }
    }

    roots
}

// ---------- Vue / Svelte SFC ----------

fn build_line_starts(lines: &[&str]) -> Vec<usize> {
    let mut starts = Vec::with_capacity(lines.len());
    let mut acc = 0usize;
    for line in lines {
        starts.push(acc);
        acc += line.len() + 1;
    }
    starts
}

fn offset_to_line_idx(line_starts: &[usize], pos: usize) -> usize {
    let idx = line_starts.partition_point(|&s| s <= pos);
    idx.saturating_sub(1)
}

fn find_tag_gt(text: &str, start: usize) -> Option<(usize, bool)> {
    let bytes = text.as_bytes();
    let mut i = start;
    let mut quote: Option<u8> = None;
    let mut last_non_ws = b' ';
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
            last_non_ws = b;
        } else if b == b'>' {
            return Some((i, last_non_ws == b'/'));
        } else if !b.is_ascii_whitespace() {
            last_non_ws = b;
        }
        i += 1;
    }
    None
}

fn find_closing_tag_ci(text: &str, from: usize, tag: &str) -> Option<(usize, usize)> {
    let lower = text[from..].to_ascii_lowercase();
    let needle = format!("</{tag}");
    let mut search_from = 0usize;
    while let Some(rel) = lower[search_from..].find(&needle) {
        let pos = search_from + rel;
        let after = pos + needle.len();
        let rest = &lower[after..];
        let ws = rest.bytes().take_while(u8::is_ascii_whitespace).count();
        if rest.as_bytes().get(ws) == Some(&b'>') {
            return Some((from + pos, from + after + ws + 1));
        }
        search_from = after;
    }
    None
}

fn find_matching_template_close(text: &str, from: usize) -> Option<(usize, usize)> {
    let lower = text[from..].to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut depth = 1usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let Some(rel) = lower[i..].find('<') else {
            break;
        };
        i += rel;
        if lower[i..].starts_with("<!--") {
            if let Some(end) = lower[i + 4..].find("-->") {
                i = i + 4 + end + 3;
                continue;
            }
            break;
        }
        if lower[i..].starts_with("</template") {
            let after = i + "</template".len();
            let ws = lower[after..]
                .bytes()
                .take_while(u8::is_ascii_whitespace)
                .count();
            if bytes.get(after + ws) == Some(&b'>') {
                depth -= 1;
                let close_end = after + ws + 1;
                if depth == 0 {
                    return Some((from + i, from + close_end));
                }
                i = close_end;
                continue;
            }
        } else if lower[i..].starts_with("<template") {
            let after = i + "<template".len();
            if bytes
                .get(after)
                .is_some_and(|&b| b.is_ascii_whitespace() || b == b'>' || b == b'/')
                && let Some((gt, self_closing)) = find_tag_gt(&text[from..], after)
            {
                if !self_closing {
                    depth += 1;
                }
                i = gt + 1;
                continue;
            }
        }
        i += 1;
    }
    None
}

fn format_sfc_tag_label(tag: &str, raw_attrs: &str) -> String {
    let compact = clean_name(raw_attrs, 40);
    if compact.is_empty() {
        format!("<{tag}>")
    } else {
        format!("<{tag} {compact}>")
    }
}

fn attr_has_word(raw_attrs: &str, name: &str) -> bool {
    let lower = raw_attrs.to_ascii_lowercase();
    lower
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
        .any(|tok| tok == name)
}

fn detect_sfc_script_lang(raw_attrs: &str) -> FileLang {
    let lower = raw_attrs.to_ascii_lowercase();
    if lower.contains("tsx") || lower.contains("jsx") {
        FileLang::Tsx
    } else {
        FileLang::TypeScript
    }
}

pub(crate) struct SfcScriptBlock<'a> {
    pub lang: FileLang,
    pub content: &'a str,
    pub byte_offset: usize,
    pub line_offset: usize,
}

pub(crate) struct SfcStyleBlock<'a> {
    pub content: &'a str,
    pub byte_offset: usize,
    pub allow_line_comment: bool,
}

pub(crate) struct SfcSections<'a> {
    pub scripts: Vec<SfcScriptBlock<'a>>,
    pub styles: Vec<SfcStyleBlock<'a>>,
    pub markup_ranges: Vec<(usize, usize)>,
}

struct SfcRawTag<'a> {
    tag_lower: String,
    raw_attrs: &'a str,
    tag_start: usize,
    gt_pos: usize,
    self_closing: bool,
    inner_end: usize,
    close_end: usize,
}

fn scan_sfc_top_tags(text: &str, include_svelte_landmarks: bool) -> Vec<SfcRawTag<'_>> {
    let mut tags = Vec::new();
    let mut i = 0usize;
    let len = text.len();

    while i < len {
        let Some(rel_lt) = text[i..].find('<') else {
            break;
        };
        i += rel_lt;
        if text[i..].starts_with("<!--") {
            match text[i + 4..].find("-->") {
                Some(end) => {
                    i = i + 4 + end + 3;
                    continue;
                }
                None => break,
            }
        }
        let Some(first_byte) = text.as_bytes().get(i + 1) else {
            break;
        };
        if !first_byte.is_ascii_alphabetic() {
            i += 1;
            continue;
        }
        let mut name_end = i + 1;
        while text
            .as_bytes()
            .get(name_end)
            .is_some_and(|&b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':'))
        {
            name_end += 1;
        }
        let tag_lower = text[i + 1..name_end].to_ascii_lowercase();
        let Some((gt_pos, self_closing)) = find_tag_gt(text, name_end) else {
            i = name_end;
            continue;
        };
        let attr_end = if self_closing {
            text[name_end..gt_pos]
                .rfind('/')
                .map_or(gt_pos, |pos| name_end + pos)
        } else {
            gt_pos
        };
        let raw_attrs = &text[name_end..attr_end];

        let is_sfc_section = matches!(tag_lower.as_str(), "script" | "style" | "template");
        let is_svelte_landmark = include_svelte_landmarks
            && matches!(
                tag_lower.as_str(),
                "main"
                    | "section"
                    | "header"
                    | "nav"
                    | "article"
                    | "aside"
                    | "footer"
                    | "form"
                    | "dialog"
            );
        if !is_sfc_section && !is_svelte_landmark {
            i = gt_pos + 1;
            continue;
        }

        let (inner_end, close_end) = if self_closing {
            (gt_pos + 1, gt_pos + 1)
        } else if tag_lower == "template" {
            find_matching_template_close(text, gt_pos + 1).unwrap_or((len, len))
        } else if is_sfc_section {
            find_closing_tag_ci(text, gt_pos + 1, &tag_lower).unwrap_or((len, len))
        } else {
            find_closing_tag_ci(text, gt_pos + 1, &tag_lower).unwrap_or((gt_pos + 1, gt_pos + 1))
        };

        tags.push(SfcRawTag {
            tag_lower,
            raw_attrs,
            tag_start: i,
            gt_pos,
            self_closing,
            inner_end,
            close_end,
        });
        i = close_end;
    }

    tags
}

pub(crate) fn extract_sfc_sections(source: &str) -> SfcSections<'_> {
    let mut scripts = Vec::new();
    let mut styles = Vec::new();
    let mut markup_ranges = Vec::new();
    let mut cursor = 0usize;

    for tag in scan_sfc_top_tags(source, false) {
        if !matches!(tag.tag_lower.as_str(), "script" | "style") {
            continue;
        }
        if tag.tag_start > cursor {
            markup_ranges.push((cursor, tag.tag_start));
        }
        cursor = tag.close_end.max(cursor);

        if tag.self_closing {
            continue;
        }
        let inner_start = tag.gt_pos + 1;
        if tag.inner_end <= inner_start {
            continue;
        }
        let content = &source[inner_start..tag.inner_end];
        if content.trim().is_empty() {
            continue;
        }
        if tag.tag_lower == "script" {
            if !attr_has_word(tag.raw_attrs, "src") {
                let line_offset = source[..inner_start]
                    .bytes()
                    .filter(|&b| b == b'\n')
                    .count();
                scripts.push(SfcScriptBlock {
                    lang: detect_sfc_script_lang(tag.raw_attrs),
                    content,
                    byte_offset: inner_start,
                    line_offset,
                });
            }
        } else {
            let allow_line_comment = attr_has_word(tag.raw_attrs, "scss")
                || attr_has_word(tag.raw_attrs, "less")
                || attr_has_word(tag.raw_attrs, "sass")
                || attr_has_word(tag.raw_attrs, "stylus")
                || attr_has_word(tag.raw_attrs, "pcss");
            styles.push(SfcStyleBlock {
                content,
                byte_offset: inner_start,
                allow_line_comment,
            });
        }
    }

    if cursor < source.len() {
        markup_ranges.push((cursor, source.len()));
    }

    SfcSections {
        scripts,
        styles,
        markup_ranges,
    }
}

pub(crate) fn extract_sfc_script_blocks(source: &str) -> Vec<SfcScriptBlock<'_>> {
    extract_sfc_sections(source).scripts
}

pub(crate) fn extract_sfc_symbols(lines: &[&str], is_svelte: bool) -> Vec<OutlineSymbol> {
    let text = lines.join("\n");
    let line_starts = build_line_starts(lines);
    let mut symbols = Vec::new();

    for tag in scan_sfc_top_tags(&text, is_svelte) {
        let start_line = offset_to_line_idx(&line_starts, tag.tag_start) + 1;
        let end_line = if tag.self_closing {
            offset_to_line_idx(&line_starts, tag.gt_pos) + 1
        } else if tag.close_end >= text.len() && tag.inner_end >= text.len() {
            lines.len()
        } else {
            offset_to_line_idx(&line_starts, tag.close_end.saturating_sub(1)) + 1
        };

        let (kind, label, children) = match tag.tag_lower.as_str() {
            "script" | "style" => {
                let mut children = Vec::new();
                let inner_start = tag.gt_pos + 1;
                if !tag.self_closing && tag.inner_end > inner_start {
                    let inner = &text[inner_start..tag.inner_end];
                    if !inner.trim().is_empty() {
                        let inner_offset = offset_to_line_idx(&line_starts, inner_start);
                        let inner_lines = inner.split('\n').count();
                        if tag.tag_lower == "script" && !attr_has_word(tag.raw_attrs, "src") {
                            children = extract_ts_js_from_str(
                                detect_sfc_script_lang(tag.raw_attrs),
                                inner,
                                inner_lines,
                            );
                            shift_symbol_lines(&mut children, inner_offset);
                        } else if tag.tag_lower == "style" {
                            children = extract_css_from_str(inner, inner_lines);
                            shift_symbol_lines(&mut children, inner_offset);
                        }
                    }
                }
                let label = format_sfc_tag_label(&tag.tag_lower, tag.raw_attrs);
                (tag.tag_lower, label, children)
            }
            "template" => (
                "template".to_string(),
                format_sfc_tag_label("template", tag.raw_attrs),
                Vec::new(),
            ),
            _ => (
                "tag".to_string(),
                format!("<{}>", tag.tag_lower),
                Vec::new(),
            ),
        };

        symbols.push(make_symbol(
            kind,
            label,
            (start_line, end_line.max(start_line)),
            true,
            None,
            children,
        ));
    }

    symbols
}
