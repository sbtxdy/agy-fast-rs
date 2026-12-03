//! Local IPC listener (Windows Named Pipe / Unix Domain Socket) attached to a resident `McpServer`.

use super::{
    FrameReadError, IPC_PROTOCOL_VERSION, IPC_SERVER_READ_TIMEOUT_SECS, MAX_CONCURRENT_IPC_CONNS,
    MAX_IPC_FRAME_BYTES, SessionDiscoveryRecord, constant_time_eq, ensure_private_dir,
    generate_session_token, is_forwardable_tool, now_unix_ms, read_bounded_ndjson_line_buf,
    resolve_ipc_runtime_dir, write_discovery_file_atomic, write_ndjson_value,
};
use crate::protocol::{CodeTools, IpcDispatchRejection, McpServer, ToolCallOverrides};
use agyrs_core::limits::MIN_INLINE_MAX_BYTES;
use agyrs_core::paths::{canonicalize_best_effort, detect_unsafe_fallback_cwd, rel_posix_under};
use serde_json::{Map, Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncWrite, BufReader};
use tokio::sync::{Semaphore, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::{Duration, timeout};

const MAX_IPC_CALL_MAX_BYTES: usize = 1_048_576;
const MAX_IPC_CALL_TIMEOUT_SECS: u64 = 600;
const IPC_SHUTDOWN_DRAIN_TIMEOUT_SECS: u64 = 15;

/// Options for configuring an IPC server instance (supports isolated directories in tests).
#[derive(Debug, Clone, Default)]
pub struct IpcServerOptions {
    pub runtime_dir: Option<PathBuf>,
    pub initial_roots: Option<Vec<PathBuf>>,
    pub plugin_root: Option<PathBuf>,
}

/// Active IPC listener handle. Call `shutdown().await` before `std::process::exit` so the
/// discovery file and Unix socket are deterministically cleaned up.
pub struct IpcServerHandle {
    #[cfg(test)]
    endpoint: String,
    #[cfg(test)]
    token: String,
    discovery_path: PathBuf,
    #[cfg(unix)]
    unix_socket_path: PathBuf,
    #[cfg(unix)]
    unix_fallback_dir: Option<PathBuf>,
    sem: Arc<Semaphore>,
    shutdown_tx: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
}

impl IpcServerHandle {
    #[cfg(test)]
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    #[cfg(test)]
    pub fn token(&self) -> &str {
        &self.token
    }

    #[cfg(test)]
    pub fn discovery_path(&self) -> &Path {
        &self.discovery_path
    }

    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(task) = self.task.take() {
            let _ = timeout(Duration::from_secs(2), task).await;
        }
        // Remove discovery and listener files immediately so no new clients can connect, then
        // wait (up to the drain cap) for all in-flight IPC tool calls to release their permits.
        self.cleanup_files();
        let _ = timeout(
            Duration::from_secs(IPC_SHUTDOWN_DRAIN_TIMEOUT_SECS),
            self.sem.acquire_many(MAX_CONCURRENT_IPC_CONNS as u32),
        )
        .await;
    }

    fn cleanup_files(&self) {
        let _ = fs::remove_file(&self.discovery_path);
        #[cfg(unix)]
        {
            let _ = fs::remove_file(&self.unix_socket_path);
            if let Some(ref dir) = self.unix_fallback_dir {
                let _ = fs::remove_dir(dir);
            }
        }
    }
}

impl Drop for IpcServerHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(task) = self.task.take() {
            task.abort();
        }
        self.cleanup_files();
    }
}

struct AcceptLoopContext {
    server: Arc<CodeTools>,
    token: Arc<str>,
    sem: Arc<Semaphore>,
    roots_rx: watch::Receiver<Vec<PathBuf>>,
    active_roots_rx: watch::Receiver<Vec<PathBuf>>,
    explicit_initial_roots: Option<Vec<String>>,
    fallback_initial_roots: Vec<String>,
    plugin_root: Option<PathBuf>,
    discovery_path: PathBuf,
    record: SessionDiscoveryRecord,
    shutdown_rx: oneshot::Receiver<()>,
}

fn is_safe_initial_root(dir: &Path, plugin_root: Option<&Path>) -> bool {
    if !dir.is_dir() {
        return false;
    }
    if detect_unsafe_fallback_cwd(dir, plugin_root).is_some() {
        return false;
    }
    if let Some(pr) = plugin_root {
        let canon_dir = canonicalize_best_effort(dir);
        let canon_pr = canonicalize_best_effort(pr);
        if rel_posix_under(&canon_pr, &canon_dir).is_some() {
            return false;
        }
    }
    true
}

