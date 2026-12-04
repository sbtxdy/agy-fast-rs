//! Single-binary dual-shell entrypoint for `agyrs` (MCP stdio server, CLI subcommands, and `session-start` hook).

pub mod cli;
#[cfg(test)]
mod contract_tests;
pub mod edit_services;
pub mod ipc;
pub mod protocol;
pub mod resources;
pub mod tools;

use crate::cli::{
    CliOutcome, is_cli_subcommand, root_help_text, run_cli_subcommand, run_schema_cli, split_flag,
    subcommand_help_text, try_run_cli_subcommand_sync,
};
use crate::protocol::{McpServer, serve_stdio};
#[cfg(test)]
use crate::tools::register_tools_with_mode;
use crate::tools::{TOOL_SPECS, register_tools_with_services};
use std::collections::HashSet;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::{Duration, timeout};

const SESSION_START_STDIN_CAP: usize = 256 * 1024;

fn parse_tool_filter(raw: &str) -> Result<HashSet<String>, String> {
    let mut set = HashSet::new();
    for part in raw.split(',') {
        let name = part.trim();
        if name.is_empty() {
            continue;
        }
        if !TOOL_SPECS.iter().any(|spec| spec.name == name) {
            let supported: Vec<&str> = TOOL_SPECS.iter().map(|spec| spec.name).collect();
            return Err(format!(
                "Unknown tool '{name}'. Supported tools: {}",
                supported.join(", ")
            ));
        }
        set.insert(name.to_string());
    }
    if set.is_empty() {
        return Err("Empty --tools list".to_string());
    }
    Ok(set)
}

async fn read_hook_stdin(read_budget: Duration) -> String {
    let mut stdin = tokio::io::stdin();
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let _ = timeout(read_budget, async {
        loop {
            match stdin.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let rem = SESSION_START_STDIN_CAP.saturating_sub(buf.len());
                    if rem == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n.min(rem)]);
                    if buf.len() >= SESSION_START_STDIN_CAP {
                        break;
                    }
                    // Return early once a complete JSON object arrives even if host omits EOF.
                    if let Ok(s) = std::str::from_utf8(&buf) {
                        let trimmed = s.trim_start_matches('\u{feff}').trim();
                        if trimmed.starts_with('{')
                            && trimmed.ends_with('}')
                            && serde_json::from_str::<serde_json::Value>(trimmed)
                                .is_ok_and(|v| v.is_object())
                        {
                            break;
                        }
                    }
                }
            }
        }
    })
    .await;
    String::from_utf8_lossy(&buf).into_owned()
}

fn hook_failed(error: &serde_json::Value) -> bool {
    match error {
        serde_json::Value::Null => false,
        serde_json::Value::Bool(value) => *value,
        serde_json::Value::String(message) => !message.trim().is_empty(),
        serde_json::Value::Array(items) => !items.is_empty(),
        serde_json::Value::Object(fields) => !fields.is_empty(),
        serde_json::Value::Number(_) => true,
    }
}

fn hook_workspace<'a>(
    payload: &'a serde_json::Value,
    path: &'a std::path::Path,
) -> Option<&'a std::path::Path> {
    use std::path::Path;
    let accepts = |root: &Path| {
        root.is_absolute()
            && (!path.is_absolute() || agyrs_core::paths::rel_posix_under(root, path).is_some())
    };
    if let Some(cwd) = payload["cwd"]
        .as_str()
        .map(Path::new)
        .filter(|p| accepts(p))
    {
        return Some(cwd);
    }
    if let Some(roots) = payload["workspacePaths"].as_array() {
        let mut matching = roots
            .iter()
            .filter_map(|v| v.as_str().map(Path::new))
            .filter(|p| accepts(p));
        if path.is_absolute() {
            return matching.max_by_key(|p| p.components().count());
        }
        let single = matching.next()?;
        return matching.next().is_none().then_some(single);
    }
    path.parent().filter(|p| p.is_absolute())
}

