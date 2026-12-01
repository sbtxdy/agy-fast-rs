use super::*;
use crate::win32::{SpawnSpec, spawn_process};

#[cfg(windows)]
#[tokio::test]
async fn handle_captures_output_drains_and_cleans_up_script() {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let cmd_exe = PathBuf::from(&root).join("System32").join("cmd.exe");
    let temp_script = crate::output::write_command_script("sh", "echo test.").expect("temp script");
    assert!(temp_script.exists());

    let spec = SpawnSpec {
        executable: cmd_exe,
        args: vec![
            "/d".to_string(),
            "/c".to_string(),
            "echo alpha& echo beta 1>&2".to_string(),
        ],
        cwd: std::env::temp_dir(),
        env: Vec::new(),
        has_stdin: false,
        merge_stderr: false,
        use_job: true,
    };
    let spawned = spawn_process(&spec).unwrap();
    let handle = ProcessHandle::from_spawned(ProcessHandleArgs {
        spawned,
        runtime: Runtime::Bash,
        cwd: std::env::temp_dir(),
        merge_stderr: false,
        stdout_encoding: StreamEncoding::Auto,
        stderr_encoding: StreamEncoding::Auto,
        strip_ansi: true,
        spill_dir: None,
        stdout_tap: None,
        stderr_tap: None,
        stdin_bytes: None,
        temp_script: Some(temp_script.clone()),
        wsl: None,
    })
    .unwrap();

    let snap = handle.wait_settled().await;
    assert_eq!(snap.exit_code, 0);
    assert!(!snap.timed_out);
    assert_eq!(snap.killed_by, None);
    assert!(!snap.kill_failed);
    assert!(!temp_script.exists());

    let out = String::from_utf8_lossy(&handle.stdout().memory_head()).into_owned();
    let err = String::from_utf8_lossy(&handle.stderr().memory_head()).into_owned();
    assert!(out.contains("alpha"), "stdout={out:?}");
    assert!(err.contains("beta"), "stderr={err:?}");
}

#[cfg(windows)]
#[tokio::test]
async fn handle_stops_long_running_tree_and_records_kill_reason() {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let ping_exe = PathBuf::from(&root).join("System32").join("ping.exe");
    let spec = SpawnSpec {
        executable: ping_exe,
        args: vec!["-n".to_string(), "30".to_string(), "127.0.0.1".to_string()],
        cwd: std::env::temp_dir(),
        env: Vec::new(),
        has_stdin: false,
        merge_stderr: true,
        use_job: true,
    };
    let spawned = spawn_process(&spec).unwrap();
    let handle = ProcessHandle::from_spawned(ProcessHandleArgs {
        spawned,
        runtime: Runtime::Bash,
        cwd: std::env::temp_dir(),
        merge_stderr: true,
        stdout_encoding: StreamEncoding::Auto,
        stderr_encoding: StreamEncoding::Auto,
        strip_ansi: true,
        spill_dir: None,
        stdout_tap: None,
        stderr_tap: None,
        stdin_bytes: None,
        temp_script: None,
        wsl: None,
    })
    .unwrap();

    assert!(handle.has_live_descendants());
    let stop = handle.stop(KillReason::Kill, 0).await;
    assert!(stop.stopped);
    assert!(!stop.kill_failed);
    assert_eq!(stop.method, Some("forced"));

    let snap = handle.wait_settled().await;
    assert_eq!(snap.exit_code, -1);
    assert_eq!(snap.killed_by, Some(KillReason::Kill));
    assert!(!handle.has_live_descendants());
}