fn format_existing_roots(roots: &[PathBuf]) -> Vec<String> {
    roots
        .iter()
        .filter(|p| p.is_dir())
        .map(|p| canonicalize_best_effort(p).to_string_lossy().into_owned())
        .collect()
}

fn push_unique_root(out: &mut Vec<String>, candidate: String) {
    let exists = out.iter().any(|existing| {
        if cfg!(any(windows, target_os = "macos")) {
            existing.eq_ignore_ascii_case(&candidate)
        } else {
            existing == &candidate
        }
    });
    if !exists {
        out.push(candidate);
    }
}

fn format_safe_active_roots(roots: &[PathBuf], plugin_root: Option<&Path>) -> Vec<String> {
    roots
        .iter()
        .filter(|p| is_safe_initial_root(p, plugin_root))
        .map(|p| canonicalize_best_effort(p).to_string_lossy().into_owned())
        .collect()
}

fn merge_discovery_roots(
    explicit_initial_roots: Option<&[String]>,
    fallback_initial_roots: &[String],
    server_roots: &[PathBuf],
    active_roots: &[PathBuf],
    plugin_root: Option<&Path>,
) -> Vec<String> {
    let mut merged = Vec::new();
    let formatted_server = format_existing_roots(server_roots);
    if let Some(explicit) = explicit_initial_roots {
        for root in explicit {
            push_unique_root(&mut merged, root.clone());
        }
    }
    for root in &formatted_server {
        push_unique_root(&mut merged, root.clone());
    }
    if explicit_initial_roots.is_none() && formatted_server.is_empty() {
        for root in fallback_initial_roots {
            push_unique_root(&mut merged, root.clone());
        }
    }
    for root in format_safe_active_roots(active_roots, plugin_root) {
        push_unique_root(&mut merged, root);
    }
    merged
}

/// Starts the opt-in local IPC listener backed by `server` using default runtime discovery dir.
pub async fn start_ipc_server(
    server: Arc<McpServer>,
    plugin_root: Option<&Path>,
) -> std::io::Result<IpcServerHandle> {
    start_ipc_server_with_options(
        server,
        IpcServerOptions {
            runtime_dir: None,
            initial_roots: None,
            plugin_root: plugin_root.map(Path::to_path_buf),
        },
    )
    .await
}

/// Starts the local IPC listener with explicit options (used by production and integration tests).
pub async fn start_ipc_server_with_options(
    server: Arc<McpServer>,
    options: IpcServerOptions,
) -> std::io::Result<IpcServerHandle> {
    start_ipc_server_for_tools(server.code_tools(), server.subscribe_roots(), options).await
}

