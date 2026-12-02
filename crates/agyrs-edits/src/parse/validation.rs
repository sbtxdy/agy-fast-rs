//! Phase 0 argument parsing, option validation, and typed batch preparation.

use crate::commit::fs_ops::{
    anchor_workspace_boundary, canonicalize_target_path, collect_read_only_dir_boundaries,
    is_path_within_dir,
};
use crate::parse::batch_merge::merge_and_validate_entries;
use crate::parse::diagnostics::{
    TOP_LEVEL_EXTRA_ALLOWED, TOP_LEVEL_KEYS, VERIFY_SPEC_KEYS, collect_unknown_key_errors,
};
use crate::parse::hunk_parse::parse_and_normalize_input_edits;
use crate::render::format::format_error_bullets_within_bytes;
use crate::types::{
    ApplyEditsRequest, EXAMPLE_APPLY_EDITS, FileEditInput, MAX_EDITS_PER_CALL, PreparedBatch,
    SyntaxCheckMode, VerifySpec,
};
use agyrs_core::args::{parse_optional_bool, with_validation_example};
use agyrs_core::budget::clamp_output_to_bytes;
use agyrs_core::limits::{
    DEFAULT_VERIFY_MAX_CHARS, DEFAULT_VERIFY_TIMEOUT_SEC, MIN_VERIFY_MAX_CHARS,
    compute_max_verify_chars_upper,
};
use agyrs_core::paths::{
    is_windows_unc_path, resolve_checked_path, to_posix_path, validate_existing_dir,
};
use agyrs_core::{ToolOutput, ToolRuntimeConfig};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

pub(crate) fn example_error_result(message: &str, max_bytes: usize) -> ToolOutput {
    clamp_output_to_bytes(
        ToolOutput::err(with_validation_example(message, EXAMPLE_APPLY_EDITS)),
        max_bytes,
    )
}

pub(crate) fn parse_bool_field(
    obj: &Map<String, Value>,
    key: &str,
    errors: &mut Vec<String>,
) -> bool {
    match obj.get(key) {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            errors.push(format!("'{key}' must be a boolean"));
            false
        }
    }
}

fn format_validation_errors_with_example(errors: &[String], max_bytes: usize) -> ToolOutput {
    let example_suffix = format!("\nExample: {EXAMPLE_APPLY_EDITS}");
    let body_budget = max_bytes.saturating_sub(example_suffix.len());
    let formatted = format_error_bullets_within_bytes(
        "Validation failed (0 files modified) [effects: none]:",
        errors,
        body_budget,
    );
    example_error_result(&formatted, max_bytes)
}

fn parse_positive_u64(val: &Value, field: &str) -> Result<u64, String> {
    if let Value::Number(n) = val {
        if let Some(u) = n.as_u64()
            && u >= 1
        {
            return Ok(u);
        }
        if let Some(f) = n.as_f64()
            && f.is_finite()
            && f >= 1.0
            && f.fract() == 0.0
            && f <= u64::MAX as f64
        {
            return Ok(f as u64);
        }
    }
    Err(format!(
        "Invalid '{field}': {val} (must be an integer >= 1)"
    ))
}

struct TopLevelOptions {
    dry_run: bool,
    best_effort: bool,
    show_diff: bool,
    rollback_on_verify_fail: bool,
    syntax_check: SyntaxCheckMode,
    verify_timeout_sec: Option<u64>,
    max_verify_chars: Option<usize>,
}

