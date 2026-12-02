//! MCP session composition, 11-tool dispatch (filtered by [`ToolFilter`]), `agyrs-shell-guide`
//! prompt, diagnostic workspace resolution, and coordinated shutdown.

use crate::diag::{DiagnosticsTracker, DoctorQuery, build_pid_summary, server_identity};
use crate::exec::Heartbeat;
use crate::jobs::{JobRegistry, ReadJobRequest, RegistryLimits};
use crate::mcp::progress::McpHeartbeat;
use crate::mcp::protocol::{McpHandler, PeerHandle, RequestContext, RpcError};
use crate::mcp::resources::{list_resource_templates, list_resources, read_resource};
use crate::mcp::responses::{
    compact_text_budget, tool_error_json, tool_invalid_params, tool_not_found, tool_ok_json,
    tool_ok_json_with_pid_summary, tool_read_ok_json,
};
use crate::mcp::schemas::{
    ParsedJobKill, parse_doctor_args, parse_exec_args, parse_exec_batch_args,
    parse_file_locks_args, parse_job_kill_args, parse_job_list_args, parse_job_start_args,
    parse_job_wait_args, parse_log_read_args, parse_port_listeners_args, parse_wsl_doctor_args,
    tool_definitions_for, tool_definitions_result_json_for,
};
use crate::mcp::workspace::{McpWorkspaceResolver, RootsFetcher};
use crate::session::{
    BatchRequest, ExecuteRequest, ExecutionService, ExecutionServiceConfig, WorkspaceError,
};
use crate::shared::limits::{
    ROOTS_CACHE_TTL_MS, ROOTS_LIST_CHANGED_CACHE_TTL_MS, ROOTS_TIMEOUT_MS,
};
use crate::shared::settings::use_compact;
use crate::shared::tools::{ReachableExits, ToolFilter, instructions_for, shell_guide_body};
use crate::shared::win_path::{is_direct_wsl_cwd, is_self_contained_windows_cwd};
use serde::Serialize;
use serde_json::{Value, json};
use std::borrow::Cow;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::OnceCell;

const PROMPT_NAME: &str = "agyrs-shell-guide";
const PROMPT_TITLE: &str = "How to drive the Windows shell through agyrs-shell";
const PROMPT_DESCRIPTION: &str = "Call this prompt once to load the exact calling rules for exec, batches, background jobs, and paging.";
const CWD_LOOKUP_TIMEOUT_HINT: &str = "Working directory lookup timed out. Pass an absolute Windows drive path or check the mapped drive.";

enum ExecCall {
    Single(ExecuteRequest),
    Batch(BatchRequest),
}

enum DoctorTarget {
    Host(DoctorQuery),
    Wsl(Option<String>),
}

/// Optional overrides when constructing an [`McpSession`] (including `--tools`/`--eager-tools`).
pub struct McpSessionConfig {
    pub execution_config: Option<ExecutionServiceConfig>,
    pub tool_filter: ToolFilter,
    pub default_workspace: Option<PathBuf>,
    pub workspace_ttl: Duration,
    pub workspace_list_changed_ttl: Duration,
    pub workspace_timeout: Duration,
    pub roots_fetcher: Option<RootsFetcher>,
}

impl Default for McpSessionConfig {
    fn default() -> Self {
        Self {
            execution_config: None,
            tool_filter: ToolFilter::default(),
            default_workspace: None,
            workspace_ttl: Duration::from_millis(ROOTS_CACHE_TTL_MS),
            workspace_list_changed_ttl: Duration::from_millis(ROOTS_LIST_CHANGED_CACHE_TTL_MS),
            workspace_timeout: Duration::from_millis(ROOTS_TIMEOUT_MS),
            roots_fetcher: None,
        }
    }
}

/// Complete MCP session coordinating workspace `roots/list`, diagnostics, job registry,
/// tool exposure filtering, and execution orchestration.
pub struct McpSession {
    peer: PeerHandle,
    tool_filter: ToolFilter,
    instructions: Cow<'static, str>,
    tools_list_json: String,
    modern_2026: AtomicBool,
    workspace: McpWorkspaceResolver,
    diagnostics: DiagnosticsTracker,
    execution: Arc<ExecutionService>,
    close_once: OnceCell<()>,
}

impl McpSession {
    /// Construct a production MCP session bound to `peer`.
    pub fn new(peer: PeerHandle) -> Arc<Self> {
        Self::with_config(peer, McpSessionConfig::default())
    }

