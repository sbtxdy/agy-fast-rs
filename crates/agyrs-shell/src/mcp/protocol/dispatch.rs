//! MCP JSON-RPC 2.0 request/notification dispatch, protocol negotiation, and response emission.

use super::{
    DEFAULT_CACHE_TTL_MS, DEFAULT_PROTOCOL_VERSION, InFlightEntry, McpHandler,
    PROTOCOL_VERSION_2026, PeerHandle, RequestContext, RequestIdKey, RpcError,
    SUPPORTED_PROTOCOL_VERSIONS,
};
use crate::mcp::resources::SKILL_RESOURCE_URI;
use crate::shared::tools::INSTRUCTIONS;
use crate::shared::{PACKAGE_NAME, PACKAGE_VERSION};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::Mutex;
use tokio_util::sync::CancellationToken;

const META_PROTOCOL_VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
const META_SERVER_INFO_KEY: &str = "io.modelcontextprotocol/serverInfo";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProtocolEra {
    Legacy2025,
    Modern2026,
}

pub(super) fn send_response(peer: &PeerHandle, id: Value, outcome: Result<Value, RpcError>) {
    let msg = match outcome {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err(err) => json!({ "jsonrpc": "2.0", "id": id, "error": err.to_json_error() }),
    };
    let _ = peer.enqueue_value(&msg);
}

pub(super) fn handle_client_notification<H: McpHandler>(
    handler: &H,
    in_flight: &Mutex<HashMap<RequestIdKey, InFlightEntry>>,
    method: &str,
    params: Option<&Value>,
) {
    match method {
        "notifications/initialized" => {}
        "notifications/roots/list_changed" => {
            handler.on_roots_list_changed();
        }
        "notifications/cancelled" => {
            if let Some(req_id) = params.and_then(|p| p.get("requestId"))
                && let Some(key) = RequestIdKey::from_value(req_id)
            {
                let token = {
                    let map = in_flight.lock().unwrap_or_else(|e| e.into_inner());
                    map.get(&key).map(|e| e.token.clone())
                };
                if let Some(tok) = token {
                    tok.cancel();
                }
            }
        }
        _ => {}
    }
}

fn negotiate_protocol_version(requested: Option<&str>) -> &'static str {
    requested
        .and_then(|v| SUPPORTED_PROTOCOL_VERSIONS.into_iter().find(|&s| s == v))
        .unwrap_or(DEFAULT_PROTOCOL_VERSION)
}

fn check_optional_object_params(params: Option<&Value>, method: &str) -> Result<(), RpcError> {
    match params {
        None | Some(Value::Null) | Some(Value::Object(_)) => Ok(()),
        Some(_) => Err(RpcError::invalid_params(format!(
            "{method} params must be a JSON object."
        ))),
    }
}

