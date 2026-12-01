//! Normalized declaration signature fingerprinting for `diff_impact`.

use agyrs_core::budget::slice_safe_chars;
use agyrs_core::lang::FileLang;
use agyrs_core::lex::{lang_uses_char_single_quote, match_char_literal_byte};

const MAX_SIGNATURE_SCAN_LINES: usize = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SingleQuoteMode {
    CharOnly,
    StringLiteral,
    Auto,
}

fn single_quote_mode_for_lang(lang: Option<FileLang>) -> SingleQuoteMode {
    if lang_uses_char_single_quote(lang) {
        return SingleQuoteMode::CharOnly;
    }
    match lang {
        Some(
            FileLang::TypeScript
            | FileLang::Tsx
            | FileLang::JavaScript
            | FileLang::Vue
            | FileLang::Svelte
            | FileLang::Python
            | FileLang::Php
            | FileLang::Ruby
            | FileLang::Sql
            | FileLang::Bash
            | FileLang::Css
            | FileLang::Html
            | FileLang::GdScript,
        ) => SingleQuoteMode::StringLiteral,
        _ => SingleQuoteMode::Auto,
    }
}

fn looks_like_char_only_decl(line: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "fn ",
        "pub ",
        "pub(",
        "async fn ",
        "const fn ",
        "unsafe ",
        "extern ",
        "impl ",
        "impl<",
        "trait ",
        "struct ",
        "enum ",
        "union ",
    ];
    let t = line.trim_start();
    PREFIXES.iter().any(|p| t.starts_with(p))
        || t.contains(" fn ")
        || t.contains("<'")
        || t.contains("&'")
}

fn is_preprocessor_directive(s: &str) -> bool {
    s.starts_with("#define")
        || s.starts_with("#include")
        || s.starts_with("#if")
        || s.starts_with("#pragma")
}

fn match_char_literal_str(line: &str, i: usize) -> Option<usize> {
    match_char_literal_byte(line, i)
}

fn is_digit_separator(bytes: &[u8], i: usize) -> bool {
    i > 0 && bytes[i - 1].is_ascii_hexdigit() && bytes.get(i + 1).is_some_and(u8::is_ascii_hexdigit)
}

fn is_rust_lifetime_at(bytes: &[u8], i: usize) -> bool {
    if bytes.get(i) != Some(&b'\'') {
        return false;
    }
    let Some(&first) = bytes.get(i + 1) else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    let mut j = i + 2;
    while bytes
        .get(j)
        .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
    {
        j += 1;
    }
    if bytes.get(j) == Some(&b'\'') {
        return false;
    }
    if i > 0 && matches!(bytes[i - 1], b'&' | b'<') {
        return true;
    }
    if matches!(
        bytes.get(j),
        None | Some(b'>' | b',' | b')' | b']' | b':' | b'+' | b';' | b'{')
    ) {
        let mut k = j;
        while k < bytes.len() {
            if bytes[k] == b'\\' {
                k += 2;
                continue;
            }
            if bytes[k] == b'\'' {
                return false;
            }
            k += 1;
        }
        return true;
    }
    false
}

fn should_skip_single_quote_as_non_string(
    bytes: &[u8],
    i: usize,
    sq_mode: SingleQuoteMode,
) -> bool {
    match sq_mode {
        SingleQuoteMode::CharOnly => true,
        SingleQuoteMode::StringLiteral => false,
        SingleQuoteMode::Auto => is_digit_separator(bytes, i) || is_rust_lifetime_at(bytes, i),
    }
}

/// Single-pass line scanner stripping `//`, inline `/* ... */`, and `#` comments while keeping
/// string/char literals intact. Invokes `visit(chunk, is_literal)`; returning `false` stops early.
fn scan_sig_line(
    line: &str,
    sq_mode: SingleQuoteMode,
    mut visit: impl FnMut(usize, &str, bool) -> bool,
) {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        let b = bytes[i];
        if b == b'\'' {
            if let Some(end) = match_char_literal_str(line, i) {
                if !visit(i, &line[i..end], true) {
                    return;
                }
                i = end;
                continue;
            }
            if should_skip_single_quote_as_non_string(bytes, i, sq_mode) {
                if !visit(i, "'", false) {
                    return;
                }
                i += 1;
                continue;
            }
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                } else if bytes[i] == b'\'' {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            if !visit(start, &line[start..i], true) {
                return;
            }
            continue;
        }

        if b == b'"' || b == b'`' {
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                } else if bytes[i] == b {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            if !visit(start, &line[start..i], true) {
                return;
            }
            continue;
        }

        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            break;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let comment_start = i;
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            if i + 1 < len {
                i += 2;
                if !visit(comment_start, " ", false) {
                    return;
                }
                continue;
            }
            break;
        }
        if b == b'#'
            && (i == 0 || bytes[i - 1].is_ascii_whitespace())
            && !matches!(bytes.get(i + 1), Some(b'[' | b'!'))
            && !is_preprocessor_directive(&line[i..])
        {
            break;
        }

        let start = i;
        i += 1;
        while i < len && !matches!(bytes[i], b'\'' | b'"' | b'`' | b'/' | b'#') {
            i += 1;
        }
        if !visit(start, &line[start..i], false) {
            return;
        }
    }
}

