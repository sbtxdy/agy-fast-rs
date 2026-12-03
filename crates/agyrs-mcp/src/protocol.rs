//! MCP JSON-RPC 2.0 protocol dispatcher and `roots/list` coordinator.

use agyrs_core::ToolOutput;
use agyrs_core::args::{parse_maybe_json_array, parse_maybe_string_or_json_array};
use agyrs_core::limits::MCP_CALL_BUDGET_SEC;
use agyrs_core::paths::{
    canonicalize_best_effort, file_uri_to_path, find_git_root, infer_common_existing_dir,
    is_same_dir, normalize_abs_target, resolve_checked_path, should_request_roots_for_args,
};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tokio::sync::{Mutex, Notify, RwLock, mpsc, watch};
use tokio::time::{Duration, timeout};

pub const SERVER_NAME: &str = "agyrs";
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const PROTOCOL_VERSION_2026: &str = "2026-07-28";
pub const DEFAULT_PROTOCOL_VERSION: &str = "2025-03-26";
pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] =
    &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
pub const ALL_SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &[
    PROTOCOL_VERSION_2026,
    "2025-11-25",
    "2025-06-18",
    "2025-03-26",
    "2024-11-05",
];
pub const UNSUPPORTED_PROTOCOL_VERSION_CODE: i64 = -32022;
pub const META_PROTOCOL_VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
pub const META_SERVER_INFO_KEY: &str = "io.modelcontextprotocol/serverInfo";
pub const DEFAULT_CACHE_TTL_MS: u64 = 3_600_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProtocolEra {
    Legacy2025,
    Modern2026,
}

#[derive(Debug, Clone, Default)]
pub struct ToolCallOverrides {
    pub inline_max_bytes: Option<usize>,
    pub call_timeout_secs: Option<u64>,
    pub entered_at: Option<std::time::Instant>,
    #[cfg(windows)]
    pub cancel: Option<tokio_util::sync::CancellationToken>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpcDispatchRejection {
    ToolNotEnabled,
}

pub type BoxToolFuture = Pin<Box<dyn Future<Output = ToolOutput> + Send>>;
pub type ToolHandler = Arc<
    dyn Fn(Map<String, Value>, Option<PathBuf>, ToolCallOverrides) -> BoxToolFuture + Send + Sync,
>;

#[derive(Clone)]
pub struct RegisteredTool {
    pub name: String,
    pub definition: Value,
    pub handler: ToolHandler,
}

#[derive(Debug, Clone)]
pub struct OutboundFrame {
    pub payload: Value,
    pub use_content_length: bool,
}

struct RootsState {
    client_supports_roots: bool,
    roots_dirty: bool,
    last_applied_seq: u64,
    pending: HashMap<String, u64>,
    known_ids: HashMap<String, u64>,
    default_root: Option<PathBuf>,
}

const MAX_ACTIVE_ROOTS: usize = 32;

fn extract_abs_targets_from_raw(raw: Option<&Value>) -> Option<Vec<PathBuf>> {
    let items = parse_maybe_string_or_json_array(Some(raw?)).ok()?;
    (!items.is_empty()).then(|| {
        items
            .iter()
            .map(|v| normalize_abs_target(Some(v)))
            .collect()
    })?
}

pub(crate) fn extract_abs_targets_for_tool(
    tool_name: &str,
    args: &Map<String, Value>,
) -> Option<Vec<PathBuf>> {
    match tool_name {
        "batch_search" => {
            let items = parse_maybe_json_array(args.get("queries")).ok()?;
            (!items.is_empty()).then(|| {
                items
                    .iter()
                    .map(|v| normalize_abs_target(v.as_object()?.get("path")))
                    .collect()
            })?
        }
        "apply_edits" => {
            let items = parse_maybe_json_array(args.get("edits")).ok()?;
            if items.is_empty() {
                return None;
            }
            let mut out = Vec::new();
            for entry in &items {
                let obj = entry.as_object()?;
                out.push(normalize_abs_target(obj.get("path"))?);
                if let Some(ren) = obj.get("renameTo")
                    && !ren.is_null()
                {
                    out.push(normalize_abs_target(Some(ren))?);
                }
            }
            if args.get("dryRun") != Some(&Value::Bool(true))
                && let Some(verify) = args.get("verify")
            {
                let cwd_val = match verify {
                    Value::String(s) if !s.trim().is_empty() => args.get("verifyCwd"),
                    Value::String(_) | Value::Null => None,
                    Value::Object(obj) => obj
                        .get("cwd")
                        .filter(|v| !v.is_null())
                        .or_else(|| args.get("verifyCwd")),
                    _ => return None,
                };
                if let Some(v) = cwd_val.filter(|v| {
                    !v.is_null() && !matches!(v, Value::String(s) if s.trim().is_empty())
                }) {
                    out.push(normalize_abs_target(Some(v))?);
                }
            }
            Some(out)
        }
        "quick_outline" => extract_abs_targets_from_raw(
            args.get("paths")
                .or_else(|| args.get("outlines"))
                .or_else(|| args.get("files")),
        ),
        "diff_impact" | "dep_graph" => extract_abs_targets_from_raw(args.get("paths")),
        _ => None,
    }
}

fn extract_candidate_root_for_tool(
    tool_name: &str,
    args: &Map<String, Value>,
    default_root: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(trimmed) = args
        .get("cwd")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return normalize_abs_target(args.get("cwd"))
            .or_else(|| default_root.and_then(|root| resolve_checked_path(trimmed, root).ok()));
    }
    if let Some(root) = default_root {
        return Some(root.to_path_buf());
    }
    let targets = extract_abs_targets_for_tool(tool_name, args)?;
    infer_common_existing_dir(&targets, None)
}

fn format_budget_label(d: Duration) -> String {
    if d.subsec_nanos() == 0 {
        format!("{}s", d.as_secs())
    } else {
        format!("{}ms", d.as_millis())
    }
}

/// Code dispatch shared by stdio and authorized IPC clients, independent of transport or roots.
pub struct CodeTools {
    tools: Vec<RegisteredTool>,
    call_budget: Duration,
    command_execution_allowed: bool,
    active_roots: std::sync::Mutex<Vec<PathBuf>>,
    active_roots_tx: watch::Sender<Vec<PathBuf>>,
}