fn resolve_request_era<H: McpHandler>(
    handler: &H,
    method: &str,
    params: Option<&Value>,
) -> Result<ProtocolEra, RpcError> {
    let meta_version = params
        .and_then(Value::as_object)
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
                Err(RpcError::unsupported_protocol_version(ver))
            }
        }
        Some(_) => Err(RpcError::invalid_params(
            "_meta['io.modelcontextprotocol/protocolVersion'] must be a string.",
        )),
        None => {
            if method == "server/discover" {
                Ok(ProtocolEra::Modern2026)
            } else if method == "initialize" {
                Ok(ProtocolEra::Legacy2025)
            } else if handler.is_modern_2026() {
                Ok(ProtocolEra::Modern2026)
            } else {
                Ok(ProtocolEra::Legacy2025)
            }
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

pub(super) async fn handle_client_request<H: McpHandler>(
    peer: &PeerHandle,
    handler: &H,
    id: Value,
    method: &str,
    params: Option<Value>,
    cancel: CancellationToken,
) {
    let era = match resolve_request_era(handler, method, params.as_ref()) {
        Ok(era) => era,
        Err(err) => {
            if !cancel.is_cancelled() {
                send_response(peer, id, Err(err));
            }
            return;
        }
    };

    let outcome: Result<Value, RpcError> = match method {
        "initialize" => handle_initialize(handler, params),
        "server/discover" => handle_server_discover(handler, params.as_ref()),
        "ping" => check_optional_object_params(params.as_ref(), "ping")
            .map(|()| decorate_result(json!({}), era, None)),
        "tools/list" => {
            if let Err(err) = check_optional_object_params(params.as_ref(), "tools/list") {
                Err(err)
            } else if era == ProtocolEra::Legacy2025
                && let Some(raw_result) = handler.list_tools_raw_json()
            {
                if !cancel.is_cancelled()
                    && let Ok(id_json) = serde_json::to_string(&id)
                {
                    let mut frame = String::with_capacity(32 + id_json.len() + raw_result.len());
                    frame.push_str("{\"jsonrpc\":\"2.0\",\"id\":");
                    frame.push_str(&id_json);
                    frame.push_str(",\"result\":");
                    frame.push_str(raw_result);
                    frame.push_str("}\n");
                    let _ = peer.enqueue_raw_frame(frame);
                }
                return;
            } else {
                Ok(decorate_result(
                    json!({ "tools": handler.list_tools() }),
                    era,
                    Some((DEFAULT_CACHE_TTL_MS, "public")),
                ))
            }
        }
        "prompts/list" => check_optional_object_params(params.as_ref(), "prompts/list").map(|()| {
            decorate_result(
                handler.list_prompts(),
                era,
                Some((DEFAULT_CACHE_TTL_MS, "public")),
            )
        }),
        "prompts/get" => match params.as_ref().and_then(Value::as_object) {
            Some(obj) => match obj.get("name").and_then(Value::as_str) {
                Some(name) if !name.is_empty() => handler
                    .get_prompt(name)
                    .map(|val| decorate_result(val, era, None)),
                _ => Err(RpcError::invalid_params(
                    "prompts/get requires a non-empty string params.name.",
                )),
            },
            None => Err(RpcError::invalid_params(
                "prompts/get requires an object params.",
            )),
        },
        "resources/list" => check_optional_object_params(params.as_ref(), "resources/list")
            .map(|()| decorate_result(handler.list_resources(), era, Some((0, "private")))),
        "resources/templates/list" => {
            check_optional_object_params(params.as_ref(), "resources/templates/list").map(|()| {
                decorate_result(
                    handler.list_resource_templates(),
                    era,
                    Some((DEFAULT_CACHE_TTL_MS, "public")),
                )
            })
        }
        "resources/read" => match params.as_ref().and_then(Value::as_object) {
            Some(obj) => match obj.get("uri").and_then(Value::as_str) {
                Some(uri) if !uri.trim().is_empty() => {
                    let cache = if uri == SKILL_RESOURCE_URI {
                        Some((DEFAULT_CACHE_TTL_MS, "public"))
                    } else {
                        Some((0, "private"))
                    };
                    handler
                        .read_resource(uri)
                        .map(|val| decorate_result(val, era, cache))
                }
                _ => Err(RpcError::invalid_params(
                    "resources/read requires a non-empty string params.uri.",
                )),
            },
            None => Err(RpcError::invalid_params(
                "resources/read requires an object params.",
            )),
        },
        "tools/call" => match parse_tool_call_params(params) {
            Ok((name, arguments, progress_token)) => {
                let ctx = RequestContext {
                    cancel: cancel.clone(),
                    progress_token,
                    peer: peer.clone(),
                    modern_2026: era == ProtocolEra::Modern2026,
                };
                Ok(decorate_result(
                    handler.call_tool(name, arguments, ctx).await,
                    era,
                    None,
                ))
            }
            Err(err) => Err(err),
        },
        other => Err(RpcError::method_not_found(other)),
    };

    if !cancel.is_cancelled() {
        send_response(peer, id, outcome);
    }
}

fn handle_server_discover<H: McpHandler>(
    handler: &H,
    params: Option<&Value>,
) -> Result<Value, RpcError> {
    check_optional_object_params(params, "server/discover")?;
    handler.on_protocol_era(true);
    handler.on_initialize(false, false);

    Ok(json!({
        "resultType": "complete",
        "supportedVersions": [PROTOCOL_VERSION_2026],
        "capabilities": {
            "tools": { "listChanged": false },
            "prompts": { "listChanged": false },
            "resources": { "subscribe": false, "listChanged": false },
        },
        "_meta": {
            META_SERVER_INFO_KEY: {
                "name": PACKAGE_NAME,
                "version": PACKAGE_VERSION,
            }
        },
        "instructions": INSTRUCTIONS,
        "ttlMs": DEFAULT_CACHE_TTL_MS,
        "cacheScope": "public",
    }))
}

fn handle_initialize<H: McpHandler>(handler: &H, params: Option<Value>) -> Result<Value, RpcError> {
    let Some(obj) = params.as_ref().and_then(Value::as_object) else {
        return Err(RpcError::invalid_params(
            "initialize requires an object params.",
        ));
    };
    let requested_version = match obj.get("protocolVersion") {
        Some(Value::String(s)) => Some(s.as_str()),
        Some(_) => {
            return Err(RpcError::invalid_params(
                "initialize params.protocolVersion must be a string.",
            ));
        }
        None => None,
    };
    let roots_cap = obj.get("capabilities").and_then(|c| c.get("roots"));
    let supports_roots = roots_cap.is_some_and(|v| !v.is_null() && *v != Value::Bool(false));
    let roots_list_changed = supports_roots
        && roots_cap
            .and_then(|v| v.get("listChanged"))
            .and_then(Value::as_bool)
            .unwrap_or(false);

    handler.on_protocol_era(false);
    handler.on_initialize(supports_roots, roots_list_changed);

    let negotiated = negotiate_protocol_version(requested_version);
    Ok(json!({
        "protocolVersion": negotiated,
        "capabilities": {
            "tools": { "listChanged": false },
            "prompts": { "listChanged": false },
            "resources": { "subscribe": false, "listChanged": false },
        },
        "serverInfo": {
            "name": PACKAGE_NAME,
            "version": PACKAGE_VERSION,
        },
        "instructions": INSTRUCTIONS,
    }))
}

fn parse_tool_call_params(
    params: Option<Value>,
) -> Result<(String, Value, Option<Value>), RpcError> {
    let Some(mut obj) = params.and_then(|v| match v {
        Value::Object(m) => Some(m),
        _ => None,
    }) else {
        return Err(RpcError::invalid_params(
            "tools/call requires an object params.",
        ));
    };

    let Some(name) = obj.remove("name").and_then(|v| match v {
        Value::String(s) if !s.is_empty() => Some(s),
        _ => None,
    }) else {
        return Err(RpcError::invalid_params(
            "tools/call requires a non-empty string params.name.",
        ));
    };

    let arguments = match obj.remove("arguments") {
        None | Some(Value::Null) => Value::Object(Map::new()),
        Some(v @ Value::Object(_)) => v,
        Some(_) => {
            return Err(RpcError::invalid_params(
                "tools/call params.arguments must be an object.",
            ));
        }
    };

    let progress_token = obj
        .get("_meta")
        .and_then(|m| m.get("progressToken"))
        .cloned();

    Ok((name, arguments, progress_token))
}
