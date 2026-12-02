use super::*;
use crate::shared::win_path::is_msys_drive_path;
use uuid::Uuid;

fn sample_req(command: &str, cwd: Option<&str>) -> AdmissionRequest {
    AdmissionRequest {
        command: command.to_string(),
        runtime: Runtime::Bash,
        cwd: cwd.map(str::to_string),
        timeout_ms: None,
        run_in_background: false,
        reachable_exits: ReachableExits::all_mcp(),
        audit_id: "audit-test-1".to_string(),
        batch_deadline: None,
        session_id: None,
        no_roots: false,
    }
}

#[tokio::test]
async fn enforces_cwd_required_for_omitted_and_relative_paths() {
    let ws = StaticWorkspaceProvider::with_default(WorkspaceDefault {
        path: std::env::temp_dir(),
        fallback_reason: None,
        configured: false,
        cwd_required: true,
        warn_fallback: false,
        freshly_verified: false,
    });

    let omitted = admit_execution(
        &sample_req("echo ok", None),
        &ws,
        &AuditTarget::Disabled,
        CancellationToken::new(),
        CancellationToken::new(),
    )
    .await;
    match omitted {
        AdmissionOutcome::Rejected(v) => {
            assert_eq!(v["error_code"], "CWD_REQUIRED");
            assert!(
                v["stderr"]
                    .as_str()
                    .unwrap()
                    .contains("AGYRS_SHELL_REQUIRE_CWD")
            );
        }
        AdmissionOutcome::Admitted(_) => panic!("expected CWD_REQUIRED"),
    }

    let relative = admit_execution(
        &sample_req("echo ok", Some("sub/dir")),
        &ws,
        &AuditTarget::Disabled,
        CancellationToken::new(),
        CancellationToken::new(),
    )
    .await;
    match relative {
        AdmissionOutcome::Rejected(v) => {
            assert_eq!(v["error_code"], "CWD_REQUIRED");
            assert!(v["stderr"].as_str().unwrap().contains("sub/dir"));
        }
        AdmissionOutcome::Admitted(_) => panic!("expected CWD_REQUIRED for relative path"),
    }
}

#[tokio::test]
async fn handles_preflight_cancel_and_session_closed_immediately() {
    let ws = StaticWorkspaceProvider::new(std::env::temp_dir());

    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let out_cancel = admit_execution(
        &sample_req("echo ok", None),
        &ws,
        &AuditTarget::Disabled,
        cancelled,
        CancellationToken::new(),
    )
    .await;
    match out_cancel {
        AdmissionOutcome::Rejected(v) => assert_eq!(v["error_code"], "EXEC_CANCELLED"),
        AdmissionOutcome::Admitted(_) => panic!("expected EXEC_CANCELLED"),
    }

    let closed = CancellationToken::new();
    closed.cancel();
    let req = sample_req("echo ok", None);
    let out_close = admit_execution(
        &req,
        &ws,
        &AuditTarget::Disabled,
        CancellationToken::new(),
        closed,
    )
    .await;
    match out_close {
        AdmissionOutcome::Rejected(v) => {
            assert_eq!(v["error_code"], "SERVER_CLOSED");
        }
        AdmissionOutcome::Admitted(_) => panic!("expected SERVER_CLOSED"),
    }
}

