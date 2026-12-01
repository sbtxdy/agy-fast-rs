use super::*;
use crate::env::detect_bash;
use std::time::Duration;

async fn has_git_bash() -> bool {
    detect_bash(false, Duration::from_secs(3), CancellationToken::new())
        .await
        .is_ok()
}

#[tokio::test]
async fn rejects_missing_flag_unknown_fields_oversized_and_blank_log_dir() {
    let cwd = std::env::temp_dir();

    let (out1, code1) = run_exec_core(
        false,
        br#"{"command":"echo ok"}"#,
        None,
        cwd.clone(),
        AuditTarget::Disabled,
        CancellationToken::new(),
        Arc::new(Mutex::new(None)),
    )
    .await;
    assert_eq!(code1, 1);
    let v1: Value = serde_json::from_str(&out1).unwrap();
    assert_eq!(v1["ok"], false);

    // Unknown field rejected by deny_unknown_fields.
    let (out2, code2) = run_exec_core(
        true,
        br#"{"command":"echo ok","extra_bad":1}"#,
        None,
        cwd.clone(),
        AuditTarget::Disabled,
        CancellationToken::new(),
        Arc::new(Mutex::new(None)),
    )
    .await;
    assert_eq!(code2, 1);
    let v2: Value = serde_json::from_str(&out2).unwrap();
    assert_eq!(v2["ok"], false);
    assert!(v2["error"].as_str().unwrap().contains("extra_bad"));

    // Blank --log-dir rejected before launch.
    let (out3, code3) = run_exec_core(
        true,
        br#"{"command":"echo ok"}"#,
        Some("   \t "),
        cwd.clone(),
        AuditTarget::Disabled,
        CancellationToken::new(),
        Arc::new(Mutex::new(None)),
    )
    .await;
    assert_eq!(code3, 1);
    assert_eq!(serde_json::from_str::<Value>(&out3).unwrap()["ok"], false);

    // >16 MiB rejected cleanly.
    let huge = vec![b' '; MAX_CLI_REQUEST_BYTES + 1];
    let (out4, code4) = run_exec_core(
        true,
        &huge,
        None,
        cwd,
        AuditTarget::Disabled,
        CancellationToken::new(),
        Arc::new(Mutex::new(None)),
    )
    .await;
    assert_eq!(code4, 1);
    assert!(out4.contains("16 MiB"));
}

