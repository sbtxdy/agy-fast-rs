//! Minimal bidirectional NDJSON stdio JSON-RPC 2.0 transport engine for MCP.
//!
//! Supports arbitrary `AsyncBufRead` / `AsyncWrite` streams (real stdio or in-memory duplex
//! streams in tests), concurrent per-request execution with `notifications/cancelled` routing,
//! reverse Server → Client RPC (`roots/list`), and Server → Client notifications
//! (`notifications/progress`). Never writes logs to stdout.

mod dispatch;

use crate::mcp::progress::NotificationSink;
use dispatch::{handle_client_notification, handle_client_request, send_response};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use thiserror::Error;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

/// Modern MCP 2026-07-28 protocol revision supported via `server/discover` and request `_meta`.
pub const PROTOCOL_VERSION_2026: &str = "2026-07-28";

/// MCP protocol versions negotiated during legacy `initialize`.
pub const SUPPORTED_PROTOCOL_VERSIONS: [&str; 4] =
    ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// Complete set of MCP protocol revisions accepted across modern 2026 and legacy 2025 eras.
pub const ALL_SUPPORTED_PROTOCOL_VERSIONS: [&str; 5] = [
    PROTOCOL_VERSION_2026,
    "2025-11-25",
    "2025-06-18",
    "2025-03-26",
    "2024-11-05",
];

/// Fallback MCP protocol version echoed when the client advertises an unknown revision.
pub const DEFAULT_PROTOCOL_VERSION: &str = "2025-03-26";

/// Default cache TTL (1 hour) for static MCP 2026-07-28 cacheable responses.
pub const DEFAULT_CACHE_TTL_MS: u64 = 3_600_000;

pub const JSONRPC_PARSE_ERROR: i64 = -32700;
pub const JSONRPC_INVALID_REQUEST: i64 = -32600;
pub const JSONRPC_METHOD_NOT_FOUND: i64 = -32601;
pub const JSONRPC_INVALID_PARAMS: i64 = -32602;
pub const JSONRPC_RESOURCE_NOT_FOUND: i64 = -32002;
pub const JSONRPC_UNSUPPORTED_PROTOCOL_VERSION: i64 = -32022;

/// Hard upper bound for a single incoming NDJSON JSON-RPC frame (16 MiB, aligned with CLI stdin).
const MAX_MCP_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// Hashable key for JSON-RPC 2.0 request IDs distinguishing strings from integers.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RequestIdKey {
    String(String),
    Signed(i64),
    Unsigned(u64),
    Raw(String),
}

impl RequestIdKey {
    pub fn from_value(val: &Value) -> Option<Self> {
        match val {
            Value::String(s) => Some(Self::String(s.clone())),
            Value::Number(n) => Some(
                n.as_i64()
                    .map(Self::Signed)
                    .or_else(|| n.as_u64().map(Self::Unsigned))
                    .unwrap_or_else(|| Self::Raw(n.to_string())),
            ),
            _ => None,
        }
    }
}

/// JSON-RPC 2.0 protocol-level error returned by request handlers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    pub data: Option<Box<Value>>,
}

impl RpcError {
    fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub fn parse_error(msg: impl Into<String>) -> Self {
        Self::new(JSONRPC_PARSE_ERROR, msg)
    }
    pub fn invalid_request(msg: impl Into<String>) -> Self {
        Self::new(JSONRPC_INVALID_REQUEST, msg)
    }
    pub fn method_not_found(method: &str) -> Self {
        Self::new(
            JSONRPC_METHOD_NOT_FOUND,
            format!("Method not found: {method}"),
        )
    }
    pub fn invalid_params(msg: impl Into<String>) -> Self {
        Self::new(JSONRPC_INVALID_PARAMS, msg)
    }
    pub fn resource_not_found(msg: impl Into<String>) -> Self {
        Self::new(JSONRPC_RESOURCE_NOT_FOUND, msg)
    }
    pub fn unsupported_protocol_version(requested: &str) -> Self {
        Self {
            code: JSONRPC_UNSUPPORTED_PROTOCOL_VERSION,
            message: format!("Unsupported protocol version: {requested}"),
            data: Some(Box::new(json!({
                "supported": ALL_SUPPORTED_PROTOCOL_VERSIONS,
                "requested": requested,
            }))),
        }
    }

