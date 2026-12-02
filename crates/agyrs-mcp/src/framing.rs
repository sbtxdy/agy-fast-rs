//! Dual-mode (NDJSON + `Content-Length`) async stdio framing transport.

use crate::protocol::{McpServer, OutboundFrame, json_rpc_error};
use serde_json::Value;
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

#[derive(Debug)]
enum ParsedFrame {
    Payload {
        bytes: Vec<u8>,
        use_content_length: bool,
    },
    Incomplete,
}

pub fn format_outbound_frame(frame: &OutboundFrame) -> Vec<u8> {
    let serialized = serde_json::to_string(&frame.payload).unwrap_or_else(|_| "{}".to_string());
    if frame.use_content_length {
        format!("Content-Length: {}\r\n\r\n{}", serialized.len(), serialized).into_bytes()
    } else {
        let mut out = serialized.into_bytes();
        out.push(b'\n');
        out
    }
}

fn find_header_end(buf: &[u8]) -> Option<(usize, usize)> {
    for i in 0..buf.len() {
        if i + 3 < buf.len() && &buf[i..i + 4] == b"\r\n\r\n" {
            return Some((i, 4));
        }
        if i + 1 < buf.len() && &buf[i..i + 2] == b"\n\n" {
            return Some((i, 2));
        }
    }
    None
}

fn parse_content_length(header_bytes: &[u8]) -> Result<Option<usize>, &'static str> {
    let header_str = std::str::from_utf8(header_bytes).map_err(|_| "invalid header utf8")?;
    for line in header_str.split('\n') {
        let trimmed = line.trim();
        if let Some((k, v)) = trimmed.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
        {
            let len = v
                .trim()
                .parse::<usize>()
                .map_err(|_| "invalid content-length")?;
            return Ok(Some(len));
        }
    }
    Ok(None)
}

fn looks_like_header_prefix(buf: &[u8]) -> bool {
    let prefix = b"content-length:";
    let compare_len = buf.len().min(prefix.len());
    buf[..compare_len].eq_ignore_ascii_case(&prefix[..compare_len])
        || (buf.len() >= 13 && buf[..13].eq_ignore_ascii_case(b"content-type:"))
}

fn try_extract_frame(buf: &mut Vec<u8>) -> ParsedFrame {
    loop {
        // Strip leading empty lines between frames.
        let leading_newlines = buf
            .iter()
            .take_while(|&&b| b == b'\r' || b == b'\n')
            .count();
        if leading_newlines > 0 {
            buf.drain(..leading_newlines);
        }
        if buf.is_empty() {
            return ParsedFrame::Incomplete;
        }

        if looks_like_header_prefix(buf) {
            let Some((hdr_end, sep_len)) = find_header_end(buf) else {
                return ParsedFrame::Incomplete;
            };
            let content_len = match parse_content_length(&buf[..hdr_end]) {
                Ok(Some(n)) => n,
                _ => {
                    buf.drain(..hdr_end + sep_len);
                    return ParsedFrame::Payload {
                        bytes: b"{invalid}".to_vec(),
                        use_content_length: true,
                    };
                }
            };
            let Some(total) = hdr_end
                .checked_add(sep_len)
                .and_then(|n| n.checked_add(content_len))
            else {
                buf.drain(..hdr_end + sep_len);
                return ParsedFrame::Payload {
                    bytes: b"{invalid}".to_vec(),
                    use_content_length: true,
                };
            };
            if buf.len() < total {
                return ParsedFrame::Incomplete;
            }
            let body = buf[hdr_end + sep_len..total].to_vec();
            buf.drain(..total);
            return ParsedFrame::Payload {
                bytes: body,
                use_content_length: true,
            };
        }

        // NDJSON line-delimited mode.
        if let Some(nl_pos) = buf.iter().position(|&b| b == b'\n') {
            let mut line = buf[..nl_pos].to_vec();
            buf.drain(..=nl_pos);
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            return ParsedFrame::Payload {
                bytes: line,
                use_content_length: false,
            };
        }

        return ParsedFrame::Incomplete;
    }
}