pub fn detect_plugin_root_from_exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let parent = exe.parent()?;
    if parent.join("plugin.json").is_file() {
        return Some(parent.to_path_buf());
    }
    let grand = parent.parent()?;
    if grand.join("plugin.json").is_file() {
        return Some(grand.to_path_buf());
    }
    None
}

pub fn emit_cli_outcome_sync(outcome: CliOutcome) -> ! {
    if !outcome.stdout.is_empty() {
        let mut stdout = std::io::stdout().lock();
        let _ = stdout.write_all(outcome.stdout.as_bytes());
        if !outcome.stdout.ends_with('\n') {
            let _ = stdout.write_all(b"\n");
        }
        let _ = stdout.flush();
    }
    if !outcome.stderr.is_empty() {
        let mut stderr = std::io::stderr().lock();
        let _ = stderr.write_all(outcome.stderr.as_bytes());
        if !outcome.stderr.ends_with('\n') {
            let _ = stderr.write_all(b"\n");
        }
        let _ = stderr.flush();
    }
    // Exit immediately after flushing so an unclosed stdin/grandchild pipe cannot stall runtime drop.
    std::process::exit(outcome.exit_code);
}

pub fn build_cli_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build CLI tokio runtime")
}

pub fn build_mcp_runtime() -> tokio::runtime::Runtime {
    let workers = std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 8))
        .unwrap_or(4);
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .enable_all()
        .build()
        .expect("build MCP tokio runtime")
}

