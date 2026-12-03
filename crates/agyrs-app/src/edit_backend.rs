//! Windows edit backend bridging `agyrs-edits` verification and lock diagnostics
//! onto the unified `agyrs-shell` execution service and `agyrs-win32` Restart Manager.

use agyrs_edits::{LockOwner, VerifyLogHandle, VerifyRequest, VerifyResult};
use agyrs_mcp::edit_services::{EditServices, EditSessionBackend};
use agyrs_shell::session::{ExecutionService, InlineVerifyRequest, PendingRetainedLog};
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Instant;
use tokio_util::sync::CancellationToken;

struct PendingShellLog(PendingRetainedLog);

impl VerifyLogHandle for PendingShellLog {
    fn retain(self: Box<Self>) -> String {
        self.0.retain()
    }
}

struct WindowsEditBackend {
    execution: Arc<ExecutionService>,
}

pub fn windows_edit_services(
    execution: Arc<ExecutionService>,
    can_execute: bool,
    can_read_log: bool,
) -> EditServices {
    EditServices::with_backend(
        Arc::new(WindowsEditBackend { execution }),
        can_execute,
        can_read_log,
    )
}

impl EditSessionBackend for WindowsEditBackend {
    fn run_verify<'a>(
        &'a self,
        req: VerifyRequest<'a>,
        standalone: bool,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = VerifyResult> + Send + 'a>> {
        Box::pin(async move {
            let started = Instant::now();
            let launch = InlineVerifyRequest {
                command: req.command.to_owned(),
                cwd: req.cwd.to_owned(),
                deadline: req.deadline,
                capture_bytes: agyrs_verify::VERIFY_MAX_CAPTURE_BYTES,
                retain_log: req.retain_log,
            };
            let decode = agyrs_core::process::decode_process_segment;
            let capture = if standalone {
                self.execution
                    .execute_standalone_verify_with_decoder(launch, cancel, decode)
                    .await
            } else {
                self.execution
                    .execute_inline_verify_with_decoder(launch, cancel, decode)
                    .await
            };
            let output = agyrs_core::process::ExecOutput {
                exit_code: capture.exit_code,
                stdout: capture.stdout,
                stderr: capture.stderr,
                timed_out: capture.timed_out,
                error: capture.error,
            };
            let pending_log = capture
                .pending_log
                .map(|pending| Box::new(PendingShellLog(pending)) as Box<dyn VerifyLogHandle>);
            VerifyResult {
                executed: agyrs_verify::prepare_executed_verify(
                    req.command,
                    output,
                    started.elapsed().as_millis(),
                    req.max_bytes,
                ),
                log_id: None,
                pending_log,
                capture_truncated: capture.capture_truncated,
            }
        })
    }

    fn lock_owners<'a>(
        &'a self,
        path: &'a Path,
    ) -> Pin<Box<dyn Future<Output = Vec<LockOwner>> + Send + 'a>> {
        let path = path.to_owned();
        let jobs = Arc::clone(self.execution.jobs());
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let Ok(info) = agyrs_win32::win32::query_file_locks(&path) else {
                    return Vec::new();
                };
                info.owners
                    .into_iter()
                    .map(|owner| LockOwner {
                        pid: owner.pid,
                        process_name: owner.name,
                        job_id: jobs.job_id_for_pid(owner.pid),
                    })
                    .collect()
            })
            .await
            .unwrap_or_default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CancellationToken, EditSessionBackend, ExecutionService, Instant, WindowsEditBackend,
    };
    use agyrs_edits::VerifyRequest;
    use agyrs_shell::session::ExecutionServiceConfig;
    use std::sync::Arc;
    use std::time::Duration;

    #[tokio::test]
    async fn windows_session_and_portable_verifier_render_the_same_capture() {
        let service = ExecutionService::with_config(ExecutionServiceConfig {
            one_shot: true,
            ..Default::default()
        });
        let backend = WindowsEditBackend {
            execution: Arc::clone(&service),
        };
        let cwd = std::env::temp_dir();
        for command in ["echo verified", "echo fatal: fixture failed >&2; exit 17"] {
            let original =
                agyrs_verify::execute_and_prepare_verify(command, &cwd, 10_000, 9_800).await;
            let result = backend
                .run_verify(
                    VerifyRequest {
                        command,
                        cwd: &cwd,
                        deadline: Instant::now() + Duration::from_secs(10),
                        max_bytes: 9_800,
                        retain_log: false,
                    },
                    false,
                    CancellationToken::new(),
                )
                .await;
            assert_eq!(result.executed.output.exit_code, original.output.exit_code);
            assert_eq!(result.executed.status, original.status);
            assert_eq!(
                result.executed.prepared.body_text,
                original.prepared.body_text
            );
            assert!(result.log_id.is_none());
            assert!(result.pending_log.is_none());
        }
        service.close().await;
    }
}