    pub fn to_json_error(&self) -> Value {
        match &self.data {
            Some(data) => json!({ "code": self.code, "message": self.message, "data": data }),
            None => json!({ "code": self.code, "message": self.message }),
        }
    }
}

/// Errors returned by outbound Server → Client JSON-RPC requests (`PeerHandle::send_request`).
#[derive(Debug, Clone, Error)]
pub enum RpcClientError {
    #[error("client RPC timed out")]
    Timeout,
    #[error("client RPC cancelled")]
    Cancelled,
    #[error("MCP transport closed")]
    Closed,
    #[error("client returned JSON-RPC error: {0}")]
    RemoteError(Value),
}

/// Per-request context handed to [`McpHandler::call_tool`].
#[derive(Clone)]
pub struct RequestContext {
    pub cancel: CancellationToken,
    pub progress_token: Option<Value>,
    pub peer: PeerHandle,
    pub modern_2026: bool,
}

/// Application-level MCP session handler invoked by [`PeerDriver`].
pub trait McpHandler: Send + Sync + 'static {
    fn on_initialize(&self, client_supports_roots: bool, client_roots_list_changed: bool);
    fn on_roots_list_changed(&self);
    fn on_protocol_era(&self, _modern_2026: bool) {}
    fn is_modern_2026(&self) -> bool {
        false
    }
    fn list_tools(&self) -> Vec<Value>;
    /// Optional pre-serialized `{"tools":[...]}` JSON result object for zero-allocation `tools/list`.
    fn list_tools_raw_json(&self) -> Option<&str> {
        None
    }
    fn list_prompts(&self) -> Value;
    fn get_prompt(&self, name: &str) -> Result<Value, RpcError>;
    fn list_resources(&self) -> Value {
        json!({ "resources": [] })
    }
    fn list_resource_templates(&self) -> Value {
        json!({ "resourceTemplates": [] })
    }
    fn read_resource(&self, uri: &str) -> Result<Value, RpcError> {
        Err(RpcError::resource_not_found(format!(
            "Resource not found: {uri}"
        )))
    }
    fn call_tool(
        &self,
        name: String,
        arguments: Value,
        ctx: RequestContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + '_>>;
}

type PendingMap = Mutex<HashMap<RequestIdKey, oneshot::Sender<Result<Value, Value>>>>;

struct PendingOutboundGuard {
    key: RequestIdKey,
    pending: Arc<PendingMap>,
}

impl Drop for PendingOutboundGuard {
    fn drop(&mut self) {
        let mut map = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        map.remove(&self.key);
    }
}

/// Cloneable handle for sending outbound notifications and Server → Client JSON-RPC requests
/// through the single serialized writer task.
#[derive(Clone)]
pub struct PeerHandle {
    tx: mpsc::UnboundedSender<String>,
    next_outbound_id: Arc<AtomicU64>,
    pending_outbound: Arc<PendingMap>,
    shutdown: CancellationToken,
}

impl PeerHandle {
    /// Returns `true` once transport shutdown has begun.
    pub fn is_closed(&self) -> bool {
        self.shutdown.is_cancelled() || self.tx.is_closed()
    }

    /// Trigger transport shutdown (unblocks reader loop and cancels in-flight RPCs).
    pub fn shutdown(&self) {
        self.shutdown.cancel();
    }

    /// Clone the transport shutdown cancellation token.
    pub fn shutdown_token(&self) -> CancellationToken {
        self.shutdown.clone()
    }