    /// Construct an MCP session with explicit overrides (e.g. custom [`ToolFilter`] or TTL).
    pub fn with_config(peer: PeerHandle, cfg: McpSessionConfig) -> Arc<Self> {
        let fetcher = cfg
            .roots_fetcher
            .unwrap_or_else(|| default_roots_fetcher(peer.clone()));
        let workspace = McpWorkspaceResolver::with_ttls_and_workspace(
            fetcher,
            false,
            cfg.workspace_ttl,
            cfg.workspace_list_changed_ttl,
            cfg.workspace_timeout,
            cfg.default_workspace,
        );
        let reachable_exits = ReachableExits::from_tool_filter(&cfg.tool_filter);
        let mut exec_cfg = cfg.execution_config.unwrap_or_else(|| {
            let jobs = Arc::new(JobRegistry::with_limits(RegistryLimits {
                reachable_exits,
                ..RegistryLimits::default()
            }));
            let audit_target = jobs.limits().audit_target.clone();
            ExecutionServiceConfig {
                jobs,
                audit_target,
                reachable_exits: Some(reachable_exits),
                ..ExecutionServiceConfig::default()
            }
        });
        if exec_cfg.reachable_exits.is_none() {
            exec_cfg.reachable_exits = Some(reachable_exits);
        }
        exec_cfg.workspace = Arc::new(workspace.clone());
        let execution = ExecutionService::with_config(exec_cfg);
        let diagnostics = DiagnosticsTracker::new();
        let instructions = instructions_for(&cfg.tool_filter);
        let tools_list_json = tool_definitions_result_json_for(&cfg.tool_filter);

        Arc::new(Self {
            peer,
            tool_filter: cfg.tool_filter,
            instructions,
            tools_list_json,
            modern_2026: AtomicBool::new(false),
            workspace,
            diagnostics,
            execution,
            close_once: OnceCell::new(),
        })
    }

    pub fn workspace(&self) -> &McpWorkspaceResolver {
        &self.workspace
    }

    pub fn execution(&self) -> &Arc<ExecutionService> {
        &self.execution
    }

    /// Idempotently close the session: abort workspace lookups, stop diagnostics and all active
    /// execution trees/jobs, drain WSL guards, and flush pending audit writes.
    pub async fn close(&self) {
        let _ = self
            .close_once
            .get_or_init(|| async {
                self.workspace.close();
                self.peer.shutdown();
                tokio::join!(self.diagnostics.close(), self.execution.close());
            })
            .await;
    }

    async fn dispatch_tool(&self, name: &str, arguments: Value, ctx: RequestContext) -> Value {
        self.dispatch_tool_inner(name, arguments, ctx)
            .await
            .unwrap_or_else(|msg| tool_invalid_params(name, &msg))
    }

    async fn dispatch_tool_inner(
        &self,
        name: &str,
        arguments: Value,
        ctx: RequestContext,
    ) -> Result<Value, String> {
        if !self.tool_filter.is_enabled(name) {
            return Ok(tool_not_found(name));
        }
        match name {
            "exec" => {
                let (req, compact) = parse_exec_args(arguments)?;
                self.run_exec(ExecCall::Single(req), compact, ctx).await
            }
            "job_start" => {
                let (req, compact) = parse_job_start_args(arguments)?;
                self.run_exec(ExecCall::Single(req), compact, ctx).await
            }
            "exec_batch" => {
                let (req, compact) = parse_exec_batch_args(arguments)?;
                self.run_exec(ExecCall::Batch(req), compact, ctx).await
            }
            "log_read" => {
                let (req, compact) = parse_log_read_args(arguments)?;
                self.run_read(req, compact, ctx, false).await
            }
            "job_wait" => {
                let (req, compact) = parse_job_wait_args(arguments)?;
                self.run_read(req, compact, ctx, true).await
            }
            "job_list" => {
                let (req, compact) = parse_job_list_args(arguments)?;
                let payload = self.execution.list_jobs(&req, compact_text_budget(compact));
                Ok(tool_ok_json(payload, compact, false))
            }
            "job_kill" => {
                let (parsed, compact) = parse_job_kill_args(arguments, |c| !use_compact(c))?;
                let payload = match parsed {
                    ParsedJobKill::Single(req) => self.execution.stop_job(&req).await,
                    ParsedJobKill::Batch(req) => self.execution.stop_jobs(&req).await,
                };
                Ok(tool_ok_json(payload, compact, false))
            }
            "doctor" => {
                let (query, compact) = parse_doctor_args(arguments)?;
                Ok(self
                    .run_doctor(DoctorTarget::Host(query), compact, ctx)
                    .await)
            }
            "wsl_doctor" => {
                let (cwd, compact) = parse_wsl_doctor_args(arguments)?;
                Ok(self.run_doctor(DoctorTarget::Wsl(cwd), compact, ctx).await)
            }
            "port_listeners" => {
                let (port, check_excluded, compact) = parse_port_listeners_args(arguments)?;
                let report = self
                    .diagnostics
                    .diagnose_port_listeners(port, check_excluded, ctx.cancel)
                    .await;
                let val =
                    serde_json::to_value(&report).expect("diagnostic report serializes to JSON");
                Ok(tool_ok_json_with_pid_summary(val, compact, || {
                    (!report.port_listeners.listeners.is_empty()).then(|| {
                        build_pid_summary(
                            report.port_listeners.listeners.iter().map(|row| row.pid),
                            None,
                        )
                    })
                }))
            }
            "file_locks" => {
                let (path, compact) = parse_file_locks_args(arguments)?;
                let report = self
                    .diagnostics
                    .diagnose_file_locks(&path, ctx.cancel)
                    .await;
                let val =
                    serde_json::to_value(&report).expect("diagnostic report serializes to JSON");
                Ok(tool_ok_json_with_pid_summary(val, compact, || {
                    report
                        .owners
                        .as_ref()
                        .filter(|o| !o.is_empty())
                        .map(|owners| {
                            build_pid_summary(owners.iter().map(|row| row.pid), report.total)
                        })
                }))
            }
            other => Ok(tool_not_found(other)),
        }
    }

