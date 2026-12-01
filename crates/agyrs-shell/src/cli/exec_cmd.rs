//! One-shot foreground CLI execution (`agyrs-shell exec --stdin-json [--log-dir DIR]`).

use crate::jobs::AuditTarget;
use crate::output::RawByteTap;
use crate::session::{
    ExecuteRequest, ExecutionService, ExecutionServiceConfig, OneShotExecInput,
    StaticWorkspaceProvider, base_result_map, validate_execute_request,
};
use crate::shared::error_code::ErrorCode;
use crate::shared::limits::MAX_CLI_REQUEST_BYTES;
use serde_json::{Map, Value, json};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

struct RawLogFiles {
    stdout_path: PathBuf,
    stderr_path: PathBuf,
    stdout_file: Option<File>,
    stderr_file: Option<File>,
    errors: Map<String, Value>,
}

impl RawLogFiles {
    fn create(parent_dir: &str, base_cwd: &Path) -> Result<Self, String> {
        let base = super::resolve_path_against(base_cwd, Path::new(parent_dir));
        fs::create_dir_all(&base)
            .map_err(|e| format!("Could not prepare log directory {}: {e}", base.display()))?;

        let run_dir = create_unique_run_dir(&base)?;
        let stdout_path = run_dir.join("stdout.log");
        let stderr_path = run_dir.join("stderr.log");

        let stdout_file = match open_exclusive(&stdout_path) {
            Ok(f) => f,
            Err(err) => {
                let _ = fs::remove_dir(&run_dir);
                return Err(format!("Could not create {}: {err}", stdout_path.display()));
            }
        };
        let stderr_file = match open_exclusive(&stderr_path) {
            Ok(f) => f,
            Err(err) => {
                drop(stdout_file);
                let _ = fs::remove_file(&stdout_path);
                let _ = fs::remove_dir(&run_dir);
                return Err(format!("Could not create {}: {err}", stderr_path.display()));
            }
        };

        Ok(Self {
            stdout_path,
            stderr_path,
            stdout_file: Some(stdout_file),
            stderr_file: Some(stderr_file),
            errors: Map::new(),
        })
    }

    fn write_chunk(&mut self, stream: &str, chunk: &[u8]) {
        let slot = if stream == "stdout" {
            &mut self.stdout_file
        } else {
            &mut self.stderr_file
        };
        let Some(file) = slot.as_mut() else {
            return;
        };
        if let Err(err) = file.write_all(chunk) {
            self.errors
                .entry(stream.to_string())
                .or_insert_with(|| json!(err.to_string()));
            *slot = None;
        }
    }

    fn close(&mut self) {
        for (stream, slot) in [
            ("stdout", &mut self.stdout_file),
            ("stderr", &mut self.stderr_file),
        ] {
            if let Some(mut f) = slot.take()
                && let Err(err) = f.flush()
            {
                self.errors
                    .entry(stream.to_string())
                    .or_insert_with(|| json!(err.to_string()));
            }
        }
    }

    fn output_files_json(&self) -> Value {
        json!({
            "stdout": self.stdout_path.to_string_lossy(),
            "stderr": self.stderr_path.to_string_lossy(),
        })
    }
}

fn create_unique_run_dir(base: &Path) -> Result<PathBuf, String> {
    let candidate = base.join(format!("run-{}", Uuid::new_v4().simple()));
    fs::create_dir(&candidate).map_err(|err| {
        format!(
            "Could not create run log directory {}: {err}",
            candidate.display()
        )
    })?;
    Ok(candidate)
}

