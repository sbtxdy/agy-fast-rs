use super::*;
use crate::shared::tools::{TOOL_NAMES, ToolFilter};
use serde_json::{Map, Value, json};

fn assert_closed_inline_objects(val: &Value, path: &str) {
    if let Some(obj) = val.as_object() {
        for forbidden in ["$ref", "$defs", "anyOf", "oneOf", "patternProperties"] {
            assert!(
                !obj.contains_key(forbidden),
                "forbidden schema keyword {forbidden} at {path}"
            );
        }
        if obj.get("type").and_then(Value::as_str) == Some("object") {
            assert_eq!(
                obj.get("additionalProperties"),
                Some(&Value::Bool(false)),
                "object schema must set additionalProperties: false at {path}"
            );
        }
        for (k, v) in obj {
            assert_closed_inline_objects(v, &format!("{path}.{k}"));
        }
    } else if let Some(arr) = val.as_array() {
        for (i, item) in arr.iter().enumerate() {
            assert_closed_inline_objects(item, &format!("{path}[{i}]"));
        }
    }
}

#[test]
fn tool_definitions_cover_exactly_11_closed_inline_tools_with_three_eager() {
    let defs = tool_definitions();
    assert_eq!(defs.len(), 11);

    let names: Vec<&str> = defs.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, TOOL_NAMES);

    let mut eager: Vec<&str> = defs
        .iter()
        .filter(|t| t["_meta"]["anthropic/alwaysLoad"] == Value::Bool(true))
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    eager.sort_unstable();
    assert_eq!(eager, vec!["exec", "exec_batch", "log_read"]);

    for tool in &defs {
        let name = tool["name"].as_str().unwrap();
        assert!(
            tool.get("outputSchema").is_none(),
            "{name} must omit outputSchema"
        );
        assert_closed_inline_objects(&tool["inputSchema"], name);
    }
}

#[test]
fn exec_batch_item_options_compresses_descriptions_while_preserving_schema_shape() {
    let defs = tool_definitions();
    let batch = defs.iter().find(|t| t["name"] == "exec_batch").unwrap();
    let top_opts = &batch["inputSchema"]["properties"]["options"];
    let item_opts =
        &batch["inputSchema"]["properties"]["commands"]["items"]["properties"]["options"];

    let top_props = top_opts["properties"].as_object().unwrap();
    let item_props = item_opts["properties"].as_object().unwrap();
    assert_eq!(
        top_props.keys().collect::<Vec<_>>(),
        item_props.keys().collect::<Vec<_>>()
    );
    let top_len = serde_json::to_string(top_opts).unwrap().len();
    let item_len = serde_json::to_string(item_opts).unwrap().len();
    assert!(
        item_len < top_len,
        "item options schema ({item_len}B) should be smaller than top-level ({top_len}B)"
    );
}