    /// Enqueue a raw JSON-RPC message object for single-line NDJSON transmission.
    pub(super) fn enqueue_value(&self, val: &Value) -> bool {
        match serde_json::to_string(val) {
            Ok(line) => self.enqueue_raw_frame(line),
            Err(_) => false,
        }
    }

    /// Enqueue an already-serialized single-line JSON-RPC frame (appending `'\n'` if absent).
    pub(super) fn enqueue_raw_frame(&self, mut line: String) -> bool {
        if !line.ends_with('\n') {
            line.push('\n');
        }
        self.tx.send(line).is_ok()
    }

    /// Emit a Server → Client JSON-RPC notification (`method`, `params`), ignoring transport closure.
    pub fn send_notification(&self, method: &str, params: Value) {
        if self.is_closed() {
            return;
        }
        let msg = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        let _ = self.enqueue_value(&msg);
    }

    /// Build a [`NotificationSink`] bound to this peer and a specific request's cancellation token.
    pub fn notification_sink(&self, req_cancel: CancellationToken) -> NotificationSink {
        let peer = self.clone();
        Arc::new(move |method, params| {
            if !req_cancel.is_cancelled() {
                peer.send_notification(method, params);
            }
        })
    }

    /// Issue a Server → Client JSON-RPC request (e.g. `roots/list`) and await its matching response
    /// with bounded timeout and cancellation cleanup.
    pub async fn send_request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
        cancel: CancellationToken,
    ) -> Result<Value, RpcClientError> {
        if self.shutdown.is_cancelled() {
            return Err(RpcClientError::Closed);
        }
        if cancel.is_cancelled() {
            return Err(RpcClientError::Cancelled);
        }

        let id_num = self.next_outbound_id.fetch_add(1, Ordering::Relaxed);
        let id_val = json!(id_num);
        let key = RequestIdKey::from_value(&id_val).expect("u64 JSON number is valid RequestIdKey");
        let (resp_tx, resp_rx) = oneshot::channel();

        {
            let mut pending = self
                .pending_outbound
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if self.shutdown.is_cancelled() {
                return Err(RpcClientError::Closed);
            }
            pending.insert(key.clone(), resp_tx);
        }
        let _guard = PendingOutboundGuard {
            key,
            pending: Arc::clone(&self.pending_outbound),
        };

        let frame = json!({
            "jsonrpc": "2.0",
            "id": id_val,
            "method": method,
            "params": params,
        });
        if !self.enqueue_value(&frame) {
            return Err(RpcClientError::Closed);
        }

        tokio::select! {
            biased;
            () = self.shutdown.cancelled() => Err(RpcClientError::Closed),
            () = cancel.cancelled() => Err(RpcClientError::Cancelled),
            () = tokio::time::sleep(timeout) => Err(RpcClientError::Timeout),
            res = resp_rx => match res {
                Ok(Ok(val)) => Ok(val),
                Ok(Err(err_val)) => Err(RpcClientError::RemoteError(err_val)),
                Err(_) => Err(RpcClientError::Closed),
            },
        }
    }
}

pub(super) struct InFlightEntry {
    pub(super) seq: u64,
    pub(super) token: CancellationToken,
}

struct InFlightGuard {
    key: RequestIdKey,
    seq: u64,
    map: Arc<Mutex<HashMap<RequestIdKey, InFlightEntry>>>,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let mut map = self.map.lock().unwrap_or_else(|e| e.into_inner());
        if map.get(&self.key).is_some_and(|e| e.seq == self.seq) {
            map.remove(&self.key);
        }
    }
}

/// Transport runner paired with a [`PeerHandle`].
pub struct PeerDriver {
    peer: PeerHandle,
    rx: mpsc::UnboundedReceiver<String>,
}