async fn dispatch_parsed_value(
    server: Arc<McpServer>,
    parsed: Value,
    use_content_length: bool,
    tx: mpsc::UnboundedSender<OutboundFrame>,
) {
    match parsed {
        Value::Array(items) => {
            if items.is_empty() {
                let _ = tx.send(OutboundFrame {
                    payload: json_rpc_error(Value::Null, -32600, "Invalid Request"),
                    use_content_length,
                });
                return;
            }
            let mut responses = Vec::new();
            for item in items {
                if let Some(resp) = server.handle_message(item, use_content_length).await {
                    responses.push(resp);
                }
            }
            if !responses.is_empty() {
                let _ = tx.send(OutboundFrame {
                    payload: Value::Array(responses),
                    use_content_length,
                });
            }
        }
        single => {
            if let Some(resp) = server.handle_message(single, use_content_length).await {
                let _ = tx.send(OutboundFrame {
                    payload: resp,
                    use_content_length,
                });
            }
        }
    }
}

fn is_ordered_control_message(parsed: &Value) -> bool {
    let Some(obj) = parsed.as_object() else {
        return false;
    };
    match obj.get("method").and_then(Value::as_str) {
        Some(
            "initialize"
            | "server/discover"
            | "notifications/initialized"
            | "notifications/roots/list_changed",
        ) => true,
        None => obj.get("id").is_some_and(Value::is_string),
        _ => false,
    }
}

async fn handle_inbound_frame(
    in_flight: &mut JoinSet<()>,
    server: &Arc<McpServer>,
    bytes: Vec<u8>,
    use_content_length: bool,
    tx: &mpsc::UnboundedSender<OutboundFrame>,
) {
    let parsed: Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(_) => {
            let _ = tx.send(OutboundFrame {
                payload: json_rpc_error(Value::Null, -32700, "Parse error"),
                use_content_length,
            });
            return;
        }
    };

    // Execute state-mutating control messages inline so pipelined initialize /
    // roots notifications take effect before subsequent tools/call tasks start.
    if is_ordered_control_message(&parsed) {
        if let Some(resp) = server.handle_message(parsed, use_content_length).await {
            let _ = tx.send(OutboundFrame {
                payload: resp,
                use_content_length,
            });
        }
        return;
    }

    let srv = Arc::clone(server);
    let out_tx = tx.clone();
    in_flight.spawn(async move {
        let fallback_id = match parsed.as_object().and_then(|o| o.get("id")) {
            Some(v @ (Value::String(_) | Value::Number(_))) => v.clone(),
            _ => Value::Null,
        };
        let worker_tx = out_tx.clone();
        let join_res = tokio::spawn(async move {
            dispatch_parsed_value(srv, parsed, use_content_length, worker_tx).await;
        })
        .await;
        if let Err(err) = join_res
            && err.is_panic()
        {
            let _ = out_tx.send(OutboundFrame {
                payload: json_rpc_error(
                    fallback_id,
                    -32603,
                    "Internal error: tool execution panicked",
                ),
                use_content_length,
            });
        }
    });
}