fn validate_top_level_options(
    obj: &Map<String, Value>,
    max_bytes: usize,
) -> Result<TopLevelOptions, ToolOutput> {
    let mut errors = Vec::new();
    let dry_run = parse_bool_field(obj, "dryRun", &mut errors);
    let best_effort = parse_bool_field(obj, "bestEffort", &mut errors);
    let show_diff = parse_bool_field(obj, "showDiff", &mut errors);
    let rollback_on_verify_fail = match obj.get("rollbackOnVerifyFail") {
        None | Some(Value::Null) => false,
        Some(v) => match parse_optional_bool(Some(v)) {
            Some(b) => b,
            None => {
                errors.push("'rollbackOnVerifyFail' must be a boolean".to_string());
                false
            }
        },
    };
    let syntax_check = match obj.get("syntaxCheck") {
        None | Some(Value::Null) => SyntaxCheckMode::Warn,
        Some(Value::Bool(true)) => SyntaxCheckMode::Warn,
        Some(Value::Bool(false)) => SyntaxCheckMode::Off,
        Some(Value::String(s)) => s.parse::<SyntaxCheckMode>().unwrap_or_else(|()| {
            errors.push(format!(
                "Invalid 'syntaxCheck' value \"{s}\": expected \"off\", \"warn\", or \"strict\""
            ));
            SyntaxCheckMode::Warn
        }),
        Some(other) => {
            errors.push(format!(
                "Invalid 'syntaxCheck' value {other}: expected \"off\", \"warn\", or \"strict\""
            ));
            SyntaxCheckMode::Warn
        }
    };
    let verify_timeout_sec = match obj.get("verifyTimeoutSec") {
        None | Some(Value::Null) => None,
        Some(v) => match parse_positive_u64(v, "verifyTimeoutSec") {
            Ok(secs) => Some(secs),
            Err(err) => {
                errors.push(err);
                None
            }
        },
    };
    let verify_chars_upper = compute_max_verify_chars_upper(max_bytes);
    let verify_chars_min = MIN_VERIFY_MAX_CHARS.min(verify_chars_upper);
    let max_verify_chars = match obj.get("maxVerifyChars") {
        None | Some(Value::Null) => None,
        Some(v) => match parse_positive_u64(v, "maxVerifyChars") {
            Ok(raw) => Some(
                usize::try_from(raw)
                    .unwrap_or(usize::MAX)
                    .clamp(verify_chars_min, verify_chars_upper),
            ),
            Err(err) => {
                errors.push(err);
                None
            }
        },
    };
    if !errors.is_empty() {
        return Err(example_error_result(
            &format!(
                "Validation failed (0 files modified) [effects: none]:\n- {}",
                errors.join("\n- ")
            ),
            max_bytes,
        ));
    }
    Ok(TopLevelOptions {
        dry_run,
        best_effort,
        show_diff,
        rollback_on_verify_fail,
        syntax_check,
        verify_timeout_sec,
        max_verify_chars,
    })
}

fn parse_top_verify_cwd(
    obj: &Map<String, Value>,
    max_bytes: usize,
) -> Result<Option<String>, ToolOutput> {
    match obj.get("verifyCwd") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(Some(s.clone())),
        Some(Value::String(_)) => Err(example_error_result(
            "Validation failed (0 files modified) [effects: none]:\n- 'verifyCwd' must be a non-empty string (omit or pass null to use workspace cwd).",
            max_bytes,
        )),
        Some(_) => Err(example_error_result(
            "Validation failed (0 files modified) [effects: none]:\n- 'verifyCwd' must be a non-empty string.",
            max_bytes,
        )),
    }
}

