use super::{TestDir, default_cfg};
use crate::{
    EditServices, VerifyRequest, VerifyResult, VerifyRunner, run_apply_edits_with_services,
};
use agyrs_core::process::ExecOutput;
use agyrs_verify::prepare_executed_verify;
use serde_json::json;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};

struct FixtureRunner {
    calls: AtomicUsize,
    output: String,
    timed_out: bool,
    capture_truncated: bool,
}

impl VerifyRunner for FixtureRunner {
    fn run<'a>(
        &'a self,
        request: VerifyRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = VerifyResult> + Send + 'a>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            let output = ExecOutput {
                stdout: self.output.clone(),
                stderr: "error: test root cause".to_owned(),
                exit_code: Some(9),
                error: None,
                timed_out: self.timed_out,
            };
            VerifyResult {
                executed: prepare_executed_verify(request.command, output, 17, request.max_bytes),
                log_id: Some("fixture-log".to_owned()),
                capture_truncated: self.capture_truncated,
            }
        })
    }
}

#[tokio::test]
async fn injected_runner_obeys_rollback_and_exposes_only_reachable_clipped_logs() {
    let dir = TestDir::new("injected-verify");
    let path = dir.path().join("edited.txt");
    for (output, timed_out, captured_short, enabled, rollback, expect_id) in [
        ("small".to_owned(), false, false, true, false, false),
        ("small".to_owned(), false, true, true, false, true),
        ("small".to_owned(), true, false, true, true, true),
        ("error line\n".repeat(1000), false, false, true, false, true),
        ("error line\n".repeat(1000), false, false, true, true, true),
        (
            "error line\n".repeat(1000),
            false,
            false,
            false,
            true,
            false,
        ),
    ] {
        std::fs::write(&path, "before").expect("seed file");
        let runner = FixtureRunner {
            calls: AtomicUsize::new(0),
            output,
            timed_out,
            capture_truncated: captured_short,
        };
        let cfg = default_cfg();
        let limit = cfg.inline_max_bytes;
        let out = run_apply_edits_with_services(
            json!({"edits":[{"path":"edited.txt","hunks":[{"target":"before","replacement":"after"}]}],
                "verify":"dummy", "maxVerifyChars":300, "rollbackOnVerifyFail":rollback}),
            dir.path(), cfg, None,
            EditServices { verify_runner:Some(&runner), log_read_enabled:enabled, ..Default::default() },
        ).await;
        assert_eq!(runner.calls.load(Ordering::SeqCst), 1);
        assert_eq!(out.is_error, rollback);
        assert!(out.text.len() <= limit);
        assert!(out.text.contains(if rollback {
            "[effects: none]"
        } else {
            "[effects: applied"
        }));
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            if rollback { "before" } else { "after" }
        );
        assert_eq!(out.text.contains("log_id: fixture-log"), expect_id);
        assert_eq!(
            out.structured_content
                .as_ref()
                .and_then(|v| v.get("log_id")),
            expect_id.then_some(&json!("fixture-log"))
        );
    }
}

#[tokio::test]
async fn expired_request_skips_local_spawn_and_rolls_back() {
    let dir = TestDir::new("expired-verify");
    let path = dir.path().join("edited.txt");
    std::fs::write(&path, "before").expect("seed");
    let output = run_apply_edits_with_services(
        json!({"edits":[{"path":"edited.txt","hunks":[{"target":"before","replacement":"after"}]}],
            "verify":"echo ran > marker.txt", "verifyTimeoutSec":1, "rollbackOnVerifyFail":true}),
        dir.path(),
        default_cfg(),
        None,
        EditServices {
            entered_at: Some(std::time::Instant::now() - std::time::Duration::from_secs(2)),
            ..Default::default()
        },
    )
    .await;
    assert!(output.is_error);
    assert!(output.text.contains("TIMEOUT") && output.text.contains("[effects: none]"));
    assert!(!dir.path().join("marker.txt").exists());
    assert_eq!(std::fs::read_to_string(&path).expect("read"), "before");
}