fn open_exclusive(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

fn validate_exec_args(stdin_json: bool, log_dir: Option<&str>) -> Result<(), String> {
    if !stdin_json {
        return Err("Use --stdin-json and supply one JSON request on stdin.".to_string());
    }
    if log_dir.is_some_and(|dir| dir.trim().is_empty()) {
        return Err("--log-dir requires a non-empty directory path.".to_string());
    }
    Ok(())
}

fn parse_request_bytes(bytes: &[u8]) -> Result<ExecuteRequest, String> {
    if bytes.len() > MAX_CLI_REQUEST_BYTES {
        return Err("The JSON request exceeds 16 MiB.".to_string());
    }
    let body = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let text = std::str::from_utf8(body)
        .map_err(|_| "Expected one UTF-8 JSON object on stdin.".to_string())?;
    let raw_val: Value = serde_json::from_str(text)
        .map_err(|_| "Expected one UTF-8 JSON object on stdin.".to_string())?;
    if !raw_val.is_object() {
        return Err("Expected one UTF-8 JSON object on stdin.".to_string());
    }
    let parsed: OneShotExecInput = serde_json::from_value(raw_val).map_err(|e| e.to_string())?;
    let req = parsed.into_execute_request();
    let _ = validate_execute_request(&req)?;
    Ok(req)
}

fn read_stdin_bounded() -> Result<Vec<u8>, String> {
    let stdin = io::stdin();
    let mut handle = stdin.lock().take((MAX_CLI_REQUEST_BYTES as u64) + 1);
    let mut buf = Vec::new();
    handle
        .read_to_end(&mut buf)
        .map_err(|e| format!("Failed to read stdin: {e}"))?;
    if buf.len() > MAX_CLI_REQUEST_BYTES {
        return Err("The JSON request exceeds 16 MiB.".to_string());
    }
    Ok(buf)
}

fn signal_exit_code(signal: &str) -> i32 {
    match signal {
        "SIGHUP" => 129,
        "SIGINT" => 130,
        "SIGTERM" => 143,
        _ => 130,
    }
}

fn compute_exit_code(result: &Map<String, Value>, interrupted: Option<&str>) -> i32 {
    let kill_failed = result
        .get("kill_failed")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let has_log_error = result.contains_key("log_error");
    if kill_failed || has_log_error {
        return 1;
    }
    if let Some(sig) = interrupted {
        return signal_exit_code(sig);
    }
    if result.get("timed_out").and_then(Value::as_bool) == Some(true) {
        return 124;
    }
    if result.get("error_code").is_some_and(|v| !v.is_null()) {
        return 1;
    }
    match result.get("exit_code").and_then(Value::as_i64) {
        Some(code) if code >= 0 => code as i32,
        _ => 1,
    }
}

fn format_ordered_cli_outcome(
    mut map: Map<String, Value>,
    interrupted: Option<&str>,
    logs: Option<&RawLogFiles>,
) -> (String, i32) {
    map.shift_remove("previewOverlap");

    if let Some(log_files) = logs {
        map.insert("output_files".to_string(), log_files.output_files_json());
        if !log_files.errors.is_empty() {
            map.insert(
                "log_error".to_string(),
                Value::Object(log_files.errors.clone()),
            );
        }
    }

    let kill_failed = map
        .get("kill_failed")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if let Some(sig) = interrupted
        && !kill_failed
    {
        let existing_code = map.get("error_code").and_then(Value::as_str);
        if existing_code == Some(ErrorCode::ExecCancelled.as_str()) {
            map.insert(
                "hint".to_string(),
                json!(format!(
                    "The CLI received {sig} during startup. The command did not start."
                )),
            );
        } else {
            map.insert(
                "error_code".to_string(),
                json!(ErrorCode::ExecCancelled.as_str()),
            );
            map.insert(
                "hint".to_string(),
                json!(format!(
                    "The CLI received {sig}; execution was cancelled and the process tree was stopped."
                )),
            );
        }
    }

    let exit_code_cli = compute_exit_code(&map, interrupted);

    let head = [
        ("ok", Some(Value::Bool(exit_code_cli == 0))),
        (
            "exit_code",
            Some(map.shift_remove("exit_code").unwrap_or(json!(-1))),
        ),
        (
            "error_code",
            map.shift_remove("error_code").filter(|v| !v.is_null()),
        ),
        ("hint", map.shift_remove("hint").filter(|v| !v.is_null())),
    ];
    let tail = [
        (
            "stderr",
            Some(map.shift_remove("stderr").unwrap_or_else(|| json!(""))),
        ),
        ("stderr_tail", map.shift_remove("stderr_tail")),
        (
            "stdout",
            Some(map.shift_remove("stdout").unwrap_or_else(|| json!(""))),
        ),
        ("stdout_tail", map.shift_remove("stdout_tail")),
    ];

    let mut ordered = Map::with_capacity(map.len() + 8);
    let push_fields = |dst: &mut Map<String, Value>, fields: [(&str, Option<Value>); 4]| {
        for (k, v) in fields {
            if let Some(val) = v {
                dst.insert(k.to_string(), val);
            }
        }
    };
    push_fields(&mut ordered, head);
    ordered.extend(map);
    push_fields(&mut ordered, tail);

    let json_text = serde_json::to_string(&Value::Object(ordered)).unwrap_or_else(|_| {
        r#"{"ok":false,"error":"failed to serialize exec result"}"#.to_string()
    });
    (json_text, exit_code_cli)
}

async fn run_exec_inner(
    stdin_json: bool,
    stdin_bytes: &[u8],
    log_dir: Option<&str>,
    cwd: PathBuf,
    audit_target: AuditTarget,
    cancel: CancellationToken,
    interrupted: Arc<Mutex<Option<&'static str>>>,
) -> Result<(String, i32), String> {
    validate_exec_args(stdin_json, log_dir)?;
    let req = parse_request_bytes(stdin_bytes)?;
    let shared_logs = log_dir
        .map(|dir| RawLogFiles::create(dir, &cwd).map(|f| Arc::new(Mutex::new(f))))
        .transpose()?;

    let make_tap = |stream: &'static str| {
        shared_logs.as_ref().map(|logs| {
            let logs = Arc::clone(logs);
            RawByteTap::new(move |chunk| {
                logs.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .write_chunk(stream, chunk);
            })
        })
    };

    let service = ExecutionService::with_config(ExecutionServiceConfig {
        workspace: Arc::new(StaticWorkspaceProvider::new(cwd)),
        audit_target,
        stdout_tap: make_tap("stdout"),
        stderr_tap: make_tap("stderr"),
        one_shot: true,
        ..ExecutionServiceConfig::default()
    });

    let outcome_res = service.execute(req, cancel, None, None).await;
    service.close().await;

    if let Some(ref logs) = shared_logs {
        logs.lock().unwrap_or_else(|e| e.into_inner()).close();
    }

    let outcome_val = outcome_res?;
    let sig = *interrupted.lock().unwrap_or_else(|e| e.into_inner());
    let map = match outcome_val {
        Value::Object(m) => m,
        _ => base_result_map(),
    };
    let logs_guard = shared_logs
        .as_ref()
        .map(|logs| logs.lock().unwrap_or_else(|e| e.into_inner()));
    Ok(format_ordered_cli_outcome(map, sig, logs_guard.as_deref()))
}