#[test]
fn parsers_reject_cross_operation_and_invalid_fields() {
    assert!(parse_exec_args(json!({ "command": "true", "run_in_background": true })).is_err());
    assert!(parse_exec_args(json!({ "command": "true", "ready": { "text": "OK" } })).is_err());
    assert!(parse_job_start_args(json!({ "command": "true", "foreground_wait_ms": 0 })).is_err());
    assert!(
        parse_job_start_args(json!({ "command": "true", "options": { "tail_lines": 1 } })).is_err()
    );
    assert!(parse_log_read_args(json!({ "job_id": "a", "log_id": "b" })).is_err());
    assert!(parse_log_read_args(json!({ "job_id": "a", "wait_ms": 10 })).is_err());
    assert!(
        parse_log_read_args(json!({ "job_id": "a", "options": { "output_encoding": "auto" } }))
            .is_err()
    );
    assert!(
        parse_job_wait_args(json!({ "job_id": "a", "search_resume": { "offset_bytes": 0 } }))
            .is_err()
    );
    assert!(
        parse_job_wait_args(json!({
            "job_id": "a",
            "ready": { "text": "OK" },
            "offset_bytes": 0,
            "search_resume": { "offset_bytes": 0 }
        }))
        .is_err()
    );
    assert!(
        parse_job_wait_args(json!({ "job_id": "a", "ready": { "text": "OK", "wait_ms": 5 } }))
            .is_err()
    );
    assert!(parse_job_kill_args(json!({ "job_ids": ["j1", "j1"] }), |_| true).is_err());
    assert!(parse_doctor_args(json!({ "which_shell": "pwsh" })).is_err());
    assert!(
        parse_doctor_args(json!({ "which": "   " }))
            .unwrap_err()
            .contains("doctor.which")
    );
    assert!(parse_port_listeners_args(json!({ "port": 0 })).is_err());
    assert!(
        parse_file_locks_args(json!({ "path": "relative.txt" }))
            .unwrap_err()
            .contains("file_locks.path")
    );

    // Removed fields `compact_mode` and `request_id` are strictly rejected by deny_unknown_fields.
    assert!(
        parse_exec_args(
            json!({ "command": "cargo test", "options": { "compact_mode": "verify" } })
        )
        .is_err()
    );
    assert!(parse_exec_args(json!({ "command": "true", "request_id": "req-1" })).is_err());
    assert!(parse_job_start_args(json!({ "command": "true", "request_id": "req-1" })).is_err());
    assert!(
        parse_log_read_args(json!({ "log_id": "log-1", "options": { "compact_mode": "verify" } }))
            .is_err()
    );
    assert!(
        parse_job_wait_args(json!({ "job_id": "job-1", "options": { "compact_mode": "json" } }))
            .is_err()
    );
}

#[test]
fn tool_definitions_for_applies_subset_and_eager_override() {
    let f1 = ToolFilter::parse(Some("exec,log_read,file_locks"), Some("none")).unwrap();
    let d1 = tool_definitions_for(&f1);
    let names: Vec<&str> = d1.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, vec!["exec", "log_read", "file_locks"]);
    assert!(d1.iter().all(|t| t.get("_meta").is_none()));

    let f2 = ToolFilter::parse(Some("exec,doctor"), Some("doctor")).unwrap();
    let d2 = tool_definitions_for(&f2);
    assert_eq!(d2.len(), 2);
    assert!(d2[0].get("_meta").is_none());
    assert_eq!(d2[1]["_meta"]["anthropic/alwaysLoad"], Value::Bool(true));
}

fn parse_tool_canonical(name: &str, args: Value) -> Result<Value, String> {
    match name {
        "exec" => {
            let (req, compact) = parse_exec_args(args)?;
            Ok(json!({ "req": req, "compact": compact }))
        }
        "exec_batch" => {
            let (req, compact) = parse_exec_batch_args(args)?;
            Ok(json!({ "req": req, "compact": compact }))
        }
        "job_start" => {
            let (req, compact) = parse_job_start_args(args)?;
            Ok(json!({ "req": req, "compact": compact }))
        }
        "log_read" => {
            let (req, compact) = parse_log_read_args(args)?;
            Ok(json!({ "req": req, "compact": compact }))
        }
        "job_wait" => {
            let (req, compact) = parse_job_wait_args(args)?;
            Ok(json!({ "req": req, "compact": compact }))
        }
        "job_list" => {
            let (req, compact) = parse_job_list_args(args)?;
            Ok(json!({ "req": req, "compact": compact }))
        }
        "job_kill" => {
            let (parsed, compact) = parse_job_kill_args(args, |_| false)?;
            let target = match parsed {
                ParsedJobKill::Single(s) => json!({ "single": s }),
                ParsedJobKill::Batch(b) => json!({ "batch": b }),
            };
            Ok(json!({ "target": target, "compact": compact }))
        }
        "doctor" => {
            let (query, compact) = parse_doctor_args(args)?;
            Ok(json!({ "query": format!("{query:?}"), "compact": compact }))
        }
        "wsl_doctor" => {
            let (cwd, compact) = parse_wsl_doctor_args(args)?;
            Ok(json!({ "cwd": cwd, "compact": compact }))
        }
        "port_listeners" => {
            let (port, check_excluded, compact) = parse_port_listeners_args(args)?;
            Ok(json!({
                "port": port,
                "check_excluded": check_excluded,
                "compact": compact,
            }))
        }
        "file_locks" => {
            let (path, compact) = parse_file_locks_args(args)?;
            Ok(json!({ "path": path.to_string_lossy(), "compact": compact }))
        }
        other => Err(format!("unexpected tool name in test: {other}")),
    }
}

