//! `agyrs outline` CLI subcommand adapter.

use super::help::subcommand_help_text;
use super::options::{
    CliOutcome, CommonCliFlags, parse_encoding_flag, parse_int_flag, resolve_cli_cwd, split_flag,
    take_value, unknown_option_error,
};
use agyrs_core::encoding::RequestedEncoding;
use agyrs_outline::{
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
    let mut kinds: Vec<String> = Vec::new();
    let mut view: Option<OutlineRenderMode> = None;
    let mut start_line: Option<usize> = None;
    let mut end_line: Option<usize> = None;
    let mut exported_only: Option<bool> = None;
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
            "-k" | "--kinds" | "--type" => {
                let raw = take_value(args, &mut i, inline_val, flag)?;
                let mut parsed_any = false;
                for part in raw.split(',') {
                    let trimmed = part.trim();
                    if !trimmed.is_empty() {
                        kinds.push(trimmed.to_string());
                        parsed_any = true;
                    }
                }
                if !parsed_any {
                    return Err(CliOutcome::usage_err(format!(
                        "Error: '{flag}' requires at least one symbol kind (e.g. 'struct,enum,fn')."
                    )));
                }
            }
            "--view" => {
                let raw = take_value(args, &mut i, inline_val, "--view")?;
                view = Some(match raw.trim().to_ascii_lowercase().as_str() {
                    "auto" => OutlineRenderMode::Auto,
                    "names" => OutlineRenderMode::Names,
                    "standard" => OutlineRenderMode::Standard,
                    other => {
                        return Err(CliOutcome::usage_err(format!(
                            "Error: invalid --view '{other}'. Expected: auto, names, standard."
                        )));
                    }
                });
            }
            "--start-line" => {
                let raw = take_value(args, &mut i, inline_val, "--start-line")?;
                start_line = Some(parse_int_flag(&raw, "--start-line", 1usize, usize::MAX)?);
            }
            "--end-line" => {
                let raw = take_value(args, &mut i, inline_val, "--end-line")?;
                end_line = Some(parse_int_flag(&raw, "--end-line", 1usize, usize::MAX)?);
            }
            "-e" | "--exported" | "--exported-only" => exported_only = Some(true),
            "--no-exported" => exported_only = Some(false),
            "--signatures" => signatures = true,
            "--include-body" | "--body" => include_body = true,
            "--encoding" => encoding = Some(take_value(args, &mut i, inline_val, "--encoding")?),
            _ if common.try_parse_flag(flag, inline_val, args, &mut i, true, false)? => {}
            other if other.starts_with('-') => {
                return Err(unknown_option_error("outline", other));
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
                "Error: `outline` JSON input must be an object ({paths,...}) or array of paths.",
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
                "Error: provide at least one file path or directory (or --json-file / --json-stdin). Run `agyrs outline --help`.",
            ));
        }
        (
            QuickOutlineRequest {
                paths,
                filter: None,
                kinds: None,
                start_line: None,
                end_line: None,
                exported_only: None,
                mode: OutlineRenderMode::Auto,
                precedence_note: None,
                encoding: RequestedEncoding::Auto,
                max_chars: None,
            },
            None,
        )
    };

    if let Some(f) = filter {
        request.filter = Some(f);
    }
    if !kinds.is_empty() {
        request.kinds = Some(kinds);
    }
    if let Some(s) = start_line {
        request.start_line = Some(s);
    }
    if let Some(e) = end_line {
        request.end_line = Some(e);
    }
    if let (Some(s), Some(e)) = (request.start_line, request.end_line)
        && s > e
    {
        return Err(CliOutcome::usage_err(format!(
            "Error: --start-line ({s}) cannot be greater than --end-line ({e})."
        )));
    }
    if let Some(exp) = exported_only {
        request.exported_only = Some(exp);
    }
    request.apply_mode_flags(include_body, signatures, view);
    if let Some(enc) = parsed_encoding {
        request.encoding = enc;
    }
    if let Some(mc) = common.max_chars {
        request.max_chars = Some(mc);
    }

    let base_cwd = resolve_cli_cwd(common.cwd.as_deref(), json_cwd.as_deref())?;
    let out = run_quick_outline_request(request, &base_cwd, common.runtime_config()).await;
    Ok(CliOutcome::from_tool_output(out))
}