fn lang_has_angle_generics(lang: Option<FileLang>) -> bool {
    !matches!(
        lang,
        Some(
            FileLang::Python
                | FileLang::Go
                | FileLang::Bash
                | FileLang::Sql
                | FileLang::Ruby
                | FileLang::GdScript
                | FileLang::Css
                | FileLang::Html
        )
    )
}

fn is_js_ts_or_auto(lang: Option<FileLang>) -> bool {
    matches!(
        lang,
        None | Some(
            FileLang::TypeScript
                | FileLang::Tsx
                | FileLang::JavaScript
                | FileLang::Vue
                | FileLang::Svelte
        )
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeclKind {
    FunctionKeyword,
    TypeOrInterface,
    Other,
}

fn classify_decl_kind(trimmed: &str, lang: Option<FileLang>) -> DeclKind {
    const MODIFIERS: &[&str] = &[
        "export",
        "default",
        "declare",
        "async",
        "abstract",
        "public",
        "private",
        "protected",
        "readonly",
        "static",
        "override",
    ];
    let mut rest = trimmed;
    while let Some((word, tail)) = rest.split_once(char::is_whitespace) {
        if MODIFIERS.contains(&word) {
            rest = tail.trim_start();
        } else {
            break;
        }
    }
    if rest.starts_with("function ")
        || rest.starts_with("function(")
        || rest.starts_with("function<")
        || rest.starts_with("function*")
    {
        return DeclKind::FunctionKeyword;
    }
    if is_js_ts_or_auto(lang) {
        let is_go_type_decl =
            lang.is_none() && (rest.contains(" struct") || rest.contains(" interface"));
        if rest.starts_with("interface ") || (rest.starts_with("type ") && !is_go_type_decl) {
            return DeclKind::TypeOrInterface;
        }
    }
    DeclKind::Other
}

fn is_colon_header_decl(trimmed: &str, lang: Option<FileLang>, next_lines: &[&str]) -> bool {
    match lang {
        Some(FileLang::Python | FileLang::GdScript) => {
            trimmed.starts_with("def ")
                || trimmed.starts_with("async def ")
                || trimmed.starts_with("class ")
                || trimmed.starts_with("func ")
        }
        Some(_) => false,
        None => {
            if trimmed.starts_with("def ") || trimmed.starts_with("async def ") {
                return true;
            }
            if trimmed.starts_with("class ") {
                if trimmed.contains('{') {
                    return false;
                }
                let next_non_empty = next_lines.iter().map(|l| l.trim()).find(|l| !l.is_empty());
                if next_non_empty.is_some_and(|n| {
                    n.starts_with("public ")
                        || n.starts_with("private ")
                        || n.starts_with("protected ")
                        || n.starts_with("virtual ")
                        || n.contains('{')
                }) {
                    return false;
                }
                return true;
            }
            false
        }
    }
}

fn ends_with_word(collected: &str, line_buf: &str, word: &str) -> bool {
    let src = if line_buf.trim_end().is_empty() {
        collected.trim_end()
    } else {
        line_buf.trim_end()
    };
    let Some(prefix) = src.strip_suffix(word) else {
        return false;
    };
    !prefix
        .chars()
        .next_back()
        .is_some_and(|c| c.is_alphanumeric() || c == '_')
}

/// Advances across `s` updating `paren`/`bracket`/`brace` depths while ignoring strings, char
/// literals, and comments. Returns the byte offset right after the delimiter that brings all
/// depths back to 0 (or `s.len()` if still open).
fn advance_balanced_delims(
    s: &str,
    sq_mode: SingleQuoteMode,
    paren: &mut usize,
    bracket: &mut usize,
    brace: &mut usize,
) -> usize {
    let mut stop_at = s.len();
    scan_sig_line(s, sq_mode, |start, chunk, is_literal| {
        if is_literal {
            return true;
        }
        for (offset, b) in chunk.bytes().enumerate() {
            match b {
                b'(' => *paren += 1,
                b')' => *paren = paren.saturating_sub(1),
                b'[' => *bracket += 1,
                b']' => *bracket = bracket.saturating_sub(1),
                b'{' => *brace += 1,
                b'}' => *brace = brace.saturating_sub(1),
                _ => continue,
            }
            if matches!(b, b')' | b']' | b'}') && *paren == 0 && *bracket == 0 && *brace == 0 {
                stop_at = start + offset + 1;
                return false;
            }
        }
        true
    });
    stop_at
}

/// Strips leading Rust attributes (`#[...]`), decorators (`@name(...)`), and comments from a line,
/// returning any declaration text that remains on the same line.
fn strip_leading_attrs_and_comments<'a>(
    raw_line: &'a str,
    sq_mode: SingleQuoteMode,
    in_block_comment: &mut bool,
    delim_paren: &mut usize,
    delim_bracket: &mut usize,
    delim_brace: &mut usize,
) -> &'a str {
    let mut rest = raw_line;
    if *in_block_comment {
        if let Some(end) = rest.find("*/") {
            *in_block_comment = false;
            rest = &rest[end + 2..];
        } else {
            return "";
        }
    }
    if *delim_paren > 0 || *delim_bracket > 0 || *delim_brace > 0 {
        let consumed =
            advance_balanced_delims(rest, sq_mode, delim_paren, delim_bracket, delim_brace);
        if *delim_paren > 0 || *delim_bracket > 0 || *delim_brace > 0 {
            return "";
        }
        rest = &rest[consumed..];
    }

    let mut stripped_any = false;
    loop {
        rest = rest.trim_start();
        if rest.is_empty() || rest.starts_with("//") {
            return "";
        }
        if rest.starts_with("/*") {
            if let Some(end) = rest[2..].find("*/") {
                rest = &rest[2 + end + 2..];
                stripped_any = true;
                continue;
            }
            *in_block_comment = true;
            return "";
        }
        if let Some(after_prefix) = rest.strip_prefix("#![").or_else(|| rest.strip_prefix("#[")) {
            let bracket_start = rest.len() - after_prefix.len() - 1;
            let consumed = advance_balanced_delims(
                &rest[bracket_start..],
                sq_mode,
                delim_paren,
                delim_bracket,
                delim_brace,
            );
            if *delim_paren > 0 || *delim_bracket > 0 || *delim_brace > 0 {
                return "";
            }
            rest = &rest[bracket_start + consumed..];
            stripped_any = true;
            continue;
        }
        if rest.starts_with('#') && !is_preprocessor_directive(rest) {
            return "";
        }
        if let Some(after_at) = rest.strip_prefix('@') {
            let ident_len = after_at
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'$'))
                .count();
            let after_ident = &after_at[ident_len..];
            if after_ident.starts_with('(') {
                let consumed = advance_balanced_delims(
                    after_ident,
                    sq_mode,
                    delim_paren,
                    delim_bracket,
                    delim_brace,
                );
                if *delim_paren > 0 || *delim_bracket > 0 || *delim_brace > 0 {
                    return "";
                }
                rest = &after_ident[consumed..];
            } else if ident_len > 0 {
                rest = after_ident;
            } else {
                return "";
            }
            stripped_any = true;
            continue;
        }
        if !stripped_any
            && (rest.starts_with('*')
                || (rest.starts_with('[') && rest.trim_end().ends_with(']') && !rest.contains('=')))
        {
            return "";
        }
        return rest;
    }
}

