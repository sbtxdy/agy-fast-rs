//! `agy-fast outline` CLI subcommand adapter.

use super::common::{
    CliOutcome, CommonCliFlags, parse_encoding_flag, resolve_cli_cwd, split_flag, take_value,
};
use super::help::subcommand_help_text;
use agy_core::ToolRuntimeConfig;
use agy_core::encoding::RequestedEncoding;
use agy_outline::{
    OutlineRenderMode, QuickOutlineRequest, parse_quick_outline_from_json,
    run_quick_outline_request,
};
use serde_json::Value;

pub(crate) async fn run_outline_cli(
    args: &[String],
    stdin_override: Option<&str>,
) -> Result<CliOutcome, CliOutcome> {
    let mut paths: Vec<String> = Vec::new();
    let mut filter: Option<String> = None;
    let mut exported_only = false;
    let mut signatures = false;
    let mut include_body = false;
    let mut encoding: Option<String> = None;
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
                    subcommand_help_text("outline").unwrap_or(""),
                ));
            }
            "-f" | "--filter" => filter = Some(take_value(args, &mut i, inline_val, flag)?),
            "-e" | "--exported" | "--exported-only" => exported_only = true,
            "--signatures" => signatures = true,
            "--include-body" | "--body" => include_body = true,
            "--encoding" => encoding = Some(take_value(args, &mut i, inline_val, "--encoding")?),
            _ if common.try_parse_flag(flag, inline_val, args, &mut i, true, false)? => {}
            other if other.starts_with('-') => {
                return Err(CliOutcome::usage_err(format!(
                    "Error: unknown option '{other}' for `outline`. Run `agy-fast outline --help`."
                )));
            }
            pos => paths.push(pos.to_string()),
        }
        i += 1;
    }

    let parsed_encoding = match encoding.as_deref() {
        None => None,
        Some(raw) => Some(parse_encoding_flag(raw)?.0),
    };

    let (mut request, json_cwd) = if common.wants_json(!paths.is_empty(), stdin_override) {
        if !paths.is_empty() {
            return Err(CliOutcome::usage_err(
                "Error: do not mix positional file paths with --json-file / --json-stdin.",
            ));
        }
        let (payload, json_cwd) = common
            .load_json_object(
                stdin_override,
                "outline",
                Some("paths"),
                None,
                "Error: `outline` JSON input must be an object ({paths,...}) or array of file paths.",
            )
            .await?;
        let req = match parse_quick_outline_from_json(&Value::Object(payload)) {
            Ok(req) => req,
            Err(err_out) => return Ok(CliOutcome::from_tool_output(err_out)),
        };
        (req, json_cwd)
    } else {
        if paths.is_empty() {
            return Err(CliOutcome::usage_err(
                "Error: provide at least one file path (or --json-file / --json-stdin). Run `agy-fast outline --help`.",
            ));
        }
        (
            QuickOutlineRequest {
                paths,
                filter: None,
                exported_only: false,
                mode: OutlineRenderMode::Standard,
                encoding: RequestedEncoding::Auto,
                max_chars: None,
            },
            None,
        )
    };

    if let Some(f) = filter {
        request.filter = Some(f);
    }
    if exported_only {
        request.exported_only = true;
    }
    if include_body {
        request.mode = OutlineRenderMode::IncludeBody;
    } else if signatures {
        request.mode = OutlineRenderMode::Signatures;
    }
    if let Some(enc) = parsed_encoding {
        request.encoding = enc;
    }
    if let Some(mc) = common.max_chars {
        request.max_chars = Some(mc);
    }

    let base_cwd = resolve_cli_cwd(common.cwd.as_deref(), json_cwd.as_deref())?;
    let out = run_quick_outline_request(
        request,
        &base_cwd,
        ToolRuntimeConfig::with_inline_max_bytes(common.max_bytes),
    )
    .await;
    Ok(CliOutcome::from_tool_output(out))
}
