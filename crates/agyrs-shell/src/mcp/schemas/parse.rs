//! Strict `#[serde(deny_unknown_fields)]` argument parsers and cross-field validators for all 11 MCP tools.

use crate::diag::{DoctorQuery, WhichShell, check_file_lock_path, check_program_name};
use crate::exec::{ExecOptions, Runtime};
use crate::jobs::{
    JobListRequest, JobListStatus, ReadJobRequest, ReadOptions, ReadySpec, StopJobRequest,
    StopJobsRequest, StreamSelection,
};
use crate::output::StreamEncoding;
use crate::session::{BatchRequest, ExecuteRequest, JobStartReady};
use crate::shared::limits::{
    DEFAULT_JOB_WAIT_MS, MAX_BATCH_COMMANDS, MAX_GRACEFUL_MS, MAX_JOB_WAIT_MS, MAX_PORT,
    MAX_RETAINED_JOBS,
};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashSet;
use std::path::PathBuf;

fn parse_strict<T: for<'de> Deserialize<'de>>(args: Value) -> Result<T, String> {
    serde_json::from_value::<T>(args).map_err(|err| err.to_string())
}

fn require_non_empty_opt(val: Option<&str>, field: &str) -> Result<(), String> {
    if val.is_some_and(str::is_empty) {
        return Err(format!("{field} must be a non-empty string."));
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExecArgs {
    command: String,
    #[serde(default, deserialize_with = "crate::shared::deserialize_null_default")]
    shell: Runtime,
    cwd: Option<String>,
    stdin: Option<String>,
    timeout_ms: Option<u64>,
    foreground_wait_ms: Option<u64>,
    #[serde(default, deserialize_with = "crate::shared::deserialize_null_default")]
    login: bool,
    compact: Option<bool>,
    options: Option<ExecOptions>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct JobStartOptionsInput {
    merge_stderr: Option<bool>,
    strip_ansi: Option<bool>,
    output_encoding: Option<StreamEncoding>,
    stdout_encoding: Option<StreamEncoding>,
    stderr_encoding: Option<StreamEncoding>,
}

// Flat explicit fields instead of #[serde(flatten)] because Serde forbids combining flatten with deny_unknown_fields.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct JobStartReadyInput {
    text: Option<String>,
    port: Option<u16>,
    abort_on_text: Option<Vec<String>>,
    #[serde(default, deserialize_with = "crate::shared::deserialize_null_default")]
    abort_on_error: bool,
    line_end: Option<bool>,
    #[serde(default, deserialize_with = "crate::shared::deserialize_null_default")]
    regex: bool,
    stream: Option<StreamSelection>,
    #[serde(default, deserialize_with = "crate::shared::deserialize_null_default")]
    case_insensitive: bool,
    wait_ms: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct JobStartArgs {
    command: String,
    #[serde(default, deserialize_with = "crate::shared::deserialize_null_default")]
    shell: Runtime,
    cwd: Option<String>,
    stdin: Option<String>,
    timeout_ms: Option<u64>,
    #[serde(default, deserialize_with = "crate::shared::deserialize_null_default")]
    login: bool,
    compact: Option<bool>,
    options: Option<JobStartOptionsInput>,
    ready: Option<JobStartReadyInput>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LogReadArgs {
    job_id: Option<String>,
    log_id: Option<String>,
    stream: Option<StreamSelection>,
    offset_bytes: Option<u64>,
    stderr_offset_bytes: Option<u64>,
    options: Option<ReadOptions>,
    include_command: Option<bool>,
    include_output: Option<bool>,
    compact: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchResumeInput {
    offset_bytes: Option<u64>,
    stderr_offset_bytes: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct JobWaitArgs {
    job_id: String,
    wait_ms: Option<u64>,
    ready: Option<ReadySpec>,
    #[serde(default, deserialize_with = "crate::shared::deserialize_null_default")]
    wait_for_output: bool,
    search_resume: Option<SearchResumeInput>,
    stream: Option<StreamSelection>,
    offset_bytes: Option<u64>,
    stderr_offset_bytes: Option<u64>,
    options: Option<ReadOptions>,
    include_command: Option<bool>,
    include_output: Option<bool>,
    compact: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct JobListArgs {
    #[serde(default, deserialize_with = "crate::shared::deserialize_null_default")]
    status: JobListStatus,
    audit_id: Option<String>,
    cwd: Option<String>,
    #[serde(default, deserialize_with = "crate::shared::deserialize_null_default")]
    include_logs: bool,
    #[serde(default, deserialize_with = "crate::shared::deserialize_null_default")]
    cursor: u64,
    page_size: Option<usize>,
    compact: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct JobKillArgs {
    job_id: Option<String>,
    job_ids: Option<Vec<String>>,
    graceful_ms: Option<u64>,
    #[serde(default, deserialize_with = "crate::shared::deserialize_null_default")]
    discard: bool,
    compact: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DoctorArgs {
    cwd: Option<String>,
    compact: Option<bool>,
    which: Option<String>,
    which_shell: Option<WhichShell>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WslDoctorArgs {
    cwd: Option<String>,
    compact: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PortListenersArgs {
    port: u16,
    #[serde(default, deserialize_with = "crate::shared::deserialize_null_default")]
    check_excluded: bool,
    compact: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileLocksArgs {
    path: String,
    compact: Option<bool>,
}

/// Parsed target for `job_kill`.
pub enum ParsedJobKill {
    Single(StopJobRequest),
    Batch(StopJobsRequest),
}

pub fn parse_exec_args(args: Value) -> Result<(ExecuteRequest, Option<bool>), String> {
    let parsed: ExecArgs = parse_strict(args)?;
    let compact = parsed.compact;
    let req = ExecuteRequest {
        command: parsed.command,
        shell: parsed.shell,
        cwd: parsed.cwd,
        stdin: parsed.stdin,
        login: parsed.login,
        timeout_ms: parsed.timeout_ms,
        foreground_wait_ms: parsed.foreground_wait_ms,
        options: parsed.options.unwrap_or_default(),
        run_in_background: false,
        ready: None,
        compact,
        one_shot: false,
    };
    Ok((req, compact))
}

pub fn parse_job_start_args(args: Value) -> Result<(ExecuteRequest, Option<bool>), String> {
    let parsed: JobStartArgs = parse_strict(args)?;
    let compact = parsed.compact;
    let options = match parsed.options {
        Some(o) => ExecOptions {
            merge_stderr: o.merge_stderr,
            strip_ansi: o.strip_ansi,
            output_encoding: o.output_encoding,
            stdout_encoding: o.stdout_encoding,
            stderr_encoding: o.stderr_encoding,
            ..ExecOptions::default()
        },
        None => ExecOptions::default(),
    };
    let ready = parsed.ready.map(|r| JobStartReady {
        spec: ReadySpec {
            text: r.text,
            regex: r.regex,
            case_insensitive: r.case_insensitive,
            line_end: r.line_end,
            port: r.port,
            stream: r.stream,
            abort_on_text: r.abort_on_text,
            abort_on_error: r.abort_on_error,
        },
        wait_ms: r.wait_ms,
    });
    let req = ExecuteRequest {
        command: parsed.command,
        shell: parsed.shell,
        cwd: parsed.cwd,
        stdin: parsed.stdin,
        login: parsed.login,
        timeout_ms: parsed.timeout_ms,
        foreground_wait_ms: None,
        options,
        run_in_background: true,
        ready,
        compact,
        one_shot: false,
    };
    Ok((req, compact))
}

pub fn parse_exec_batch_args(args: Value) -> Result<(BatchRequest, Option<bool>), String> {
    let req: BatchRequest = parse_strict(args)?;
    let compact = req.compact;
    Ok((req, compact))
}

pub fn parse_log_read_args(args: Value) -> Result<(ReadJobRequest, Option<bool>), String> {
    let parsed: LogReadArgs = parse_strict(args)?;
    if parsed.job_id.is_some() == parsed.log_id.is_some() {
        return Err("Supply one job_id or log_id.".to_string());
    }
    require_non_empty_opt(parsed.job_id.as_deref(), "job_id")?;
    require_non_empty_opt(parsed.log_id.as_deref(), "log_id")?;
    let compact = parsed.compact;
    let req = ReadJobRequest {
        job_id: parsed.job_id,
        log_id: parsed.log_id,
        stream: parsed.stream,
        offset_bytes: parsed.offset_bytes,
        stderr_offset_bytes: parsed.stderr_offset_bytes,
        wait_ms: None,
        wait_for_output: false,
        ready: None,
        include_output: parsed.include_output,
        include_command: parsed.include_command,
        compact,
        options: parsed.options.unwrap_or_default(),
    };
    Ok((req, compact))
}

pub fn parse_job_wait_args(args: Value) -> Result<(ReadJobRequest, Option<bool>), String> {
    let parsed: JobWaitArgs = parse_strict(args)?;
    if parsed.job_id.is_empty() {
        return Err("job_id must be a non-empty string.".to_string());
    }
    if let Some(wms) = parsed.wait_ms
        && (wms == 0 || wms > MAX_JOB_WAIT_MS)
    {
        return Err(format!(
            "wait_ms must be between 1 and {MAX_JOB_WAIT_MS}; repeat call to keep waiting."
        ));
    }
    if parsed.search_resume.is_some()
        && (parsed.ready.is_none()
            || parsed.offset_bytes.is_some()
            || parsed.stderr_offset_bytes.is_some())
    {
        return Err("Use search_resume with ready, in place of top-level offsets.".to_string());
    }

    let (offset_bytes, stderr_offset_bytes) = match parsed.search_resume {
        Some(sr) => (sr.offset_bytes, sr.stderr_offset_bytes),
        None => (parsed.offset_bytes, parsed.stderr_offset_bytes),
    };
    let compact = parsed.compact;
    let req = ReadJobRequest {
        job_id: Some(parsed.job_id),
        log_id: None,
        stream: parsed.stream,
        offset_bytes,
        stderr_offset_bytes,
        wait_ms: Some(parsed.wait_ms.unwrap_or(DEFAULT_JOB_WAIT_MS)),
        wait_for_output: parsed.wait_for_output,
        ready: parsed.ready,
        include_output: parsed.include_output,
        include_command: parsed.include_command,
        compact,
        options: parsed.options.unwrap_or_default(),
    };
    Ok((req, compact))
}

pub fn parse_job_list_args(args: Value) -> Result<(JobListRequest, Option<bool>), String> {
    let parsed: JobListArgs = parse_strict(args)?;
    require_non_empty_opt(parsed.audit_id.as_deref(), "audit_id")?;
    if let Some(ps) = parsed.page_size
        && (ps == 0 || ps > MAX_RETAINED_JOBS)
    {
        return Err(format!(
            "page_size must be between 1 and {MAX_RETAINED_JOBS}."
        ));
    }
    let req = JobListRequest {
        status: parsed.status,
        audit_id: parsed.audit_id,
        cwd: parsed.cwd,
        include_logs: parsed.include_logs,
        cursor: parsed.cursor,
        page_size: parsed.page_size,
    };
    Ok((req, parsed.compact))
}

const JOB_KILL_TARGET_ERR: &str = "Supply one job_id or up to eight distinct job_ids.";

pub fn parse_job_kill_args(
    args: Value,
    include_command_from_compact: impl FnOnce(Option<bool>) -> bool,
) -> Result<(ParsedJobKill, Option<bool>), String> {
    let parsed: JobKillArgs = parse_strict(args)?;
    if parsed.job_id.is_some() == parsed.job_ids.is_some() {
        return Err(JOB_KILL_TARGET_ERR.to_string());
    }
    let graceful_ms = parsed.graceful_ms.unwrap_or(0);
    if graceful_ms > MAX_GRACEFUL_MS {
        return Err(format!(
            "graceful_ms must be between 0 and {MAX_GRACEFUL_MS}."
        ));
    }
    let compact = parsed.compact;
    let include_command = Some(include_command_from_compact(compact));

    if let Some(job_id) = parsed.job_id {
        if job_id.is_empty() {
            return Err("job_id must be a non-empty string.".to_string());
        }
        return Ok((
            ParsedJobKill::Single(StopJobRequest {
                job_id,
                graceful_ms,
                discard: parsed.discard,
                include_command,
            }),
            compact,
        ));
    }

    let job_ids = parsed.job_ids.unwrap_or_default();
    let mut seen = HashSet::with_capacity(job_ids.len());
    if job_ids.is_empty()
        || job_ids.len() > MAX_BATCH_COMMANDS
        || job_ids
            .iter()
            .any(|id| id.is_empty() || !seen.insert(id.as_str()))
    {
        return Err(JOB_KILL_TARGET_ERR.to_string());
    }
    Ok((
        ParsedJobKill::Batch(StopJobsRequest {
            job_ids,
            graceful_ms,
            discard: parsed.discard,
            include_command,
        }),
        compact,
    ))
}

pub fn parse_doctor_args(args: Value) -> Result<(DoctorQuery, Option<bool>), String> {
    let parsed: DoctorArgs = parse_strict(args)?;
    if parsed.which_shell.is_some() && parsed.which.is_none() {
        return Err("which_shell requires which.".to_string());
    }
    let which = match parsed.which {
        Some(raw) => Some(check_program_name(&raw, "doctor.which")?),
        None => None,
    };
    let query = DoctorQuery {
        cwd: parsed.cwd,
        which,
        which_shell: parsed.which_shell,
        one_shot: false,
    };
    Ok((query, parsed.compact))
}

pub fn parse_wsl_doctor_args(args: Value) -> Result<(Option<String>, Option<bool>), String> {
    let parsed: WslDoctorArgs = parse_strict(args)?;
    Ok((parsed.cwd, parsed.compact))
}

pub fn parse_port_listeners_args(args: Value) -> Result<(u16, bool, Option<bool>), String> {
    let parsed: PortListenersArgs = parse_strict(args)?;
    if parsed.port == 0 {
        return Err(format!("port must be between 1 and {MAX_PORT}."));
    }
    Ok((parsed.port, parsed.check_excluded, parsed.compact))
}

pub fn parse_file_locks_args(args: Value) -> Result<(PathBuf, Option<bool>), String> {
    let parsed: FileLocksArgs = parse_strict(args)?;
    let validated = check_file_lock_path(&parsed.path, "file_locks.path")?;
    Ok((validated, parsed.compact))
}