/// Bind the local IPC listener directly to the unified session's registry and workspace updates.
pub async fn start_ipc_server_for_tools(
    server: Arc<CodeTools>,
    roots_rx: watch::Receiver<Vec<PathBuf>>,
    options: IpcServerOptions,
) -> std::io::Result<IpcServerHandle> {
    let runtime_dir = options
        .runtime_dir
        .clone()
        .or_else(resolve_ipc_runtime_dir)
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "unable to resolve private IPC runtime directory",
            )
        })?;
    ensure_private_dir(&runtime_dir)?;

    let token = generate_session_token();
    let short_id = &token[..16];
    let pid = std::process::id();
    let discovery_path = runtime_dir.join(format!("session-{pid}.json"));
    let created_at_ms = now_unix_ms();
    let active_roots_rx = server.subscribe_active_roots();
    let explicit_initial_roots = options.initial_roots.as_deref().map(format_existing_roots);
    let fallback_initial_roots = if explicit_initial_roots.is_none() {
        std::env::current_dir()
            .ok()
            .filter(|cwd| is_safe_initial_root(cwd, options.plugin_root.as_deref()))
            .map(|cwd| {
                vec![
                    canonicalize_best_effort(&cwd)
                        .to_string_lossy()
                        .into_owned(),
                ]
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let initial_roots = {
        let server_roots = roots_rx.borrow();
        let active_roots = active_roots_rx.borrow();
        merge_discovery_roots(
            explicit_initial_roots.as_deref(),
            &fallback_initial_roots,
            &server_roots,
            &active_roots,
            options.plugin_root.as_deref(),
        )
    };

    #[cfg(windows)]
    let (endpoint, first_pipe) = {
        use tokio::net::windows::named_pipe::ServerOptions;
        let pipe_name = format!(r"\\.\pipe\agyrs-ipc-{pid}-{short_id}");
        let pipe = ServerOptions::new()
            .first_pipe_instance(true)
            .reject_remote_clients(true)
            .create(&pipe_name)?;
        (pipe_name, pipe)
    };

    #[cfg(unix)]
    let (endpoint, unix_socket_path, unix_fallback_dir, listener) = {
        use std::os::unix::fs::PermissionsExt;
        use tokio::net::UnixListener;

        let candidate = runtime_dir.join(format!("agyrs-ipc-{pid}-{short_id}.sock"));
        let (sock_path, fallback_dir) = if candidate.as_os_str().len() > 96 {
            let fallback = std::env::temp_dir().join(format!("agyrs-ipc-{pid}-{short_id}"));
            ensure_private_dir(&fallback)?;
            let sp = fallback.join("s.sock");
            (sp, Some(fallback))
        } else {
            (candidate, None)
        };
        let _ = fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path)?;
        fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600))?;
        let ep = sock_path.to_string_lossy().into_owned();
        (ep, sock_path, fallback_dir, listener)
    };

    let base_record = SessionDiscoveryRecord {
        version: IPC_PROTOCOL_VERSION,
        pid,
        endpoint: endpoint.clone(),
        token: token.clone(),
        roots: initial_roots,
        created_at_ms,
    };
    write_discovery_file_atomic(&discovery_path, &base_record)?;

    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_IPC_CONNS));
    let ctx = AcceptLoopContext {
        roots_rx,
        active_roots_rx,
        explicit_initial_roots,
        fallback_initial_roots,
        plugin_root: options.plugin_root,
        server,
        token: Arc::from(token.as_str()),
        sem: Arc::clone(&sem),
        discovery_path: discovery_path.clone(),
        record: base_record,
        shutdown_rx,
    };

    #[cfg(windows)]
    let task = tokio::spawn(run_windows_accept_loop(endpoint.clone(), first_pipe, ctx));

    #[cfg(unix)]
    let task = tokio::spawn(run_unix_accept_loop(listener, ctx));

    Ok(IpcServerHandle {
        #[cfg(test)]
        endpoint,
        #[cfg(test)]
        token,
        discovery_path,
        #[cfg(unix)]
        unix_socket_path,
        #[cfg(unix)]
        unix_fallback_dir,
        sem,
        shutdown_tx: Some(shutdown_tx),
        task: Some(task),
    })
}

fn update_discovery_roots(ctx: &mut AcceptLoopContext) {
    let server_roots = ctx.roots_rx.borrow_and_update().clone();
    let active_roots = ctx.active_roots_rx.borrow_and_update().clone();
    let merged = merge_discovery_roots(
        ctx.explicit_initial_roots.as_deref(),
        &ctx.fallback_initial_roots,
        &server_roots,
        &active_roots,
        ctx.plugin_root.as_deref(),
    );
    if ctx.record.roots != merged {
        ctx.record.roots = merged;
        let _ = write_discovery_file_atomic(&ctx.discovery_path, &ctx.record);
    }
}

fn spawn_connection_handler<S>(
    stream: S,
    server: Arc<CodeTools>,
    token: Arc<str>,
    sem: Arc<Semaphore>,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    match sem.try_acquire_owned() {
        Ok(permit) => {
            tokio::spawn(async move {
                let _permit = permit;
                handle_ipc_connection(stream, server, token).await;
            });
        }
        Err(_) => {
            tokio::spawn(async move {
                let mut stream = stream;
                let _ = write_ndjson_value(
                    &mut stream,
                    &fallback_error("IPC server concurrency limit reached"),
                )
                .await;
            });
        }
    }
}

#[cfg(windows)]
async fn run_windows_accept_loop(
    pipe_name: String,
    mut current_pipe: tokio::net::windows::named_pipe::NamedPipeServer,
    mut ctx: AcceptLoopContext,
) {
    use tokio::net::windows::named_pipe::ServerOptions;

    let mut roots_open = true;
    let mut active_roots_open = true;

    loop {
        tokio::select! {
            _ = &mut ctx.shutdown_rx => break,
            changed = ctx.roots_rx.changed(), if roots_open => {
                if changed.is_ok() {
                    update_discovery_roots(&mut ctx);
                } else {
                    roots_open = false;
                }
            }
            changed = ctx.active_roots_rx.changed(), if active_roots_open => {
                if changed.is_ok() {
                    update_discovery_roots(&mut ctx);
                } else {
                    active_roots_open = false;
                }
            }
            connect_res = current_pipe.connect() => {
                match connect_res {
                    Ok(()) => {
                        let connected = current_pipe;
                        match ServerOptions::new()
                            .reject_remote_clients(true)
                            .create(&pipe_name)
                        {
                            Ok(next_pipe) => {
                                current_pipe = next_pipe;
                                spawn_connection_handler(
                                    connected,
                                    Arc::clone(&ctx.server),
                                    Arc::clone(&ctx.token),
                                    Arc::clone(&ctx.sem),
                                );
                            }
                            Err(_) => {
                                spawn_connection_handler(
                                    connected,
                                    Arc::clone(&ctx.server),
                                    Arc::clone(&ctx.token),
                                    Arc::clone(&ctx.sem),
                                );
                                break;
                            }
                        }
                    }
                    Err(_) => {
                        match ServerOptions::new()
                            .reject_remote_clients(true)
                            .create(&pipe_name)
                        {
                            Ok(next_pipe) => current_pipe = next_pipe,
                            Err(_) => break,
                        }
                    }
                }
            }
        }
    }
}

