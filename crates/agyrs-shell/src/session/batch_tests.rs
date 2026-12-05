use super::*;
use crate::output::StreamEncoding;
use crate::shared::limits::COMPACT_SCREEN_BYTES;
use crate::shared::preview::json_content_len;

#[test]
fn prepare_batch_validates_bounds_and_tags_item_index() {
    let empty = BatchRequest {
        commands: vec![],
        ..BatchRequest::default()
    };
    assert!(
        prepare_batch_items(&empty)
            .unwrap_err()
            .contains("commands")
    );

    let bad_conc = BatchRequest {
        commands: vec![BatchCommandItem {
            command: "echo ok".to_string(),
            ..BatchCommandItem::default()
        }],
        concurrency: Some(MAX_CONCURRENCY + 1),
        ..BatchRequest::default()
    };
    assert!(
        prepare_batch_items(&bad_conc)
            .unwrap_err()
            .contains("concurrency")
    );

    let bad_wait = BatchRequest {
        commands: vec![BatchCommandItem {
            command: "echo ok".to_string(),
            ..BatchCommandItem::default()
        }],
        foreground_wait_ms: Some(QUEUE_FLOOR_MS),
        ..BatchRequest::default()
    };
    assert!(
        prepare_batch_items(&bad_wait)
            .unwrap_err()
            .contains("foreground_wait_ms")
    );

    let bad_item = BatchRequest {
        commands: vec![
            BatchCommandItem {
                command: "echo 0".to_string(),
                ..BatchCommandItem::default()
            },
            BatchCommandItem {
                command: "   ".to_string(),
                ..BatchCommandItem::default()
            },
        ],
        ..BatchRequest::default()
    };
    let err = prepare_batch_items(&bad_item).unwrap_err();
    assert!(err.starts_with("commands[1]:"), "unexpected err: {err}");

    let shared = ExecOptions {
        output_encoding: Some(StreamEncoding::Utf16Le),
        ..ExecOptions::default()
    };
    let request = BatchRequest {
        commands: vec![
            BatchCommandItem {
                command: "echo ok".to_string(),
                ..BatchCommandItem::default()
            };
            2
        ],
        options: Some(shared.clone()),
        ..BatchRequest::default()
    };
    let items = prepare_batch_items(&request).unwrap();
    assert!(items.iter().all(|item| item.request.options == shared));
}

#[test]
fn maximal_failure_summaries_fit_inside_compact_screen_budgets() {
    use crate::shared::limits::DEFAULT_PLUGIN_COMPACT_SCREEN_BYTES;

    let long_name = "测试命令名称".repeat(20);
    let long_diag = format!(
        "\x1b[31merror line 1\n\x07{}\x1b[0m",
        "错误详情\"\\".repeat(30)
    );

    let summaries: Vec<Value> = (0..MAX_BATCH_COMMANDS)
        .map(|idx| {
            summarize_failure(&json!({
                "index": idx,
                "name": long_name,
                "exit_code": 1,
                "log_id": "log-0123456789abcdef01234567",
                "stderr": long_diag,
            }))
        })
        .collect();

    for row in &summaries {
        let name = row["name"].as_str().unwrap();
        let diag = row["diagnostic"].as_str().unwrap();
        assert!(json_content_len(name) <= FAILURE_NAME_JSON_BYTES);
        assert!(json_content_len(diag) <= FAILURE_DIAG_JSON_BYTES);
        assert!(diag.encode_utf16().count() <= FAILURE_DIAG_UTF16);
        assert!(!diag.contains('\x1b'));
        assert!(!diag.contains('\x07'));
    }

    let envelope_8 = json!({
        "ok": false,
        "total": 8,
        "succeeded": 0,
        "failed": 8,
        "handed_off": 0,
        "not_started": 0,
        "duration_ms": 123,
        "failure_summary": &summaries[..8],
    });
    let wire_bytes_8 = serde_json::to_string(&envelope_8).unwrap().len();
    assert!(
        wire_bytes_8 < COMPACT_SCREEN_BYTES,
        "8 failure summaries should fit inside 4 KiB screen (got {wire_bytes_8} bytes)"
    );

    let envelope_max = json!({
        "ok": false,
        "total": MAX_BATCH_COMMANDS,
        "succeeded": 0,
        "failed": MAX_BATCH_COMMANDS,
        "handed_off": 0,
        "not_started": 0,
        "duration_ms": 123,
        "failure_summary": summaries,
    });
    let wire_bytes_max = serde_json::to_string(&envelope_max).unwrap().len();
    assert!(
        wire_bytes_max < DEFAULT_PLUGIN_COMPACT_SCREEN_BYTES,
        "{MAX_BATCH_COMMANDS} failure summaries should fit inside {DEFAULT_PLUGIN_COMPACT_SCREEN_BYTES}B plugin compact screen (got {wire_bytes_max} bytes)"
    );
}

#[test]
fn strip_passing_body_omits_read_hint_when_untruncated_and_keeps_when_truncated() {
    let short_pass = json!({
        "exit_code": 0,
        "audit_id": "aud-1",
        "stdout": "alpha-ok\n",
        "truncated": false,
        "spill_truncated": false,
        "log_id": "log-1",
        "read_hint": "log_read {\"log_id\":\"log-1\",\"stream\":\"stdout\",\"offset_bytes\":0,\"options\":{\"tail_bytes\":4096}}",
    });
    let stripped_short = strip_passing_body(0, Some("pass-a"), &short_pass);
    assert_eq!(stripped_short["log_id"], json!("log-1"));
    assert!(stripped_short.get("read_hint").is_none());
    assert!(stripped_short.get("stdout").is_none());

    let trunc_pass = json!({
        "exit_code": 0,
        "audit_id": "aud-2",
        "stdout": "head...",
        "truncated": true,
        "spill_truncated": false,
        "log_id": "log-2",
        "read_hint": "log_read {\"log_id\":\"log-2\",\"stream\":\"stdout\",\"offset_bytes\":0,\"options\":{\"tail_bytes\":1536}}",
    });
    let stripped_trunc = strip_passing_body(1, Some("pass-b"), &trunc_pass);
    assert_eq!(stripped_trunc["log_id"], json!("log-2"));
    assert_eq!(stripped_trunc["read_hint"], trunc_pass["read_hint"]);
}