pub async fn serve_stdio<R, W>(server: Arc<McpServer>, mut input: R, mut output: W)
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (tx, mut rx) = mpsc::unbounded_channel::<OutboundFrame>();
    server.attach_outbound(tx.clone()).await;

    let writer_handle = tokio::spawn(async move {
        while let Some(frame) = rx.recv().await {
            let wire = format_outbound_frame(&frame);
            if output.write_all(&wire).await.is_err() {
                break;
            }
            if output.flush().await.is_err() {
                break;
            }
        }
    });

    let mut buf = Vec::with_capacity(8192);
    let mut read_chunk = [0u8; 8192];
    let mut in_flight = JoinSet::new();

    loop {
        match input.read(&mut read_chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                buf.extend_from_slice(&read_chunk[..n]);
                loop {
                    match try_extract_frame(&mut buf) {
                        ParsedFrame::Incomplete => break,
                        ParsedFrame::Payload {
                            bytes,
                            use_content_length,
                        } => {
                            handle_inbound_frame(
                                &mut in_flight,
                                &server,
                                bytes,
                                use_content_length,
                                &tx,
                            )
                            .await;
                        }
                    }
                }
            }
        }
        // Reap finished tasks periodically to keep memory bounded during soak tests.
        while in_flight.try_join_next().is_some() {}
    }

    // Handle a trailing NDJSON line without final newline at EOF.
    let trailing: Vec<u8> = buf
        .into_iter()
        .skip_while(|b| b.is_ascii_whitespace())
        .collect();
    if !trailing.is_empty() && !looks_like_header_prefix(&trailing) {
        handle_inbound_frame(&mut in_flight, &server, trailing, false, &tx).await;
    }

    server.mark_stdin_ended().await;
    while in_flight.join_next().await.is_some() {}
    drop(tx);
    let _ = writer_handle.await;
}

#[cfg(test)]
mod framing_tests {
    use super::*;