pub fn run_code_entry(args: Vec<String>) -> ! {
    if let Some(first) = args.first().map(String::as_str) {
        match first {
            "-h" | "--help" => {
                emit_cli_outcome_sync(CliOutcome::ok(root_help_text()));
            }
            "-V" | "--version" => {
                emit_cli_outcome_sync(CliOutcome::ok(format!(
                    "agyrs {}",
                    env!("CARGO_PKG_VERSION")
                )));
            }
            "--build-info" => {
                let git_dirty: serde_json::Value = match env!("AGYRS_BUILD_GIT_DIRTY") {
                    "true" => serde_json::Value::Bool(true),
                    "false" => serde_json::Value::Bool(false),
                    _ => serde_json::Value::Null,
                };
                let payload = serde_json::json!({
                    "name": "agyrs",
                    "version": env!("CARGO_PKG_VERSION"),
                    "git_sha": env!("AGYRS_BUILD_GIT_SHA"),
                    "git_dirty": git_dirty,
                    "profile": env!("AGYRS_BUILD_PROFILE"),
                    "target": env!("AGYRS_BUILD_TARGET"),
                });
                emit_cli_outcome_sync(CliOutcome::ok(payload.to_string()));
            }
            "schema" => {
                emit_cli_outcome_sync(run_schema_cli(&args[1..]));
            }
            "hook-post-tool" => {
                let rt = build_cli_runtime();
                rt.block_on(async {
                    let input = read_hook_stdin(Duration::from_millis(100)).await;
                    if let Ok(payload) = serde_json::from_str::<serde_json::Value>(
                        input.trim_start_matches('\u{feff}'),
                    ) && !hook_failed(&payload["error"])
                        && let Some(raw) = payload
                            .pointer("/toolCall/args/Path")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.trim().is_empty())
                    {
                        let path = std::path::Path::new(raw);
                        if let Some(cwd) = hook_workspace(&payload, path) {
                            ipc::client::notify_external_write(cwd, path).await;
                        }
                    }
                });
                emit_cli_outcome_sync(CliOutcome::ok("{}"));
            }
            "session-start" => {
                if args.get(1).is_some_and(|a| a == "-h" || a == "--help") {
                    emit_cli_outcome_sync(CliOutcome::ok(
                        subcommand_help_text("session-start").unwrap_or(""),
                    ));
                }
                let rt = build_cli_runtime();
                rt.block_on(async {
                    let raw_stdin = read_hook_stdin(Duration::from_millis(1500)).await;
                    let out = agyrs_snapshot::run_session_start_from_stdin(&raw_stdin).await;
                    let mut stdout = tokio::io::stdout();
                    let _ = stdout.write_all(out.as_bytes()).await;
                    let _ = stdout.write_all(b"\n").await;
                    let _ = stdout.flush().await;
                });
                // Exit immediately after flushing stdout so an unclosed host stdin pipe cannot stall
                // Tokio's Runtime::drop waiting on its internal blocking stdin reader thread.
                std::process::exit(0);
            }
            sub if is_cli_subcommand(sub) => {
                if let Some(outcome) = try_run_cli_subcommand_sync(sub, &args[1..]) {
                    emit_cli_outcome_sync(outcome);
                }
                let rt = build_cli_runtime();
                let outcome = rt.block_on(run_cli_subcommand(sub, &args[1..], None));
                emit_cli_outcome_sync(outcome);
            }
            "mcp" => {}
            other if !other.starts_with('-') => {
                emit_cli_outcome_sync(CliOutcome::usage_err(format!(
                    "Error: unknown subcommand '{other}'. Run `agyrs --help` for usage."
                )));
            }
            _ => {}
        }
    }

    let mcp_args: &[String] = if args.first().map(String::as_str) == Some("mcp") {
        &args[1..]
    } else {
        &args[..]
    };

    let mut tool_filter: Option<HashSet<String>> = None;
    let mut read_only = false;
    let mut read_only_dirs: Vec<PathBuf> = Vec::new();
    let mut workspace_dir: Option<PathBuf> = std::env::var_os("AGYRS_WORKSPACE")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let mut enable_ipc = crate::ipc::env_flag_enabled(crate::ipc::ENV_SESSION_IPC);
    let mut i = 0;
    while i < mcp_args.len() {
        let (flag, inline_val) = split_flag(&mcp_args[i]);
        match flag {
            "-h" | "--help" => {
                emit_cli_outcome_sync(CliOutcome::ok(subcommand_help_text("mcp").unwrap_or("")));
            }
            "--ipc" => {
                if inline_val.is_some() {
                    emit_cli_outcome_sync(CliOutcome::usage_err(
                        "Error: --ipc does not take a value. Run `agyrs mcp --help`.",
                    ));
                }
                enable_ipc = true;
            }
            "--read-only" => {
                if inline_val.is_some() {
                    emit_cli_outcome_sync(CliOutcome::usage_err(
                        "Error: --read-only does not take a value. Run `agyrs mcp --help`.",
                    ));
                }
                read_only = true;
            }
            "--read-only-dir" | "--workspace" | "--tools" => {
                let val = match inline_val {
                    Some(v) => v,
                    None => {
                        i += 1;
                        match mcp_args.get(i) {
                            Some(v) => v.as_str(),
                            None => {
                                let expect = if flag == "--tools" {
                                    "a comma-separated list"
                                } else {
                                    "a directory path"
                                };
                                emit_cli_outcome_sync(CliOutcome::usage_err(format!(
                                    "Error: {flag} requires {expect}"
                                )));
                            }
                        }
                    }
                };
                if flag == "--tools" {
                    match parse_tool_filter(val) {
                        Ok(set) => tool_filter = Some(set),
                        Err(e) => {
                            emit_cli_outcome_sync(CliOutcome::usage_err(format!("Error: {e}")));
                        }
                    }
                } else {
                    let trimmed = val.trim();
                    if trimmed.is_empty() {
                        emit_cli_outcome_sync(CliOutcome::usage_err(format!(
                            "Error: {flag} requires a non-empty directory path"
                        )));
                    }
                    if flag == "--read-only-dir" {
                        read_only_dirs.push(PathBuf::from(trimmed));
                    } else {
                        workspace_dir = Some(PathBuf::from(trimmed));
                    }
                }
            }
            other => {
                emit_cli_outcome_sync(CliOutcome::usage_err(format!(
                    "Error: unknown option '{other}'. Run `agyrs --help` for usage."
                )));
            }
        }
        i += 1;
    }

    let has_any_enabled_tool = TOOL_SPECS.iter().any(|spec| {
        (!read_only || spec.read_only) && tool_filter.as_ref().is_none_or(|s| s.contains(spec.name))
    });
    if !has_any_enabled_tool {
        emit_cli_outcome_sync(CliOutcome::usage_err(
            "Error: --read-only left no enabled tools after filtering --tools.",
        ));
    }

    let startup_cwd = agyrs_core::paths::canonicalize_best_effort(
        &std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
    );
    let workspace_dir = workspace_dir.map(|ws| {
        let resolved = agyrs_core::paths::resolve_path(&ws.to_string_lossy(), &startup_cwd);
        let canonical = agyrs_core::paths::canonicalize_best_effort(&resolved);
        if !canonical.is_dir() {
            emit_cli_outcome_sync(CliOutcome::usage_err(format!(
                "Error: --workspace path is not an existing directory: {}",
                ws.display()
            )));
        }
        canonical
    });
    let ro_anchor = workspace_dir.as_deref().unwrap_or(&startup_cwd);
    if !read_only_dirs.is_empty() {
        let normalized_ro: Vec<PathBuf> = read_only_dirs
            .into_iter()
            .map(|dir| {
                let resolved = agyrs_core::paths::resolve_path(&dir.to_string_lossy(), ro_anchor);
                let canonical = agyrs_core::paths::canonicalize_best_effort(&resolved);
                if !canonical.is_dir() {
                    emit_cli_outcome_sync(CliOutcome::usage_err(format!(
                        "Error: --read-only-dir path is not an existing directory: {}",
                        resolved.display()
                    )));
                }
                canonical
            })
            .collect();
        agyrs_edits::set_process_read_only_dirs(normalized_ro);
    }

    let rt = build_mcp_runtime();
    rt.block_on(async {
        let plugin_root = detect_plugin_root_from_exe();
        let services = edit_services::EditServices::default();
        let registered = register_tools_with_services(
            tool_filter.as_ref(),
            read_only,
            plugin_root.clone(),
            services,
        );
        let server = Arc::new(
            McpServer::new(registered)
                .with_workspace_root_sync(true)
                .with_plugin_root(plugin_root.clone())
                .with_default_root(workspace_dir),
        );
        let ipc_handle = if enable_ipc {
            match crate::ipc::start_ipc_server(Arc::clone(&server), plugin_root.as_deref()).await {
                Ok(handle) => Some(handle),
                Err(err) => {
                    eprintln!("Warning: failed to start agyrs session IPC listener: {err}");
                    None
                }
            }
        } else {
            None
        };
        serve_stdio(server, tokio::io::stdin(), tokio::io::stdout()).await;
        if let Some(handle) = ipc_handle {
            handle.shutdown().await;
        }
        agyrs_edits::close_checkpoint_session();
    });
    // All in-flight requests and stdout frames are already flushed; exit immediately so an
    // orphaned grandchild process from a prior `verify` call cannot stall Tokio Runtime::drop.
    std::process::exit(0);
}