#[tokio::test]
async fn background_admission_rejects_missing_cwd_and_writes_audit() {
    let audit_path =
        std::env::temp_dir().join(format!("gitbash-admit-audit-{}.jsonl", Uuid::new_v4()));
    let missing = std::env::temp_dir().join(format!("gitbash-no-such-dir-{}", Uuid::new_v4()));
    let ws = StaticWorkspaceProvider::new(std::env::temp_dir());

    let mut req = sample_req("echo hi", Some(&missing.to_string_lossy()));
    req.run_in_background = true;

    let out = admit_execution(
        &req,
        &ws,
        &AuditTarget::Path(audit_path.clone()),
        CancellationToken::new(),
        CancellationToken::new(),
    )
    .await;
    match out {
        AdmissionOutcome::Rejected(v) => {
            // On machines with Git Bash this hits INVALID_CWD; without Git Bash it hits BASH_NOT_FOUND.
            let code = v["error_code"].as_str().unwrap();
            assert!(
                code == "INVALID_CWD" || code == "BASH_NOT_FOUND",
                "unexpected error_code: {code}"
            );
        }
        AdmissionOutcome::Admitted(_) => panic!("missing background cwd must be rejected"),
    }
    flush_session_audits().await;
    let content = std::fs::read_to_string(&audit_path).unwrap_or_default();
    assert!(content.contains("audit-test-1"));
    let _ = std::fs::remove_file(&audit_path);
}

#[test]
fn msys_drive_path_check_handles_non_ascii_utf8_boundaries() {
    assert!(is_msys_drive_path("/d/项目名"));
    assert!(is_msys_drive_path("/c/中文目录/测试"));
    assert!(is_msys_drive_path("/cygdrive/d/项目名"));
    assert!(is_msys_drive_path("/CYGDRIVE/d/项目名"));
    assert!(!is_msys_drive_path("/a中文路径"));
    assert!(!is_msys_drive_path("/测试路径/子目录"));
}

#[tokio::test]
async fn cwd_verified_propagates_only_for_freshly_verified_local_omitted_cwd() {
    let temp_dir = std::env::temp_dir();
    let temp_str = temp_dir.to_string_lossy().into_owned();
    let verified_ws = StaticWorkspaceProvider::with_default(WorkspaceDefault {
        path: temp_dir.clone(),
        fallback_reason: None,
        configured: false,
        cwd_required: false,
        warn_fallback: false,
        freshly_verified: true,
    });
    let unverified_ws = StaticWorkspaceProvider::new(temp_dir);
    let network_ws = StaticWorkspaceProvider::with_default(WorkspaceDefault {
        path: PathBuf::from(r"\\server\share\repo"),
        fallback_reason: None,
        configured: false,
        cwd_required: false,
        warn_fallback: false,
        freshly_verified: true,
    });

    let first = admit_execution(
        &sample_req("echo ok", None),
        &verified_ws,
        &AuditTarget::Disabled,
        CancellationToken::new(),
        CancellationToken::new(),
    )
    .await;
    let omitted_launch = match first {
        AdmissionOutcome::Admitted(launch) => launch,
        AdmissionOutcome::Rejected(v) if v["error_code"] == "BASH_NOT_FOUND" => return,
        AdmissionOutcome::Rejected(v) => panic!("unexpected rejection: {v}"),
    };
    assert!(omitted_launch.cwd_verified);

    let cases: [(&str, Option<&str>, &StaticWorkspaceProvider, bool, bool); 6] = [
        ("blank cwd", Some("   "), &verified_ws, false, true),
        ("relative cwd", Some("sub"), &verified_ws, false, false),
        (
            "explicit absolute cwd",
            Some(temp_str.as_str()),
            &verified_ws,
            false,
            false,
        ),
        ("unverified provider", None, &unverified_ws, false, false),
        ("network workspace root", None, &network_ws, false, false),
        (
            "background check verifies cwd",
            None,
            &unverified_ws,
            true,
            true,
        ),
    ];

    for (label, cwd, provider, bg, expected_verified) in cases {
        let mut req = sample_req("echo ok", cwd);
        req.run_in_background = bg;
        let out = admit_execution(
            &req,
            provider,
            &AuditTarget::Disabled,
            CancellationToken::new(),
            CancellationToken::new(),
        )
        .await;
        match out {
            AdmissionOutcome::Admitted(launch) => {
                assert_eq!(launch.cwd_verified, expected_verified, "case: {label}");
            }
            AdmissionOutcome::Rejected(v) => panic!("unexpected rejection for {label}: {v}"),
        }
    }
}