#[cfg(test)]
pub(crate) fn extract_signature_fingerprint(
    lines: &[&str],
    start_line: usize,
    end_line: usize,
) -> (String, usize) {
    extract_signature_fingerprint_with_lang(lines, start_line, end_line, None)
}

/// Language-aware signature fingerprint extractor that distinguishes Rust/C/Java/Go char literals
/// and Rust lifetimes from single-quoted string literals.
pub(crate) fn extract_signature_fingerprint_with_lang(
    lines: &[&str],
    start_line: usize,
    end_line: usize,
    lang: Option<FileLang>,
) -> (String, usize) {
    if lines.is_empty() || start_line == 0 || start_line > lines.len() {
        return (String::new(), start_line);
    }
    let last_idx = end_line.min(lines.len()).saturating_sub(1);
    let mut idx = start_line.saturating_sub(1);
    let base_sq_mode = single_quote_mode_for_lang(lang);

    let (mut delim_paren, mut delim_bracket, mut delim_brace) = (0usize, 0usize, 0usize);
    let mut in_block_comment = false;
    let mut first_line_override: Option<&str> = None;

    while idx <= last_idx {
        let remaining = strip_leading_attrs_and_comments(
            lines[idx],
            base_sq_mode,
            &mut in_block_comment,
            &mut delim_paren,
            &mut delim_bracket,
            &mut delim_brace,
        );
        if remaining.is_empty() {
            idx += 1;
            continue;
        }
        first_line_override = Some(remaining);
        break;
    }

    if idx > last_idx {
        idx = start_line.saturating_sub(1);
        first_line_override = None;
    }

    let max_scan_end = (idx + MAX_SIGNATURE_SCAN_LINES).min(last_idx + 1);
    let mut collected = String::new();
    let (mut paren_depth, mut bracket_depth, mut brace_depth, mut angle_depth) =
        (0usize, 0usize, 0usize, 0usize);
    let mut sig_end_line = idx + 1;
    let mut is_colon_header: Option<bool> = None;
    let mut decl_kind = DeclKind::Other;
    let mut effective_sq_mode = base_sq_mode;
    let track_angles = lang_has_angle_generics(lang);
    let js_ts_or_auto = is_js_ts_or_auto(lang);
    let mut in_type_annotation = false;
    let mut type_paren_closed = false;
    let mut last_was_type_arrow = false;
    let mut last_non_ws: Option<u8> = None;

    'outer: for (offset, &orig_line) in lines[idx..max_scan_end].iter().enumerate() {
        sig_end_line = idx + offset + 1;
        let raw_line = if offset == 0 {
            first_line_override.unwrap_or(orig_line)
        } else {
            orig_line
        };

        if is_colon_header.is_none() {
            let raw_trimmed = raw_line.trim();
            if !raw_trimmed.is_empty() {
                if effective_sq_mode == SingleQuoteMode::Auto
                    && looks_like_char_only_decl(raw_trimmed)
                {
                    effective_sq_mode = SingleQuoteMode::CharOnly;
                }
                decl_kind = classify_decl_kind(raw_trimmed, lang);
                is_colon_header = Some(is_colon_header_decl(
                    raw_trimmed,
                    lang,
                    &lines[idx + offset + 1..max_scan_end],
                ));
            }
        }

        let mut line_buf = String::new();
        let mut stopped = false;

        scan_sig_line(raw_line, effective_sq_mode, |_, chunk, is_literal| {
            if is_literal {
                line_buf.push_str(chunk);
                if let Some(&b) = chunk
                    .as_bytes()
                    .iter()
                    .rev()
                    .find(|b| !b.is_ascii_whitespace())
                {
                    last_non_ws = Some(b);
                    last_was_type_arrow = false;
                }
                return true;
            }
            let cb = chunk.as_bytes();
            let mut k = 0usize;
            while k < cb.len() {
                let b = cb[k];
                let prev_in_chunk = k.checked_sub(1).map(|p| cb[p]);
                let next_in_chunk = cb.get(k + 1).copied();
                let at_top =
                    paren_depth == 0 && bracket_depth == 0 && brace_depth == 0 && angle_depth == 0;

                if b == b'-' && next_in_chunk == Some(b'>') {
                    line_buf.push_str("->");
                    last_non_ws = Some(b'>');
                    last_was_type_arrow = false;
                    k += 2;
                    continue;
                }

                if b == b'=' && next_in_chunk == Some(b'>') {
                    if at_top {
                        let is_type_arrow = decl_kind == DeclKind::TypeOrInterface
                            || decl_kind == DeclKind::FunctionKeyword
                            || (in_type_annotation && type_paren_closed);
                        if is_type_arrow {
                            line_buf.push_str("=>");
                            last_non_ws = Some(b'>');
                            type_paren_closed = false;
                            last_was_type_arrow = true;
                            k += 2;
                            continue;
                        }
                        line_buf.push_str("=>");
                        stopped = true;
                        return false;
                    }
                    line_buf.push_str("=>");
                    last_non_ws = Some(b'>');
                    k += 2;
                    continue;
                }

                match b {
                    b'(' => paren_depth += 1,
                    b')' => {
                        paren_depth = paren_depth.saturating_sub(1);
                        if in_type_annotation
                            && paren_depth == 0
                            && bracket_depth == 0
                            && brace_depth == 0
                            && angle_depth == 0
                        {
                            type_paren_closed = true;
                        }
                    }
                    b'[' => bracket_depth += 1,
                    b']' => bracket_depth = bracket_depth.saturating_sub(1),
                    b'<' if track_angles
                        && next_in_chunk != Some(b'=')
                        && next_in_chunk != Some(b'<')
                        && prev_in_chunk != Some(b'<')
                        && !(prev_in_chunk.is_some_and(|b| b.is_ascii_whitespace())
                            && next_in_chunk.is_some_and(|b| b.is_ascii_whitespace()))
                        && !ends_with_word(&collected, &line_buf, "operator") =>
                    {
                        angle_depth += 1;
                    }
                    b'>' if track_angles && angle_depth > 0 && next_in_chunk != Some(b'=') => {
                        angle_depth -= 1;
                    }
                    b':' if is_colon_header == Some(true)
                        && paren_depth == 0
                        && bracket_depth == 0
                        && brace_depth == 0 =>
                    {
                        line_buf.push(':');
                        stopped = true;
                        return false;
                    }
                    b':' if at_top
                        && next_in_chunk != Some(b':')
                        && prev_in_chunk != Some(b':') =>
                    {
                        if js_ts_or_auto {
                            in_type_annotation = true;
                            type_paren_closed = false;
                        }
                    }
                    b'=' if at_top
                        && next_in_chunk != Some(b'=')
                        && !matches!(prev_in_chunk, Some(b'=' | b'!' | b'<' | b'>')) =>
                    {
                        in_type_annotation = false;
                        type_paren_closed = false;
                    }
                    b'{' => {
                        if !at_top {
                            brace_depth += 1;
                        } else {
                            let is_ts_type_brace = decl_kind == DeclKind::TypeOrInterface
                                || (js_ts_or_auto
                                    && (matches!(last_non_ws, Some(b':' | b'|' | b'&'))
                                        || last_was_type_arrow));
                            let is_go_empty_type_brace = matches!(lang, Some(FileLang::Go) | None)
                                && (ends_with_word(&collected, &line_buf, "struct")
                                    || ends_with_word(&collected, &line_buf, "interface"))
                                && chunk[k + 1..].trim_start().starts_with('}');
                            if is_ts_type_brace || is_go_empty_type_brace {
                                brace_depth += 1;
                            } else {
                                stopped = true;
                                return false;
                            }
                        }
                    }
                    b'}' => brace_depth = brace_depth.saturating_sub(1),
                    b';' if paren_depth == 0 && bracket_depth == 0 && brace_depth == 0 => {
                        stopped = true;
                        return false;
                    }
                    _ => {}
                }

                let ch_len = chunk[k..].chars().next().map_or(1, char::len_utf8);
                let piece = &chunk[k..k + ch_len];
                line_buf.push_str(piece);
                if !b.is_ascii_whitespace() {
                    last_non_ws = Some(b);
                    last_was_type_arrow = false;
                }
                k += ch_len;
            }
            true
        });

        let trimmed = line_buf.trim();
        if !trimmed.is_empty() {
            if !collected.is_empty() {
                collected.push(' ');
            }
            collected.push_str(trimmed);
        }

        if stopped {
            break 'outer;
        }
    }

    (normalize_sig_whitespace(&collected), sig_end_line)
}

fn normalize_sig_whitespace(raw: &str) -> String {
    let mut collapsed = String::with_capacity(raw.len());
    for token in raw.split_whitespace() {
        if !collapsed.is_empty() {
            collapsed.push(' ');
        }
        collapsed.push_str(token);
    }

    let bytes = collapsed.as_bytes();
    let mut out = String::with_capacity(collapsed.len());
    for (i, ch) in collapsed.char_indices() {
        if ch == ' ' {
            let prev = i.checked_sub(1).map(|p| bytes[p]);
            let next = bytes.get(i + 1).copied();
            if prev == Some(b'(') || next == Some(b')') || next == Some(b',') {
                continue;
            }
        }
        out.push(ch);
    }
    out.trim().to_string()
}

pub(super) fn truncate_signature_display(sig: &str, max_chars: usize) -> String {
    if sig.chars().count() <= max_chars {
        sig.to_string()
    } else if max_chars <= 3 {
        slice_safe_chars(sig, max_chars).to_string()
    } else {
        format!("{}...", slice_safe_chars(sig, max_chars - 3))
    }
}
