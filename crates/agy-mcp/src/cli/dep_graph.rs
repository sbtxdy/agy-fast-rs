//! `agy-fast dep-graph` CLI subcommand adapter.

use super::common::{
    CliOutcome, CommonCliFlags, parse_enum_flag, parse_int_flag, resolve_cli_cwd, split_flag,
    take_value,
};
use super::help::subcommand_help_text;
use agy_analyze::{
    DEFAULT_DEP_GRAPH_DEPTH, DepDirection, DepGraphRequest, MAX_DEP_GRAPH_DEPTH,
    MIN_DEP_GRAPH_DEPTH, parse_dep_graph_from_json, run_dep_graph_request,
};
use agy_outline::TreeSitterAstAnalyzer;
use serde_json::Value;
use std::sync::Arc;

pub(crate) async fn run_dep_graph_cli(
    args: &[String],
    stdin_override: Option<&str>,
) -> Result<CliOutcome, CliOutcome> {
    let mut paths: Vec<String> = Vec::new();
    let mut direction: Option<DepDirection> = None;
    let mut depth: Option<usize> = None;
    let mut detect_cycles: Option<bool> = None;
    let mut include_external = false;
    let mut common = CommonCliFlags::new();
    let mut after_double_dash = false;
    let mut i = 0;

    while i < args.len() {
        if after_double_dash {
            paths.push(args[i].clone());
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
                return Ok(CliOutcome::ok(
                    subcommand_help_text("dep-graph").unwrap_or(""),
                ));
            }
            "-d" | "--direction" => {
                let raw = take_value(args, &mut i, inline_val, flag)?;
                direction = Some(parse_enum_flag(&raw, "direction", "both, deps, rdeps")?);
            }
            "--depth" => {
                let raw = take_value(args, &mut i, inline_val, "--depth")?;
                depth = Some(parse_int_flag(
                    &raw,
                    "--depth",
                    MIN_DEP_GRAPH_DEPTH,
                    MAX_DEP_GRAPH_DEPTH,
                )?);
            }
            "--no-cycles" => detect_cycles = Some(false),
            "--cycles" => detect_cycles = Some(true),
            "--external" | "--include-external" => include_external = true,
            _ if common.try_parse_flag(flag, inline_val, args, &mut i, true, true)? => {}
            other if other.starts_with('-') => {
                return Err(CliOutcome::usage_err(format!(
                    "Error: unknown option '{other}' for `dep-graph`. Run `agy-fast dep-graph --help`."
                )));
            }
            pos => paths.push(pos.to_string()),
        }
        i += 1;
    }

    let (mut request, json_cwd) = if common.wants_json(!paths.is_empty(), stdin_override) {
        if !paths.is_empty() {
            return Err(CliOutcome::usage_err(
                "Error: do not mix positional file paths with --json-file / --json-stdin.",
            ));
        }
        let (payload, json_cwd) = common
            .load_json_object(
                stdin_override,
                "dep-graph",
                Some("paths"),
                None,
                "Error: `dep-graph` JSON input must be an object ({paths,...}) or array of paths.",
            )
            .await?;
        let req = match parse_dep_graph_from_json(&Value::Object(payload)) {
            Ok(req) => req,
            Err(err_out) => return Ok(CliOutcome::from_tool_output(err_out)),
        };
        (req, json_cwd)
    } else {
        if paths.is_empty() {
            return Err(CliOutcome::usage_err(
                "Error: provide at least one file or directory path (or --json-file / --json-stdin). Run `agy-fast dep-graph --help`.",
            ));
        }
        (
            DepGraphRequest {
                paths,
                direction: DepDirection::Both,
                depth: DEFAULT_DEP_GRAPH_DEPTH,
                detect_cycles: true,
                include_external: false,
                max_chars: None,
            },
            None,
        )
    };

    if let Some(dir) = direction {
        request.direction = dir;
    }
    if let Some(d) = depth {
        request.depth = d;
    }
    if let Some(dc) = detect_cycles {
        request.detect_cycles = dc;
    }
    if include_external {
        request.include_external = true;
    }
    if let Some(mc) = common.max_chars {
        request.max_chars = Some(mc);
    }

    let base_cwd = resolve_cli_cwd(common.cwd.as_deref(), json_cwd.as_deref())?;
    let out = run_dep_graph_request(
        request,
        &base_cwd,
        common.runtime_config(),
        Arc::new(TreeSitterAstAnalyzer),
    )
    .await;
    Ok(CliOutcome::from_tool_output(out))
}