fn parse_verify_spec_json(
    obj: &Map<String, Value>,
    max_bytes: usize,
) -> Result<Option<VerifySpec>, ToolOutput> {
    let top_verify_cwd = parse_top_verify_cwd(obj, max_bytes)?;
    let parsed = match obj.get("verify") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() => {
            return Err(example_error_result(
                "Validation failed (0 files modified) [effects: none]:\n- 'verify' must be a non-empty command string (omit or pass null to skip).",
                max_bytes,
            ));
        }
        Some(Value::String(s)) => Some(VerifySpec {
            command: s.clone(),
            cwd: None,
            timeout_sec: None,
        }),
        Some(Value::Object(map)) => {
            let unknown = collect_unknown_key_errors(map, VERIFY_SPEC_KEYS, &[], &[], "verify.");
            if !unknown.is_empty() {
                return Err(format_validation_errors_with_example(&unknown, max_bytes));
            }
            let cmd = match map.get("command") {
                Some(Value::String(s)) if !s.trim().is_empty() => s.clone(),
                _ => {
                    return Err(example_error_result(
                        "Validation failed (0 files modified) [effects: none]:\n- 'verify.command' must be a non-empty string.",
                        max_bytes,
                    ));
                }
            };
            let cwd = match map.get("cwd") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
                Some(Value::String(_)) => {
                    return Err(example_error_result(
                        "Validation failed (0 files modified) [effects: none]:\n- 'verify.cwd' must be a non-empty string (omit or pass null to use workspace cwd).",
                        max_bytes,
                    ));
                }
                Some(_) => {
                    return Err(example_error_result(
                        "Validation failed (0 files modified) [effects: none]:\n- 'verify.cwd' must be a non-empty string.",
                        max_bytes,
                    ));
                }
            };
            let timeout_sec = match map.get("timeoutSec") {
                None | Some(Value::Null) => None,
                Some(v) => match parse_positive_u64(v, "verify.timeoutSec") {
                    Ok(secs) => Some(secs),
                    Err(err) => {
                        return Err(example_error_result(
                            &format!(
                                "Validation failed (0 files modified) [effects: none]:\n- {err}"
                            ),
                            max_bytes,
                        ));
                    }
                },
            };
            Some(VerifySpec {
                command: cmd,
                cwd,
                timeout_sec,
            })
        }
        Some(_) => {
            return Err(example_error_result(
                "Validation failed (0 files modified) [effects: none]:\n- 'verify' must be a command string or { command, cwd?, timeoutSec? } object.",
                max_bytes,
            ));
        }
    };

    match (parsed, top_verify_cwd) {
        (None, Some(_)) => Err(example_error_result(
            "Validation failed (0 files modified) [effects: none]:\n- 'verifyCwd' requires 'verify'.",
            max_bytes,
        )),
        (Some(mut spec), Some(top_cwd)) => {
            if let Some(ref nested_cwd) = spec.cwd {
                if nested_cwd != &top_cwd {
                    return Err(example_error_result(
                        "Validation failed (0 files modified) [effects: none]:\n- Conflicting 'verifyCwd' and 'verify.cwd' values (omit legacy 'verify.cwd' or pass matching paths).",
                        max_bytes,
                    ));
                }
            } else {
                spec.cwd = Some(top_cwd);
            }
            Ok(Some(spec))
        }
        (spec, None) => Ok(spec),
    }
}

/// Parses untyped JSON arguments into a strongly-typed [`ApplyEditsRequest`], detecting
/// host serialization corruption and hunk alias conflicts while preserving exact diagnostics.
pub fn parse_apply_edits_from_json(
    args: &Value,
    max_bytes: usize,
) -> Result<ApplyEditsRequest, ToolOutput> {
    let Some(obj) = args.as_object() else {
        return Err(example_error_result(
            "Error: arguments must be a JSON object with an 'edits' array.",
            max_bytes,
        ));
    };

    let unknown_top =
        collect_unknown_key_errors(obj, TOP_LEVEL_KEYS, TOP_LEVEL_EXTRA_ALLOWED, &[], "");
    if !unknown_top.is_empty() {
        return Err(format_validation_errors_with_example(
            &unknown_top,
            max_bytes,
        ));
    }

    let parsed_edits = parse_and_normalize_input_edits(obj.get("edits"), max_bytes)?;
    let opts = validate_top_level_options(obj, max_bytes)?;
    let verify = parse_verify_spec_json(obj, max_bytes)?;

    let mut entry_validation_errors = Vec::new();
    let mut edits = Vec::with_capacity(parsed_edits.len());
    for (i, entry) in parsed_edits.into_iter().enumerate() {
        let Some(raw_path) = entry.path else {
            entry_validation_errors.push(format!("edits[{i}]: 'path' must be a non-empty string"));
            entry_validation_errors.extend(
                entry
                    .entry_errors
                    .into_iter()
                    .map(|e| format!("edits[{i}] {e}")),
            );
            continue;
        };
        if !entry.entry_errors.is_empty() {
            for err in entry.entry_errors {
                let sep = if err.starts_with("hunk #") { " " } else { ": " };
                entry_validation_errors.push(format!("{raw_path}{sep}{err}"));
            }
            continue;
        }
        edits.push(FileEditInput {
            path: raw_path,
            hunks: entry.hunks,
            create: entry.create,
            overwrite: entry.overwrite,
            delete: entry.delete,
            rename_to: entry.rename_to,
        });
    }
    if !entry_validation_errors.is_empty() {
        return Err(format_validation_errors_with_example(
            &entry_validation_errors,
            max_bytes,
        ));
    }

    Ok(ApplyEditsRequest {
        edits,
        dry_run: opts.dry_run,
        best_effort: opts.best_effort,
        show_diff: opts.show_diff,
        syntax_check: opts.syntax_check,
        rollback_on_verify_fail: opts.rollback_on_verify_fail,
        verify,
        verify_timeout_sec: opts.verify_timeout_sec,
        max_verify_chars: opts.max_verify_chars,
    })
}

