//! Input parsing, typed query schema, validation, and host-corruption diagnostics.

pub mod json;
pub mod types;

pub use json::{format_query_header, parse_batch_queries, parse_single_query};
pub use types::{
    BatchSearchRequest, DEFAULT_MAX_LINE_CHARS, DEFAULT_MAX_RESULTS, EnclosingRole, GlobKind,
    MAX_CONTEXT_LINES, MAX_MAX_DEPTH, MAX_MAX_LINE_CHARS, MAX_MAX_RESULTS, MAX_QUERIES_PER_CALL,
    MIN_MAX_DEPTH, MIN_MAX_LINE_CHARS, MIN_MAX_RESULTS, OutputMode, SearchQuery, SearchQueryType,
    SortBy,
};

use agyrs_core::args::with_validation_example;
use agyrs_core::encoding::RequestedEncoding;
use types::encoding_cache_key;

pub const EXAMPLE_BATCH_SEARCH: &str =
    r#"{"cwd":"C:\\path\\to\\repo","queries":[{"type":"text","pattern":"foo"}]}"#;

pub fn format_parsed_query_header(index: usize, query: &SearchQuery) -> String {
    let type_label = query.query_type.as_str();
    let path_suffix = match query.path.as_deref() {
        Some(s) if !s.is_empty() => format!(" (in {s})"),
        _ => String::new(),
    };
    format!(
        "## Query {} [{type_label}] {}{path_suffix}",
        index + 1,
        query.pattern
    )
}

pub fn validate_and_normalize_query(mut query: SearchQuery) -> Result<SearchQuery, String> {
    if query.pattern.is_empty() {
        return Err(with_validation_example(
            "Query 'pattern' must be a non-empty string",
            EXAMPLE_BATCH_SEARCH,
        ));
    }
    if query.word_boundary && query.query_type == SearchQueryType::Regex {
        return Err(
            "wordBoundary is only supported for type: \"text\" queries (for regex queries, include explicit boundaries such as \\b in pattern)"
                .to_string(),
        );
    }
    if query.kind != GlobKind::File && query.query_type != SearchQueryType::Glob {
        return Err("kind is only supported for type: \"glob\" queries".to_string());
    }
    if query.path.as_deref().is_some_and(str::is_empty) {
        query.path = None;
    }
    if query.glob.as_deref().is_some_and(str::is_empty) {
        query.glob = None;
    }
    if query
        .file_type
        .as_deref()
        .is_some_and(|s| s.trim().is_empty())
    {
        query.file_type = None;
    }
    if query.query_type == SearchQueryType::Glob
        && query.kind == GlobKind::Directory
        && query.file_type.is_some()
    {
        return Err("fileType is not supported with kind: \"directory\"".to_string());
    }
    if let Some(depth) = query.max_depth {
        if query.query_type == SearchQueryType::Git {
            return Err("maxDepth is not supported for type: \"git\" queries".to_string());
        }
        if !(MIN_MAX_DEPTH..=MAX_MAX_DEPTH).contains(&depth) {
            return Err(format!(
                "maxDepth must be between {MIN_MAX_DEPTH} and {MAX_MAX_DEPTH} (got {depth})"
            ));
        }
    }
    if query.encoding_label.is_none() && query.encoding != RequestedEncoding::Auto {
        query.encoding_label = Some(encoding_cache_key(query.encoding).to_string());
    }
    query.enclosing |= query.enclosing_role != EnclosingRole::All;
    query.context_lines = query.context_lines.min(MAX_CONTEXT_LINES);
    query.max_results = query.max_results.clamp(MIN_MAX_RESULTS, MAX_MAX_RESULTS);
    query.max_line_chars = query
        .max_line_chars
        .clamp(MIN_MAX_LINE_CHARS, MAX_MAX_LINE_CHARS);
    Ok(query)
}
