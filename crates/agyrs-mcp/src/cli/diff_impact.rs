//! `agyrs diff-impact` CLI subcommand adapter.

use super::help::subcommand_help_text;
use super::options::{
    CliOutcome, CommonCliFlags, parse_int_flag, resolve_cli_cwd, split_flag, take_value,
    unknown_option_error,
};
use agyrs_analyze::{
    DiffImpactRequest, MAX_CALLERS_PER_SYMBOL, MIN_CALLERS_PER_SYMBOL, parse_diff_impact_from_json,
    run_diff_impact_request,
};
use agyrs_outline::TreeSitterAstAnalyzer;
use serde_json::{Map, Value, json};
use std::sync::Arc;

pub(crate) async fn run_diff_impact_cli(
    args: &[String],
    stdin_override: Option<&str>,
) -> Result<CliOutcome, CliOutcome> {
    let mut base: Option<String> = None;
    let mut staged = false;
    let mut with_callers: Option<bool> = None;
    let mut max_callers: Option<usize> = None;
    let mut paths: Vec<String> = Vec::new();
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
                    subcommand_help_text("diff-impact").unwrap_or(""),
                ));
            }
            "--base" => base = Some(take_value(args, &mut i, inline_val, "--base")?),
            "--staged" | "--cached" => staged = true,
            "--with-callers" => with_callers = Some(true),
            "--no-callers" => with_callers = Some(false),
            "--max-callers" => {
                let raw = take_value(args, &mut i, inline_val, "--max-callers")?;
                max_callers = Some(parse_int_flag(
                    &raw,
                    "--max-callers",
                    MIN_CALLERS_PER_SYMBOL,
                    MAX_CALLERS_PER_SYMBOL,
                )?);
            }
            _ if common.try_parse_flag(flag, inline_val, args, &mut i, true, true)? => {}
            other if other.starts_with('-') => {
                return Err(unknown_option_error("diff-impact", other));
            }
            pos => paths.push(pos.to_string()),
        }
        i += 1;
    }

    let wants_json = common.json_file.is_some() || common.json_stdin;
    let (mut request, json_cwd) = if wants_json {
        if !paths.is_empty() {
            return Err(CliOutcome::usage_err(
                "Error: do not mix positional paths with --json-file / --json-stdin.",
            ));
        }
        let (map, json_cwd) = common
            .load_json_object(
                stdin_override,
                "diff-impact",
                None,
                None,
                "Error: `diff-impact` JSON input must be an object ({base?,staged?,paths?,...}).",
            )
            .await?;
        common.raise_default_max_bytes_for_json_max_chars(&map);
        let req = match parse_diff_impact_from_json(&Value::Object(map)) {
            Ok(req) => req,
            Err(err_out) => return Ok(CliOutcome::from_tool_output(err_out)),
        };
        (req, json_cwd)
    } else {
        (DiffImpactRequest::default(), None)
    };

    if let Some(b) = base {
        request.base = Some(b);
    }
    if staged {
        request.staged = true;
    }
    if let Some(wc) = with_callers {
        request.with_callers = wc;
    }
    if let Some(mc) = max_callers {
        request.max_callers_per_symbol = mc;
    }
    if !paths.is_empty() {
        request.paths = paths;
    }
    if let Some(mc) = common.max_chars {
        request.max_chars = Some(mc);
    }

    let base_cwd = resolve_cli_cwd(common.cwd.as_deref(), json_cwd.as_deref())?;
    let runtime_cfg = common.runtime_config();
    if !common.no_ipc {
        let mut ipc_args = Map::new();
        ipc_args.insert(
            "cwd".to_string(),
            Value::String(base_cwd.to_string_lossy().into_owned()),
        );
        if let Some(ref b) = request.base {
            ipc_args.insert("base".to_string(), json!(b));
        }
        if request.staged {
            ipc_args.insert("staged".to_string(), json!(true));
        }
        if !request.paths.is_empty() {
            ipc_args.insert("paths".to_string(), json!(request.paths));
        }
        ipc_args.insert("withCallers".to_string(), json!(request.with_callers));
        ipc_args.insert(
            "maxCallersPerSymbol".to_string(),
            json!(request.max_callers_per_symbol),
        );
        if let Some(mc) = request.max_chars {
            ipc_args.insert("maxChars".to_string(), json!(mc));
        }
        if let Some(out) = crate::ipc::try_forward_tool(
            "diff_impact",
            &ipc_args,
            &base_cwd,
            runtime_cfg.inline_max_bytes,
            runtime_cfg.call_timeout_secs,
            common.no_ipc,
        )
        .await
        {
            return Ok(CliOutcome::from_tool_output(out));
        }
    }
    let out = run_diff_impact_request(
        request,
        &base_cwd,
        runtime_cfg,
        Arc::new(TreeSitterAstAnalyzer),
    )
    .await;
    Ok(CliOutcome::from_tool_output(out))
}