pub(crate) fn parse_outside_cwd_env_value(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

pub(crate) fn is_outside_cwd_write_allowed() -> bool {
    std::env::var("AGYRS_ALLOW_OUTSIDE_CWD")
        .ok()
        .is_some_and(|v| parse_outside_cwd_env_value(&v))
}

pub(crate) fn prepare_request_batch(
    request: ApplyEditsRequest,
    base_cwd: &Path,
    config: ToolRuntimeConfig,
    allow_outside_cwd: bool,
    extra_read_only_dirs: &[PathBuf],
) -> Result<PreparedBatch, ToolOutput> {
    let max_bytes = config.inline_max_bytes;

    if request.edits.is_empty() {
        return Err(example_error_result(
            "Error: 'edits' must be a non-empty array of file edit objects.",
            max_bytes,
        ));
    }
    if request.edits.len() > MAX_EDITS_PER_CALL {
        return Err(clamp_output_to_bytes(
            ToolOutput::err(format!(
                "Error: 'edits' supports at most {MAX_EDITS_PER_CALL} file entries per call."
            )),
            max_bytes,
        ));
    }
    if let Err(err) = validate_existing_dir(base_cwd, "cwd") {
        return Err(clamp_output_to_bytes(ToolOutput::err(err), max_bytes));
    }
    let (norm_base, canon_base) = anchor_workspace_boundary(base_cwd);

    if let Some(ref v) = request.verify {
        if v.command.trim().is_empty() {
            return Err(example_error_result(
                "Validation failed (0 files modified) [effects: none]:\n- 'verify.command' must be a non-empty string.",
                max_bytes,
            ));
        }
        if let Some(ref raw_cwd) = v.cwd
            && raw_cwd.trim().is_empty()
        {
            return Err(example_error_result(
                "Validation failed (0 files modified) [effects: none]:\n- 'verify.cwd' must be a non-empty string (omit or pass null to use workspace cwd).",
                max_bytes,
            ));
        }
        if !request.dry_run
            && let Some(ref raw_cwd) = v.cwd
        {
            let resolved = match resolve_checked_path(raw_cwd, &norm_base) {
                Ok(p) => p,
                Err(err) => {
                    let scoped = err.replacen("Error: path ", "Error: 'verify.cwd' ", 1);
                    return Err(clamp_output_to_bytes(
                        ToolOutput::err(format!(
                            "Validation failed (0 files modified) [effects: none]:\n- {scoped}"
                        )),
                        max_bytes,
                    ));
                }
            };
            if !allow_outside_cwd {
                if is_windows_unc_path(&resolved.to_string_lossy())
                    && !is_path_within_dir(&resolved, &norm_base)
                {
                    let cwd_display = to_posix_path(&norm_base.to_string_lossy());
                    return Err(clamp_output_to_bytes(
                        ToolOutput::err(format!(
                            "Validation failed (0 files modified) [effects: none]:\n- Error: 'verify.cwd' cannot escape workspace cwd ({cwd_display}). Pass a directory inside 'cwd', or set AGYRS_ALLOW_OUTSIDE_CWD=1."
                        )),
                        max_bytes,
                    ));
                }
                let canon_verify = canonicalize_target_path(&resolved);
                let canon_ok = is_path_within_dir(&canon_verify, &canon_base);
                let lexical_ok =
                    crate::commit::fs_ops::is_lexical_boundary_ok(&resolved, &norm_base, canon_ok);
                if !lexical_ok || !canon_ok {
                    let via_symlink = if lexical_ok && !canon_ok {
                        " (resolved target escapes cwd via symlink)"
                    } else {
                        ""
                    };
                    let cwd_display = to_posix_path(&norm_base.to_string_lossy());
                    return Err(clamp_output_to_bytes(
                        ToolOutput::err(format!(
                            "Validation failed (0 files modified) [effects: none]:\n- Error: 'verify.cwd' cannot escape workspace cwd ({cwd_display}){via_symlink}. Pass a directory inside 'cwd', or set AGYRS_ALLOW_OUTSIDE_CWD=1."
                        )),
                        max_bytes,
                    ));
                }
            }
            if let Err(err) = validate_existing_dir(&resolved, "verify.cwd") {
                return Err(clamp_output_to_bytes(
                    ToolOutput::err(format!(
                        "Validation failed (0 files modified) [effects: none]:\n- {err}"
                    )),
                    max_bytes,
                ));
            }
        }
    }

    if request.verify_timeout_sec == Some(0) {
        return Err(example_error_result(
            "Validation failed (0 files modified) [effects: none]:\n- Invalid 'verifyTimeoutSec': 0 (must be an integer >= 1)",
            max_bytes,
        ));
    }
    if request.verify.as_ref().and_then(|v| v.timeout_sec) == Some(0) {
        return Err(example_error_result(
            "Validation failed (0 files modified) [effects: none]:\n- Invalid 'verify.timeoutSec': 0 (must be an integer >= 1)",
            max_bytes,
        ));
    }
    if request.max_verify_chars == Some(0) {
        return Err(example_error_result(
            "Validation failed (0 files modified) [effects: none]:\n- Invalid 'maxVerifyChars': 0 (must be an integer >= 1)",
            max_bytes,
        ));
    }

    let call_budget = config.call_timeout_secs.max(1);
    let verify_timeout_sec = request
        .verify
        .as_ref()
        .and_then(|v| v.timeout_sec)
        .or(request.verify_timeout_sec)
        .unwrap_or(DEFAULT_VERIFY_TIMEOUT_SEC)
        .clamp(1, call_budget);
    let verify_chars_upper = compute_max_verify_chars_upper(max_bytes);
    let max_verify_chars = request
        .max_verify_chars
        .unwrap_or(DEFAULT_VERIFY_MAX_CHARS)
        .clamp(
            MIN_VERIFY_MAX_CHARS.min(verify_chars_upper),
            verify_chars_upper,
        );

    let read_only_dirs = collect_read_only_dir_boundaries(&norm_base, extra_read_only_dirs);
    let (all_entries, errors) = merge_and_validate_entries(
        request.edits,
        &norm_base,
        allow_outside_cwd,
        &read_only_dirs,
    );
    if !errors.is_empty() {
        return Err(format_validation_errors_with_example(&errors, max_bytes));
    }

    Ok(PreparedBatch {
        dry_run: request.dry_run,
        best_effort: request.best_effort,
        show_diff: request.show_diff,
        syntax_check: request.syntax_check,
        rollback_on_verify_fail: request.rollback_on_verify_fail,
        verify: request.verify,
        verify_timeout_sec,
        max_verify_chars,
        norm_base,
        canon_base,
        read_only_dirs,
        all_entries,
    })
}

#[cfg(test)]
pub(crate) fn prepare_batch_entries(
    args: &Value,
    base_cwd: &Path,
    config: ToolRuntimeConfig,
) -> Result<PreparedBatch, ToolOutput> {
    prepare_batch_entries_with_outside_cwd(args, base_cwd, config, false)
}

#[cfg(test)]
pub(crate) fn prepare_batch_entries_with_outside_cwd(
    args: &Value,
    base_cwd: &Path,
    config: ToolRuntimeConfig,
    allow_outside_cwd: bool,
) -> Result<PreparedBatch, ToolOutput> {
    let request = parse_apply_edits_from_json(args, config.inline_max_bytes)?;
    prepare_request_batch(request, base_cwd, config, allow_outside_cwd, &[])
}
