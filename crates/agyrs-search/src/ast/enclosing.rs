//! Word-boundary helpers and `AstAnalyzer`-backed `enclosing` annotation.

use super::AstCaches;
use crate::parse::types::{
    EnclosingTag, SearchLine, SearchQuery, SearchQueryType, TextSearchResult,
};
use agyrs_core::{AstAnalyzer, OutlineSymbol};
use rayon::prelude::*;
use regex::{Regex, RegexBuilder};
use std::path::Path;

#[derive(Debug, Clone)]
pub struct IndexedOutlineSymbol {
    pub name: String,
    pub kind: String,
    pub start_line: usize,
    pub end_line: usize,
    pub depth: usize,
    pub decl_line: usize,
}

pub fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

pub fn has_word_boundary(text: &str, start: usize, end: usize) -> bool {
    let bytes = text.as_bytes();
    let before_ok = start == 0 || !is_word_byte(bytes[start - 1]);
    let after_ok = end >= bytes.len() || !is_word_byte(bytes[end]);
    before_ok && after_ok
}

pub fn find_word_boundary_span_in_line(line: &str, scan_regex: &Regex) -> Option<(usize, usize)> {
    scan_regex
        .find_iter(line)
        .find(|m| has_word_boundary(line, m.start(), m.end()))
        .map(|m| (m.start(), m.end()))
}

fn normalize_symbol_name_for_match(sym_name: &str) -> (String, String) {
    let mut cleaned = sym_name.trim().to_string();
    // Strip Go receiver prefix `(s *Server) `.
    if cleaned.starts_with('(')
        && let Some(close) = cleaned.find(')')
    {
        let rest = cleaned[close + 1..].trim_start();
        if !rest.is_empty() {
            cleaned = rest.to_string();
        }
    }
    // Iteratively strip innermost `<...>` generic parameter lists.
    loop {
        let mut changed = false;
        let mut next = String::with_capacity(cleaned.len());
        let bytes = cleaned.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'<'
                && let Some(rel_end) = cleaned[i + 1..].find(['<', '>'])
                && bytes[i + 1 + rel_end] == b'>'
            {
                i += rel_end + 2;
                changed = true;
                continue;
            }
            if let Some(ch) = cleaned[i..].chars().next() {
                next.push(ch);
                i += ch.len_utf8();
            } else {
                break;
            }
        }
        cleaned = next;
        if !changed {
            break;
        }
    }
    let full = cleaned.trim().to_string();
    let bare = full
        .rsplit(['.', ':'])
        .next()
        .unwrap_or(&full)
        .trim()
        .to_string();
    (full, bare)
}

fn has_ident_boundary(text: &str, start: usize, end: usize) -> bool {
    let is_ident = |ch: char| ch.is_alphanumeric() || ch == '_' || ch == '$';
    let before_ok = text[..start]
        .chars()
        .next_back()
        .is_none_or(|c| !is_ident(c));
    let after_ok = text[end..].chars().next().is_none_or(|c| !is_ident(c));
    before_ok && after_ok
}

fn contains_whole_token(haystack: &str, needle: &str, case_sensitive: bool) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    if case_sensitive {
        if haystack == needle {
            return true;
        }
        let mut offset = 0;
        while let Some(pos) = haystack[offset..].find(needle) {
            let start = offset + pos;
            let end = start + needle.len();
            if has_ident_boundary(haystack, start, end) {
                return true;
            }
            let step = haystack[start..].chars().next().map_or(1, char::len_utf8);
            offset = start + step;
        }
        false
    } else if haystack.is_ascii() && needle.is_ascii() {
        if haystack.eq_ignore_ascii_case(needle) {
            return true;
        }
        let hay_bytes = haystack.as_bytes();
        let needle_bytes = needle.as_bytes();
        for start in 0..=hay_bytes.len() - needle_bytes.len() {
            let end = start + needle_bytes.len();
            if hay_bytes[start..end].eq_ignore_ascii_case(needle_bytes)
                && has_ident_boundary(haystack, start, end)
            {
                return true;
            }
        }
        false
    } else {
        let hay_lo = haystack.to_lowercase();
        let needle_lo = needle.to_lowercase();
        contains_whole_token(&hay_lo, &needle_lo, true)
    }
}

fn matches_symbol_token(sym_name: &str, token: &str, case_sensitive: bool) -> bool {
    if token.is_empty() {
        return false;
    }
    let (full, bare) = normalize_symbol_name_for_match(sym_name);
    contains_whole_token(token, sym_name, case_sensitive)
        || (full != sym_name && contains_whole_token(token, &full, case_sensitive))
        || (bare != full && bare != sym_name && contains_whole_token(token, &bare, case_sensitive))
}

fn flatten_symbols(symbols: &[OutlineSymbol], depth: usize, out: &mut Vec<IndexedOutlineSymbol>) {
    for sym in symbols {
        out.push(IndexedOutlineSymbol {
            name: sym.name.clone(),
            kind: sym.kind.clone(),
            start_line: sym.start_line,
            end_line: sym.end_line,
            depth,
            decl_line: sym.decl_line_or_start(),
        });
        if !sym.children.is_empty() {
            flatten_symbols(&sym.children, depth + 1, out);
        }
    }
}

fn compare_narrowest(a: &IndexedOutlineSymbol, b: &IndexedOutlineSymbol) -> std::cmp::Ordering {
    a.end_line
        .saturating_sub(a.start_line)
        .cmp(&b.end_line.saturating_sub(b.start_line))
        .then_with(|| b.depth.cmp(&a.depth))
        .then_with(|| b.start_line.cmp(&a.start_line))
}

