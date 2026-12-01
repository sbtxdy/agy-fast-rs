//! MCP JSON-RPC 2.0 protocol dispatcher and `roots/list` coordinator.

use agy_core::ToolOutput;
use agy_core::paths::{file_uri_to_path, should_request_roots_for_args};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tokio::sync::{Mutex, Notify, RwLock, mpsc};
use tokio::time::{Duration, timeout};

pub const SERVER_NAME: &str = "agy-fast";
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const DEFAULT_PROTOCOL_VERSION: &str = "2025-03-26";
pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] =
    &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

pub type BoxToolFuture = Pin<Box<dyn Future<Output = ToolOutput> + Send>>;
pub type ToolHandler =
    Arc<dyn Fn(Map<String, Value>, Option<PathBuf>) -> BoxToolFuture + Send + Sync>;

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

pub struct McpServer {
    tools: Vec<RegisteredTool>,
    roots_state: Mutex<RootsState>,
    roots_seq: AtomicU64,
    roots_notify: Notify,
    stdin_ended: AtomicBool,
    outbound_tx: RwLock<Option<mpsc::UnboundedSender<OutboundFrame>>>,
    roots_timeout: Duration,
}

impl McpServer {
    pub fn new(tools: Vec<RegisteredTool>) -> Self {
        Self {
            tools,
            roots_state: Mutex::new(RootsState {
                client_supports_roots: false,
                roots_dirty: false,
                last_applied_seq: 0,
                pending: HashMap::new(),
                known_ids: HashMap::new(),
                default_root: None,
            }),
            roots_seq: AtomicU64::new(0),
            roots_notify: Notify::new(),
            stdin_ended: AtomicBool::new(false),
            outbound_tx: RwLock::new(None),
            roots_timeout: Duration::from_millis(1000),
        }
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

        let params = obj.get("params").and_then(Value::as_object);
        match method {
            "initialize" => Some(self.handle_initialize(id, params).await),
            "ping" => Some(json!({ "jsonrpc": "2.0", "id": id, "result": {} })),
            "tools/list" => Some(self.handle_tools_list(id)),
            "resources/list" => {
                Some(json!({ "jsonrpc": "2.0", "id": id, "result": { "resources": [] } }))
            }
            "resources/templates/list" => {
                Some(json!({ "jsonrpc": "2.0", "id": id, "result": { "resourceTemplates": [] } }))
            }
            "prompts/list" => {
                Some(json!({ "jsonrpc": "2.0", "id": id, "result": { "prompts": [] } }))
            }
            "tools/call" => Some(self.handle_tools_call(id, params, use_content_length).await),
            _ => Some(json_rpc_error(
                id,
                -32601,
                &format!("Method not found: {method}"),
            )),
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
                "capabilities": { "tools": {} },
                "serverInfo": {
                    "name": SERVER_NAME,
                    "version": SERVER_VERSION,
                }
            }
        })
    }

    fn handle_tools_list(&self, id: Value) -> Value {
        let defs: Vec<Value> = self.tools.iter().map(|t| t.definition.clone()).collect();
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": { "tools": defs }
        })
    }

    async fn handle_tools_call(
        &self,
        id: Value,
        params: Option<&Map<String, Value>>,
        use_content_length: bool,
    ) -> Value {
        let name = params
            .and_then(|p| p.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let Some(tool) = self.tools.iter().find(|t| t.name == name) else {
            return json_rpc_error(id, -32602, &format!("Unknown tool: {name}"));
        };

        let args = match parse_tool_arguments(name, params.and_then(|p| p.get("arguments"))) {
            Ok(map) => map,
            Err(msg) => return json_rpc_error(id, -32602, &msg),
        };

        if should_request_roots_for_args(&args) {
            self.ensure_roots_if_needed(use_content_length).await;
        }
        let default_root = self.default_workspace_root().await;
        let out = (tool.handler)(args, default_root).await;

        json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "content": [{ "type": "text", "text": out.text }],
                "isError": out.is_error
            }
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
                let req_id = format!("agy-fast-roots-{seq}");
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
                let first_valid = roots.iter().find_map(|entry| {
                    let uri = entry.as_object()?.get("uri")?.as_str()?;
                    let path = file_uri_to_path(uri)?;
                    if path.is_dir() { Some(path) } else { None }
                });
                st.default_root = first_valid;
            }
        }
        drop(st);
        self.roots_notify.notify_waiters();
        true
    }
}

fn parse_tool_arguments(name: &str, raw: Option<&Value>) -> Result<Map<String, Value>, String> {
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
        assert_eq!(fallback["result"]["protocolVersion"], DEFAULT_PROTOCOL_VERSION);

        let dir = std::env::temp_dir().join(format!("agy-mcp-proto-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let uri = format!("file:///{}", dir.to_string_lossy().replace('\\', "/").trim_start_matches('/'));

        // Simulate two pending roots requests (seq 1 and seq 2) to verify ordering and empty-roots clearing.
        {
            let mut st = server.roots_state.lock().await;
            st.known_ids.insert("agy-fast-roots-1".to_string(), 1);
            st.pending.insert("agy-fast-roots-1".to_string(), 1);
            st.known_ids.insert("agy-fast-roots-2".to_string(), 2);
            st.pending.insert("agy-fast-roots-2".to_string(), 2);
        }
        assert!(
            server
                .handle_message(
                    json!({
                        "jsonrpc": "2.0",
                        "id": "agy-fast-roots-2",
                        "result": { "roots": [{ "uri": uri }] }
                    }),
                    false,
                )
                .await
                .is_none()
        );
        assert_eq!(server.default_workspace_root().await.as_deref(), Some(dir.as_path()));

        // Stale seq 1 arriving late with empty roots must NOT overwrite newer seq 2.
        assert!(
            server
                .handle_message(
                    json!({
                        "jsonrpc": "2.0",
                        "id": "agy-fast-roots-1",
                        "result": { "roots": [] }
                    }),
                    false,
                )
                .await
                .is_none()
        );
        assert_eq!(server.default_workspace_root().await.as_deref(), Some(dir.as_path()));

        // Newer seq 3 returning empty `roots: []` MUST clear stale `default_root`.
        {
            let mut st = server.roots_state.lock().await;
            st.known_ids.insert("agy-fast-roots-3".to_string(), 3);
            st.pending.insert("agy-fast-roots-3".to_string(), 3);
        }
        assert!(
            server
                .handle_message(
                    json!({
                        "jsonrpc": "2.0",
                        "id": "agy-fast-roots-3",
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
}
