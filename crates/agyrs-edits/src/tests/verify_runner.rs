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

#[tokio::test]
async fn disabled_execution_rejects_string_object_and_cwd_before_writing() {
    let dir = TestDir::new("verify-permission");
    let file = dir.path().join("sample.txt");
    std::fs::write(&file, "before").expect("seed");
    for (key, value) in [
        ("verify", json!("exit 0")),
        ("verify", json!({"command":"exit 0"})),
        ("verifyCwd", json!(".")),
    ] {
        let mut args = json!({"edits":[{"path":"sample.txt","hunks":[{"target":"before","replacement":"after"}]}]});
        args[key] = value;
        let services = EditServices {
            command_execution_allowed: false,
            ..Default::default()
        };
        let denied =
            run_apply_edits_with_services(args.clone(), dir.path(), default_cfg(), None, services)
                .await;
        assert!(
            denied.is_error
                && denied.text.contains("[effects: none]")
                && denied.text.contains("Command execution is disabled")
        );
        if key == "verify" {
            args["dryRun"] = json!(true);
            let dry =
                run_apply_edits_with_services(args, dir.path(), default_cfg(), None, services)
                    .await;
            assert!(!dry.is_error, "{}", dry.text);
        }
        assert_eq!(std::fs::read_to_string(&file).expect("read"), "before");
    }
}

#[cfg(windows)]
#[tokio::test]
async fn sharing_failures_identify_the_locked_file_in_planning_and_parallel_commit() {
    use crate::{LockDiagnostics, LockOwner};
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::Path;
    struct Owners;
    impl LockDiagnostics for Owners {
        fn owners<'a>(
            &'a self,
            path: &'a Path,
        ) -> Pin<Box<dyn Future<Output = Vec<LockOwner>> + Send + 'a>> {
            assert_eq!(path.file_name().and_then(|s| s.to_str()), Some("held.txt"));
            Box::pin(async {
                vec![LockOwner {
                    pid: std::process::id(),
                    process_name: "reader".into(),
                    job_id: Some("my-job".into()),
                }]
            })
        }
    }
    let dir = TestDir::new("lock-owner");
    let held = dir.path().join("held.txt");
    let other = dir.path().join("other.txt");
    std::fs::write(&held, "a").expect("write");
    std::fs::write(&other, "a").expect("write");
    for share in [0, 1] {
        let _locked = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(share)
            .open(&held)
            .expect("lock");
        let result = run_apply_edits_with_services(
            json!({"edits":[
            {"path":"other.txt","hunks":[{"target":"a","replacement":"b"}]},
            {"path":"held.txt","hunks":[{"target":"a","replacement":"b"}]}]}),
            dir.path(),
            default_cfg(),
            None,
            EditServices {
                lock_diagnostics: Some(&Owners),
                ..Default::default()
            },
        )
        .await;
        assert!(
            result.is_error && result.text.contains("[effects: none]"),
            "{}",
            result.text
        );
        assert!(result.text.contains(&format!(
            "reader (PID {}, job_id: my-job)",
            std::process::id()
        )));
        let data = result.structured_content.expect("structured details");
        assert_eq!(data["file_locks"][0]["job_id"], "my-job");
        assert_eq!(data["file_locks"][0]["pid"], std::process::id());
        assert_eq!(std::fs::read_to_string(&other).expect("read"), "a");
    }
}