impl CodeTools {
    pub fn new(tools: Vec<RegisteredTool>, command_execution_allowed: bool) -> Self {
        let (active_roots_tx, _active_roots_rx) = watch::channel(Vec::new());
        Self {
            tools,
            call_budget: Duration::from_secs(MCP_CALL_BUDGET_SEC),
            command_execution_allowed,
            active_roots: std::sync::Mutex::new(Vec::new()),
            active_roots_tx,
        }
    }

    pub fn has_tool(&self, name: &str) -> bool {
        self.tools.iter().any(|tool| tool.name == name)
    }

    pub fn command_execution_allowed(&self) -> bool {
        self.command_execution_allowed
    }

    pub fn subscribe_active_roots(&self) -> watch::Receiver<Vec<PathBuf>> {
        self.active_roots_tx.subscribe()
    }

    pub(crate) fn record_active_root(&self, path: PathBuf) {
        let dir = if path.is_dir() {
            path
        } else if path.is_file()
            && let Some(parent) = path.parent().filter(|p| p.is_dir())
        {
            parent.to_path_buf()
        } else {
            return;
        };
        let canon = canonicalize_best_effort(&find_git_root(&dir).unwrap_or(dir));
        if !canon.is_dir() {
            return;
        }
        let mut roots = self
            .active_roots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if roots.iter().any(|existing| is_same_dir(existing, &canon)) {
            return;
        }
        if roots.len() >= MAX_ACTIVE_ROOTS {
            roots.remove(0);
        }
        roots.push(canon);
        let snapshot = roots.clone();
        drop(roots);
        self.active_roots_tx.send_replace(snapshot);
    }

    async fn run_with_budget(
        &self,
        tool: &RegisteredTool,
        args: Map<String, Value>,
        default_root: Option<PathBuf>,
        overrides: ToolCallOverrides,
    ) -> ToolOutput {
        // Give mutating `apply_edits` a small grace window beyond the production call budget so
        // post-timeout process-tree cleanup and `rollbackOnVerifyFail` cannot be dropped mid-flight.
        const MUTATING_ROLLBACK_GRACE: Duration = Duration::from_secs(5);
        let base_budget = overrides
            .call_timeout_secs
            .map(Duration::from_secs)
            .unwrap_or(self.call_budget);
        let elapsed = overrides
            .entered_at
            .map_or(Duration::ZERO, |start| start.elapsed());
        #[cfg(windows)]
        if tool.name == "apply_edits" {
            let mut call = overrides;
            let cancel = call.cancel.get_or_insert_default().clone();
            let future = (tool.handler)(args, default_root, call);
            tokio::pin!(future);
            return tokio::select! {
                biased;
                output = &mut future => output,
                () = tokio::time::sleep(base_budget.saturating_sub(elapsed)) => {
                    // An edit may already have committed. Signal its runner and allow a bounded
                    // grace window for process-tree teardown and rollback before reporting timeout.
                    cancel.cancel();
                    match timeout(MUTATING_ROLLBACK_GRACE, &mut future).await {
                        Ok(output) => output,
                        Err(_) => ToolOutput::err(format!(
                            "Error: tool '{}' timed out after {} call budget (cleanup grace exceeded). [effects: unknown — inspect disk state before retrying]",
                            tool.name,
                            format_budget_label(base_budget),
                        )),
                    }
                }
            };
        }
        let effective_budget =
            if tool.name == "apply_edits" && base_budget >= Duration::from_secs(10) {
                base_budget.saturating_add(MUTATING_ROLLBACK_GRACE)
            } else {
                base_budget
            };
        match timeout(
            effective_budget.saturating_sub(elapsed),
            (tool.handler)(args, default_root, overrides),
        )
        .await
        {
            Ok(out) => out,
            Err(_) => ToolOutput::err(format!(
                "Error: tool '{}' timed out after {} call budget.",
                tool.name,
                format_budget_label(base_budget),
            )),
        }
    }

    async fn execute_registered_tool(
        &self,
        tool: &RegisteredTool,
        args: Map<String, Value>,
        default_root: Option<PathBuf>,
        overrides: ToolCallOverrides,
    ) -> ToolOutput {
        let candidate_root =
            extract_candidate_root_for_tool(&tool.name, &args, default_root.as_deref());
        let output = self
            .run_with_budget(tool, args, default_root, overrides)
            .await;
        if !output.is_error
            && let Some(dir) = candidate_root
        {
            self.record_active_root(dir);
        }
        output
    }

    pub async fn call(
        &self,
        name: &str,
        args: Map<String, Value>,
        cwd: Option<PathBuf>,
        overrides: ToolCallOverrides,
    ) -> Result<ToolOutput, IpcDispatchRejection> {
        let Some(tool) = self.tools.iter().find(|t| t.name == name) else {
            return Err(IpcDispatchRejection::ToolNotEnabled);
        };
        Ok(self
            .execute_registered_tool(tool, args, cwd, overrides)
            .await)
    }
}

pub struct McpServer {
    code: Arc<CodeTools>,
    plugin_root: Option<PathBuf>,
    modern_protocol: AtomicBool,
    roots_state: Mutex<RootsState>,
    roots_tx: watch::Sender<Vec<PathBuf>>,
    roots_seq: AtomicU64,
    roots_notify: Notify,
    stdin_ended: AtomicBool,
    outbound_tx: RwLock<Option<mpsc::UnboundedSender<OutboundFrame>>>,
    roots_timeout: Duration,
}

impl McpServer {
    pub fn new(tools: Vec<RegisteredTool>) -> Self {
        let (roots_tx, _roots_rx) = watch::channel(Vec::new());
        Self {
            code: Arc::new(CodeTools::new(tools, true)),
            plugin_root: None,
            modern_protocol: AtomicBool::new(false),
            roots_state: Mutex::new(RootsState {
                client_supports_roots: false,
                roots_dirty: false,
                last_applied_seq: 0,
                pending: HashMap::new(),
                known_ids: HashMap::new(),
                default_root: None,
            }),
            roots_tx,
            roots_seq: AtomicU64::new(0),
            roots_notify: Notify::new(),
            stdin_ended: AtomicBool::new(false),
            outbound_tx: RwLock::new(None),
            roots_timeout: Duration::from_millis(1000),
        }
    }