/// Create a coupled `(PeerHandle, PeerDriver)` pair so session objects can hold [`PeerHandle`]
/// before the transport I/O loop begins.
pub fn create_peer() -> (PeerHandle, PeerDriver) {
    let (tx, rx) = mpsc::unbounded_channel();
    let peer = PeerHandle {
        tx,
        next_outbound_id: Arc::new(AtomicU64::new(1)),
        pending_outbound: Arc::new(Mutex::new(HashMap::new())),
        shutdown: CancellationToken::new(),
    };
    let driver = PeerDriver {
        peer: peer.clone(),
        rx,
    };
    (peer, driver)
}

enum InboundFrame {
    Request {
        id: Value,
        key: RequestIdKey,
        method: String,
        params: Option<Value>,
    },
    Notification {
        method: String,
        params: Option<Value>,
    },
    Response(Map<String, Value>),
}

fn parse_inbound_frame(
    buf: &[u8],
    first_line: &mut bool,
) -> Result<Option<InboundFrame>, (Value, RpcError)> {
    let is_first = std::mem::replace(first_line, false);
    let raw = std::str::from_utf8(buf)
        .map_err(|_| (Value::Null, RpcError::parse_error("Invalid UTF-8 frame.")))?;
    let raw = if is_first {
        raw.strip_prefix('\u{feff}').unwrap_or(raw)
    } else {
        raw
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }

    let Value::Object(mut obj) = serde_json::from_str::<Value>(trimmed)
        .map_err(|err| (Value::Null, RpcError::parse_error(err.to_string())))?
    else {
        return Err((
            Value::Null,
            RpcError::invalid_request("JSON-RPC message must be an object."),
        ));
    };

    if let Some(method_val) = obj.remove("method") {
        let Value::String(method) = method_val else {
            let id = obj.remove("id").unwrap_or(Value::Null);
            return Err((
                id,
                RpcError::invalid_request("JSON-RPC method must be a string."),
            ));
        };
        let params = obj.remove("params");
        if let Some(id) = obj.remove("id") {
            let key = RequestIdKey::from_value(&id).ok_or_else(|| {
                (
                    Value::Null,
                    RpcError::invalid_request("JSON-RPC id must be a string or number."),
                )
            })?;
            return Ok(Some(InboundFrame::Request {
                id,
                key,
                method,
                params,
            }));
        }
        return Ok(Some(InboundFrame::Notification { method, params }));
    }

    if obj.contains_key("id") && (obj.contains_key("result") || obj.contains_key("error")) {
        return Ok(Some(InboundFrame::Response(obj)));
    }

    let id = obj.remove("id").unwrap_or(Value::Null);
    Err((
        id,
        RpcError::invalid_request("Unrecognized JSON-RPC message."),
    ))
}