fn minimal_required_value(prop_name: &str) -> Value {
    match prop_name {
        "command" => json!("echo ok"),
        "commands" => json!([{ "command": "echo ok" }]),
        "job_id" => json!("job-1"),
        "port" => json!(8080),
        "path" => json!(r"C:\temp\demo.txt"),
        other => panic!("unexpected required schema property: {other}"),
    }
}

fn minimal_tool_bases(name: &str, schema: &Value) -> Vec<Map<String, Value>> {
    let mut base = Map::new();
    if let Some(required) = schema.get("required").and_then(Value::as_array) {
        for field in required {
            let key = field.as_str().expect("required entry must be a string");
            base.insert(key.to_string(), minimal_required_value(key));
        }
    }
    match name {
        "log_read" => {
            let mut by_job = base.clone();
            by_job.insert("job_id".to_string(), json!("job-1"));
            let mut by_log = base;
            by_log.insert("log_id".to_string(), json!("log-1"));
            vec![by_job, by_log]
        }
        "job_kill" => {
            let mut single = base.clone();
            single.insert("job_id".to_string(), json!("job-1"));
            let mut batch = base;
            batch.insert("job_ids".to_string(), json!(["job-1"]));
            vec![single, batch]
        }
        _ => vec![base],
    }
}

fn fill_object_optional_nulls(
    schema: &Value,
    base: &Map<String, Value>,
    expand_nested_objects: bool,
) -> Map<String, Value> {
    let props = schema["properties"]
        .as_object()
        .expect("object schema must declare properties");
    let mut out = Map::new();
    for (prop_name, prop_schema) in props {
        if let Some(existing) = base.get(prop_name) {
            if expand_nested_objects
                && prop_schema.get("type").and_then(Value::as_str) == Some("array")
                && let Some(item_schema) = prop_schema.get("items")
                && item_schema.get("type").and_then(Value::as_str) == Some("object")
                && let Some(items) = existing.as_array()
            {
                let filled_items: Vec<Value> = items
                    .iter()
                    .map(|item| {
                        let item_obj = item.as_object().expect("array item must be an object");
                        Value::Object(fill_object_optional_nulls(item_schema, item_obj, true))
                    })
                    .collect();
                out.insert(prop_name.clone(), Value::Array(filled_items));
            } else {
                out.insert(prop_name.clone(), existing.clone());
            }
            continue;
        }
        if expand_nested_objects
            && prop_schema.get("type").and_then(Value::as_str) == Some("object")
        {
            out.insert(
                prop_name.clone(),
                Value::Object(fill_object_optional_nulls(prop_schema, &Map::new(), true)),
            );
        } else {
            out.insert(prop_name.clone(), Value::Null);
        }
    }
    out
}

