//! Safe async subprocess execution with timeout, output capping, and Windows Git Bash lookup.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

#[derive(Debug, Clone)]
pub struct ExecOutput {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub error: Option<String>,
}

async fn read_capped_into<R: AsyncReadExt + Unpin>(
    mut reader: R,
    max_bytes: usize,
    sink: Arc<Mutex<Vec<u8>>>,
) {
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let mut guard = sink
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if guard.len() < max_bytes {
                    let keep = (max_bytes - guard.len()).min(n);
                    guard.extend_from_slice(&buf[..keep]);
                }
            }
        }
    }
}

async fn kill_process_tree(pid: Option<u32>) {
    #[cfg(windows)]
    if let Some(pid) = pid {
        let mut tk = Command::new("taskkill");
        tk.args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if let Ok(mut tk_child) = tk.spawn() {
            let _ = tokio::time::timeout(Duration::from_millis(2000), tk_child.wait()).await;
        }
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
    }
}

pub async fn exec_binary_async(
    program: &str,
    args: &[String],
    cwd: &Path,
    timeout_ms: u64,
    max_output_bytes: usize,
    extra_env: &[(&str, &str)],
) -> ExecOutput {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return ExecOutput {
                exit_code: None,
                stdout: String::new(),
                stderr: String::new(),
                timed_out: false,
                error: Some(e.to_string()),
            };
        }
    };
    let child_pid = child.id();

    let stdout_buf = Arc::new(Mutex::new(Vec::new()));
    let stderr_buf = Arc::new(Mutex::new(Vec::new()));
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_task = tokio::spawn({
        let sink = Arc::clone(&stdout_buf);
        async move {
            if let Some(p) = stdout_pipe {
                read_capped_into(p, max_output_bytes, sink).await;
            }
        }
    });
    let stderr_task = tokio::spawn({
        let sink = Arc::clone(&stderr_buf);
        async move {
            if let Some(p) = stderr_pipe {
                read_capped_into(p, max_output_bytes, sink).await;
            }
        }
    });

    let wait_res =
        tokio::time::timeout(Duration::from_millis(timeout_ms.max(50)), child.wait()).await;
    let (exit_code, timed_out) = match wait_res {
        Ok(Ok(status)) => (status.code(), false),
        Ok(Err(e)) => {
            stdout_task.abort();
            stderr_task.abort();
            return ExecOutput {
                exit_code: None,
                stdout: String::new(),
                stderr: String::new(),
                timed_out: false,
                error: Some(e.to_string()),
            };
        }
        Err(_) => {
            kill_process_tree(child_pid).await;
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_millis(500), child.wait()).await;
            (None, true)
        }
    };

    // Bound pipe drain so an orphaned grandchild keeping stdio handles open can never
    // deadlock the MCP tool call; already-captured bytes remain preserved in the shared buffers.
    let drain_window = Duration::from_millis(400);
    let mut stdout_task = stdout_task;
    if tokio::time::timeout(drain_window, &mut stdout_task)
        .await
        .is_err()
    {
        stdout_task.abort();
    }
    let mut stderr_task = stderr_task;
    if tokio::time::timeout(drain_window, &mut stderr_task)
        .await
        .is_err()
    {
        stderr_task.abort();
    }

    let stdout_bytes = std::mem::take(
        &mut *stdout_buf
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    let stderr_bytes = std::mem::take(
        &mut *stderr_buf
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    let bytes_to_string = |bytes: Vec<u8>| match String::from_utf8(bytes) {
        Ok(s) => s,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    };
    ExecOutput {
        exit_code,
        stdout: bytes_to_string(stdout_bytes),
        stderr: bytes_to_string(stderr_bytes),
        timed_out,
        error: None,
    }
}

/// Locates Git Bash (`bash.exe`) on Windows for `agy-verify` (`apply_edits` inline verify and `agy-fast verify`).
pub fn find_windows_git_bash() -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    let candidates = [
        r"C:\Program Files\Git\bin\bash.exe",
        r"C:\Program Files\Git\usr\bin\bash.exe",
        r"C:\Program Files (x86)\Git\bin\bash.exe",
    ];
    for c in candidates {
        let p = PathBuf::from(c);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(path_env) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_env) {
            let cand = dir.join("bash.exe");
            if cand.is_file() {
                let lower = cand.to_string_lossy().to_ascii_lowercase();
                if !lower.contains("\\system32\\") {
                    return Some(cand);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn timeout_kills_process_tree_and_does_not_deadlock_on_inherited_stdout() {
        let dir = std::env::temp_dir();
        let (prog, args): (String, Vec<String>) = if cfg!(windows) {
            if let Some(bash) = find_windows_git_bash() {
                (
                    bash.to_string_lossy().into_owned(),
                    vec![
                        "-c".to_string(),
                        "echo before_sleep; sleep 10 & wait".to_string(),
                    ],
                )
            } else {
                (
                    "cmd.exe".to_string(),
                    vec![
                        "/c".to_string(),
                        "echo before_sleep & ping -n 20 127.0.0.1 >nul".to_string(),
                    ],
                )
            }
        } else {
            (
                "sh".to_string(),
                vec![
                    "-c".to_string(),
                    "echo before_sleep; sleep 10 & wait".to_string(),
                ],
            )
        };

        let started = std::time::Instant::now();
        let out = exec_binary_async(&prog, &args, &dir, 300, 64 * 1024, &[]).await;
        let elapsed = started.elapsed();
        assert!(out.timed_out, "expected command to time out");
        assert!(
            elapsed < Duration::from_secs(5),
            "process timeout must not hang waiting on grandchild pipe EOF (took {elapsed:?})"
        );
    }
}
