//! `agy-fast search` CLI subcommand adapter.

use super::common::{
    CliOutcome, CommonCliFlags, join_git_tokens, parse_encoding_flag, parse_enum_flag,
    parse_int_flag, resolve_cli_cwd, split_flag, take_value,
};
use super::help::subcommand_help_text;
use agy_core::encoding::RequestedEncoding;
use agy_outline::TreeSitterAstAnalyzer;
use agy_search::{
    BatchSearchRequest, EnclosingRole, GlobKind, MAX_CONTEXT_LINES, MAX_MAX_DEPTH,
    MAX_MAX_LINE_CHARS, MAX_MAX_RESULTS, MIN_MAX_DEPTH, MIN_MAX_LINE_CHARS, MIN_MAX_RESULTS,
    OutputMode, SearchQuery, SearchQueryType, SortBy, run_batch_search, run_batch_search_request,
};
use serde_json::{Value, json};
use std::sync::Arc;

pub(crate) async fn run_search_cli(
    args: &[String],
    stdin_override: Option<&str>,
) -> Result<CliOutcome, CliOutcome> {
    let mut query_type: Option<String> = None;
    let mut path_filter: Option<String> = None;
    let mut globs: Vec<String> = Vec::new();
    let mut kind: Option<String> = None;
    let mut file_type: Option<String> = None;
    let mut output_mode: Option<String> = None;
    let mut sort_by: Option<String> = None;
    let mut case_sensitive: Option<bool> = None;
    let mut multiline = false;
    let mut context_lines: Option<usize> = None;
    let mut max_results: Option<usize> = None;
    let mut max_line_chars: Option<usize> = None;
    let mut max_depth: Option<usize> = None;
    let mut include_ignored = false;
    let mut with_stats = false;
    let mut encoding: Option<String> = None;
    let mut word_boundary = false;
    let mut enclosing = false;
    let mut enclosing_role: Option<String> = None;
    let mut exclude_comments = false;
    let mut exclude_strings = false;

    let mut common = CommonCliFlags::new();
    let mut positionals: Vec<String> = Vec::new();
    let mut after_double_dash = false;
    let mut i = 0;

    while i < args.len() {
        if after_double_dash
            || (query_type
                .as_deref()
                .is_some_and(|t| t.eq_ignore_ascii_case("git"))
                && !positionals.is_empty())
        {
            positionals.push(args[i].clone());
            i += 1;
            continue;
        }
        if args[i] == "--" {
            after_double_dash = true;
            i += 1;
            continue;
        }

        let (flag, inline_val) = split_flag(&args[i]);
        match flag {
            "-h" | "--help" => {
                return Ok(CliOutcome::ok(subcommand_help_text("search").unwrap_or("")));
            }
            "-t" | "--type" => query_type = Some(take_value(args, &mut i, inline_val, flag)?),
            "-p" | "--path" => path_filter = Some(take_value(args, &mut i, inline_val, flag)?),
            "-g" | "--glob" => globs.push(take_value(args, &mut i, inline_val, flag)?),
            "--kind" => kind = Some(take_value(args, &mut i, inline_val, "--kind")?),
            "--file-type" => {
                file_type = Some(take_value(args, &mut i, inline_val, "--file-type")?);
            }
            "-m" | "--mode" | "--output-mode" => {
                output_mode = Some(take_value(args, &mut i, inline_val, flag)?);
            }
            "--sort" | "--sort-by" => {
                sort_by = Some(take_value(args, &mut i, inline_val, flag)?);
            }
            "-i" | "--ignore-case" => case_sensitive = Some(false),
            "-s" | "--case-sensitive" => case_sensitive = Some(true),
            "-U" | "--multiline" => multiline = true,
            "-C" | "--context" | "--context-lines" => {
                let raw = take_value(args, &mut i, inline_val, flag)?;
                context_lines = Some(parse_int_flag(&raw, flag, 0, MAX_CONTEXT_LINES)?);
            }
            "--max-results" => {
                let raw = take_value(args, &mut i, inline_val, "--max-results")?;
                max_results = Some(parse_int_flag(
                    &raw,
                    "--max-results",
                    MIN_MAX_RESULTS,
                    MAX_MAX_RESULTS,
                )?);
            }
            "--max-line-chars" => {
                let raw = take_value(args, &mut i, inline_val, "--max-line-chars")?;
                max_line_chars = Some(parse_int_flag(
                    &raw,
                    "--max-line-chars",
                    MIN_MAX_LINE_CHARS,
                    MAX_MAX_LINE_CHARS,
                )?);
            }
            "--max-depth" => {
                let raw = take_value(args, &mut i, inline_val, "--max-depth")?;
                max_depth = Some(parse_int_flag(
                    &raw,
                    "--max-depth",
                    MIN_MAX_DEPTH,
                    MAX_MAX_DEPTH,
                )?);
            }
            "--include-ignored" => include_ignored = true,
            "--with-stats" => with_stats = true,
            "--encoding" => encoding = Some(take_value(args, &mut i, inline_val, "--encoding")?),
            "-w" | "--word" | "--word-boundary" => word_boundary = true,
            "--enclosing" => enclosing = true,
            "--role" | "--enclosing-role" => {
                enclosing_role = Some(take_value(args, &mut i, inline_val, flag)?);
            }
            "--no-comments" | "--exclude-comments" => exclude_comments = true,
            "--no-strings" | "--exclude-strings" => exclude_strings = true,
            "--code-only" => {
                exclude_comments = true;
                exclude_strings = true;
            }
            _ if common.try_parse_flag(flag, inline_val, args, &mut i, true, true)? => {}
            other if other.starts_with('-') => {
                return Err(CliOutcome::usage_err(format!(
                    "Error: unknown option '{other}' for `search`. Run `agy-fast search --help`."
                )));
            }
            pos => positionals.push(pos.to_string()),
        }
        i += 1;
    }

    let config = common.runtime_config();
    let analyzer = Arc::new(TreeSitterAstAnalyzer);

    let has_query_flags = query_type.is_some()
        || path_filter.is_some()
        || !globs.is_empty()
        || kind.is_some()
        || file_type.is_some()
        || output_mode.is_some()
        || sort_by.is_some()
        || case_sensitive.is_some()
        || multiline
        || context_lines.is_some()
        || max_results.is_some()
        || max_line_chars.is_some()
        || max_depth.is_some()
        || include_ignored
        || with_stats
        || encoding.is_some()
        || word_boundary
        || enclosing
        || enclosing_role.is_some()
        || exclude_comments
        || exclude_strings;

    if common.wants_json(!positionals.is_empty(), stdin_override) {
        if !positionals.is_empty() {
            return Err(CliOutcome::usage_err(
                "Error: do not mix positional pattern with --json-file / --json-stdin.",
            ));
        }
        if has_query_flags {
            return Err(CliOutcome::usage_err(
                "Error: query-level CLI flags (e.g. --type, --mode, --path, --code-only) cannot be mixed with --json-file / --json-stdin; put per-query options inside the JSON payload (only --cwd, --max-chars, --max-bytes, --timeout apply globally).",
            ));
        }
        let (mut payload, json_cwd) = common
            .load_json_object(
                stdin_override,
                "search",
                Some("queries"),
                Some(("queries", "pattern")),
                "Error: `search` JSON input must be {queries:[...]}, a query array, or a single query object.",
            )
            .await?;
        if let Some(mc) = common.max_chars {
            payload.insert("maxChars".to_string(), json!(mc));
        }
        let base_cwd = resolve_cli_cwd(common.cwd.as_deref(), json_cwd.as_deref())?;
        let out = run_batch_search(Value::Object(payload), &base_cwd, config, analyzer).await;
        return Ok(CliOutcome::from_tool_output(out));
    }

    if positionals.is_empty() {
        return Err(CliOutcome::usage_err(
            "Error: missing search <PATTERN> (or pass --json-file / --json-stdin). Run `agy-fast search --help`.",
        ));
    }

    let parsed_type: SearchQueryType = match query_type.as_deref() {
        None => SearchQueryType::Text,
        Some(raw) => parse_enum_flag(raw, "query type", "text, regex, glob, git")?,
    };
    let pattern = if parsed_type == SearchQueryType::Git {
        join_git_tokens(&positionals)
    } else if positionals.len() > 1 {
        return Err(CliOutcome::usage_err(format!(
            "Error: unexpected extra argument '{}'. Use -p/--path to restrict a directory or --json-stdin for batch queries.",
            positionals[1]
        )));
    } else {
        positionals[0].clone()
    };

    let parsed_kind: GlobKind = match kind.as_deref() {
        None => GlobKind::File,
        Some(raw) => parse_enum_flag(raw, "kind", "file, directory, all")?,
    };
    let parsed_mode: OutputMode = match output_mode.as_deref() {
        None => OutputMode::Content,
        Some(raw) => parse_enum_flag(
            raw,
            "outputMode",
            "content, files_with_matches, count, summary",
        )?,
    };
    let parsed_sort: SortBy = match sort_by.as_deref() {
        None => SortBy::Path,
        Some(raw) => parse_enum_flag(raw, "sortBy", "path, mtime")?,
    };
    let parsed_role: EnclosingRole = match enclosing_role.as_deref() {
        None => EnclosingRole::All,
        Some(raw) => parse_enum_flag(raw, "enclosingRole", "all, def, ref")?,
    };
    let (parsed_enc, enc_label) = match encoding.as_deref() {
        None => (RequestedEncoding::Auto, None),
        Some(raw) => {
            let (enc, label) = parse_encoding_flag(raw)?;
            (enc, Some(label))
        }
    };

    let mut query = SearchQuery::new(parsed_type, pattern);
    query.path = path_filter;
    if !globs.is_empty() {
        query.glob = Some(globs.join(","));
    }
    query.kind = parsed_kind;
    query.file_type = file_type;
    query.multiline = multiline;
    query.output_mode = parsed_mode;
    query.sort_by = parsed_sort;
    if let Some(cs) = case_sensitive {
        query.case_sensitive = cs;
    }
    if let Some(c) = context_lines {
        query.context_lines = c;
    }
    if let Some(mr) = max_results {
        query.max_results = mr;
    }
    if let Some(mlc) = max_line_chars {
        query.max_line_chars = mlc;
    }
    query.max_depth = max_depth;
    query.include_ignored = include_ignored;
    query.with_stats = with_stats;
    query.encoding = parsed_enc;
    query.encoding_label = enc_label;
    query.word_boundary = word_boundary;
    query.enclosing = enclosing || parsed_role != EnclosingRole::All;
    query.enclosing_role = parsed_role;
    query.exclude_comments = exclude_comments;
    query.exclude_strings = exclude_strings;

    let base_cwd = resolve_cli_cwd(common.cwd.as_deref(), None)?;
    let req = BatchSearchRequest {
        queries: vec![query],
        max_chars: common.max_chars,
    };
    let out = run_batch_search_request(req, &base_cwd, config, analyzer).await;
    Ok(CliOutcome::from_tool_output(out))
}
