//! Unified connection lifetime. Both engines use the shell peer and its workspace resolver.
use crate::edit_backend::{windows_edit_services, windows_output_compactor};
use crate::registry::{Engine, Registry};
use agyrs_core::paths::should_request_roots_for_args;
use agyrs_mcp::ipc::server::{IpcServerOptions, start_ipc_server_for_tools};
use agyrs_mcp::protocol::{CodeTools, ToolCallOverrides, parse_tool_arguments, tool_result};
use agyrs_mcp::{detect_plugin_root_from_exe, resources, tools::register_tools_with_services};
use agyrs_shell::mcp::{
    McpHandler, McpSession, McpSessionConfig, PeerHandle, RequestContext, RpcError, create_peer,
};
use agyrs_shell::session::WorkspaceError;
use serde_json::{Value, json};
use std::borrow::Cow;
use std::future::Future;
use std::io;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::BufReader;

struct UnifiedSession {
    registry: Registry,
    tools_json: String,
    shell: Arc<McpSession>,
    code: Arc<CodeTools>,
    workspace: Option<PathBuf>,
    plugin_root: Option<PathBuf>,
}

impl UnifiedSession {
    fn new(peer: PeerHandle, registry: Registry, workspace: Option<PathBuf>) -> Self {
        let shell = McpSession::with_config(
            peer,
            McpSessionConfig {
                tool_filter: registry.shell_filter(),
                default_workspace: workspace.clone(),
                output_compactor: Some(windows_output_compactor()),
                ..McpSessionConfig::default()
            },
        );
        let plugin_root = detect_plugin_root_from_exe();
        let allow = registry.can_execute();
        let edits = windows_edit_services(
            Arc::clone(shell.execution()),
            allow,
            registry.find("log_read").is_some(),
        );
        let code = CodeTools::new(
            register_tools_with_services(
                Some(&registry.code_names()),
                false,
                plugin_root.clone(),
                edits,
            ),
            allow,
        );
        let tools_json = json!({"tools": registry.definitions()}).to_string();
        Self {
            shell,
            code: Arc::new(code),
            registry,
            workspace,
            plugin_root,
            tools_json,
        }
    }

    async fn workspace_for(&self, ctx: &RequestContext, allow_roots: bool) -> Option<PathBuf> {
        if let Some(path) = &self.workspace {
            return Some(path.clone());
        }
        let resolver = self.shell.workspace();
        let shutdown = ctx.peer.shutdown_token();
        let outcome = if !ctx.modern_2026 && allow_roots {
            let caller_timeout = resolver
                .roots_timeout()
                .saturating_add(Duration::from_millis(500));
            match resolver
                .resolve_for_diagnostic(caller_timeout, ctx.cancel.clone(), shutdown.clone())
                .await
            {
                Err(WorkspaceError::Timeout) => {
                    resolver
                        .resolve_for_diagnostic_no_roots(ctx.cancel.clone(), shutdown)
                        .await
                }
                other => other,
            }
        } else {
            resolver
                .resolve_for_diagnostic_no_roots(ctx.cancel.clone(), shutdown)
                .await
        };
        // An unconfigured process cwd must still pass the code engine's unsafe-fallback and
        // absolute-target inference checks. A verified client root or configured path is trusted.
        outcome
            .ok()
            .filter(|root| root.configured || root.fallback_reason.is_none())
            .map(|root| root.path)
    }
}