#[tokio::test]
async fn real_bash_exec_bom_exit_code_timeout_cancel_and_raw_log_dir() {
    if !has_git_bash().await {
        return;
    }
    let work = std::env::temp_dir().join(format!("gitbash-cli-exec-{}", Uuid::new_v4()));
    fs::create_dir_all(&work).unwrap();

    // 1. UTF-8 BOM input + ordered JSON output + exit code 0.
    let mut bom_req = vec![0xEF, 0xBB, 0xBF];
    bom_req.extend_from_slice(br#"{"command":"printf 'out-line\\n'; printf 'err-line\\n' >&2"}"#);
    let (out, code) = run_exec_core(
        true,
        &bom_req,
        None,
        work.clone(),
        AuditTarget::Disabled,
        CancellationToken::new(),
        Arc::new(Mutex::new(None)),
    )
    .await;
    assert_eq!(code, 0, "out={out}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["ok"], true);
    assert_eq!(v["exit_code"], 0);
    assert_eq!(v["stdout"], "out-line\n");
    assert_eq!(v["stderr"], "err-line\n");
    let keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys[0], "ok");
    assert_eq!(keys[1], "exit_code");
    assert_eq!(keys[keys.len() - 2], "stderr");
    assert_eq!(keys[keys.len() - 1], "stdout");

    // 2. Non-zero natural exit returns child exit code.
    let (out_nz, code_nz) = run_exec_core(
        true,
        br#"{"command":"exit 7"}"#,
        None,
        work.clone(),
        AuditTarget::Disabled,
        CancellationToken::new(),
        Arc::new(Mutex::new(None)),
    )
    .await;
    assert_eq!(code_nz, 7);
    let v_nz: Value = serde_json::from_str(&out_nz).unwrap();
    assert_eq!(v_nz["ok"], false);
    assert_eq!(v_nz["exit_code"], 7);

    // 3. Timeout returns exit code 124.
    let (out_to, code_to) = run_exec_core(
        true,
        br#"{"command":"sleep 10","timeout_ms":1000}"#,
        None,
        work.clone(),
        AuditTarget::Disabled,
        CancellationToken::new(),
        Arc::new(Mutex::new(None)),
    )
    .await;
    assert_eq!(code_to, 124, "out={out_to}");
    let v_to: Value = serde_json::from_str(&out_to).unwrap();
    assert_eq!(v_to["timed_out"], true);

    // 4. Pre-launch Ctrl-C interruption returns EXEC_CANCELLED + signal hint + exit 130.
    let pre_cancel = CancellationToken::new();
    pre_cancel.cancel();
    let (out_cc, code_cc) = run_exec_core(
        true,
        br#"{"command":"echo never"}"#,
        None,
        work.clone(),
        AuditTarget::Disabled,
        pre_cancel,
        Arc::new(Mutex::new(Some("SIGINT"))),
    )
    .await;
    assert_eq!(code_cc, 130, "out={out_cc}");
    let v_cc: Value = serde_json::from_str(&out_cc).unwrap();
    assert_eq!(v_cc["error_code"], "EXEC_CANCELLED");
    assert!(v_cc["hint"].as_str().unwrap().contains("SIGINT"));

    // 5. `--log-dir` captures FULL raw stdout/stderr independent of `max_output_bytes` & `filter_regex`.
    let log_root = work.join("logs");
    let (out_log, code_log) = run_exec_core(
        true,
        br#"{"command":"printf 'raw-alpha\\nraw-beta\\n'; printf 'raw-err\\n' >&2","options":{"filter_regex":"beta","max_output_bytes":16}}"#,
        Some(log_root.to_str().unwrap()),
        work.clone(),
        AuditTarget::Disabled,
        CancellationToken::new(),
        Arc::new(Mutex::new(None)),
    )
    .await;
    assert_eq!(code_log, 0, "out={out_log}");
    let v_log: Value = serde_json::from_str(&out_log).unwrap();
    assert_eq!(v_log["stdout"], "raw-beta\n");
    let stdout_log = v_log["output_files"]["stdout"].as_str().unwrap();
    let stderr_log = v_log["output_files"]["stderr"].as_str().unwrap();
    assert_eq!(
        fs::read_to_string(stdout_log).unwrap(),
        "raw-alpha\nraw-beta\n"
    );
    assert_eq!(fs::read_to_string(stderr_log).unwrap(), "raw-err\n");

    // 6. `--log-dir` streams >64 KiB raw output directly through ExecutionService without truncation.
    let (out_big, code_big) = run_exec_core(
        true,
        br#"{"command":"awk 'BEGIN { for (i = 0; i < 4000; i++) printf \"row-%04d-xxxxxxxxxxxxxxxx\\n\", i }'","options":{"max_output_bytes":64}}"#,
        Some(log_root.to_str().unwrap()),
        work.clone(),
        AuditTarget::Disabled,
        CancellationToken::new(),
        Arc::new(Mutex::new(None)),
    )
    .await;
    assert_eq!(code_big, 0, "out={out_big}");
    let v_big: Value = serde_json::from_str(&out_big).unwrap();
    let big_stdout_log = v_big["output_files"]["stdout"].as_str().unwrap();
    let big_bytes = fs::read(big_stdout_log).unwrap();
    assert_eq!(big_bytes.len(), 4000 * 26);

    let _ = fs::remove_dir_all(&work);
}