    fn make_heartbeat(&self, ctx: &RequestContext) -> Option<McpHeartbeat> {
        let sink = ctx.peer.notification_sink(ctx.cancel.clone());
        McpHeartbeat::from_token(ctx.progress_token.clone(), sink, ctx.cancel.clone())
    }

    async fn run_exec(
        &self,
        call: ExecCall,
        compact: Option<bool>,
        ctx: RequestContext,
    ) -> Result<Value, String> {
        let screen_budget = compact_text_budget(compact);
        let hb = self.make_heartbeat(&ctx);
        let hb_ref = hb.as_ref().map(|h| h as &dyn Heartbeat);
        let payload = match call {
            ExecCall::Single(mut req) => {
                if ctx.modern_2026 && req.cwd.as_deref().is_none_or(|c| c.trim().is_empty()) {
                    req.cwd = Some(
                        self.workspace
                            .fallback_workspace_path()
                            .to_string_lossy()
                            .into_owned(),
                    );
                }
                self.execution
                    .execute(req, ctx.cancel, hb_ref, screen_budget)
                    .await?
            }
            ExecCall::Batch(mut req) => {
                if ctx.modern_2026 && req.cwd.as_deref().is_none_or(|c| c.trim().is_empty()) {
                    req.cwd = Some(
                        self.workspace
                            .fallback_workspace_path()
                            .to_string_lossy()
                            .into_owned(),
                    );
                }
                self.execution
                    .execute_batch(req, ctx.cancel, hb_ref, screen_budget)
                    .await?
            }
        };
        drop(hb);
        Ok(tool_ok_json(payload, compact, false))
    }

    async fn run_read(
        &self,
        req: ReadJobRequest,
        compact: Option<bool>,
        ctx: RequestContext,
        use_heartbeat: bool,
    ) -> Result<Value, String> {
        let prepared = self.execution.prepare_read(&req)?;
        let screen_budget = compact_text_budget(compact);
        let hb = use_heartbeat.then(|| self.make_heartbeat(&ctx)).flatten();
        let hb_ref = hb.as_ref().map(|h| h as &dyn Heartbeat);
        let result = self
            .execution
            .read_prepared(&req, prepared, ctx.cancel, hb_ref, screen_budget)
            .await;
        drop(hb);
        let omit_unselected =
            !req.wait_for_output && req.offset_bytes.is_none() && req.stderr_offset_bytes.is_none();
        Ok(tool_read_ok_json(
            result,
            compact,
            omit_unselected,
            req.stream,
        ))
    }

    async fn resolve_diagnostic_cwd(
        &self,
        needs_base: bool,
        compact: Option<bool>,
        ctx: &RequestContext,
    ) -> Result<Option<PathBuf>, Value> {
        if !needs_base {
            return Ok(None);
        }
        if ctx.modern_2026 {
            return Ok(Some(self.workspace.fallback_workspace_path()));
        }
        match self
            .workspace
            .resolve_for_diagnostic(
                self.workspace
                    .roots_timeout()
                    .saturating_add(Duration::from_millis(500)),
                ctx.cancel.clone(),
                self.execution.shutdown_token(),
            )
            .await
        {
            Ok(ws) => Ok(Some(ws.path)),
            Err(WorkspaceError::Timeout) => Err(tool_error_json(
                json!({ "ok": false, "hint": CWD_LOOKUP_TIMEOUT_HINT }),
                compact,
            )),
            Err(WorkspaceError::Cancelled | WorkspaceError::Closed) => Err(tool_ok_json(
                json!({
                    "ok": false,
                    "error_code": "CANCELLED",
                    "server": server_identity(),
                }),
                compact,
                false,
            )),
        }
    }