    pub fn with_plugin_root(mut self, plugin_root: Option<PathBuf>) -> Self {
        self.plugin_root = plugin_root;
        self
    }

    pub fn with_default_root(self, default_root: Option<PathBuf>) -> Self {
        if let Some(root) = default_root {
            if let Ok(mut st) = self.roots_state.try_lock() {
                st.default_root = Some(root.clone());
            }
            self.roots_tx.send_replace(vec![root]);
        }
        self
    }

    pub fn subscribe_roots(&self) -> watch::Receiver<Vec<PathBuf>> {
        self.roots_tx.subscribe()
    }

    pub fn code_tools(&self) -> Arc<CodeTools> {
        Arc::clone(&self.code)
    }

    #[cfg(test)]
    pub(crate) fn with_call_budget(mut self, budget: Duration) -> Self {
        Arc::get_mut(&mut self.code)
            .expect("server has not been shared")
            .call_budget = budget;
        self
    }

    pub async fn attach_outbound(&self, tx: mpsc::UnboundedSender<OutboundFrame>) {
        *self.outbound_tx.write().await = Some(tx);
    }

    pub async fn mark_stdin_ended(&self) {
        self.stdin_ended.store(true, Ordering::SeqCst);
        *self.outbound_tx.write().await = None;
        let mut st = self.roots_state.lock().await;
        st.pending.clear();
        drop(st);
        self.roots_notify.notify_waiters();
    }

    pub async fn default_workspace_root(&self) -> Option<PathBuf> {
        self.roots_state.lock().await.default_root.clone()
    }

