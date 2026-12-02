//! `agyrs apply` CLI subcommand adapter.

use super::help::subcommand_help_text;
use super::options::{
    CLI_MAX_BYTES_CEILING, CliOutcome, CommonCliFlags, parse_enum_flag, parse_int_flag,
    resolve_cli_cwd, split_flag, take_value, unknown_option_error,
};
use crate::edit_services::EditServices;
use agyrs_core::ToolRuntimeConfig;
use agyrs_core::limits::{MCP_CALL_BUDGET_SEC, MIN_VERIFY_MAX_CHARS};
use agyrs_edits::{ApplyEditsRequest, SyntaxCheckMode, VerifySpec, parse_apply_edits_from_json};
use serde_json::{Map, Value, json};
use std::path::PathBuf;
use std::time::Instant;

fn extract_json_positive_usize(val: Option<&Value>) -> Option<usize> {
    let Value::Number(n) = val? else {
        return None;
    };
    if let Some(u) = n.as_u64()
        && u >= 1
    {
        return usize::try_from(u).ok();
    }
    if let Some(f) = n.as_f64()
        && f.is_finite()
        && f >= 1.0
        && f.fract() == 0.0
        && f <= usize::MAX as f64
    {
        return Some(f as usize);
    }
    None
}

struct PreparedApplyCli {
    request: ApplyEditsRequest,
    ipc_payload: Map<String, Value>,
    base_cwd: PathBuf,
    runtime_cfg: ToolRuntimeConfig,
    read_only_dirs: Vec<PathBuf>,
    no_ipc: bool,
}

enum PrepareApplyOutcome {
    Ready(Box<PreparedApplyCli>),
    Immediate(CliOutcome),
}