/// Core testable one-shot runner operating on caller-supplied request bytes and cancellation token.
pub(crate) async fn run_exec_core(
    stdin_json: bool,
    stdin_bytes: &[u8],
    log_dir: Option<&str>,
    cwd: PathBuf,
    audit_target: AuditTarget,
    cancel: CancellationToken,
    interrupted: Arc<Mutex<Option<&'static str>>>,
) -> (String, i32) {
    run_exec_inner(
        stdin_json,
        stdin_bytes,
        log_dir,
        cwd,
        audit_target,
        cancel,
        interrupted,
    )
    .await
    .unwrap_or_else(|msg| (super::error_json(&msg), 1))
}

async fn wait_for_interrupt_signal() -> &'static str {
    let _ = tokio::signal::ctrl_c().await;
    "SIGINT"
}

/// CLI entrypoint for `agyrs-shell exec --stdin-json [--log-dir DIR]` (alias `run`).
pub async fn run_exec(stdin_json: bool, log_dir: Option<String>) -> Result<i32, String> {
    validate_exec_args(stdin_json, log_dir.as_deref())?;
    let stdin_bytes = read_stdin_bounded()?;

    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let cancel = CancellationToken::new();
    let interrupted: Arc<Mutex<Option<&'static str>>> = Arc::new(Mutex::new(None));

    let sig_cancel = cancel.clone();
    let sig_store = Arc::clone(&interrupted);
    let sig_task = tokio::spawn(async move {
        let sig = wait_for_interrupt_signal().await;
        {
            let mut guard = sig_store.lock().unwrap_or_else(|e| e.into_inner());
            if guard.is_none() {
                *guard = Some(sig);
            }
        }
        sig_cancel.cancel();
    });

    let (json_out, exit_code) = run_exec_core(
        stdin_json,
        &stdin_bytes,
        log_dir.as_deref(),
        cwd,
        AuditTarget::Default,
        cancel,
        interrupted,
    )
    .await;

    sig_task.abort();
    println!("{json_out}");
    Ok(exit_code)
}

#[cfg(test)]
#[path = "exec_cmd_tests.rs"]
mod tests;
