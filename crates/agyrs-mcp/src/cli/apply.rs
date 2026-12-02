//! `agyrs apply` CLI subcommand adapter.

use super::help::subcommand_help_text;
use super::options::{
    CLI_MAX_BYTES_CEILING, CliOutcome, CommonCliFlags, parse_enum_flag, parse_int_flag,
    resolve_cli_cwd, split_flag, take_value, unknown_option_error,
};
use agyrs_core::limits::{MCP_CALL_BUDGET_SEC, MIN_VERIFY_MAX_CHARS};
use agyrs_edits::{
    SyntaxCheckMode, VerifySpec, parse_apply_edits_from_json, run_apply_edits_request,
    run_apply_edits_request_with_read_only_dirs,
};
use agyrs_outline::TreeSitterAstAnalyzer;
use serde_json::{Map, Value, json};
use std::path::PathBuf;
use std::sync::Arc;

pub(crate) async fn run_apply_cli(
    args: &[String],
    stdin_override: Option<&str>,
) -> Result<CliOutcome, CliOutcome> {
    let mut common = CommonCliFlags::new();
    let mut dry_run = false;
    let mut best_effort = false;
    let mut show_diff = false;
    let mut syntax_check: Option<SyntaxCheckMode> = None;
    let mut rollback_on_verify_fail = false;
    let mut verify_cmd: Option<String> = None;
    let mut verify_cwd: Option<String> = None;
    let mut verify_timeout: Option<u64> = None;
    let mut max_verify_chars: Option<usize> = None;
    let mut read_only_dirs: Vec<PathBuf> = Vec::new();
    let mut i = 0;

    while i < args.len() {
        let (flag, inline_val) = split_flag(&args[i]);
        match flag {
            "-h" | "--help" => {
                return Ok(CliOutcome::ok(subcommand_help_text("apply").unwrap_or("")));
            }
            "--dry-run" => dry_run = true,
            "--best-effort" => best_effort = true,
            "--show-diff" => show_diff = true,
            "--syntax-check" => {
                let raw = take_value(args, &mut i, inline_val, "--syntax-check")?;
                syntax_check = Some(parse_enum_flag(
                    &raw,
                    "--syntax-check",
                    "off, warn, strict",
                )?);
            }
            "--no-syntax-check" => syntax_check = Some(SyntaxCheckMode::Off),
            "--rollback-on-verify-fail" => rollback_on_verify_fail = true,
            "--verify" => verify_cmd = Some(take_value(args, &mut i, inline_val, "--verify")?),
            "--verify-cwd" => {
                let raw = take_value(args, &mut i, inline_val, "--verify-cwd")?;
                if raw.trim().is_empty() {
                    return Err(CliOutcome::usage_err(
                        "Error: option '--verify-cwd' cannot be empty.",
                    ));
                }
                verify_cwd = Some(raw);
            }
            "--verify-timeout" => {
                let raw = take_value(args, &mut i, inline_val, "--verify-timeout")?;
                verify_timeout = Some(parse_int_flag(
                    &raw,
                    "--verify-timeout",
                    1,
                    MCP_CALL_BUDGET_SEC,
                )?);
            }
            "--max-verify-chars" => {
                let raw = take_value(args, &mut i, inline_val, "--max-verify-chars")?;
                max_verify_chars = Some(parse_int_flag(
                    &raw,
                    "--max-verify-chars",
                    MIN_VERIFY_MAX_CHARS,
                    CLI_MAX_BYTES_CEILING,
                )?);
            }
            "--read-only-dir" => {
                let raw = take_value(args, &mut i, inline_val, "--read-only-dir")?;
                if raw.trim().is_empty() {
                    return Err(CliOutcome::usage_err(
                        "Error: option '--read-only-dir' cannot be empty.",
                    ));
                }
                read_only_dirs.push(PathBuf::from(raw.trim()));
            }
            _ if common.try_parse_flag(flag, inline_val, args, &mut i, false, false)? => {}
            other if other.starts_with('-') => {
                return Err(unknown_option_error("apply", other));
            }
            other => {
                return Err(CliOutcome::usage_err(format!(
                    "Error: unexpected argument '{other}' for `apply`. Pass edits via --json-file <FILE> or --json-stdin."
                )));
            }
        }
        i += 1;
    }

    if verify_cwd.is_some() && verify_cmd.is_none() {
        return Err(CliOutcome::usage_err(
            "Error: '--verify-cwd' requires '--verify <CMD>'.",
        ));
    }

    let (mut ipc_payload, json_cwd) = common
        .load_json_object(
            stdin_override,
            "apply",
            Some("edits"),
            None,
            "Error: `apply` JSON input must be an object ({edits:[...],...}) or bare edits array.",
        )
        .await?;
    let base_cwd = resolve_cli_cwd(common.cwd.as_deref(), json_cwd.as_deref())?;

    let mut request =
        match parse_apply_edits_from_json(&Value::Object(ipc_payload.clone()), common.max_bytes) {
            Ok(req) => req,
            Err(err_out) => return Ok(CliOutcome::from_tool_output(err_out)),
        };

    if dry_run {
        request.dry_run = true;
        ipc_payload.insert("dryRun".to_string(), json!(true));
    }
    if best_effort {
        request.best_effort = true;
        ipc_payload.insert("bestEffort".to_string(), json!(true));
    }
    if show_diff {
        request.show_diff = true;
        ipc_payload.insert("showDiff".to_string(), json!(true));
    }
    if let Some(mode) = syntax_check {
        request.syntax_check = mode;
        let mode_str = match mode {
            SyntaxCheckMode::Off => "off",
            SyntaxCheckMode::Warn => "warn",
            SyntaxCheckMode::Strict => "strict",
        };
        ipc_payload.insert("syntaxCheck".to_string(), json!(mode_str));
    }
    if rollback_on_verify_fail {
        request.rollback_on_verify_fail = true;
        ipc_payload.insert("rollbackOnVerifyFail".to_string(), json!(true));
    }
    if let Some(cmd) = verify_cmd {
        let mut verify_obj = Map::new();
        verify_obj.insert("command".to_string(), json!(cmd));
        if let Some(ref vc) = verify_cwd {
            verify_obj.insert("cwd".to_string(), json!(vc));
        }
        if let Some(vt) = verify_timeout {
            verify_obj.insert("timeoutSec".to_string(), json!(vt));
        }
        ipc_payload.insert("verify".to_string(), Value::Object(verify_obj));
        request.verify = Some(VerifySpec {
            command: cmd,
            cwd: verify_cwd,
            timeout_sec: verify_timeout,
        });
    }
    if let Some(t) = verify_timeout {
        request.verify_timeout_sec = Some(t);
        ipc_payload.insert("verifyTimeoutSec".to_string(), json!(t));
        if let Some(ref mut v) = request.verify {
            v.timeout_sec = Some(t);
        }
        if let Some(Value::Object(v_map)) = ipc_payload.get_mut("verify") {
            v_map.insert("timeoutSec".to_string(), json!(t));
        }
    }
    if let Some(mvc) = max_verify_chars {
        request.max_verify_chars = Some(mvc);
        ipc_payload.insert("maxVerifyChars".to_string(), json!(mvc));
        common.raise_default_max_bytes(mvc.saturating_add(1_300));
    }

    let runtime_cfg = common.runtime_config();
    ipc_payload.insert(
        "cwd".to_string(),
        Value::String(base_cwd.to_string_lossy().into_owned()),
    );
    let has_env_ro_dirs =
        std::env::var_os(agyrs_edits::ENV_READ_ONLY_DIRS).is_some_and(|v| !v.is_empty());
    if read_only_dirs.is_empty()
        && !has_env_ro_dirs
        && let Some(out) = crate::ipc::try_forward_tool(
            "apply_edits",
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

    let out = if read_only_dirs.is_empty() {
        run_apply_edits_request(
            request,
            &base_cwd,
            runtime_cfg,
            Some(Arc::new(TreeSitterAstAnalyzer)),
        )
        .await
    } else {
        run_apply_edits_request_with_read_only_dirs(
            request,
            &base_cwd,
            runtime_cfg,
            Some(Arc::new(TreeSitterAstAnalyzer)),
            &read_only_dirs,
        )
        .await
    };
    Ok(CliOutcome::from_tool_output(out))
}