    pub async fn handle_message(&self, raw: Value, use_content_length: bool) -> Option<Value> {
        let Some(obj) = raw.as_object() else {
            return Some(json_rpc_error(Value::Null, -32600, "Invalid Request"));
        };

        let has_id = obj.contains_key("id");
        let id = match obj.get("id") {
            Some(v @ (Value::String(_) | Value::Number(_))) => v.clone(),
            _ => Value::Null,
        };
        let method = obj.get("method").and_then(Value::as_str).unwrap_or("");

        // Handle responses to server-initiated `roots/list` requests.
        if method.is_empty()
            && let Value::String(ref str_id) = id
            && self.try_handle_roots_response(str_id, obj).await
        {
            return None;
        }

        if method.is_empty() {
            return Some(json_rpc_error(
                id,
                -32600,
                "Invalid Request: missing method",
            ));
        }

        // Notifications must not produce a response.
        if !has_id {
            self.handle_notification(method).await;
            return None;
        }

        let raw_params = obj.get("params");
        let params = raw_params.and_then(Value::as_object);
        let era = match self.resolve_request_era(&id, method, params) {
            Ok(era) => era,
            Err(err_resp) => return Some(err_resp),
        };

        match method {
            "initialize" => Some(self.handle_initialize(id, params).await),
            "server/discover" => {
                if raw_params.is_some_and(|v| !v.is_null() && !v.is_object()) {
                    return Some(json_rpc_error(
                        id,
                        -32602,
                        "Invalid params: 'params' for 'server/discover' must be an object",
                    ));
                }
                Some(self.handle_server_discover(id).await)
            }
            "ping" => Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": decorate_result(json!({}), era, None)
            })),
            "tools/list" => Some(self.handle_tools_list(id, era)),
            "resources/list" => Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": decorate_result(
                    crate::resources::list_resources_result(),
                    era,
                    Some((DEFAULT_CACHE_TTL_MS, "public")),
                )
            })),
            "resources/templates/list" => Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": decorate_result(
                    crate::resources::list_resource_templates_result(),
                    era,
                    Some((DEFAULT_CACHE_TTL_MS, "public")),
                )
            })),
            "resources/read" => Some(
                self.handle_resources_read(id, params, era, use_content_length)
                    .await,
            ),
            "prompts/list" => Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": decorate_result(
                    json!({ "prompts": [] }),
                    era,
                    Some((DEFAULT_CACHE_TTL_MS, "public")),
                )
            })),
            "tools/call" => Some(
                self.handle_tools_call(id, params, era, use_content_length)
                    .await,
            ),
            _ => Some(json_rpc_error(
                id,
                -32601,
                &format!("Method not found: {method}"),
            )),
        }
    }

    fn resolve_request_era(
        &self,
        id: &Value,
        method: &str,
        params: Option<&Map<String, Value>>,
    ) -> Result<ProtocolEra, Value> {
        let meta_version = params
            .and_then(|p| p.get("_meta"))
            .and_then(Value::as_object)
            .and_then(|m| m.get(META_PROTOCOL_VERSION_KEY));

        match meta_version {
            Some(Value::String(raw)) => {
                let ver = raw.trim();
                if ver == PROTOCOL_VERSION_2026 {
                    Ok(ProtocolEra::Modern2026)
                } else if SUPPORTED_PROTOCOL_VERSIONS.contains(&ver) {
                    Ok(ProtocolEra::Legacy2025)
                } else {
                    Err(json_rpc_error_with_data(
                        id.clone(),
                        UNSUPPORTED_PROTOCOL_VERSION_CODE,
                        &format!("Unsupported protocol version: {ver}"),
                        json!({
                            "supported": ALL_SUPPORTED_PROTOCOL_VERSIONS,
                            "requested": ver
                        }),
                    ))
                }
            }
            Some(_) => Err(json_rpc_error(
                id.clone(),
                -32602,
                "Invalid params: _meta['io.modelcontextprotocol/protocolVersion'] must be a string",
            )),
            None => {
                if method == "server/discover" {
                    self.modern_protocol.store(true, Ordering::Release);
                    Ok(ProtocolEra::Modern2026)
                } else if method == "initialize" {
                    Ok(ProtocolEra::Legacy2025)
                } else if self.modern_protocol.load(Ordering::Acquire) {
                    Ok(ProtocolEra::Modern2026)
                } else {
                    Ok(ProtocolEra::Legacy2025)
                }
            }
        }
    }

    async fn handle_notification(&self, method: &str) {
        if matches!(
            method,
            "notifications/initialized" | "notifications/roots/list_changed"
        ) {
            let mut st = self.roots_state.lock().await;
            if st.client_supports_roots {
                st.roots_dirty = true;
            }
        }
    }

    async fn handle_initialize(&self, id: Value, params: Option<&Map<String, Value>>) -> Value {
        self.modern_protocol.store(false, Ordering::Release);
        let requested = params
            .and_then(|p| p.get("protocolVersion"))
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let protocol_version = if SUPPORTED_PROTOCOL_VERSIONS.contains(&requested) {
            requested
        } else {
            DEFAULT_PROTOCOL_VERSION
        };

        let supports_roots = params
            .and_then(|p| p.get("capabilities"))
            .and_then(Value::as_object)
            .and_then(|c| c.get("roots"))
            .is_some_and(Value::is_object);
        {
            let mut st = self.roots_state.lock().await;
            st.client_supports_roots = supports_roots;
            st.roots_dirty = supports_roots;
        }

        json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": protocol_version,
                "capabilities": {
                    "tools": {},
                    "resources": {
                        "subscribe": false,
                        "listChanged": false
                    }
                },
                "serverInfo": {
                    "name": SERVER_NAME,
                    "version": SERVER_VERSION,
                }
            }
        })
    }

    async fn handle_server_discover(&self, id: Value) -> Value {
        // MCP 2026-07-28 stdio servers MUST NOT emit server-initiated requests (`roots/list`).
        self.modern_protocol.store(true, Ordering::Release);
        {
            let mut st = self.roots_state.lock().await;
            st.client_supports_roots = false;
            st.roots_dirty = false;
        }

        json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "resultType": "complete",
                "supportedVersions": [PROTOCOL_VERSION_2026],
                "capabilities": {
                    "tools": {},
                    "resources": {
                        "subscribe": false,
                        "listChanged": false
                    }
                },
                "_meta": {
                    META_SERVER_INFO_KEY: {
                        "name": SERVER_NAME,
                        "version": SERVER_VERSION,
                    }
                },
                "ttlMs": DEFAULT_CACHE_TTL_MS,
                "cacheScope": "public"
            }
        })
    }

    fn handle_tools_list(&self, id: Value, era: ProtocolEra) -> Value {
        let defs: Vec<Value> = self
            .code
            .tools
            .iter()
            .map(|t| t.definition.clone())
            .collect();
        let result = decorate_result(
            json!({ "tools": defs }),
            era,
            Some((DEFAULT_CACHE_TTL_MS, "public")),
        );
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result
        })
    }

    async fn handle_resources_read(
        &self,
        id: Value,
        params: Option<&Map<String, Value>>,
        era: ProtocolEra,
        use_content_length: bool,
    ) -> Value {
        let Some(params) = params else {
            return json_rpc_error(
                id,
                -32602,
                "Invalid params: 'params' must be an object with a non-empty string 'uri'",
            );
        };
        let Some(uri) = params
            .get("uri")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        else {
            return json_rpc_error(
                id,
                -32602,
                "Invalid params: 'uri' must be a non-empty string",
            );
        };

        let is_snapshot = crate::resources::is_snapshot_uri(uri);
        let default_root = if is_snapshot {
            if era == ProtocolEra::Legacy2025 {
                self.ensure_roots_if_needed(use_content_length).await;
            }
            self.default_workspace_root().await
        } else {
            None
        };

        match crate::resources::read_resource(
            uri,
            default_root.as_deref(),
            self.plugin_root.as_deref(),
        )
        .await
        {
            Ok(result) => {
                let cache = if is_snapshot {
                    Some((0, "private"))
                } else {
                    Some((DEFAULT_CACHE_TTL_MS, "public"))
                };
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": decorate_result(result, era, cache)
                })
            }
            Err((code, msg)) => json_rpc_error(id, code, &msg),
        }
    }

    async fn handle_tools_call(
        &self,
        id: Value,
        params: Option<&Map<String, Value>>,
        era: ProtocolEra,
        use_content_length: bool,
    ) -> Value {
        let name = params
            .and_then(|p| p.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let Some(tool) = self.code.tools.iter().find(|t| t.name == name) else {
            return json_rpc_error(id, -32602, &format!("Unknown tool: {name}"));
        };

        let args = match parse_tool_arguments(name, params.and_then(|p| p.get("arguments"))) {
            Ok(map) => map,
            Err(msg) => return json_rpc_error(id, -32602, &msg),
        };

        if era == ProtocolEra::Legacy2025 && should_request_roots_for_args(&args) {
            self.ensure_roots_if_needed(use_content_length).await;
        }
        let default_root = self.default_workspace_root().await;
        let out = self
            .code
            .execute_registered_tool(tool, args, default_root, ToolCallOverrides::default())
            .await;

        let result = decorate_result(tool_result(out), era, None);
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result
        })
    }

    async fn ensure_roots_if_needed(&self, use_content_length: bool) {
        if self.stdin_ended.load(Ordering::SeqCst) {
            return;
        }
        let maybe_req = {
            let mut st = self.roots_state.lock().await;
            if !st.client_supports_roots {
                return;
            }
            if st.roots_dirty {
                st.roots_dirty = false;
                let seq = self.roots_seq.fetch_add(1, Ordering::SeqCst) + 1;
                let req_id = format!("agyrs-roots-{seq}");
                st.pending.insert(req_id.clone(), seq);
                st.known_ids.insert(req_id.clone(), seq);
                Some((req_id, seq))
            } else if st.pending.is_empty() {
                return;
            } else {
                None
            }
        };

        let sent_req_id = if let Some((req_id, _seq)) = maybe_req {
            let sent = if let Some(tx) = self.outbound_tx.read().await.as_ref() {
                tx.send(OutboundFrame {
                    payload: json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "method": "roots/list"
                    }),
                    use_content_length,
                })
                .is_ok()
            } else {
                false
            };
            if !sent {
                let mut st = self.roots_state.lock().await;
                st.pending.remove(&req_id);
                st.known_ids.remove(&req_id);
                st.roots_dirty = true;
                return;
            }
            Some(req_id)
        } else {
            None
        };

        let waited = timeout(self.roots_timeout, async {
            loop {
                let notified = self.roots_notify.notified();
                tokio::pin!(notified);
                // Register waiter BEFORE checking state and releasing the lock to prevent lost wakeups.
                notified.as_mut().enable();
                {
                    let st = self.roots_state.lock().await;
                    if st.pending.is_empty() || self.stdin_ended.load(Ordering::SeqCst) {
                        return;
                    }
                }
                notified.await;
            }
        })
        .await;

        if waited.is_err() {
            let mut st = self.roots_state.lock().await;
            if let Some(ref req_id) = sent_req_id {
                st.pending.remove(req_id);
            } else {
                st.pending.clear();
            }
            drop(st);
            self.roots_notify.notify_waiters();
        }
    }

    async fn try_handle_roots_response(&self, id: &str, msg: &Map<String, Value>) -> bool {
        let mut st = self.roots_state.lock().await;
        let Some(seq) = st.known_ids.remove(id) else {
            return false;
        };
        st.pending.remove(id);
        let has_error = msg.get("error").is_some_and(|v| !v.is_null());
        if !has_error && seq >= st.last_applied_seq {
            st.last_applied_seq = seq;
            st.pending.retain(|_, &mut s| s >= seq);
            if let Some(roots) = msg
                .get("result")
                .and_then(Value::as_object)
                .and_then(|r| r.get("roots"))
                .and_then(Value::as_array)
            {
                let valid_roots: Vec<PathBuf> = roots
                    .iter()
                    .filter_map(|entry| {
                        let uri = entry.as_object()?.get("uri")?.as_str()?;
                        let path = file_uri_to_path(uri)?;
                        if path.is_dir() { Some(path) } else { None }
                    })
                    .collect();
                st.default_root = valid_roots.first().cloned();
                self.roots_tx.send_replace(valid_roots);
            }
        }
        drop(st);
        self.roots_notify.notify_waiters();
        true
    }
}

