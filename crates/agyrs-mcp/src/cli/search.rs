//! `agyrs search` CLI subcommand adapter.

use super::help::subcommand_help_text;
use super::options::{
    CliOutcome, CommonCliFlags, join_git_tokens, parse_encoding_flag, parse_enum_flag,
    parse_int_flag, resolve_cli_cwd, split_flag, take_value, unknown_option_error,
};
use agyrs_core::encoding::RequestedEncoding;
use agyrs_outline::TreeSitterAstAnalyzer;
use agyrs_search::{
    BatchSearchRequest, EnclosingRole, GlobKind, MAX_CONTEXT_LINES, MAX_MAX_DEPTH,
    MAX_MAX_LINE_CHARS, MAX_MAX_RESULTS, MIN_MAX_DEPTH, MIN_MAX_LINE_CHARS, MIN_MAX_RESULTS,
    OutputMode, SearchQuery, SearchQueryType, SortBy, run_batch_search, run_batch_search_request,
};
use serde_json::{Map, Value, json};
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
                return Err(unknown_option_error("search", other));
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
        payload.insert(
            "cwd".to_string(),
            Value::String(base_cwd.to_string_lossy().into_owned()),
        );
        if let Some(out) = crate::ipc::try_forward_tool(
            "batch_search",
            &payload,
            &base_cwd,
            config.inline_max_bytes,
            config.call_timeout_secs,
            common.no_ipc,
        )
        .await
        {
            return Ok(CliOutcome::from_tool_output(out));
        }
        let out = run_batch_search(Value::Object(payload), &base_cwd, config, analyzer).await;
        return Ok(CliOutcome::from_tool_output(out));
    }

    if positionals.is_empty() {
        return Err(CliOutcome::usage_err(
            "Error: missing search <PATTERN> (or pass --json-file / --json-stdin). Run `agyrs search --help`.",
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
    query.case_sensitive = case_sensitive.unwrap_or(parsed_type != SearchQueryType::Glob);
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
    if !common.no_ipc {
        let mut q_obj = Map::new();
        q_obj.insert("type".to_string(), json!(query.query_type.as_str()));
        q_obj.insert("pattern".to_string(), json!(query.pattern));
        if let Some(ref p) = query.path {
            q_obj.insert("path".to_string(), json!(p));
        }
        if let Some(ref g) = query.glob {
            q_obj.insert("glob".to_string(), json!(g));
        }
        let kind_str = match query.kind {
            GlobKind::File => "file",
            GlobKind::Directory => "directory",
            GlobKind::All => "all",
        };
        q_obj.insert("kind".to_string(), json!(kind_str));
        if let Some(d) = query.max_depth {
            q_obj.insert("maxDepth".to_string(), json!(d));
        }
        if query.multiline {
            q_obj.insert("multiline".to_string(), json!(true));
        }
        let mode_str = match query.output_mode {
            OutputMode::Content => "content",
            OutputMode::FilesWithMatches => "files_with_matches",
            OutputMode::Count => "count",
            OutputMode::Summary => "summary",
        };
        q_obj.insert("outputMode".to_string(), json!(mode_str));
        if let Some(ref ft) = query.file_type {
            q_obj.insert("fileType".to_string(), json!(ft));
        }
        let sort_str = match query.sort_by {
            SortBy::Path => "path",
            SortBy::Mtime => "mtime",
        };
        q_obj.insert("sortBy".to_string(), json!(sort_str));
        q_obj.insert("caseSensitive".to_string(), json!(query.case_sensitive));
        q_obj.insert("contextLines".to_string(), json!(query.context_lines));
        q_obj.insert("maxResults".to_string(), json!(query.max_results));
        q_obj.insert("maxLineChars".to_string(), json!(query.max_line_chars));
        if query.include_ignored {
            q_obj.insert("includeIgnored".to_string(), json!(true));
        }
        if query.with_stats {
            q_obj.insert("withStats".to_string(), json!(true));
        }
        if let Some(ref enc) = query.encoding_label {
            q_obj.insert("encoding".to_string(), json!(enc));
        }
        if query.word_boundary {
            q_obj.insert("wordBoundary".to_string(), json!(true));
        }
        if query.enclosing {
            q_obj.insert("enclosing".to_string(), json!(true));
        }
        let role_str = match query.enclosing_role {
            EnclosingRole::All => "all",
            EnclosingRole::Def => "def",
            EnclosingRole::Ref => "ref",
        };
        if query.enclosing || query.enclosing_role != EnclosingRole::All {
            q_obj.insert("enclosingRole".to_string(), json!(role_str));
        }
        if query.exclude_comments {
            q_obj.insert("excludeComments".to_string(), json!(true));
        }
        if query.exclude_strings {
            q_obj.insert("excludeStrings".to_string(), json!(true));
        }
        let mut ipc_args = Map::new();
        ipc_args.insert(
            "cwd".to_string(),
            Value::String(base_cwd.to_string_lossy().into_owned()),
        );
        ipc_args.insert(
            "queries".to_string(),
            Value::Array(vec![Value::Object(q_obj)]),
        );
        if let Some(mc) = common.max_chars {
            ipc_args.insert("maxChars".to_string(), json!(mc));
        }
        if let Some(out) = crate::ipc::try_forward_tool(
            "batch_search",
            &ipc_args,
            &base_cwd,
            config.inline_max_bytes,
            config.call_timeout_secs,
            common.no_ipc,
        )
        .await
        {
            return Ok(CliOutcome::from_tool_output(out));
        }
    }
    let req = BatchSearchRequest {
        queries: vec![query],
        max_chars: common.max_chars,
    };
    let out = run_batch_search_request(req, &base_cwd, config, analyzer).await;
    Ok(CliOutcome::from_tool_output(out))
}