fn empty_nested_objects_baseline(schema: &Value, base: &Map<String, Value>) -> Map<String, Value> {
    let props = schema["properties"]
        .as_object()
        .expect("object schema must declare properties");
    let mut out = base.clone();
    for (prop_name, prop_schema) in props {
        if let Some(existing) = base.get(prop_name) {
            if prop_schema.get("type").and_then(Value::as_str) == Some("array")
                && let Some(item_schema) = prop_schema.get("items")
                && item_schema.get("type").and_then(Value::as_str) == Some("object")
                && let Some(items) = existing.as_array()
            {
                let normalized: Vec<Value> = items
                    .iter()
                    .map(|item| {
                        let item_obj = item.as_object().expect("array item must be an object");
                        Value::Object(empty_nested_objects_baseline(item_schema, item_obj))
                    })
                    .collect();
                out.insert(prop_name.clone(), Value::Array(normalized));
            }
            continue;
        }
        if prop_schema.get("type").and_then(Value::as_str) == Some("object") {
            out.insert(prop_name.clone(), Value::Object(Map::new()));
        }
    }
    out
}

#[test]
fn schema_parser_bidirectional_consistency_accepts_optional_nulls_and_rejects_unknown_fields() {
    use crate::session::OneShotExecInput;

    let defs = tool_definitions();
    assert_eq!(defs.len(), 11);

    for tool in &defs {
        let name = tool["name"].as_str().unwrap();
        let schema = &tool["inputSchema"];
        let bases = minimal_tool_bases(name, schema);

        for base in &bases {
            let baseline = parse_tool_canonical(name, Value::Object(base.clone()))
                .unwrap_or_else(|e| panic!("{name} minimal baseline failed: {e}"));

            // 1. Every optional top-level property explicitly set to JSON `null` must match omitting it.
            let top_nulls = fill_object_optional_nulls(schema, base, false);
            let parsed_top_nulls = parse_tool_canonical(name, Value::Object(top_nulls.clone()))
                .unwrap_or_else(|e| {
                    panic!("{name} top-level optional nulls failed ({top_nulls:?}): {e}")
                });
            assert_eq!(
                parsed_top_nulls, baseline,
                "{name}: explicit top-level nulls must match omitted optional fields"
            );

            // 2. Nested optional objects (options, ready, search_resume, commands[].options) with all
            //    sub-properties explicitly set to JSON `null` must match empty nested objects.
            let nested_baseline_args = empty_nested_objects_baseline(schema, base);
            let nested_baseline = parse_tool_canonical(name, Value::Object(nested_baseline_args))
                .unwrap_or_else(|e| panic!("{name} empty nested objects baseline failed: {e}"));
            let nested_nulls = fill_object_optional_nulls(schema, base, true);
            let parsed_nested_nulls =
                parse_tool_canonical(name, Value::Object(nested_nulls.clone())).unwrap_or_else(
                    |e| panic!("{name} nested optional nulls failed ({nested_nulls:?}): {e}"),
                );
            assert_eq!(
                parsed_nested_nulls, nested_baseline,
                "{name}: explicit nested optional nulls must match omitted nested fields"
            );

            // 3. Unknown top-level field must still be strictly rejected.
            let mut with_unknown = base.clone();
            with_unknown.insert("__unexpected_schema_field__".to_string(), json!(true));
            assert!(
                parse_tool_canonical(name, Value::Object(with_unknown)).is_err(),
                "{name} must reject unknown top-level fields"
            );
        }
    }

    // CLI `exec --stdin-json` (`OneShotExecInput`) optional nulls match omitting them; unknown rejected.
    let one_shot_omitted: OneShotExecInput =
        serde_json::from_value(json!({ "command": "echo ok" })).unwrap();
    let one_shot_nulls: OneShotExecInput = serde_json::from_value(json!({
        "command": "echo ok",
        "shell": null,
        "login": null,
        "options": null,
    }))
    .unwrap();
    assert_eq!(
        serde_json::to_value(one_shot_nulls.into_execute_request()).unwrap(),
        serde_json::to_value(one_shot_omitted.into_execute_request()).unwrap(),
    );
    assert!(
        serde_json::from_value::<OneShotExecInput>(json!({
            "command": "echo ok",
            "unknown_key": 1,
        }))
        .is_err()
    );
}