impl McpHandler for UnifiedSession {
    fn report_cancelled_tool(&self, name: &str) -> bool {
        self.registry
            .find(name)
            .is_some_and(|entry| entry.name == "apply_edits")
    }
    fn server_name(&self) -> &'static str {
        "agyrs"
    }
    fn on_initialize(&self, roots: bool, changed: bool) {
        self.shell
            .on_initialize(roots && self.workspace.is_none(), changed);
    }
    fn on_roots_list_changed(&self) {
        self.shell.on_roots_list_changed();
    }
    fn on_protocol_era(&self, modern: bool) {
        self.shell.on_protocol_era(modern);
    }
    fn is_modern_2026(&self) -> bool {
        self.shell.is_modern_2026()
    }

    fn list_tools(&self) -> Vec<Value> {
        self.registry.definitions()
    }
    fn list_tools_raw_json(&self) -> Option<&str> {
        Some(&self.tools_json)
    }
    fn instructions(&self) -> Cow<'_, str> {
        if self.registry.code_names().is_empty() {
            return self.shell.instructions();
        }
        if self.registry.shell_filter().enabled_tools().is_empty() {
            return Cow::Borrowed(
                "Inspect and edit source in the current workspace. Use the listed tools and embedded guides.",
            );
        }
        Cow::Owned(format!(
            "Inspect and edit workspace source. {}",
            self.shell.instructions()
        ))
    }

    fn list_prompts(&self) -> Value {
        self.shell.list_prompts()
    }
    fn get_prompt(&self, name: &str) -> Result<Value, RpcError> {
        self.shell.get_prompt(name)
    }

    fn list_resources(&self) -> Value {
        let mut result = resources::list_resources_result();
        let shell = self.shell.list_resources();
        if let (Some(items), Some(extra)) = (
            result["resources"].as_array_mut(),
            shell["resources"].as_array(),
        ) {
            items.extend(extra.iter().cloned());
        }
        result
    }
    fn list_resource_templates(&self) -> Value {
        self.shell.list_resource_templates()
    }
    fn read_resource_async<'a>(
        &'a self,
        uri: &'a str,
        ctx: RequestContext,
    ) -> Pin<Box<dyn Future<Output = Result<Value, RpcError>> + Send + 'a>> {
        Box::pin(async move {
            if uri.starts_with("agyrs-shell://") || uri == "skill://agyrs-shell/SKILL.md" {
                return self.shell.read_resource(uri);
            }
            let root = if resources::is_snapshot_uri(uri) {
                self.workspace_for(&ctx, true).await
            } else {
                None
            };
            resources::read_resource(uri, root.as_deref(), self.plugin_root.as_deref())
                .await
                .map_err(|(_, message)| RpcError::resource_not_found(message))
        })
    }

    fn prepare_arguments(&self, name: &str, args: Value) -> Result<Value, RpcError> {
        let Some(entry) = self.registry.find(name) else {
            if Registry::is_shell_name(name) {
                return self.shell.prepare_arguments(name, args);
            }
            return Err(RpcError::invalid_params(format!("Unknown tool: {name}")));
        };
        match entry.engine {
            Engine::Code(_) => parse_tool_arguments(entry.name, Some(&args))
                .map(Value::Object)
                .map_err(RpcError::invalid_params),
            Engine::Shell => self.shell.prepare_arguments(entry.name, args),
        }
    }
    fn call_tool(
        &self,
        name: String,
        args: Value,
        ctx: RequestContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + '_>> {
        Box::pin(async move {
            let Some(entry) = self.registry.find(&name) else {
                if Registry::is_shell_name(&name) {
                    // The shell session keeps its established disabled/retired tool error shape.
                    return self.shell.call_tool(name, args, ctx).await;
                }
                return json!({"isError": true, "content":[{"type":"text", "text":format!("Unknown tool: {name}")}]});
            };
            match entry.engine {
                Engine::Shell => self.shell.call_tool(entry.name.to_owned(), args, ctx).await,
                Engine::Code(_) => {
                    let Value::Object(args) = args else {
                        return json!({"isError":true,"content":[{"type":"text","text":"Expected object arguments."}]});
                    };
                    let root = self
                        .workspace_for(&ctx, should_request_roots_for_args(&args))
                        .await;
                    let call = ToolCallOverrides {
                        entered_at: Some(ctx.entered_at),
                        cancel: Some(ctx.cancel),
                        ..Default::default()
                    };
                    let output = self
                        .code
                        .call(entry.name, args, root, call)
                        .await
                        .expect("registry and code dispatch share the same tool selection");
                    tool_result(output)
                }
            }
        })
    }
}

pub async fn serve(registry: Registry, workspace: Option<PathBuf>, ipc: bool) -> io::Result<()> {
    let (peer, driver) = create_peer();
    let session = Arc::new(UnifiedSession::new(peer.clone(), registry, workspace));
    let listener = if ipc {
        let options = IpcServerOptions {
            plugin_root: session.plugin_root.clone(),
            ..Default::default()
        };
        match start_ipc_server_for_tools(
            Arc::clone(&session.code),
            session.shell.workspace().subscribe_roots(),
            options,
        )
        .await
        {
            Ok(handle) => Some(handle),
            Err(err) => {
                eprintln!("Warning: failed to start agyrs session IPC listener: {err}");
                None
            }
        }
    } else {
        None
    };
    let signal = peer.clone();
    let signal_task = tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            signal.shutdown();
        }
    });
    // Close running process trees as soon as the wire closes, while existing code calls unwind
    // their verify/rollback transactions. Draining an unrelated search cannot delay cleanup.
    let shell = Arc::clone(&session.shell);
    let shutdown = peer.shutdown_token();
    let cleanup = tokio::spawn(async move {
        shutdown.cancelled().await;
        shell.close().await;
    });
    let result = driver
        .run(
            BufReader::new(tokio::io::stdin()),
            tokio::io::stdout(),
            session,
        )
        .await;
    peer.shutdown();
    if let Some(handle) = listener {
        handle.shutdown().await;
    }
    const SHUTDOWN_CLEANUP_TIMEOUT: Duration = Duration::from_secs(15);
    if tokio::time::timeout(SHUTDOWN_CLEANUP_TIMEOUT, cleanup)
        .await
        .is_err()
    {
        eprintln!("Warning: timed out waiting for agyrs session cleanup after 15s.");
    }
    signal_task.abort();
    result
}
