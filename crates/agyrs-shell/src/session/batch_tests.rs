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

    // Merged encoding mismatch caught on item index 0.
    let bad_merge = BatchRequest {
        commands: vec![BatchCommandItem {
            command: "echo hi".to_string(),
            options: Some(ExecOptions {
                stderr_encoding: Some(StreamEncoding::Gb18030),
                merge_stderr: Some(true),
                ..ExecOptions::default()
            }),
            ..BatchCommandItem::default()
        }],
        options: Some(ExecOptions {
            stdout_encoding: Some(StreamEncoding::Utf16Le),
            ..ExecOptions::default()
        }),
        ..BatchRequest::default()
    };
    let merr = prepare_batch_items(&bad_merge).unwrap_err();
    assert!(merr.starts_with("commands[0]:"), "unexpected err: {merr}");
}

#[test]
fn eight_maximal_failure_summaries_fit_inside_4kib_screen() {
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

    let envelope = json!({
        "ok": false,
        "total": 8,
        "succeeded": 0,
        "failed": 8,
        "handed_off": 0,
        "not_started": 0,
        "duration_ms": 123,
        "failure_summary": summaries,
    });
    let wire_bytes = serde_json::to_string(&envelope).unwrap().len();
    assert!(
        wire_bytes < COMPACT_SCREEN_BYTES,
        "8 failure summaries should fit inside 4 KiB screen (got {wire_bytes} bytes)"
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