    async fn run_doctor(
        &self,
        target: DoctorTarget,
        compact: Option<bool>,
        ctx: RequestContext,
    ) -> Value {
        let needs_base = match &target {
            DoctorTarget::Host(q) => !q.cwd.as_deref().is_some_and(is_self_contained_windows_cwd),
            DoctorTarget::Wsl(cwd) => !cwd.as_deref().is_some_and(is_direct_wsl_cwd),
        };
        let default_cwd = match self.resolve_diagnostic_cwd(needs_base, compact, &ctx).await {
            Ok(cwd) => cwd,
            Err(resp) => return resp,
        };
        match target {
            DoctorTarget::Host(query) => {
                let report = self
                    .diagnostics
                    .diagnose_host(query, default_cwd, ctx.cancel)
                    .await;
                format_doctor_report(
                    &report,
                    report.cwd_timed_out,
                    report.hint.as_deref(),
                    compact,
                )
            }
            DoctorTarget::Wsl(cwd) => {
                let report = self
                    .diagnostics
                    .diagnose_wsl(cwd.as_deref(), default_cwd.as_deref(), ctx.cancel)
                    .await;
                format_doctor_report(
                    &report,
                    report.cwd_timed_out,
                    report.hint.as_deref(),
                    compact,
                )
            }
        }
    }
}

fn format_doctor_report<T: Serialize>(
    report: &T,
    cwd_timed_out: bool,
    hint: Option<&str>,
    compact: Option<bool>,
) -> Value {
    if cwd_timed_out {
        let hint = hint.unwrap_or(CWD_LOOKUP_TIMEOUT_HINT);
        return tool_error_json(json!({ "ok": false, "hint": hint }), compact);
    }
    let val = serde_json::to_value(report).expect("diagnostic report serializes to JSON");
    tool_ok_json(val, compact, false)
}

impl McpHandler for McpSession {
    fn on_initialize(&self, client_supports_roots: bool, client_roots_list_changed: bool) {
        self.workspace
            .set_roots_capabilities(client_supports_roots, client_roots_list_changed);
    }

    fn on_roots_list_changed(&self) {
        self.workspace.invalidate();
    }

    fn on_protocol_era(&self, modern_2026: bool) {
        self.modern_2026.store(modern_2026, Ordering::Release);
        if modern_2026 {
            self.workspace.set_roots_capabilities(false, false);
        }
    }

    fn is_modern_2026(&self) -> bool {
        self.modern_2026.load(Ordering::Acquire)
    }

    fn list_tools(&self) -> Vec<Value> {
        tool_definitions_for(&self.tool_filter)
    }

    fn list_tools_raw_json(&self) -> Option<&str> {
        Some(&self.tools_list_json)
    }

    fn instructions(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.instructions)
    }

    fn list_prompts(&self) -> Value {
        json!({
            "prompts": [{
                "name": PROMPT_NAME,
                "title": PROMPT_TITLE,
                "description": PROMPT_DESCRIPTION,
            }],
        })
    }

    fn get_prompt(&self, name: &str) -> Result<Value, RpcError> {
        if name != PROMPT_NAME {
            return Err(RpcError::invalid_params(format!("Prompt {name} not found")));
        }
        let raw_body = shell_guide_body();
        let body = match raw_body.find("\n## References") {
            Some(pos) => raw_body[..pos].trim(),
            None => raw_body,
        };
        Ok(json!({
            "description": PROMPT_DESCRIPTION,
            "messages": [{
                "role": "user",
                "content": {
                    "type": "text",
                    "text": body,
                },
            }],
        }))
    }

    fn call_tool(
        &self,
        name: String,
        arguments: Value,
        ctx: RequestContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + '_>> {
        Box::pin(async move { self.dispatch_tool(&name, arguments, ctx).await })
    }

    fn list_resources(&self) -> Value {
        list_resources(&self.execution)
    }

    fn list_resource_templates(&self) -> Value {
        list_resource_templates()
    }

    fn read_resource(&self, uri: &str) -> Result<Value, RpcError> {
        read_resource(&self.execution, uri)
    }
}

fn default_roots_fetcher(peer: PeerHandle) -> RootsFetcher {
    Arc::new(move |timeout, cancel| {
        let peer = peer.clone();
        Box::pin(async move {
            let result = peer
                .send_request("roots/list", json!({}), timeout, cancel)
                .await
                .map_err(|err| err.to_string())?;
            let uris = result
                .get("roots")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| {
                            item.get("uri").and_then(Value::as_str).map(str::to_string)
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            Ok(uris)
        })
    })
}

#[cfg(test)]
#[path = "server_tests.rs"]
mod tests;