    #[tokio::test]
    async fn isolates_tool_panic_and_keeps_serving_subsequent_requests() {
        use crate::protocol::RegisteredTool;
        use serde_json::json;

        let panicking_tool = RegisteredTool {
            name: "boom".to_string(),
            definition: json!({ "name": "boom", "inputSchema": { "type": "object" } }),
            handler: Arc::new(|_args, _root, _overrides| {
                Box::pin(async {
                    panic!("simulated tool panic");
                })
            }),
        };
        let server = Arc::new(McpServer::new(vec![panicking_tool]));

        let input_stream = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"boom","arguments":{}}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#,
            "\n"
        );
        let (mut out_reader, out_writer) = tokio::io::duplex(4096);
        serve_stdio(server, input_stream.as_bytes(), out_writer).await;

        let mut output = Vec::new();
        out_reader
            .read_to_end(&mut output)
            .await
            .expect("read output");
        let out_str = String::from_utf8(output).expect("valid utf8");
        let frames: Vec<Value> = out_str
            .lines()
            .map(|l| serde_json::from_str(l).expect("valid json frame"))
            .collect();
        assert_eq!(frames.len(), 2);

        let err_frame = frames
            .iter()
            .find(|f| f.get("id") == Some(&json!(1)))
            .expect("panic request must still receive an error frame");
        assert_eq!(err_frame["error"]["code"], json!(-32603));

        let ping_frame = frames
            .iter()
            .find(|f| f.get("id") == Some(&json!(2)))
            .expect("subsequent ping must succeed after isolated panic");
        assert_eq!(ping_frame["result"], json!({}));
    }

    #[tokio::test]
    async fn pipelined_initialize_completes_before_following_tool_call() {
        use crate::protocol::RegisteredTool;
        use agyrs_core::ToolOutput;
        use serde_json::json;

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
        let server = Arc::new(McpServer::new(vec![echo_tool]));
        let (mut in_writer, in_reader) = tokio::io::duplex(8192);
        let (mut out_reader, out_writer) = tokio::io::duplex(8192);

        let srv = Arc::clone(&server);
        let serve_task = tokio::spawn(async move {
            serve_stdio(srv, in_reader, out_writer).await;
        });

        // Pipeline initialize + notifications/initialized + tools/call in a single write.
        let pipelined = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{"roots":{}}}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"echo_root","arguments":{}}}"#,
            "\n"
        );
        in_writer
            .write_all(pipelined.as_bytes())
            .await
            .expect("write");

        // Server MUST emit initialize response AND roots/list request (not race past initialize).
        let mut collected = String::new();
        let mut buf = [0u8; 2048];
        let mut saw_roots_req = false;
        for _ in 0..10 {
            let n =
                tokio::time::timeout(std::time::Duration::from_secs(2), out_reader.read(&mut buf))
                    .await
                    .expect("timeout")
                    .expect("read");
            if n == 0 {
                break;
            }
            collected.push_str(&String::from_utf8_lossy(&buf[..n]));
            for line in collected.lines() {
                if let Ok(v) = serde_json::from_str::<Value>(line)
                    && v.get("method").and_then(Value::as_str) == Some("roots/list")
                {
                    let req_id = v["id"].as_str().expect("roots req id");
                    let dir = std::env::temp_dir();
                    let uri = format!(
                        "file:///{}",
                        dir.to_string_lossy()
                            .replace('\\', "/")
                            .trim_start_matches('/')
                    );
                    let resp = format!(
                        "{}\n",
                        json!({"jsonrpc": "2.0", "id": req_id, "result": {"roots": [{"uri": uri}]}})
                    );
                    in_writer
                        .write_all(resp.as_bytes())
                        .await
                        .expect("write roots resp");
                    saw_roots_req = true;
                    break;
                }
            }
            if saw_roots_req {
                break;
            }
        }
        assert!(
            saw_roots_req,
            "expected roots/list request, got: {collected}"
        );
        drop(in_writer);
        let mut rest = Vec::new();
        out_reader.read_to_end(&mut rest).await.expect("read rest");
        collected.push_str(&String::from_utf8_lossy(&rest));
        serve_task.await.expect("serve_stdio");

        let tool_resp = collected
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .find(|v| v.get("id") == Some(&json!(2)))
            .expect("tool response");
        let text = tool_resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("");
        assert_ne!(
            text, "none",
            "pipelined tools/call should have observed roots from initialize"
        );
    }

    #[tokio::test]
    async fn ndjson_skips_whitespace_only_lines_without_stalling_buffered_frames() {
        use serde_json::json;

        let mut buf = b"\n\r\n   \n{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n".to_vec();
        match try_extract_frame(&mut buf) {
            ParsedFrame::Payload {
                bytes,
                use_content_length,
            } => {
                assert!(!use_content_length);
                let parsed: Value = serde_json::from_slice(&bytes).expect("valid ping json");
                assert_eq!(parsed["id"], json!(1));
                assert_eq!(parsed["method"], json!("ping"));
            }
            ParsedFrame::Incomplete => {
                panic!("whitespace-only leading line must not stall buffered NDJSON frame");
            }
        }
        assert!(buf.is_empty(), "remaining buffer should be empty: {buf:?}");

        // Multiple blank/whitespace lines with trailing unterminated spaces must cleanly yield Incomplete.
        let mut blank_only = b"\n   \r\n\t \n  ".to_vec();
        assert!(matches!(
            try_extract_frame(&mut blank_only),
            ParsedFrame::Incomplete
        ));
        assert_eq!(blank_only, b"  ");

        // End-to-end stdio stream with whitespace-only lines before and between frames serves all frames.
        let server = Arc::new(McpServer::new(Vec::new()));
        let input = concat!(
            "\n\r\n   \n",
            r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#,
            "\n   \t \r\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#,
            "\n"
        );
        let (mut out_reader, out_writer) = tokio::io::duplex(4096);
        serve_stdio(server, input.as_bytes(), out_writer).await;
        let mut out = Vec::new();
        out_reader.read_to_end(&mut out).await.expect("read output");
        let frames: Vec<Value> = String::from_utf8(out)
            .expect("utf8")
            .lines()
            .map(|l| serde_json::from_str(l).expect("json"))
            .collect();
        assert_eq!(
            frames.len(),
            2,
            "expected 2 ping responses, got: {frames:?}"
        );
        assert!(frames.iter().any(|f| f["id"] == json!(1)));
        assert!(frames.iter().any(|f| f["id"] == json!(2)));
    }
}
