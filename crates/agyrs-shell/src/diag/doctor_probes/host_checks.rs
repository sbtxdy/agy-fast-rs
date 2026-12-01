//! Bounded Windows host checks executed after the Bash probe: audit directory writability,
//! native Windows Job Object creation, and post-probe working directory validation.

use super::available_tool_names;
use crate::audit::{AuditDirCheck, audit_dir, check_audit_directory_writable};
use crate::diag::doctor::{DoctorReport, JobObjectCheck, WindowsHostChecks};
use crate::diag::system_checks::host_error_hint;
use crate::diag::{BlockingOutcome, run_blocking_cancellable};
use crate::exec::{PreflightError, check_windows_cwd};
use crate::shared::error_code::ErrorCode;
use crate::shared::limits::SPAWN_PATH_CHECK_MS;
use crate::win32::CommandJob;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const AUDIT_DIR_PROBE_TIMEOUT: Duration = Duration::from_millis(1_500);

pub(crate) async fn check_post_probe_cwd_error(
    cwd_path: &Path,
    cwd_display: &str,
    warnings: &mut Vec<String>,
    cancel: &CancellationToken,
    cancel_msg: &str,
) -> Result<(), Box<DoctorReport>> {
    match check_windows_cwd(
        cwd_path,
        Duration::from_millis(SPAWN_PATH_CHECK_MS),
        cancel.clone(),
    )
    .await
    {
        Ok(_) => Ok(()),
        Err(PreflightError::Timeout) => Err(Box::new(DoctorReport::cwd_timeout(
            cwd_display.to_string(),
            std::mem::take(warnings),
        ))),
        Err(PreflightError::Cancelled) => Err(Box::new(DoctorReport::cancelled(
            cwd_display.to_string(),
            std::mem::take(warnings),
            cancel_msg,
        ))),
        Err(PreflightError::InvalidCwd {
            cwd: cwd_str,
            message,
            ..
        }) => {
            let suffix = format!(" cwd: {cwd_str}");
            let detail = message.strip_suffix(&suffix).unwrap_or(&message).trim();
            let base = host_error_hint(ErrorCode::InvalidCwd).unwrap_or("");
            let hint = match (detail.is_empty(), base.is_empty()) {
                (false, false) => format!("{detail} {base}"),
                (false, true) => detail.to_string(),
                (true, _) => base.to_string(),
            };
            Err(Box::new(DoctorReport::minimal_error(
                Some(ErrorCode::InvalidCwd),
                Some(hint),
                cwd_display.to_string(),
                std::mem::take(warnings),
                message,
            )))
        }
    }
}

async fn check_audit_dir_bounded(
    dir: PathBuf,
    cancel: &CancellationToken,
) -> Result<AuditDirCheck, ()> {
    let dir_clone = dir.clone();
    match run_blocking_cancellable(cancel, Some(AUDIT_DIR_PROBE_TIMEOUT), move || {
        check_audit_directory_writable(&dir_clone)
    })
    .await
    {
        BlockingOutcome::Cancelled => Err(()),
        BlockingOutcome::Done(Ok(check)) => Ok(check),
        BlockingOutcome::Done(Err(err)) => Ok(AuditDirCheck {
            path: dir,
            writable: Some(false),
            checked_directory: None,
            parent_writable: None,
            error: Some(err.to_string()),
        }),
        BlockingOutcome::TimedOut => Ok(AuditDirCheck {
            path: dir,
            writable: None,
            checked_directory: None,
            parent_writable: None,
            error: Some("CHECK_TIMED_OUT".to_string()),
        }),
    }
}

fn check_windows_job() -> WindowsHostChecks {
    let job_check = match CommandJob::create() {
        Ok(_job) => JobObjectCheck {
            ok: true,
            error: None,
        },
        Err(err) => JobObjectCheck {
            ok: false,
            error: Some(err.to_string()),
        },
    };
    WindowsHostChecks {
        job_object: Some(job_check),
    }
}

pub(crate) struct IndependentHostChecks {
    pub(crate) audit_directory: AuditDirCheck,
    pub(crate) windows: Option<WindowsHostChecks>,
}

pub(crate) async fn run_independent_host_checks(
    cwd_display: &str,
    cancel: &CancellationToken,
) -> Result<IndependentHostChecks, Box<DoctorReport>> {
    let Ok(audit_directory) = check_audit_dir_bounded(audit_dir(), cancel).await else {
        return Err(Box::new(DoctorReport::cancelled(
            cwd_display.to_string(),
            Vec::new(),
            "Bash diagnosis cancelled.",
        )));
    };
    let windows = Some(check_windows_job());
    Ok(IndependentHostChecks {
        audit_directory,
        windows,
    })
}

pub(crate) struct PostProbeChecks {
    pub(crate) available_tools: Vec<String>,
    pub(crate) audit_directory: AuditDirCheck,
    pub(crate) windows: Option<WindowsHostChecks>,
}

pub(crate) async fn finalize_post_probe_checks(
    native_tools: &BTreeMap<String, String>,
    independent: IndependentHostChecks,
    cwd_display: &str,
    warnings: &mut Vec<String>,
    cancel: &CancellationToken,
) -> Result<PostProbeChecks, Box<DoctorReport>> {
    let Some(available_tools) = available_tool_names(native_tools, warnings, cancel).await else {
        return Err(Box::new(DoctorReport::cancelled(
            cwd_display.to_string(),
            std::mem::take(warnings),
            "Bash diagnosis cancelled.",
        )));
    };

    if let Some(ref err) = independent.audit_directory.error {
        warnings.push(format!("Audit directory write probe failed: {err}"));
    }
    if let Some(job) = independent
        .windows
        .as_ref()
        .and_then(|w| w.job_object.as_ref())
        && !job.ok
    {
        let err = job.error.as_deref().unwrap_or("unknown error");
        warnings.push(format!("Windows Job Object check failed: {err}"));
    }

    Ok(PostProbeChecks {
        available_tools,
        audit_directory: independent.audit_directory,
        windows: independent.windows,
    })
}