pub(crate) fn classify_matched_line(
    line: &mut SearchLine,
    symbols: &[IndexedOutlineSymbol],
    query: &SearchQuery,
    line_regex: Option<&Regex>,
) -> bool {
    let first_token: &str = match query.query_type {
        SearchQueryType::Text => &query.pattern,
        _ => match (line.match_start, line.match_end) {
            (Some(s), Some(e))
                if e > s
                    && e <= line.text.len()
                    && line.text.is_char_boundary(s)
                    && line.text.is_char_boundary(e) =>
            {
                &line.text[s..e]
            }
            _ => "",
        },
    };

    let line_num = line.line_number;
    let mut best_enclosing: Option<&IndexedOutlineSymbol> = None;
    let mut best_def: Option<&IndexedOutlineSymbol> = None;
    let mut has_decl_on_line = false;

    for entry in symbols {
        if entry.start_line <= line_num && line_num <= entry.end_line {
            if best_enclosing.is_none_or(|cur| compare_narrowest(entry, cur).is_lt()) {
                best_enclosing = Some(entry);
            }
            if entry.decl_line == line_num {
                has_decl_on_line = true;
                if matches_symbol_token(&entry.name, first_token, query.case_sensitive)
                    && best_def.is_none_or(|cur| compare_narrowest(entry, cur).is_lt())
                {
                    best_def = Some(entry);
                }
            }
        }
    }

    // Check additional matches on a declaration line in case an earlier match precedes the declared name.
    if best_def.is_none() && has_decl_on_line {
        let mut extra_tokens: Vec<&str> = Vec::new();
        if query.query_type == SearchQueryType::Regex
            && let Some(re) = line_regex
        {
            extra_tokens.extend(re.find_iter(&line.text).skip(1).map(|m| m.as_str()));
        } else if !line.extra_match_spans.is_empty() {
            for &(s, e) in &line.extra_match_spans {
                if e > s
                    && e <= line.text.len()
                    && line.text.is_char_boundary(s)
                    && line.text.is_char_boundary(e)
                {
                    extra_tokens.push(&line.text[s..e]);
                }
            }
        }
        if !extra_tokens.is_empty() {
            for entry in symbols {
                if entry.start_line <= line_num
                    && line_num <= entry.end_line
                    && entry.decl_line == line_num
                    && extra_tokens
                        .iter()
                        .any(|tok| matches_symbol_token(&entry.name, tok, query.case_sensitive))
                    && best_def.is_none_or(|cur| compare_narrowest(entry, cur).is_lt())
                {
                    best_def = Some(entry);
                }
            }
        }
    }

    if let Some(def_sym) = best_def {
        line.annotation = Some(EnclosingTag::Def {
            kind: def_sym.kind.clone(),
            name: def_sym.name.clone(),
            start_line: def_sym.start_line,
            end_line: def_sym.end_line,
        });
        return true;
    }

    if let Some(inner) = best_enclosing {
        line.annotation = Some(EnclosingTag::RefIn {
            kind: inner.kind.clone(),
            name: inner.name.clone(),
            start_line: inner.start_line,
            end_line: inner.end_line,
        });
    } else {
        line.annotation = Some(EnclosingTag::TopRef);
    }
    false
}

pub(crate) fn flatten_outline_symbols(raw_symbols: &[OutlineSymbol]) -> Vec<IndexedOutlineSymbol> {
    let mut flat = Vec::new();
    flatten_symbols(raw_symbols, 0, &mut flat);
    flat
}

pub(crate) fn extract_indexed_symbols_from_source(
    abs_path: &Path,
    source: &str,
    analyzer: &dyn AstAnalyzer,
) -> Vec<IndexedOutlineSymbol> {
    let raw_symbols = analyzer.extract_symbols_from_str(abs_path, source);
    flatten_outline_symbols(&raw_symbols)
}

pub(crate) fn build_query_line_regex(query: &SearchQuery, include_text: bool) -> Option<Regex> {
    if query.multiline {
        return None;
    }
    let pattern = match query.query_type {
        SearchQueryType::Regex => query.pattern.clone(),
        SearchQueryType::Text if include_text => regex::escape(&query.pattern),
        _ => return None,
    };
    RegexBuilder::new(&pattern)
        .case_insensitive(!query.case_sensitive)
        .multi_line(true)
        .crlf(true)
        .build()
        .ok()
}

pub fn annotate_enclosing_matches(
    query: &SearchQuery,
    res: &mut TextSearchResult,
    analyzer: &dyn AstAnalyzer,
    caches: &AstCaches,
) -> (usize, usize) {
    let line_regex = build_query_line_regex(query, false);
    res.files
        .par_iter_mut()
        .map(|fm| {
            let entry = caches.entry(&fm.abs_path, query.encoding);
            let loaded_symbols = entry.symbols(&fm.abs_path, query.encoding, analyzer);
            if loaded_symbols.is_none() && analyzer.is_supported_path(&fm.abs_path) {
                return (0, 0);
            }
            let symbols = loaded_symbols.as_deref().map_or(&[][..], Vec::as_slice);
            let (mut defs, mut refs) = (0usize, 0usize);
            for line in &mut fm.lines {
                if !line.is_match {
                    continue;
                }
                if classify_matched_line(line, symbols, query, line_regex.as_ref()) {
                    defs += 1;
                } else {
                    refs += 1;
                }
            }
            (defs, refs)
        })
        .reduce(|| (0, 0), |(d1, r1), (d2, r2)| (d1 + d2, r1 + r2))
}