async fn prepare_apply_cli(
    args: &[String],
    stdin_override: Option<&str>,
    command_execution_allowed: bool,
) -> Result<PrepareApplyOutcome, CliOutcome> {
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
                return Ok(PrepareApplyOutcome::Immediate(CliOutcome::ok(
                    subcommand_help_text("apply").unwrap_or(""),
                )));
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

    let (mut ipc_payload, json_cwd) = common
        .load_json_object(
            stdin_override,
            "apply",
            Some("edits"),
            None,
            "Error: `apply` JSON input must be an object ({edits:[...],...}) or bare edits array.",
        )
        .await?;
    let verify_present = verify_cmd.is_some()
        || verify_cwd.is_some()
        || ["verify", "verifyCwd"]
            .iter()
            .any(|key| ipc_payload.get(*key).is_some_and(|v| !v.is_null()));
    if let Some(out) = agyrs_edits::check_verify_permission(
        command_execution_allowed,
        dry_run || ipc_payload.get("dryRun").and_then(Value::as_bool) == Some(true),
        verify_present,
    ) {
        return Ok(PrepareApplyOutcome::Immediate(
            CliOutcome::from_tool_output(out),
        ));
    }
    let base_cwd = resolve_cli_cwd(common.cwd.as_deref(), json_cwd.as_deref())?;

    if max_verify_chars.is_none()
        && let Some(mvc) = extract_json_positive_usize(ipc_payload.get("maxVerifyChars"))
        && mvc <= CLI_MAX_BYTES_CEILING
    {
        common.raise_default_max_bytes(mvc.saturating_add(1_300));
    }

    let mut request =
        match parse_apply_edits_from_json(&Value::Object(ipc_payload.clone()), common.max_bytes) {
            Ok(req) => req,
            Err(err_out) => {
                return Ok(PrepareApplyOutcome::Immediate(
                    CliOutcome::from_tool_output(err_out),
                ));
            }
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
        let effective_cwd = verify_cwd
            .clone()
            .or_else(|| request.verify.as_ref().and_then(|v| v.cwd.clone()));
        let effective_timeout =
            verify_timeout.or_else(|| request.verify.as_ref().and_then(|v| v.timeout_sec));
        ipc_payload.insert("verify".to_string(), json!(cmd));
        if let Some(ref vc) = effective_cwd {
            ipc_payload.insert("verifyCwd".to_string(), json!(vc));
        } else {
            ipc_payload.remove("verifyCwd");
        }
        if let Some(t) = effective_timeout {
            ipc_payload.insert("verifyTimeoutSec".to_string(), json!(t));
        }
        request.verify = Some(VerifySpec {
            command: cmd,
            cwd: effective_cwd,
            timeout_sec: effective_timeout,
        });
    } else if let Some(vc) = verify_cwd {
        let Some(ref mut v) = request.verify else {
            return Err(CliOutcome::usage_err(
                "Error: '--verify-cwd' requires '--verify <CMD>' (or 'verify' in JSON input).",
            ));
        };
        v.cwd = Some(vc.clone());
        if let Some(Value::Object(v_map)) = ipc_payload.get_mut("verify") {
            v_map.remove("cwd");
        }
        ipc_payload.insert("verifyCwd".to_string(), json!(vc));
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
    Ok(PrepareApplyOutcome::Ready(Box::new(PreparedApplyCli {
        request,
        ipc_payload,
        base_cwd,
        runtime_cfg,
        read_only_dirs,
        no_ipc: common.no_ipc,
    })))
}

pub(crate) async fn run_apply_cli(
    args: &[String],
    stdin_override: Option<&str>,
) -> Result<CliOutcome, CliOutcome> {
    run_apply_cli_with_services(args, stdin_override, &EditServices::default()).await
}

pub(super) async fn run_apply_cli_with_services(
    args: &[String],
    stdin_override: Option<&str>,
    services: &EditServices,
) -> Result<CliOutcome, CliOutcome> {
    let entered_at = Instant::now();
    let prepared = match prepare_apply_cli(
        args,
        stdin_override,
        services.command_execution_allowed(),
    )
    .await?
    {
        PrepareApplyOutcome::Immediate(outcome) => return Ok(outcome),
        PrepareApplyOutcome::Ready(p) => *p,
    };

    let has_env_ro_dirs =
        std::env::var_os(agyrs_edits::ENV_READ_ONLY_DIRS).is_some_and(|v| !v.is_empty());
    if prepared.read_only_dirs.is_empty()
        && !has_env_ro_dirs
        && let Some(out) = crate::ipc::try_forward_tool(
            "apply_edits",
            &prepared.ipc_payload,
            &prepared.base_cwd,
            prepared.runtime_cfg.inline_max_bytes,
            prepared.runtime_cfg.call_timeout_secs,
            prepared.no_ipc,
        )
        .await
    {
        return Ok(CliOutcome::from_tool_output(out));
    }

    let out = services
        .apply_request(
            prepared.request,
            &prepared.base_cwd,
            prepared.runtime_cfg,
            &prepared.read_only_dirs,
            entered_at,
        )
        .await;
    Ok(CliOutcome::from_tool_output(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn vec_s(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[tokio::test]
    async fn apply_cli_supports_flat_ipc_verify_cwd_override_and_json_max_verify_chars_budget() {
        let base =
            std::env::temp_dir().join(format!("agyrs-apply-cli-f1f3-{}", std::process::id()));
        let sub = base.join("sub");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&sub).expect("mkdir sub");
        let cwd_str = base.to_string_lossy().into_owned();

        // 1. CLI --verify + --verify-cwd builds flat ipc_payload (no nested verify object).
        let flat_args = vec_s(&[
            "--cwd",
            &cwd_str,
            "--verify",
            "cargo test",
            "--verify-cwd",
            "sub",
            "--verify-timeout",
            "30",
        ]);
        let flat_stdin = r#"{"edits":[{"path":"a.txt","create":"hi"}]}"#;
        let PrepareApplyOutcome::Ready(flat) =
            prepare_apply_cli(&flat_args, Some(flat_stdin), true)
                .await
                .expect("flat prepare ok")
        else {
            panic!("expected Ready");
        };
        assert_eq!(flat.ipc_payload.get("verify"), Some(&json!("cargo test")));
        assert_eq!(flat.ipc_payload.get("verifyCwd"), Some(&json!("sub")));
        assert_eq!(flat.ipc_payload.get("verifyTimeoutSec"), Some(&json!(30)));
        assert_eq!(
            flat.request.verify.as_ref().map(|v| v.command.as_str()),
            Some("cargo test")
        );
        assert_eq!(
            flat.request.verify.as_ref().and_then(|v| v.cwd.as_deref()),
            Some("sub")
        );

        // 2. CLI --verify-cwd works when verify is supplied inside JSON (string or legacy object).
        let json_verify_args = vec_s(&["--cwd", &cwd_str, "--verify-cwd", "sub"]);
        let json_verify_stdin = r#"{"verify":"echo ok","edits":[{"path":"a.txt","create":"hi"}]}"#;
        let PrepareApplyOutcome::Ready(from_json_verify) =
            prepare_apply_cli(&json_verify_args, Some(json_verify_stdin), true)
                .await
                .expect("verify-cwd with json verify")
        else {
            panic!("expected Ready");
        };
        assert_eq!(
            from_json_verify
                .request
                .verify
                .as_ref()
                .and_then(|v| v.cwd.as_deref()),
            Some("sub")
        );
        assert_eq!(
            from_json_verify.ipc_payload.get("verifyCwd"),
            Some(&json!("sub"))
        );

        let legacy_obj_stdin = r#"{"verify":{"command":"echo ok","cwd":"."},"edits":[{"path":"a.txt","create":"hi"}]}"#;
        let PrepareApplyOutcome::Ready(from_legacy) =
            prepare_apply_cli(&json_verify_args, Some(legacy_obj_stdin), true)
                .await
                .expect("verify-cwd overrides legacy verify.cwd")
        else {
            panic!("expected Ready");
        };
        assert_eq!(
            from_legacy
                .request
                .verify
                .as_ref()
                .and_then(|v| v.cwd.as_deref()),
            Some("sub")
        );
        assert_eq!(
            from_legacy.ipc_payload.get("verifyCwd"),
            Some(&json!("sub"))
        );
        assert!(
            from_legacy.ipc_payload["verify"]
                .as_object()
                .is_some_and(|m| !m.contains_key("cwd")),
            "legacy verify.cwd must be cleared on IPC payload when CLI overrides --verify-cwd"
        );

        // 2b. CLI --verify overriding legacy verify object preserves legacy timeoutSec in ipc_payload.
        let legacy_timeout_stdin = r#"{"edits":[{"path":"a.txt","create":"hi"}],"verify":{"command":"old","timeoutSec":15}}"#;
        let PrepareApplyOutcome::Ready(override_legacy) = prepare_apply_cli(
            &vec_s(&["--cwd", &cwd_str, "--verify", "cargo test"]),
            Some(legacy_timeout_stdin),
            true,
        )
        .await
        .expect("override legacy verify ok") else {
            panic!("expected Ready");
        };
        assert_eq!(
            override_legacy.ipc_payload.get("verify"),
            Some(&json!("cargo test"))
        );
        assert_eq!(
            override_legacy.ipc_payload.get("verifyTimeoutSec"),
            Some(&json!(15))
        );
        assert_eq!(
            override_legacy
                .request
                .verify
                .as_ref()
                .and_then(|v| v.timeout_sec),
            Some(15)
        );

        // 3. CLI --verify-cwd with no verify anywhere still exits 2 with usage error.
        let no_verify_err = prepare_apply_cli(&json_verify_args, Some(flat_stdin), true)
            .await
            .err()
            .expect("expected usage error when verify missing");
        assert_eq!(no_verify_err.exit_code, 2);
        assert!(
            no_verify_err.stderr.contains("--verify-cwd")
                && no_verify_err.stderr.contains("--verify")
        );

        // 4. F3: JSON maxVerifyChars raises default max_bytes unless --max-bytes is explicit.
        let big_mvc_stdin = r#"{"maxVerifyChars":20000,"edits":[{"path":"a.txt","create":"hi"}]}"#;
        let PrepareApplyOutcome::Ready(raised) =
            prepare_apply_cli(&vec_s(&["--cwd", &cwd_str]), Some(big_mvc_stdin), true)
                .await
                .expect("json maxVerifyChars prepare ok")
        else {
            panic!("expected Ready");
        };
        assert_eq!(raised.runtime_cfg.inline_max_bytes, 21_300);
        assert_eq!(raised.request.max_verify_chars, Some(20_000));

        // Explicit --max-bytes caps JSON maxVerifyChars without raising.
        let PrepareApplyOutcome::Ready(capped) = prepare_apply_cli(
            &vec_s(&["--cwd", &cwd_str, "--max-bytes", "9800"]),
            Some(big_mvc_stdin),
            true,
        )
        .await
        .expect("explicit max-bytes prepare ok") else {
            panic!("expected Ready");
        };
        assert_eq!(capped.runtime_cfg.inline_max_bytes, 9_800);
        assert_eq!(capped.request.max_verify_chars, Some(8_500));

        let _ = fs::remove_dir_all(&base);
    }
}