pub fn tool_result(out: ToolOutput) -> Value {
    let mut value = json!({
        "content": [{ "type": "text", "text": out.text }],
        "isError": out.is_error,
    });
    if let Some(content) = out.structured_content {
        value["structuredContent"] = content;
    }
    value
}

pub fn parse_tool_arguments(name: &str, raw: Option<&Value>) -> Result<Map<String, Value>, String> {
    match raw {
        None | Some(Value::Null) => Ok(Map::new()),
        Some(Value::Object(map)) => Ok(map.clone()),
        Some(Value::String(s)) if s.trim_start().starts_with('{') => {
            match serde_json::from_str::<Value>(s) {
                Ok(Value::Object(map)) => Ok(map),
                Ok(_) => Err(format!(
                    "Invalid params: 'arguments' for '{name}' must be a JSON object"
                )),
                Err(_) => Err(format!(
                    "Invalid params: malformed JSON string in 'arguments' for '{name}'"
                )),
            }
        }
        Some(other) => {
            let kind = if other.is_array() {
                "array"
            } else if other.is_boolean() {
                "boolean"
            } else if other.is_number() {
                "number"
            } else {
                "string"
            };
            Err(format!(
                "Invalid params: 'arguments' for '{name}' must be an object (received {kind})"
            ))
        }
    }
}

fn decorate_result(
    mut result: Value,
    era: ProtocolEra,
    cache: Option<(u64, &'static str)>,
) -> Value {
    if era == ProtocolEra::Modern2026
        && let Value::Object(ref mut map) = result
    {
        map.insert("resultType".to_string(), json!("complete"));
        if let Some((ttl_ms, scope)) = cache {
            map.insert("ttlMs".to_string(), json!(ttl_ms));
            map.insert("cacheScope".to_string(), json!(scope));
        }
    }
    result
}

pub fn json_rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message
        }
    })
}