#[cfg(test)]
mod contract_snapshot_tests {
    use super::*;
    use serde_json::{Value, json};
    use std::io::Cursor;

    async fn run_wire_exchange(input: &[u8]) -> Vec<u8> {
        let server = Arc::new(McpServer::new(register_tools_with_mode(None, false, None)));
        let reader = Cursor::new(input.to_vec());
        let (tx, mut rx) = tokio::io::duplex(64 * 1024);
        let serve_task = tokio::spawn(async move {
            serve_stdio(server, reader, tx).await;
        });
        let mut out = Vec::new();
        rx.read_to_end(&mut out).await.expect("read duplex");
        serve_task.await.expect("serve_stdio finished");
        out
    }

    #[tokio::test]
    async fn public_contract_snapshot_initialize_and_tools_list() {
        let wire = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
            "\n",
        );
        let out = run_wire_exchange(wire.as_bytes()).await;
        let text = String::from_utf8(out).expect("utf8 output");
        let lines: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).expect("valid json line"))
            .collect();
        assert_eq!(lines.len(), 2, "notification must not emit response");

        let init = &lines[0]["result"];
        assert_eq!(init["serverInfo"]["name"], "agyrs");
        assert_eq!(init["protocolVersion"], "2025-03-26");
        assert_eq!(
            init["capabilities"]["resources"],
            json!({ "subscribe": false, "listChanged": false })
        );

        let tools = lines[1]["result"]["tools"].as_array().expect("tools array");
        let names: Vec<&str> = tools
            .iter()
            .map(|t| t["name"].as_str().expect("tool name"))
            .collect();
        assert_eq!(
            names,
            vec![
                "batch_search",
                "apply_edits",
                "quick_outline",
                "diff_impact",
                "dep_graph",
                "read_slices",
                "checkpoint"
            ]
        );

        assert_eq!(tools[0]["inputSchema"]["required"], json!(["queries"]));
        assert_eq!(tools[1]["inputSchema"]["required"], json!(["edits"]));
        assert_eq!(tools[2]["inputSchema"]["required"], json!(["paths"]));
        assert!(tools[3]["inputSchema"].get("required").is_none());
        assert_eq!(tools[4]["inputSchema"]["required"], json!(["paths"]));
    }

    #[tokio::test]
    async fn supports_content_length_batch_and_malformed_frame_recovery() {
        let batch = r#"[{"jsonrpc":"2.0","id":10,"method":"ping"},{"jsonrpc":"2.0","method":"notifications/initialized"},{"jsonrpc":"2.0","id":11,"method":"resources/list"}]"#;
        let framed = format!("Content-Length: {}\r\n\r\n{}", batch.len(), batch);
        let out = run_wire_exchange(framed.as_bytes()).await;
        let text = String::from_utf8(out).expect("utf8");
        assert!(text.starts_with("Content-Length: "));
        let (_, body) = text.split_once("\r\n\r\n").expect("header sep");
        let parsed: Value = serde_json::from_str(body).expect("batch array");
        assert_eq!(parsed.as_array().expect("arr").len(), 2);

        // Malformed NDJSON line followed by a valid ping must recover cleanly.
        let mixed = "{not valid json\n{\"jsonrpc\":\"2.0\",\"id\":99,\"method\":\"ping\"}\n";
        let out2 = run_wire_exchange(mixed.as_bytes()).await;
        let text2 = String::from_utf8(out2).expect("utf8");
        let msgs: Vec<Value> = text2
            .lines()
            .map(|l| serde_json::from_str(l).expect("json"))
            .collect();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0]["error"]["code"], -32700);
        assert_eq!(msgs[1]["id"], 99);
    }

    #[tokio::test]
    async fn public_contract_snapshot_resources_wire_protocol() {
        let wire = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"resources/list"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":3,"method":"resources/templates/list"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":4,"method":"resources/read","params":{"uri":"skill://agyrs-cli/SKILL.md"}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":5,"method":"resources/read","params":{"uri":"file:///etc/passwd"}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":6,"method":"resources/read","params":{"uri":""}}"#,
            "\n",
        );
        let out = run_wire_exchange(wire.as_bytes()).await;
        let text = String::from_utf8(out).expect("utf8 output");
        let lines: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).expect("valid json line"))
            .collect();
        assert_eq!(lines.len(), 6);

        let by_id = |id: i64| -> &Value {
            lines
                .iter()
                .find(|v| v["id"] == json!(id))
                .unwrap_or_else(|| panic!("missing response for id {id}"))
        };

        assert_eq!(
            by_id(1)["result"]["capabilities"]["resources"],
            json!({ "subscribe": false, "listChanged": false })
        );
        let listed = by_id(2)["result"]["resources"]
            .as_array()
            .expect("resources array");
        assert_eq!(listed.len(), 4);
        assert_eq!(by_id(3)["result"]["resourceTemplates"], json!([]));
        assert_eq!(
            by_id(4)["result"]["contents"][0]["uri"],
            "skill://agyrs-cli/SKILL.md"
        );
        assert!(
            by_id(4)["result"]["contents"][0]["text"]
                .as_str()
                .is_some_and(|s| s.contains("agyrs"))
        );
        assert_eq!(by_id(5)["error"]["code"], -32002);
        assert_eq!(by_id(6)["error"]["code"], -32602);
    }
}
