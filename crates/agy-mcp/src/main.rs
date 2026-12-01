//! Single-binary dual-shell entrypoint for `agy-fast` (MCP stdio server, CLI subcommands, and `session-start` hook).

mod cli;
#[cfg(test)]
mod contract_tests;
mod framing;
mod protocol;
mod tools;

use crate::cli::{
    CliOutcome, is_cli_subcommand, root_help_text, run_cli_subcommand, split_flag,
    subcommand_help_text,
};
use crate::framing::serve_stdio;
use crate::protocol::McpServer;
use crate::tools::{TOOL_SPECS, register_default_tools};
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

async fn read_session_start_stdin() -> String {
    let mut stdin = tokio::io::stdin();
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let _ = timeout(Duration::from_millis(1500), async {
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

fn detect_plugin_root_from_exe() -> Option<PathBuf> {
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

fn emit_cli_outcome_sync(outcome: CliOutcome) -> ! {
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

fn build_cli_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build CLI tokio runtime")
}

fn build_mcp_runtime() -> tokio::runtime::Runtime {
    let workers = std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 8))
        .unwrap_or(4);
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .enable_all()
        .build()
        .expect("build MCP tokio runtime")
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();

    if let Some(first) = args.first().map(String::as_str) {
        match first {
            "-h" | "--help" => {
                emit_cli_outcome_sync(CliOutcome::ok(root_help_text()));
            }
            "-V" | "--version" => {
                emit_cli_outcome_sync(CliOutcome::ok(format!(
                    "agy-fast {}",
                    env!("CARGO_PKG_VERSION")
                )));
            }
            "session-start" => {
                if args.get(1).is_some_and(|a| a == "-h" || a == "--help") {
                    emit_cli_outcome_sync(CliOutcome::ok(
                        subcommand_help_text("session-start").unwrap_or(""),
                    ));
                }
                let rt = build_cli_runtime();
                rt.block_on(async {
                    let raw_stdin = read_session_start_stdin().await;
                    let out = agy_snapshot::run_session_start_from_stdin(&raw_stdin).await;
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
                let rt = build_cli_runtime();
                let outcome = rt.block_on(run_cli_subcommand(sub, &args[1..], None));
                emit_cli_outcome_sync(outcome);
            }
            "mcp" => {}
            other if !other.starts_with('-') => {
                emit_cli_outcome_sync(CliOutcome::usage_err(format!(
                    "Error: unknown subcommand '{other}'. Run `agy-fast --help` for usage."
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
    let mut i = 0;
    while i < mcp_args.len() {
        let (flag, inline_val) = split_flag(&mcp_args[i]);
        match flag {
            "-h" | "--help" => {
                emit_cli_outcome_sync(CliOutcome::ok(subcommand_help_text("mcp").unwrap_or("")));
            }
            "--tools" => {
                let val = match inline_val {
                    Some(v) => v,
                    None => {
                        i += 1;
                        match mcp_args.get(i) {
                            Some(v) => v.as_str(),
                            None => {
                                emit_cli_outcome_sync(CliOutcome::usage_err(
                                    "Error: --tools requires a comma-separated list",
                                ));
                            }
                        }
                    }
                };
                match parse_tool_filter(val) {
                    Ok(set) => tool_filter = Some(set),
                    Err(e) => {
                        emit_cli_outcome_sync(CliOutcome::usage_err(format!("Error: {e}")));
                    }
                }
            }
            other => {
                emit_cli_outcome_sync(CliOutcome::usage_err(format!(
                    "Error: unknown option '{other}'. Run `agy-fast --help` for usage."
                )));
            }
        }
        i += 1;
    }

    let rt = build_mcp_runtime();
    rt.block_on(async {
        let registered =
            register_default_tools(tool_filter.as_ref(), detect_plugin_root_from_exe());
        let server = Arc::new(McpServer::new(registered));
        serve_stdio(server, tokio::io::stdin(), tokio::io::stdout()).await;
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
        let server = Arc::new(McpServer::new(register_default_tools(None, None)));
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
        assert_eq!(init["serverInfo"]["name"], "agy-fast");
        assert_eq!(init["protocolVersion"], "2025-03-26");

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
                "dep_graph"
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
}