impl PeerDriver {
    /// Run the bidirectional NDJSON JSON-RPC 2.0 loop until EOF, transport error, or shutdown.
    pub async fn run<R, W, H>(self, mut reader: R, mut writer: W, handler: Arc<H>) -> io::Result<()>
    where
        R: AsyncBufRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
        H: McpHandler,
    {
        let Self { peer, mut rx } = self;

        let writer_stop = CancellationToken::new();
        let writer_stop_clone = writer_stop.clone();
        let writer_shutdown = peer.shutdown.clone();
        let writer_task = tokio::spawn(async move {
            let mut batch_buf = String::new();
            loop {
                let maybe_line = tokio::select! {
                    biased;
                    line = rx.recv() => line,
                    () = writer_stop_clone.cancelled() => {
                        // Drain any remaining queued replies before exiting.
                        batch_buf.clear();
                        while let Ok(line) = rx.try_recv() {
                            batch_buf.push_str(&line);
                        }
                        if !batch_buf.is_empty() {
                            let _ = write_ndjson_bytes(&mut writer, batch_buf.as_bytes()).await;
                        }
                        break;
                    }
                };
                let Some(first) = maybe_line else {
                    break;
                };
                // Coalesce any immediately queued frames so we flush in a single syscall.
                let write_res = match rx.try_recv() {
                    Err(_) => write_ndjson_bytes(&mut writer, first.as_bytes()).await,
                    Ok(second) => {
                        batch_buf.clear();
                        batch_buf.push_str(&first);
                        batch_buf.push_str(&second);
                        while let Ok(extra) = rx.try_recv() {
                            batch_buf.push_str(&extra);
                        }
                        write_ndjson_bytes(&mut writer, batch_buf.as_bytes()).await
                    }
                };
                if write_res.is_err() {
                    writer_shutdown.cancel();
                    break;
                }
            }
        });

        let in_flight: Arc<Mutex<HashMap<RequestIdKey, InFlightEntry>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let (active_tx, mut active_rx) = mpsc::channel::<()>(1);
        let mut req_seq: u64 = 0;
        let mut first_line = true;
        let mut buf = Vec::new();
        let mut read_error: Option<io::Error> = None;

        loop {
            buf.clear();
            let read_res = tokio::select! {
                biased;
                () = peer.shutdown.cancelled() => break,
                res = read_bounded_line(&mut reader, &mut buf, MAX_MCP_FRAME_BYTES) => res,
            };
            match read_res {
                Ok(BoundedLine::Eof) => break,
                Ok(BoundedLine::TooLarge) => {
                    first_line = false;
                    send_response(
                        &peer,
                        Value::Null,
                        Err(RpcError::invalid_request(
                            "JSON-RPC message exceeds maximum frame size (16 MiB).",
                        )),
                    );
                }
                Ok(BoundedLine::Line) => match parse_inbound_frame(&buf, &mut first_line) {
                    Ok(None) => {}
                    Ok(Some(InboundFrame::Request {
                        id,
                        key,
                        method,
                        params,
                    })) => {
                        req_seq = req_seq.wrapping_add(1);
                        let seq = req_seq;
                        let req_cancel = peer.shutdown.child_token();
                        if matches!(method.as_str(), "initialize" | "server/discover") {
                            handle_client_request(
                                &peer,
                                handler.as_ref(),
                                id,
                                &method,
                                params,
                                req_cancel,
                            )
                            .await;
                            continue;
                        }
                        {
                            let mut map = in_flight.lock().unwrap_or_else(|e| e.into_inner());
                            map.insert(
                                key.clone(),
                                InFlightEntry {
                                    seq,
                                    token: req_cancel.clone(),
                                },
                            );
                        }
                        let in_flight_guard = InFlightGuard {
                            key,
                            seq,
                            map: Arc::clone(&in_flight),
                        };
                        let active_guard = active_tx.clone();
                        let peer_clone = peer.clone();
                        let handler_clone = Arc::clone(&handler);
                        tokio::spawn(async move {
                            let _active_guard = active_guard;
                            let _in_flight_guard = in_flight_guard;
                            handle_client_request(
                                &peer_clone,
                                handler_clone.as_ref(),
                                id,
                                &method,
                                params,
                                req_cancel,
                            )
                            .await;
                        });
                    }
                    Ok(Some(InboundFrame::Notification { method, params })) => {
                        handle_client_notification(
                            handler.as_ref(),
                            &in_flight,
                            &method,
                            params.as_ref(),
                        );
                    }
                    Ok(Some(InboundFrame::Response(obj))) => {
                        route_client_response(&peer.pending_outbound, &obj);
                    }
                    Err((id, err)) => send_response(&peer, id, Err(err)),
                },
                Err(err) => {
                    read_error = Some(err);
                    break;
                }
            }
        }

        // Transport ended: cancelling `shutdown` automatically cancels every child `req_cancel` token.
        peer.shutdown.cancel();
        {
            let mut pending = peer
                .pending_outbound
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            pending.clear();
        }

        drop(active_tx);
        let _ = active_rx.recv().await;

        writer_stop.cancel();
        let _ = writer_task.await;

        match read_error {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }
}

enum BoundedLine {
    Eof,
    Line,
    TooLarge,
}

async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> io::Result<BoundedLine> {
    let mut overflow = false;
    loop {
        let avail = reader.fill_buf().await?;
        if avail.is_empty() {
            return Ok(if overflow {
                BoundedLine::TooLarge
            } else if buf.is_empty() {
                BoundedLine::Eof
            } else {
                BoundedLine::Line
            });
        }
        let (take, found_nl) = match memchr::memchr(b'\n', avail) {
            Some(idx) => (idx + 1, true),
            None => (avail.len(), false),
        };
        if !overflow {
            if buf.len().saturating_add(take) > max_bytes {
                overflow = true;
                buf.clear();
            } else {
                buf.extend_from_slice(&avail[..take]);
            }
        }
        reader.consume(take);
        if found_nl {
            return Ok(if overflow {
                BoundedLine::TooLarge
            } else {
                BoundedLine::Line
            });
        }
    }
}

async fn write_ndjson_bytes<W: AsyncWrite + Unpin>(writer: &mut W, bytes: &[u8]) -> io::Result<()> {
    writer.write_all(bytes).await?;
    writer.flush().await
}

fn route_client_response(pending_outbound: &PendingMap, obj: &Map<String, Value>) {
    let Some(key) = obj.get("id").and_then(RequestIdKey::from_value) else {
        return;
    };
    let sender = {
        let mut pending = pending_outbound.lock().unwrap_or_else(|e| e.into_inner());
        pending.remove(&key)
    };
    let Some(tx) = sender else {
        return;
    };
    if let Some(err_val) = obj.get("error") {
        let _ = tx.send(Err(err_val.clone()));
    } else {
        let res_val = obj.get("result").cloned().unwrap_or(Value::Null);
        let _ = tx.send(Ok(res_val));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use tokio::io::BufReader;
    use tokio::sync::Notify;

    #[derive(Default)]
    struct StubHandler {
        first_entered: Notify,
        release_first: Notify,
        second_entered: Notify,
        second_cancelled: AtomicBool,
        second_done: Notify,
    }

    impl McpHandler for StubHandler {
        fn on_initialize(&self, _client_supports_roots: bool, _client_roots_list_changed: bool) {}
        fn on_roots_list_changed(&self) {}
        fn list_tools(&self) -> Vec<Value> {
            Vec::new()
        }
        fn list_prompts(&self) -> Value {
            json!({ "prompts": [] })
        }
        fn get_prompt(&self, name: &str) -> Result<Value, RpcError> {
            Err(RpcError::invalid_params(format!("Prompt {name} not found")))
        }
        fn call_tool(
            &self,
            _name: String,
            arguments: Value,
            ctx: RequestContext,
        ) -> Pin<Box<dyn Future<Output = Value> + Send + '_>> {
            Box::pin(async move {
                match arguments.get("action").and_then(Value::as_str) {
                    Some("hold_first") => {
                        self.first_entered.notify_one();
                        self.release_first.notified().await;
                        json!({ "content": [{ "type": "text", "text": "first-done" }] })
                    }
                    Some("wait_cancel") => {
                        self.second_entered.notify_one();
                        ctx.cancel.cancelled().await;
                        self.second_cancelled.store(true, Ordering::Release);
                        self.second_done.notify_one();
                        json!({ "content": [{ "type": "text", "text": "cancelled" }] })
                    }
                    _ => json!({ "content": [{ "type": "text", "text": "ok" }] }),
                }
            })
        }
    }

    async fn read_json_line<R: AsyncBufRead + Unpin>(reader: &mut R) -> Value {
        let mut line = String::new();
        let n = tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line))
            .await
            .expect("timed out reading JSON-RPC response")
            .expect("read error");
        assert!(n > 0, "unexpected EOF on peer transport");
        serde_json::from_str(line.trim()).expect("valid JSON-RPC frame")
    }

    #[tokio::test]
    async fn read_bounded_line_rejects_oversized_frame_and_recovers_on_next_line() {
        let input = b"{\"too\":\"big_payload\"}\n{\"ok\":true}\n";
        let mut reader = BufReader::new(&input[..]);
        let mut buf = Vec::new();
        assert!(matches!(
            read_bounded_line(&mut reader, &mut buf, 16).await.unwrap(),
            BoundedLine::TooLarge
        ));
        buf.clear();
        assert!(matches!(
            read_bounded_line(&mut reader, &mut buf, 16).await.unwrap(),
            BoundedLine::Line
        ));
        assert_eq!(std::str::from_utf8(&buf).unwrap(), "{\"ok\":true}\n");
        buf.clear();
        assert!(matches!(
            read_bounded_line(&mut reader, &mut buf, 16).await.unwrap(),
            BoundedLine::Eof
        ));
    }

    #[tokio::test]
    async fn peer_driver_recovers_after_oversized_frame_with_32600_and_serves_next_request() {
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let (server_read, server_write) = tokio::io::split(server_io);
        let (client_read, mut client_write) = tokio::io::split(client_io);
        let mut client_reader = BufReader::new(client_read);

        let (_peer, driver) = create_peer();
        let handler = Arc::new(StubHandler::default());
        let driver_task = tokio::spawn(async move {
            driver
                .run(BufReader::new(server_read), server_write, handler)
                .await
        });

        // Stream a >16 MiB single NDJSON line in 64 KiB chunks to exceed MAX_MCP_FRAME_BYTES.
        client_write.write_all(b"{\"pad\":\"").await.unwrap();
        let chunk = vec![b'x'; 64 * 1024];
        for _ in 0..257 {
            client_write.write_all(&chunk).await.unwrap();
        }
        client_write.write_all(b"\"}\n").await.unwrap();

        // Immediately follow with a normal JSON-RPC request on the next line.
        client_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":42,\"method\":\"ping\",\"params\":{}}\n")
            .await
            .unwrap();
        client_write.flush().await.unwrap();

        let err_resp = read_json_line(&mut client_reader).await;
        assert_eq!(err_resp["id"], Value::Null);
        assert_eq!(err_resp["error"]["code"], json!(JSONRPC_INVALID_REQUEST));
        assert!(
            err_resp["error"]["message"]
                .as_str()
                .is_some_and(|m| m.contains("16 MiB")),
            "unexpected oversized frame error: {err_resp}"
        );

        let ok_resp = read_json_line(&mut client_reader).await;
        assert_eq!(ok_resp["id"], json!(42));
        assert_eq!(ok_resp["result"], json!({}));
        assert!(ok_resp.get("error").is_none());

        client_write.shutdown().await.unwrap();
        drop(client_write);
        drop(client_reader);
        driver_task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn in_flight_guard_reusing_same_id_does_not_evict_newer_request() {
        // 1. Direct guard invariant: dropping an older seq guard must not remove a newer seq entry.
        let map: Arc<Mutex<HashMap<RequestIdKey, InFlightEntry>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let key = RequestIdKey::String("dup-id".to_string());
        {
            let mut m = map.lock().unwrap();
            m.insert(
                key.clone(),
                InFlightEntry {
                    seq: 1,
                    token: CancellationToken::new(),
                },
            );
        }
        let guard_old = InFlightGuard {
            key: key.clone(),
            seq: 1,
            map: Arc::clone(&map),
        };
        {
            let mut m = map.lock().unwrap();
            m.insert(
                key.clone(),
                InFlightEntry {
                    seq: 2,
                    token: CancellationToken::new(),
                },
            );
        }
        let guard_new = InFlightGuard {
            key: key.clone(),
            seq: 2,
            map: Arc::clone(&map),
        };

        drop(guard_old);
        assert_eq!(map.lock().unwrap().get(&key).map(|e| e.seq), Some(2));
        drop(guard_new);
        assert!(map.lock().unwrap().is_empty());

        // 2. End-to-end PeerDriver verification: completing an older request with reused id
        //    leaves the newer request cancellable via `notifications/cancelled`.
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let (server_read, server_write) = tokio::io::split(server_io);
        let (client_read, mut client_write) = tokio::io::split(client_io);
        let mut client_reader = BufReader::new(client_read);

        let (_peer, driver) = create_peer();
        let handler = Arc::new(StubHandler::default());
        let handler_run = Arc::clone(&handler);
        let driver_task = tokio::spawn(async move {
            driver
                .run(BufReader::new(server_read), server_write, handler_run)
                .await
        });

        let req1 = json!({
            "jsonrpc": "2.0",
            "id": "same-id",
            "method": "tools/call",
            "params": { "name": "exec", "arguments": { "action": "hold_first" } }
        });
        client_write
            .write_all(format!("{req1}\n").as_bytes())
            .await
            .unwrap();
        client_write.flush().await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), handler.first_entered.notified())
            .await
            .expect("first request must enter handler");

        let req2 = json!({
            "jsonrpc": "2.0",
            "id": "same-id",
            "method": "tools/call",
            "params": { "name": "exec", "arguments": { "action": "wait_cancel" } }
        });
        client_write
            .write_all(format!("{req2}\n").as_bytes())
            .await
            .unwrap();
        client_write.flush().await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), handler.second_entered.notified())
            .await
            .expect("second request must overwrite in_flight entry and enter handler");

        // Complete the older request and let its `InFlightGuard` drop.
        handler.release_first.notify_one();
        let first_resp = read_json_line(&mut client_reader).await;
        assert_eq!(first_resp["id"], json!("same-id"));
        assert_eq!(
            first_resp["result"]["content"][0]["text"],
            json!("first-done")
        );
        tokio::time::sleep(Duration::from_millis(20)).await;

        // Cancelling "same-id" must still reach the newer request.
        let cancel_note = json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": "same-id" }
        });
        client_write
            .write_all(format!("{cancel_note}\n").as_bytes())
            .await
            .unwrap();
        client_write.flush().await.unwrap();

        tokio::time::timeout(Duration::from_secs(5), handler.second_done.notified())
            .await
            .expect("newer request with reused id must receive cancellation");
        assert!(handler.second_cancelled.load(Ordering::Acquire));

        client_write.shutdown().await.unwrap();
        drop(client_write);
        drop(client_reader);
        driver_task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn pending_outbound_guard_clears_map_on_timeout_and_cancellation() {
        let (peer, _driver) = create_peer();

        // 1. Timeout cleans up pending_outbound.
        let err_timeout = peer
            .send_request(
                "roots/list",
                json!({}),
                Duration::from_millis(20),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err_timeout, RpcClientError::Timeout));
        assert!(peer.pending_outbound.lock().unwrap().is_empty());

        // 2. CancellationToken cancellation cleans up pending_outbound.
        let cancel = CancellationToken::new();
        let peer_req = peer.clone();
        let cancel_req = cancel.clone();
        let peer_watch = peer.clone();
        let cancel_watch = cancel.clone();
        let (cancel_res, ()) = tokio::join!(
            peer_req.send_request("roots/list", json!({}), Duration::from_secs(5), cancel_req),
            async move {
                for _ in 0..100 {
                    if !peer_watch.pending_outbound.lock().unwrap().is_empty() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                assert_eq!(peer_watch.pending_outbound.lock().unwrap().len(), 1);
                cancel_watch.cancel();
            }
        );
        assert!(matches!(cancel_res, Err(RpcClientError::Cancelled)));
        assert!(peer.pending_outbound.lock().unwrap().is_empty());

        // 3. Dropping the in-flight future externally also triggers PendingOutboundGuard::drop.
        let dropped = tokio::time::timeout(
            Duration::from_millis(15),
            peer.send_request(
                "roots/list",
                json!({}),
                Duration::from_secs(5),
                CancellationToken::new(),
            ),
        )
        .await;
        assert!(dropped.is_err());
        assert!(peer.pending_outbound.lock().unwrap().is_empty());
    }
}
