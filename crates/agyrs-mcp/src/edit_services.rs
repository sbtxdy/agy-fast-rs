//! Session services shared by code tool dispatch, local CLI edits and IPC.

use crate::protocol::ToolCallOverrides;
use agyrs_core::{AstAnalyzer, ToolOutput, ToolRuntimeConfig};
use agyrs_edits::{ApplyEditsRequest, EditServices as EditBindings};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

#[cfg(windows)]
use agyrs_shell::session::ExecutionService;
#[cfg(windows)]
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct EditServices {
    #[cfg(windows)]
    runner: Option<SessionVerify>,
    command_execution_allowed: bool,
    log_read_enabled: bool,
}

impl Default for EditServices {
    fn default() -> Self {
        Self {
            #[cfg(windows)]
            runner: None,
            command_execution_allowed: true,
            log_read_enabled: false,
        }
    }
}

impl EditServices {
    #[cfg(windows)]
    pub fn windows(
        execution: Arc<ExecutionService>,
        can_execute: bool,
        can_read_log: bool,
    ) -> Self {
        Self {
            runner: Some(SessionVerify {
                execution,
                cancel: CancellationToken::new(),
            }),
            command_execution_allowed: can_execute,
            log_read_enabled: can_read_log,
        }
    }

    pub fn command_execution_allowed(&self) -> bool {
        self.command_execution_allowed
    }

    fn bindings<'a>(
        &'a self,
        entered_at: Instant,
        read_only_dirs: &'a [PathBuf],
    ) -> EditBindings<'a> {
        EditBindings {
            #[cfg(windows)]
            verify_runner: self
                .runner
                .as_ref()
                .map(|r| r as &dyn agyrs_edits::VerifyRunner),
            #[cfg(not(windows))]
            verify_runner: None,
            entered_at: Some(entered_at),
            log_read_enabled: self.log_read_enabled,
            extra_read_only_dirs: read_only_dirs,
            command_execution_allowed: self.command_execution_allowed,
            #[cfg(windows)]
            lock_diagnostics: self
                .runner
                .as_ref()
                .map(|r| r as &dyn agyrs_edits::LockDiagnostics),
            #[cfg(not(windows))]
            lock_diagnostics: None,
        }
    }

    pub async fn apply(
        &self,
        args: Value,
        cwd: &Path,
        config: ToolRuntimeConfig,
        analyzer: Arc<dyn AstAnalyzer>,
        call: ToolCallOverrides,
    ) -> ToolOutput {
        #[cfg(windows)]
        let services = {
            let mut services = self.clone();
            if let (Some(runner), Some(cancel)) = (&mut services.runner, call.cancel) {
                runner.cancel = cancel;
            }
            services
        };
        #[cfg(not(windows))]
        let services = self;
        agyrs_edits::run_apply_edits_with_services(
            args,
            cwd,
            config,
            Some(analyzer),
            services.bindings(call.entered_at.unwrap_or_else(Instant::now), &[]),
        )
        .await
    }

    pub(crate) async fn standalone_verify(
        &self,
        command: &str,
        cwd: &Path,
        config: agyrs_verify::StandaloneVerifyConfig,
    ) -> ToolOutput {
        #[cfg(windows)]
        if let Some(runner) = &self.runner {
            return agyrs_verify::runner::run_standalone_verify_with(
                command,
                cwd,
                config,
                async |command, cwd, timeout_ms, max_bytes| {
                    runner
                        .execute(
                            agyrs_edits::VerifyRequest {
                                command,
                                cwd,
                                deadline: Instant::now()
                                    + std::time::Duration::from_millis(timeout_ms),
                                max_bytes,
                                retain_log: false,
                            },
                            true,
                        )
                        .await
                        .executed
                },
            )
            .await;
        }
        agyrs_verify::run_standalone_verify(command, cwd, config).await
    }

    pub(crate) async fn apply_request(
        &self,
        request: ApplyEditsRequest,
        cwd: &Path,
        config: ToolRuntimeConfig,
        read_only_dirs: &[PathBuf],
        entered_at: Instant,
    ) -> ToolOutput {
        agyrs_edits::run_apply_edits_request_with_services(
            request,
            cwd,
            config,
            Some(Arc::new(agyrs_outline::TreeSitterAstAnalyzer)),
            self.bindings(entered_at, read_only_dirs),
        )
        .await
    }
}

#[cfg(windows)]
#[derive(Clone)]
struct SessionVerify {
    execution: Arc<ExecutionService>,
    cancel: CancellationToken,
}

#[cfg(windows)]
impl agyrs_edits::LockDiagnostics for SessionVerify {
    fn owners<'a>(
        &'a self,
        path: &'a Path,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Vec<agyrs_edits::LockOwner>> + Send + 'a>>
    {
        let path = path.to_owned();
        let jobs = Arc::clone(self.execution.jobs());
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let Ok(info) = agyrs_win32::win32::query_file_locks(&path) else {
                    return Vec::new();
                };
                info.owners
                    .into_iter()
                    .map(|owner| agyrs_edits::LockOwner {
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

#[cfg(windows)]
impl agyrs_edits::VerifyRunner for SessionVerify {
    fn run<'a>(
        &'a self,
        req: agyrs_edits::VerifyRequest<'a>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = agyrs_edits::VerifyResult> + Send + 'a>>
    {
        Box::pin(self.execute(req, false))
    }
}

#[cfg(windows)]
impl SessionVerify {
    async fn execute(
        &self,
        req: agyrs_edits::VerifyRequest<'_>,
        standalone: bool,
    ) -> agyrs_edits::VerifyResult {
        let started = Instant::now();
        let launch = agyrs_shell::session::InlineVerifyRequest {
            command: req.command.to_owned(),
            cwd: req.cwd.to_owned(),
            deadline: req.deadline,
            capture_bytes: agyrs_verify::VERIFY_MAX_CAPTURE_BYTES,
            retain_log: req.retain_log,
        };
        let cancel = self.cancel.clone();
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
        agyrs_edits::VerifyResult {
            executed: agyrs_verify::prepare_executed_verify(
                req.command,
                output,
                started.elapsed().as_millis(),
                req.max_bytes,
            ),
            log_id: capture.log_id,
            capture_truncated: capture.capture_truncated,
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::{CancellationToken, ExecutionService, Instant, SessionVerify};
    use agyrs_edits::{VerifyRequest, VerifyRunner};
    use agyrs_shell::session::ExecutionServiceConfig;
    use std::time::Duration;

    #[tokio::test]
    async fn windows_session_and_portable_verifier_render_the_same_capture() {
        let service = ExecutionService::with_config(ExecutionServiceConfig {
            one_shot: true,
            ..Default::default()
        });
        let runner = SessionVerify {
            execution: service.clone(),
            cancel: CancellationToken::new(),
        };
        let cwd = std::env::temp_dir();
        for command in ["echo verified", "echo fatal: fixture failed >&2; exit 17"] {
            let original =
                agyrs_verify::execute_and_prepare_verify(command, &cwd, 10_000, 9_800).await;
            let result = runner
                .run(VerifyRequest {
                    command,
                    cwd: &cwd,
                    deadline: Instant::now() + Duration::from_secs(10),
                    max_bytes: 9_800,
                    retain_log: false,
                })
                .await;
            assert_eq!(result.executed.output.exit_code, original.output.exit_code);
            assert_eq!(result.executed.status, original.status);
            assert_eq!(
                result.executed.prepared.body_text,
                original.prepared.body_text
            );
            assert!(result.log_id.is_none());
        }
        service.close().await;
    }
}