pub fn json_rpc_error_with_data(id: Value, code: i64, message: &str, data: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
            "data": data
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn initialize_negotiates_version_and_tracks_roots_lifecycle() {
        let server = McpServer::new(Vec::new());
        let init = server
            .handle_message(
                json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "initialize",
                    "params": {
                        "protocolVersion": "2025-11-25",
                        "capabilities": { "roots": { "listChanged": true } }
                    }
                }),
                false,
            )
            .await
            .expect("initialize response");
        assert_eq!(init["result"]["protocolVersion"], "2025-11-25");

        let fallback = server
            .handle_message(
                json!({
                    "jsonrpc": "2.0",
                    "id": 2,
                    "method": "initialize",
                    "params": { "protocolVersion": "1999-01-01", "capabilities": { "roots": {} } }
                }),
                false,
            )
            .await
            .expect("fallback response");
        assert_eq!(
            fallback["result"]["protocolVersion"],
            DEFAULT_PROTOCOL_VERSION
        );

        let dir = std::env::temp_dir().join(format!("agyrs-mcp-proto-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let uri = format!(
            "file:///{}",
            dir.to_string_lossy()
                .replace('\\', "/")
                .trim_start_matches('/')
        );

        // Simulate two pending roots requests (seq 1 and seq 2) to verify ordering and empty-roots clearing.
        {
            let mut st = server.roots_state.lock().await;
            st.known_ids.insert("agyrs-roots-1".to_string(), 1);
            st.pending.insert("agyrs-roots-1".to_string(), 1);
            st.known_ids.insert("agyrs-roots-2".to_string(), 2);
            st.pending.insert("agyrs-roots-2".to_string(), 2);
        }
        assert!(
            server
                .handle_message(
                    json!({
                        "jsonrpc": "2.0",
                        "id": "agyrs-roots-2",
                        "result": { "roots": [{ "uri": uri }] }
                    }),
                    false,
                )
                .await
                .is_none()
        );
        assert_eq!(
            server.default_workspace_root().await.as_deref(),
            Some(dir.as_path())
        );

        // Stale seq 1 arriving late with empty roots must NOT overwrite newer seq 2.
        assert!(
            server
                .handle_message(
                    json!({
                        "jsonrpc": "2.0",
                        "id": "agyrs-roots-1",
                        "result": { "roots": [] }
                    }),
                    false,
                )
                .await
                .is_none()
        );
        assert_eq!(
            server.default_workspace_root().await.as_deref(),
            Some(dir.as_path())
        );

        // Newer seq 3 returning empty `roots: []` MUST clear stale `default_root`.
        {
            let mut st = server.roots_state.lock().await;
            st.known_ids.insert("agyrs-roots-3".to_string(), 3);
            st.pending.insert("agyrs-roots-3".to_string(), 3);
        }
        assert!(
            server
                .handle_message(
                    json!({
                        "jsonrpc": "2.0",
                        "id": "agyrs-roots-3",
                        "result": { "roots": [] }
                    }),
                    false,
                )
                .await
                .is_none()
        );
        assert_eq!(server.default_workspace_root().await, None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn validates_tool_arguments_and_unknown_methods() {
        assert!(parse_tool_arguments("t", None).expect("none").is_empty());
        assert!(
            parse_tool_arguments("t", Some(&json!("{\"a\":1}")))
                .expect("json string")
                .contains_key("a")
        );
        assert!(parse_tool_arguments("t", Some(&json!([1, 2]))).is_err());
        assert!(parse_tool_arguments("t", Some(&json!("{bad"))).is_err());

        let server = McpServer::new(Vec::new());
        let unk_method = server
            .handle_message(json!({"jsonrpc": "2.0", "id": 5, "method": "nope"}), false)
            .await
            .expect("error");
        assert_eq!(unk_method["error"]["code"], -32601);

        let unk_tool = server
            .handle_message(
                json!({"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {"name": "ghost"}}),
                false,
            )
            .await
            .expect("error");
        assert_eq!(unk_tool["error"]["code"], -32602);
    }

    #[tokio::test]
    async fn tools_call_enforces_call_budget_timeout_and_keeps_serving() {
        use crate::framing::serve_stdio;
        use std::time::Instant;
        use tokio::io::AsyncReadExt;

        let default_server = McpServer::new(Vec::new());
        assert_eq!(
            default_server.code.call_budget,
            Duration::from_secs(MCP_CALL_BUDGET_SEC)
        );

        let slow_tool = RegisteredTool {
            name: "slow_tool".to_string(),
            definition: json!({ "name": "slow_tool", "inputSchema": { "type": "object" } }),
            handler: Arc::new(|_args, _root, _overrides| {
                Box::pin(async {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    ToolOutput::ok("too-late")
                })
            }),
        };
        let fast_tool = RegisteredTool {
            name: "fast_tool".to_string(),
            definition: json!({ "name": "fast_tool", "inputSchema": { "type": "object" } }),
            handler: Arc::new(|_args, _root, _overrides| {
                Box::pin(async { ToolOutput::ok("fast-ok") })
            }),
        };
        let server = Arc::new(
            McpServer::new(vec![slow_tool, fast_tool]).with_call_budget(Duration::from_millis(80)),
        );

        let started = Instant::now();
        let timed_out = server
            .handle_message(
                json!({
                    "jsonrpc": "2.0",
                    "id": 10,
                    "method": "tools/call",
                    "params": { "name": "slow_tool", "arguments": {} }
                }),
                false,
            )
            .await
            .expect("timeout response");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "slow tool must time out promptly"
        );
        assert!(
            timed_out.get("error").is_none(),
            "timeout should return MCP tool result frame, got: {timed_out}"
        );
        assert_eq!(timed_out["result"]["isError"], json!(true));
        let timeout_text = timed_out["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("");
        assert!(
            timeout_text.contains("slow_tool")
                && timeout_text.contains("timed out")
                && timeout_text.contains("80ms"),
            "unexpected timeout message: {timeout_text}"
        );

        // Subsequent tools/list and fast tools/call continue succeeding immediately.
        let listed = server
            .handle_message(
                json!({"jsonrpc": "2.0", "id": 11, "method": "tools/list"}),
                false,
            )
            .await
            .expect("tools/list response");
        assert_eq!(
            listed["result"]["tools"].as_array().expect("tools").len(),
            2
        );

        let fast = server
            .handle_message(
                json!({
                    "jsonrpc": "2.0",
                    "id": 12,
                    "method": "tools/call",
                    "params": { "name": "fast_tool", "arguments": {} }
                }),
                false,
            )
            .await
            .expect("fast_tool response");
        assert_eq!(fast["result"]["isError"], json!(false));
        assert_eq!(fast["result"]["content"][0]["text"], json!("fast-ok"));

        // Verify over stdio framing that a timed-out call does not break the session stream.
        let wire = concat!(
            r#"{"jsonrpc":"2.0","id":21,"method":"tools/call","params":{"name":"slow_tool","arguments":{}}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":22,"method":"tools/list"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":23,"method":"tools/call","params":{"name":"fast_tool","arguments":{}}}"#,
            "\n"
        );
        let (mut out_reader, out_writer) = tokio::io::duplex(8192);
        serve_stdio(Arc::clone(&server), wire.as_bytes(), out_writer).await;
        let mut raw_out = Vec::new();
        out_reader
            .read_to_end(&mut raw_out)
            .await
            .expect("read stdio output");
        let frames: Vec<Value> = String::from_utf8(raw_out)
            .expect("utf8 output")
            .lines()
            .map(|l| serde_json::from_str(l).expect("valid json frame"))
            .collect();
        assert_eq!(frames.len(), 3, "expected 3 responses, got: {frames:?}");
        let f_slow = frames
            .iter()
            .find(|f| f["id"] == json!(21))
            .expect("slow response");
        assert_eq!(f_slow["result"]["isError"], json!(true));
        let f_list = frames
            .iter()
            .find(|f| f["id"] == json!(22))
            .expect("list response");
        assert_eq!(
            f_list["result"]["tools"].as_array().expect("tools").len(),
            2
        );
        let f_fast = frames
            .iter()
            .find(|f| f["id"] == json!(23))
            .expect("fast response");
        assert_eq!(f_fast["result"]["isError"], json!(false));
        assert_eq!(f_fast["result"]["content"][0]["text"], json!("fast-ok"));
    }

    #[tokio::test]
    async fn resources_capability_list_templates_and_read_contracts() {
        use agyrs_core::limits::MAX_SNAPSHOT_BYTES;
        use std::path::Path;

        let server = McpServer::new(Vec::new());

        let init = server
            .handle_message(
                json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "initialize",
                    "params": {
                        "protocolVersion": "2025-03-26",
                        "capabilities": { "roots": {} }
                    }
                }),
                false,
            )
            .await
            .expect("initialize response");
        assert_eq!(
            init["result"]["capabilities"]["resources"],
            json!({ "subscribe": false, "listChanged": false })
        );

        let listed = server
            .handle_message(
                json!({ "jsonrpc": "2.0", "id": 2, "method": "resources/list" }),
                false,
            )
            .await
            .expect("resources/list response");
        let resources = listed["result"]["resources"]
            .as_array()
            .expect("resources array");
        assert_eq!(resources.len(), 4);
        let uris: Vec<&str> = resources
            .iter()
            .map(|r| r["uri"].as_str().expect("uri"))
            .collect();
        assert_eq!(
            uris,
            vec![
                "skill://agyrs-recon/SKILL.md",
                "skill://agyrs-atomic-refactor/SKILL.md",
                "skill://agyrs-cli/SKILL.md",
                "agyrs://snapshot",
            ]
        );
        for skill in &resources[..3] {
            assert!(skill["size"].as_u64().is_some_and(|n| n > 0));
            let sha = skill["_meta"]["sha256"].as_str().expect("sha256 metadata");
            assert_eq!(sha.len(), 64);
            assert!(sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        }

        let templates = server
            .handle_message(
                json!({ "jsonrpc": "2.0", "id": 3, "method": "resources/templates/list" }),
                false,
            )
            .await
            .expect("resources/templates/list response");
        assert_eq!(templates["result"]["resourceTemplates"], json!([]));

        let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("crates")
            .parent()
            .expect("repo root");
        for (idx, (uri, rel)) in [
            (
                "skill://agyrs-recon/SKILL.md",
                "skills/agyrs-recon/SKILL.md",
            ),
            (
                "skill://agyrs-atomic-refactor/SKILL.md",
                "skills/agyrs-atomic-refactor/SKILL.md",
            ),
            ("skill://agyrs-cli/SKILL.md", "skills/agyrs-cli/SKILL.md"),
        ]
        .iter()
        .enumerate()
        {
            let read = server
                .handle_message(
                    json!({
                        "jsonrpc": "2.0",
                        "id": 10 + idx,
                        "method": "resources/read",
                        "params": { "uri": uri }
                    }),
                    false,
                )
                .await
                .expect("skill read response");
            let content = &read["result"]["contents"][0];
            assert_eq!(content["uri"], *uri);
            assert_eq!(content["mimeType"], "text/markdown");
            let expected = std::fs::read_to_string(repo_root.join(rel)).expect("read skill");
            assert_eq!(content["text"].as_str(), Some(expected.as_str()));
        }

        // Negotiate a real temp directory as default_root and read `agyrs://snapshot`.
        let ws = std::env::temp_dir().join(format!("agyrs-mcp-res-snap-{}", std::process::id()));
        std::fs::create_dir_all(&ws).expect("mkdir ws");
        std::fs::write(ws.join("README.md"), "# Snapshot Test\n").expect("write readme");
        {
            let mut st = server.roots_state.lock().await;
            st.client_supports_roots = false;
            st.roots_dirty = false;
            st.default_root = Some(ws.clone());
        }
        let snap = server
            .handle_message(
                json!({
                    "jsonrpc": "2.0",
                    "id": 20,
                    "method": "resources/read",
                    "params": { "uri": "agyrs://snapshot" }
                }),
                false,
            )
            .await
            .expect("snapshot read response");
        let snap_content = &snap["result"]["contents"][0];
        assert_eq!(snap_content["uri"], "agyrs://snapshot");
        assert_eq!(snap_content["mimeType"], "text/plain");
        let snap_text = snap_content["text"].as_str().expect("snapshot text");
        assert!(snap_text.len() <= MAX_SNAPSHOT_BYTES);
        assert!(snap_text.contains("Docs: README.md"), "snap: {snap_text}");
        let _ = std::fs::remove_dir_all(&ws);

        // Unknown / arbitrary / traversal URIs must return -32002.
        for (idx, bad_uri) in [
            "skill://missing/SKILL.md",
            "file:///etc/passwd",
            "skill://../AGENTS.md",
        ]
        .iter()
        .enumerate()
        {
            let err = server
                .handle_message(
                    json!({
                        "jsonrpc": "2.0",
                        "id": 30 + idx,
                        "method": "resources/read",
                        "params": { "uri": bad_uri }
                    }),
                    false,
                )
                .await
                .expect("not found error");
            assert_eq!(
                err["error"]["code"],
                crate::resources::RESOURCE_NOT_FOUND_CODE
            );
        }

        // Missing/invalid params or empty uri must return -32602.
        let invalid_cases = [
            json!({ "jsonrpc": "2.0", "id": 40, "method": "resources/read" }),
            json!({ "jsonrpc": "2.0", "id": 41, "method": "resources/read", "params": [] }),
            json!({ "jsonrpc": "2.0", "id": 42, "method": "resources/read", "params": {} }),
            json!({ "jsonrpc": "2.0", "id": 43, "method": "resources/read", "params": { "uri": "" } }),
            json!({ "jsonrpc": "2.0", "id": 44, "method": "resources/read", "params": { "uri": "   " } }),
            json!({ "jsonrpc": "2.0", "id": 45, "method": "resources/read", "params": { "uri": 123 } }),
        ];
        for req in invalid_cases {
            let err = server
                .handle_message(req, false)
                .await
                .expect("invalid params error");
            assert_eq!(err["error"]["code"], -32602, "unexpected reply: {err}");
        }
    }

    #[tokio::test]
    async fn supports_mcp_2026_07_28_discover_stateless_meta_caching_and_no_roots() {
        let ws = std::env::temp_dir().join(format!("agyrs-mcp-2026-{}", std::process::id()));
        std::fs::create_dir_all(&ws).expect("mkdir");
        std::fs::write(ws.join("README.md"), "# 2026 Test\n").expect("write readme");

        let echo_tool = RegisteredTool {
            name: "echo_root".to_string(),
            definition: json!({ "name": "echo_root", "inputSchema": { "type": "object" } }),
            handler: Arc::new(|_args, root, _overrides| {
                Box::pin(async move {
                    ToolOutput::ok(
                        root.map(|p| p.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "none".to_string()),
                    )
                })
            }),
        };
        let server = McpServer::new(vec![echo_tool]).with_default_root(Some(ws.clone()));
        let (out_tx, mut out_rx) = mpsc::unbounded_channel();
        server.attach_outbound(out_tx).await;

        // 1. server/discover enters Modern2026 and returns complete discovery payload.
        let disc = server
            .handle_message(
                json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "server/discover",
                    "params": {
                        "_meta": {
                            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                            "io.modelcontextprotocol/clientInfo": { "name": "test-2026", "version": "1.0" }
                        }
                    }
                }),
                false,
            )
            .await
            .expect("discover response");
        assert_eq!(disc["result"]["resultType"], "complete");
        assert_eq!(disc["result"]["supportedVersions"], json!(["2026-07-28"]));
        assert_eq!(
            disc["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
            SERVER_NAME
        );
        assert_eq!(disc["result"]["ttlMs"], json!(DEFAULT_CACHE_TTL_MS));
        assert_eq!(disc["result"]["cacheScope"], "public");

        // 2. tools/list & resources/read carry resultType + appropriate cacheScope/ttlMs.
        let tools_resp = server
            .handle_message(
                json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
                false,
            )
            .await
            .expect("tools/list");
        assert_eq!(tools_resp["result"]["resultType"], "complete");
        assert_eq!(tools_resp["result"]["ttlMs"], json!(DEFAULT_CACHE_TTL_MS));
        assert_eq!(tools_resp["result"]["cacheScope"], "public");

        let skill_resp = server
            .handle_message(
                json!({
                    "jsonrpc": "2.0",
                    "id": 3,
                    "method": "resources/read",
                    "params": { "uri": "skill://agyrs-cli/SKILL.md" }
                }),
                false,
            )
            .await
            .expect("skill read");
        assert_eq!(skill_resp["result"]["resultType"], "complete");
        assert_eq!(skill_resp["result"]["cacheScope"], "public");
        assert_eq!(skill_resp["result"]["ttlMs"], json!(DEFAULT_CACHE_TTL_MS));

        let snap_resp = server
            .handle_message(
                json!({
                    "jsonrpc": "2.0",
                    "id": 4,
                    "method": "resources/read",
                    "params": { "uri": "agyrs://snapshot" }
                }),
                false,
            )
            .await
            .expect("snapshot read");
        assert_eq!(snap_resp["result"]["resultType"], "complete");
        assert_eq!(snap_resp["result"]["cacheScope"], "private");
        assert_eq!(snap_resp["result"]["ttlMs"], json!(0));

        // 3. tools/call uses --workspace default_root and MUST NOT emit server->client roots/list.
        let call_resp = server
            .handle_message(
                json!({
                    "jsonrpc": "2.0",
                    "id": 5,
                    "method": "tools/call",
                    "params": { "name": "echo_root", "arguments": {} }
                }),
                false,
            )
            .await
            .expect("tools/call");
        assert_eq!(call_resp["result"]["resultType"], "complete");
        assert_eq!(
            call_resp["result"]["content"][0]["text"],
            ws.to_string_lossy().as_ref()
        );
        assert!(
            out_rx.try_recv().is_err(),
            "2026-07-28 stdio mode must never emit server->client requests"
        );

        // 4. Unsupported protocol version in _meta returns -32022 with supported/requested data.
        let unsup = server
            .handle_message(
                json!({
                    "jsonrpc": "2.0",
                    "id": 6,
                    "method": "tools/list",
                    "params": {
                        "_meta": {
                            "io.modelcontextprotocol/protocolVersion": "2099-01-01"
                        }
                    }
                }),
                false,
            )
            .await
            .expect("unsupported version error");
        assert_eq!(
            unsup["error"]["code"],
            json!(UNSUPPORTED_PROTOCOL_VERSION_CODE)
        );
        assert_eq!(unsup["error"]["data"]["requested"], "2099-01-01");
        assert!(
            unsup["error"]["data"]["supported"]
                .as_array()
                .is_some_and(|arr| arr.iter().any(|v| v == "2026-07-28"))
        );

        // 5. Stateless 2026 call without prior server/discover works directly via _meta.
        let fresh = McpServer::new(Vec::new());
        let stateless = fresh
            .handle_message(
                json!({
                    "jsonrpc": "2.0",
                    "id": 7,
                    "method": "ping",
                    "params": {
                        "_meta": {
                            "io.modelcontextprotocol/protocolVersion": "2026-07-28"
                        }
                    }
                }),
                false,
            )
            .await
            .expect("stateless ping");
        assert_eq!(stateless["result"], json!({ "resultType": "complete" }));

        let _ = std::fs::remove_dir_all(&ws);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_apply_edits_timeout_enforces_bounded_cleanup_grace() {
        let tools = CodeTools::new(
            vec![RegisteredTool {
                name: "apply_edits".to_string(),
                definition: json!({"name": "apply_edits"}),
                handler: Arc::new(|_, _, _| Box::pin(std::future::pending::<ToolOutput>())),
            }],
            true,
        );
        let output = tools
            .call(
                "apply_edits",
                Map::new(),
                None,
                ToolCallOverrides {
                    call_timeout_secs: Some(0),
                    ..Default::default()
                },
            )
            .await
            .expect("apply_edits registered");
        assert!(output.is_error);
        assert!(
            output.text.contains("timed out") && output.text.contains("cleanup grace exceeded"),
            "unexpected timeout output: {}",
            output.text
        );
    }
}
