//! Session services and request-scoped limits used by the edit transaction.

use agyrs_core::process::ExecOutput;
use agyrs_verify::{ExecutedVerify, execute_and_prepare_verify, prepare_executed_verify};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::Instant;

pub struct VerifyRequest<'a> {
    pub command: &'a str,
    pub cwd: &'a Path,
    /// Includes time already spent planning and committing the edit, and any executor queue.
    pub deadline: Instant,
    pub max_bytes: usize,
    pub retain_log: bool,
}

pub struct VerifyResult {
    pub executed: ExecutedVerify,
    pub log_id: Option<String>,
    pub capture_truncated: bool,
}

pub trait VerifyRunner: Send + Sync {
    /// Return after subprocess cleanup so the caller can safely restore committed files.
    fn run<'a>(
        &'a self,
        request: VerifyRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = VerifyResult> + Send + 'a>>;
}

#[derive(Clone, Copy, Default)]
pub struct EditServices<'a> {
    pub verify_runner: Option<&'a dyn VerifyRunner>,
    pub log_read_enabled: bool,
    pub extra_read_only_dirs: &'a [PathBuf],
    pub entered_at: Option<Instant>,
}

pub(crate) struct LocalVerifyRunner;

impl VerifyRunner for LocalVerifyRunner {
    fn run<'a>(
        &'a self,
        request: VerifyRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = VerifyResult> + Send + 'a>> {
        Box::pin(async move {
            let remaining = request.deadline.saturating_duration_since(Instant::now());
            let timeout_ms = u64::try_from(remaining.as_millis()).unwrap_or(u64::MAX);
            let executed = if timeout_ms == 0 {
                prepare_executed_verify(
                    request.command,
                    ExecOutput {
                        exit_code: None,
                        stdout: String::new(),
                        stderr: String::new(),
                        timed_out: true,
                        error: None,
                    },
                    0,
                    request.max_bytes,
                )
            } else {
                execute_and_prepare_verify(
                    request.command,
                    request.cwd,
                    timeout_ms,
                    request.max_bytes,
                )
                .await
            };
            VerifyResult {
                executed,
                log_id: None,
                capture_truncated: false,
            }
        })
    }
}