#[cfg(unix)]
async fn run_unix_accept_loop(listener: tokio::net::UnixListener, mut ctx: AcceptLoopContext) {
    let mut roots_open = true;
    let mut active_roots_open = true;

    loop {
        tokio::select! {
            _ = &mut ctx.shutdown_rx => break,
            changed = ctx.roots_rx.changed(), if roots_open => {
                if changed.is_ok() {
                    update_discovery_roots(&mut ctx);
                } else {
                    roots_open = false;
                }
            }
            changed = ctx.active_roots_rx.changed(), if active_roots_open => {
                if changed.is_ok() {
                    update_discovery_roots(&mut ctx);
                } else {
                    active_roots_open = false;
                }
            }
            accept_res = listener.accept() => {
                match accept_res {
                    Ok((stream, _addr)) => {
                        spawn_connection_handler(
                            stream,
                            Arc::clone(&ctx.server),
                            Arc::clone(&ctx.token),
                            Arc::clone(&ctx.sem),
                        );
                    }
                    Err(_) => {
                        // Brief backoff avoids tight-spinning on transient EMFILE/ENFILE errors.
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                }
            }
        }
    }
}

fn fallback_error(msg: &str) -> Value {
    json!({
        "v": IPC_PROTOCOL_VERSION,
        "ok": false,
        "fallback": true,
        "error": msg,
    })
}

fn unavailable_tool(name: &str) -> Value {
    if name == "apply_edits" {
        protocol_error("apply_edits is disabled on this host. [effects: none]")
    } else {
        fallback_error(&format!("Tool '{name}' is disabled on host server"))
    }
}

fn protocol_error(msg: &str) -> Value {
    json!({
        "v": IPC_PROTOCOL_VERSION,
        "ok": false,
        "fallback": false,
        "error": msg,
    })
}

fn validate_version_and_token(obj: &Map<String, Value>, expected_token: &str) -> Result<(), Value> {
    let version = obj.get("v").and_then(Value::as_u64).unwrap_or(0);
    if version != u64::from(IPC_PROTOCOL_VERSION) {
        return Err(fallback_error("IPC protocol version mismatch"));
    }
    let Some(token) = obj.get("token").and_then(Value::as_str) else {
        return Err(fallback_error("IPC authentication failed: missing token"));
    };
    if !constant_time_eq(token, expected_token) {
        return Err(fallback_error("IPC authentication failed: invalid token"));
    }
    Ok(())
}

async fn read_frame_with_timeout<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
) -> Result<Option<Value>, Value> {
    let read_res = timeout(
        Duration::from_secs(IPC_SERVER_READ_TIMEOUT_SECS),
        read_bounded_ndjson_line_buf(reader, MAX_IPC_FRAME_BYTES),
    )
    .await;

    let line = match read_res {
        Ok(Ok(Some(line))) => line,
        Ok(Ok(None)) => return Ok(None),
        Ok(Err(FrameReadError::TooLarge)) => {
            return Err(protocol_error("IPC frame exceeds 4 MiB limit"));
        }
        Ok(Err(FrameReadError::InvalidUtf8)) => {
            return Err(protocol_error("IPC frame is not valid UTF-8"));
        }
        Ok(Err(FrameReadError::Io)) => return Ok(None),
        Err(_) => return Err(fallback_error("IPC request read timed out")),
    };

    serde_json::from_str::<Value>(&line)
        .map(Some)
        .map_err(|_| protocol_error("IPC frame is not valid JSON"))
}

