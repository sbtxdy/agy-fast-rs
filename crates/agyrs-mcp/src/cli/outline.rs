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
use serde_json::{Map, Value, json};

pub(crate) async fn run_outline_cli(
    args: &[String],
    stdin_override: Option<&str>,
) -> Result<CliOutcome, CliOutcome> {
    let mut paths: Vec<String> = Vec::new();
    let mut filter: Option<String> = None;
    let mut symbols: Vec<String> = Vec::new();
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
            "-s" | "--symbol" | "--symbols" => {
                let raw = take_value(args, &mut i, inline_val, flag)?;
                let mut parsed_any = false;
                for part in raw.split(',') {
                    let trimmed = part.trim();
                    if !trimmed.is_empty() {
                        symbols.push(trimmed.to_string());
                        parsed_any = true;
                    }
                }
                if !parsed_any {
                    return Err(CliOutcome::usage_err(format!(
                        "Error: '{flag}' requires at least one symbol name (e.g. 'Session::dispatch,main')."
                    )));
                }
            }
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

    let (mut request, json_cwd, mut ipc_payload) = if common
        .wants_json(!paths.is_empty(), stdin_override)
    {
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
        common.raise_default_max_bytes_for_json_max_chars(&payload);
        let req = match parse_quick_outline_from_json(&Value::Object(payload.clone())) {
            Ok(req) => req,
            Err(err_out) => return Ok(CliOutcome::from_tool_output(err_out)),
        };
        (req, json_cwd, payload)
    } else {
        if paths.is_empty() {
            return Err(CliOutcome::usage_err(
                "Error: provide at least one file path or directory (or --json-file / --json-stdin). Run `agyrs outline --help`.",
            ));
        }
        let mut map = Map::new();
        map.insert("paths".to_string(), json!(paths));
        (
            QuickOutlineRequest {
                paths,
                filter: None,
                symbols: None,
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
            map,
        )
    };

    if let Some(f) = filter {
        ipc_payload.insert("filter".to_string(), json!(f));
        request.filter = Some(f);
    }
    if !symbols.is_empty() {
        ipc_payload.insert("symbols".to_string(), json!(symbols));
        request.symbols = Some(symbols);
    }
    if !kinds.is_empty() {
        ipc_payload.insert("kinds".to_string(), json!(kinds.join(",")));
        request.kinds = Some(kinds);
    }
    if let Some(s) = start_line {
        ipc_payload.insert("startLine".to_string(), json!(s));
        request.start_line = Some(s);
    }
    if let Some(e) = end_line {
        ipc_payload.insert("endLine".to_string(), json!(e));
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
        ipc_payload.insert("exportedOnly".to_string(), json!(exp));
        request.exported_only = Some(exp);
    }
    if include_body {
        ipc_payload.insert("includeBody".to_string(), json!(true));
    }
    if signatures {
        ipc_payload.insert("signatures".to_string(), json!(true));
    }
    if let Some(v) = view {
        let view_str = match v {
            OutlineRenderMode::Auto => "auto",
            OutlineRenderMode::Names => "names",
            OutlineRenderMode::Standard => "standard",
            OutlineRenderMode::Signatures => "standard",
            OutlineRenderMode::IncludeBody => "standard",
        };
        ipc_payload.insert("view".to_string(), json!(view_str));
    }
    request.apply_mode_flags(include_body, signatures, view);
    if let Some(enc) = parsed_encoding {
        if let Some(ref raw_enc) = encoding {
            ipc_payload.insert(
                "encoding".to_string(),
                json!(raw_enc.trim().to_ascii_lowercase()),
            );
        }
        request.encoding = enc;
    }
    if let Some(mc) = common.max_chars {
        ipc_payload.insert("maxChars".to_string(), json!(mc));
        request.max_chars = Some(mc);
    }

    let base_cwd = resolve_cli_cwd(common.cwd.as_deref(), json_cwd.as_deref())?;
    let runtime_cfg = common.runtime_config();
    ipc_payload.insert(
        "cwd".to_string(),
        Value::String(base_cwd.to_string_lossy().into_owned()),
    );
    if let Some(out) = crate::ipc::try_forward_tool(
        "quick_outline",
        &ipc_payload,
        &base_cwd,
        runtime_cfg.inline_max_bytes,
        runtime_cfg.call_timeout_secs,
        common.no_ipc,
    )
    .await
    {
        return Ok(CliOutcome::from_tool_output(out));
    }
    let out = run_quick_outline_request(request, &base_cwd, runtime_cfg).await;
    Ok(CliOutcome::from_tool_output(out))
}