async fn dispatch_call_frame(
    obj: &Map<String, Value>,
    server: &CodeTools,
    authenticated: bool,
    expected_token: &str,
) -> Value {
    if !authenticated && let Err(err_val) = validate_version_and_token(obj, expected_token) {
        return err_val;
    }

    let Some(tool_name) = obj.get("tool").and_then(Value::as_str) else {
        return protocol_error("IPC call missing string field 'tool'");
    };
    if !is_forwardable_tool(tool_name) {
        return fallback_error(&format!("Tool '{tool_name}' is not eligible for IPC"));
    }
    if !server.has_tool(tool_name) {
        return unavailable_tool(tool_name);
    }

    let args = match obj.get("arguments") {
        Some(Value::Object(map)) => map.clone(),
        _ => return protocol_error("IPC call requires object field 'arguments'"),
    };
    let cwd = obj
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);
    let max_bytes = obj
        .get("max_bytes")
        .and_then(Value::as_u64)
        .map(|n| (n as usize).clamp(MIN_INLINE_MAX_BYTES, MAX_IPC_CALL_MAX_BYTES));
    let timeout_secs = obj
        .get("timeout_secs")
        .and_then(Value::as_u64)
        .map(|n| n.clamp(1, MAX_IPC_CALL_TIMEOUT_SECS));

    match server
        .call(
            tool_name,
            args,
            cwd,
            ToolCallOverrides {
                inline_max_bytes: max_bytes,
                call_timeout_secs: timeout_secs,
                entered_at: Some(std::time::Instant::now()),
                #[cfg(windows)]
                cancel: None,
            },
        )
        .await
    {
        Ok(out) => {
            let mut reply = json!({
                "v": IPC_PROTOCOL_VERSION,
                "ok": true,
                "is_error": out.is_error,
                "text": out.text,
            });
            if let Some(data) = out.structured_content {
                reply["structuredContent"] = data;
            }
            reply
        }
        Err(IpcDispatchRejection::ToolNotEnabled) => unavailable_tool(tool_name),
    }
}

/// Handles a single IPC client connection.
/// Supports both:
/// 1. Two-phase handshake (`{"v":1,"op":"hello","token":...,"tool":...}` -> ack -> `{"v":1,"op":"call",...}`),
///    used by CLI clients so connect+auth+availability check fits inside the 50 ms budget without
///    risking non-idempotent replay of `apply_edits`.
/// 2. Single-frame direct call (`{"v":1,"token":...,"tool":...,"arguments":...,"cwd":...}`),
///    for simple direct protocol callers and tests.
pub(crate) async fn handle_ipc_connection<S>(stream: S, server: Arc<CodeTools>, token: Arc<str>)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (read_half, mut write_half) = tokio::io::split(stream);
    let mut reader = BufReader::new(read_half);

    let first_val = match read_frame_with_timeout(&mut reader).await {
        Ok(Some(v)) => v,
        Ok(None) => return,
        Err(err_val) => {
            let _ = write_ndjson_value(&mut write_half, &err_val).await;
            return;
        }
    };

    let Some(first_obj) = first_val.as_object() else {
        let _ =
            write_ndjson_value(&mut write_half, &protocol_error("IPC frame must be object")).await;
        return;
    };

    let op = first_obj.get("op").and_then(Value::as_str);
    if op == Some("hello") {
        if let Err(err_val) = validate_version_and_token(first_obj, &token) {
            let _ = write_ndjson_value(&mut write_half, &err_val).await;
            return;
        }
        // v1 clients retry locally after *any* unsuccessful hello. A policy denial for a
        // write must reach the call response, where those clients honor fallback=false.
        if let Some(tool_name) = first_obj.get("tool").and_then(Value::as_str)
            && tool_name != "apply_edits"
            && (!is_forwardable_tool(tool_name) || !server.has_tool(tool_name))
        {
            let _ = write_ndjson_value(&mut write_half, &unavailable_tool(tool_name)).await;
            return;
        }
        if write_ndjson_value(
            &mut write_half,
            &json!({
                "v": IPC_PROTOCOL_VERSION, "ok": true,
                "can_apply": server.has_tool("apply_edits"),
                "can_verify": server.command_execution_allowed(),
            }),
        )
        .await
        .is_err()
        {
            return;
        }

        let call_val = match read_frame_with_timeout(&mut reader).await {
            Ok(Some(v)) => v,
            Ok(None) => return,
            Err(err_val) => {
                let _ = write_ndjson_value(&mut write_half, &err_val).await;
                return;
            }
        };
        let Some(call_obj) = call_val.as_object() else {
            let _ = write_ndjson_value(&mut write_half, &protocol_error("IPC call must be object"))
                .await;
            return;
        };
        let resp = dispatch_call_frame(call_obj, &server, true, &token).await;
        let _ = write_ndjson_value(&mut write_half, &resp).await;
        return;
    }

    let resp = dispatch_call_frame(first_obj, &server, false, &token).await;
    let _ = write_ndjson_value(&mut write_half, &resp).await;
}
