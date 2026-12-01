use super::*;

impl WslScopeControl {
    /// Construct a standalone test controller without launching WSL, for cross-module
    /// registry lifecycle and eviction tests.
    pub(crate) fn for_registry_test(
        guard_proc: crate::win32::OwnedHandle,
        opened: bool,
        confirmed_stopped: bool,
    ) -> (Arc<Self>, watch::Sender<bool>) {
        let (guard_ended_tx, guard_ended_rx) = watch::channel(confirmed_stopped);
        let control = Arc::new(Self {
            executable: PathBuf::from(r"C:\__agyrs_shell_nonexistent_wsl__.exe"),
            distro: "TestDistro".to_string(),
            unit_name: format!("agyrs-shell-test-{}", Uuid::new_v4().simple()),
            scope_unit: "agyrs-shell-test.scope".to_string(),
            launcher_env: Vec::new(),
            session_id: None,
            session_close: None,
            opened: AtomicBool::new(opened),
            closing: AtomicBool::new(false),
            shell_exited: AtomicBool::new(false),
            retained: AtomicBool::new(false),
            confirmed_stopped: AtomicBool::new(confirmed_stopped),
            last_stop_result: Mutex::new(None),
            guard_stdin: Mutex::new(None),
            guard_proc: Some(Arc::new(guard_proc)),
            session_guard: None,
            pending_child_stdin: Mutex::new(None),
            guard_ended_rx,
            stop_lock: tokio::sync::Mutex::new(()),
        });
        (control, guard_ended_tx)
    }

    pub(crate) fn mark_confirmed_stopped_for_test(&self) {
        self.retained.store(false, Ordering::Release);
        self.confirmed_stopped.store(true, Ordering::Release);
    }

    pub(crate) fn mark_retained_for_test(&self) {
        self.retained.store(true, Ordering::Release);
    }
}

#[cfg(windows)]
fn system_exe(name: &str) -> PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    PathBuf::from(root).join("System32").join(name)
}

#[cfg(windows)]
fn spawn_monitored_mock_guard(
    executable: PathBuf,
    args: Vec<String>,
    opened_initially: bool,
) -> (Arc<WslScopeControl>, u32, std::thread::JoinHandle<()>) {
    let mut guard = spawn_process_no_console(&SpawnSpec {
        executable,
        args,
        cwd: std::env::temp_dir(),
        env: Vec::new(),
        has_stdin: true,
        merge_stderr: false,
        use_job: false,
    })
    .expect("spawn mock WSL guard process");

    if let Some(mut guard_stderr) = guard.stderr.take() {
        let _ = std::thread::Builder::new()
            .name("gitbash-test-wsl-guard-err".to_string())
            .spawn(move || {
                let mut sink = [0u8; 512];
                while let Ok(n) = guard_stderr.read(&mut sink) {
                    if n == 0 {
                        break;
                    }
                }
            });
    }

    let pid = guard.pid;
    let (guard_ended_tx, guard_ended_rx) = watch::channel(false);
    let guard_proc = Arc::new(guard.process_handle);
    let control = Arc::new(WslScopeControl {
        executable: PathBuf::from(r"C:\__agyrs_shell_nonexistent_wsl__.exe"),
        distro: "TestDistro".to_string(),
        unit_name: format!("agyrs-shell-mock-{}", Uuid::new_v4().simple()),
        scope_unit: "agyrs-shell-mock.scope".to_string(),
        launcher_env: Vec::new(),
        session_id: None,
        session_close: None,
        opened: AtomicBool::new(opened_initially),
        closing: AtomicBool::new(false),
        shell_exited: AtomicBool::new(false),
        retained: AtomicBool::new(false),
        confirmed_stopped: AtomicBool::new(false),
        last_stop_result: Mutex::new(None),
        guard_stdin: Mutex::new(guard.stdin.take()),
        guard_proc: Some(Arc::clone(&guard_proc)),
        session_guard: None,
        pending_child_stdin: Mutex::new(None),
        guard_ended_rx,
        stop_lock: tokio::sync::Mutex::new(()),
    });

    let monitor_ctrl = Arc::clone(&control);
    let monitor_proc = Arc::clone(&guard_proc);
    let monitor_thread = std::thread::Builder::new()
        .name("gitbash-test-wsl-guard".to_string())
        .spawn(move || {
            run_wsl_guard_monitor(
                monitor_ctrl,
                guard.stdout,
                monitor_proc,
                Vec::new(),
                None,
                guard_ended_tx,
            );
        })
        .expect("spawn guard monitor thread");

    (control, pid, monitor_thread)
}

#[cfg(windows)]
async fn wait_for_condition(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if pred() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    pred()
}

#[test]
fn guard_scripts_and_unit_constants_match_contract() {
    assert!(GUARD_SCRIPT.contains("printf 'ready\\n'"));
    assert!(GUARD_SCRIPT.contains("printf 'retained\\n'"));
    assert!(LAUNCH_GATE.contains("[[ \"$gate\" == run ]]"));
    assert!(GRACEFUL_SIGNAL_SCRIPT.contains("/run/user/$UID/$1/grace"));
    assert!(GRACEFUL_SIGNAL_SCRIPT.contains("--signal=SIGTERM"));
    assert!(WSL_COMMAND_PY.contains("os.WEXITSTATUS"));
}

#[tokio::test]
async fn drain_wsl_guards_is_noop_when_session_has_no_guards() {
    drain_wsl_guards(999_999_991).await;
}

#[cfg(windows)]
#[tokio::test]
async fn guard_clean_exit_zero_after_finished_marks_confirmed_stopped() {
    let ps_exe = system_exe(r"WindowsPowerShell\v1.0\powershell.exe");
    if !ps_exe.is_file() {
        return;
    }
    let script = "[Console]::Out.Write('ready' + [char]10); [Console]::Out.Flush(); \
                  $s = [Console]::In.ReadLine(); if ($s -eq 'finished') { exit 0 } else { exit 2 }";
    let (control, _pid, monitor) = spawn_monitored_mock_guard(
        ps_exe,
        vec![
            "-NoProfile".to_string(),
            "-NonInteractive".to_string(),
            "-Command".to_string(),
            script.to_string(),
        ],
        false,
    );

    assert!(
        wait_for_condition(Duration::from_secs(8), || control
            .opened
            .load(Ordering::Acquire))
        .await,
        "mock guard must emit ready\\n and open the launch gate"
    );
    assert!(!control.is_confirmed_stopped());
    assert_eq!(control.has_live_wsl_members(), Some(false));

    control.notify_shell_exited();
    assert!(
        control.wait_guard_ended(Duration::from_secs(8)).await,
        "mock guard must exit cleanly after receiving finished\\n"
    );
    monitor.join().expect("monitor thread must finish cleanly");

    assert!(
        control.is_confirmed_stopped(),
        "clean exit 0 after finished\\n must mark confirmed_stopped"
    );
    assert_eq!(control.has_live_wsl_members(), Some(false));
}

#[cfg(windows)]
#[tokio::test]
async fn guard_retained_signal_reports_live_members_and_never_confirms_stopped() {
    let ps_exe = system_exe(r"WindowsPowerShell\v1.0\powershell.exe");
    if !ps_exe.is_file() {
        return;
    }
    let script = "[Console]::Out.Write('ready' + [char]10); [Console]::Out.Flush(); \
                  $s = [Console]::In.ReadLine(); \
                  if ($s -eq 'finished') { \
                    [Console]::Out.Write('retained' + [char]10); [Console]::Out.Flush(); \
                    $null = [Console]::In.ReadLine(); \
                  }; exit 0";
    let (control, _pid, monitor) = spawn_monitored_mock_guard(
        ps_exe,
        vec![
            "-NoProfile".to_string(),
            "-NonInteractive".to_string(),
            "-Command".to_string(),
            script.to_string(),
        ],
        false,
    );

    assert!(
        wait_for_condition(Duration::from_secs(8), || control
            .opened
            .load(Ordering::Acquire))
        .await,
        "mock guard must open gate"
    );
    control.notify_shell_exited();

    assert!(
        wait_for_condition(Duration::from_secs(8), || control.has_live_wsl_members()
            == Some(true))
        .await,
        "retained\\n must set has_live_wsl_members() == Some(true)"
    );
    assert!(!control.is_confirmed_stopped());

    // Closing the guard without verified stop leaves the scope unconfirmed (`None`).
    control.close_guard();
    assert!(control.wait_guard_ended(Duration::from_secs(8)).await);
    monitor.join().expect("monitor thread must finish");

    assert!(!control.is_confirmed_stopped());
    assert_eq!(control.has_live_wsl_members(), None);
}

#[cfg(windows)]
#[tokio::test]
async fn guard_retained_then_natural_exit_zero_marks_confirmed_stopped() {
    let ps_exe = system_exe(r"WindowsPowerShell\v1.0\powershell.exe");
    if !ps_exe.is_file() {
        return;
    }
    // Simulate a short-lived background descendant: guard emits `retained\n`, waits briefly
    // without `close_guard()`, then exits 0 once systemd `is-active` turns false.
    let script = "[Console]::Out.Write('ready' + [char]10); [Console]::Out.Flush(); \
                  $s = [Console]::In.ReadLine(); \
                  if ($s -eq 'finished') { \
                    [Console]::Out.Write('retained' + [char]10); [Console]::Out.Flush(); \
                    Start-Sleep -Milliseconds 150; \
                    exit 0; \
                  }; exit 1";
    let (control, _pid, monitor) = spawn_monitored_mock_guard(
        ps_exe,
        vec![
            "-NoProfile".to_string(),
            "-NonInteractive".to_string(),
            "-Command".to_string(),
            script.to_string(),
        ],
        false,
    );

    assert!(
        wait_for_condition(Duration::from_secs(8), || control
            .opened
            .load(Ordering::Acquire))
        .await,
        "mock guard must open gate"
    );
    control.notify_shell_exited();

    assert!(
        wait_for_condition(Duration::from_secs(8), || control.has_live_wsl_members()
            == Some(true))
        .await,
        "retained\\n must initially report live members"
    );
    assert!(!control.is_confirmed_stopped());

    // Without calling `close_guard()`, natural exit 0 must confirm stopped.
    assert!(control.wait_guard_ended(Duration::from_secs(8)).await);
    monitor.join().expect("monitor thread must finish");

    assert!(control.is_confirmed_stopped());
    assert_eq!(control.has_live_wsl_members(), Some(false));
}

#[cfg(windows)]
#[tokio::test]
async fn guard_nonzero_exit_remains_unconfirmed_with_unknown_members() {
    let ps_exe = system_exe(r"WindowsPowerShell\v1.0\powershell.exe");
    if !ps_exe.is_file() {
        return;
    }
    let script = "[Console]::Out.Write('ready' + [char]10); [Console]::Out.Flush(); \
                  $null = [Console]::In.ReadLine(); exit 7";
    let (control, _pid, monitor) = spawn_monitored_mock_guard(
        ps_exe,
        vec![
            "-NoProfile".to_string(),
            "-NonInteractive".to_string(),
            "-Command".to_string(),
            script.to_string(),
        ],
        false,
    );

    assert!(
        wait_for_condition(Duration::from_secs(8), || control
            .opened
            .load(Ordering::Acquire))
        .await,
        "mock guard must open gate"
    );
    control.notify_shell_exited();
    assert!(control.wait_guard_ended(Duration::from_secs(8)).await);
    monitor.join().expect("monitor thread must finish");

    assert!(!control.is_confirmed_stopped());
    assert_eq!(control.has_live_wsl_members(), None);
}

#[cfg(windows)]
#[tokio::test]
async fn stop_wsl_scope_force_terminates_hung_guard_ignoring_stdin_eof() {
    // `ping.exe` ignores stdin EOF for ~29s, forcing `stop_wsl_scope_with_exit` to escalate to
    // `terminate_process_handle(&self.guard_proc, 1)` after `WSL_GUARD_RELEASE_TIMEOUT`.
    let (control, guard_pid, monitor) = spawn_monitored_mock_guard(
        system_exe("ping.exe"),
        vec!["-n".to_string(), "30".to_string(), "127.0.0.1".to_string()],
        true,
    );
    assert!(crate::win32::is_pid_alive(guard_pid));

    let started = Instant::now();
    let res = control.stop_wsl_scope_with_exit(0, false).await;
    let elapsed = started.elapsed();

    assert!(
        elapsed >= Duration::from_millis(2_500) && elapsed < Duration::from_secs(12),
        "expected release timeout + forced guard termination, elapsed={elapsed:?}"
    );
    assert_eq!(
        res,
        WslStopResult {
            confirmed: None,
            method: None,
        }
    );
    assert!(
        control.wait_guard_ended(Duration::from_secs(2)).await,
        "forced guard termination must finish monitor"
    );
    monitor
        .join()
        .expect("monitor thread must exit after forced kill");
    assert!(
        !crate::win32::is_pid_alive(guard_pid),
        "hung guard process pid {guard_pid} must be terminated"
    );
    assert!(!control.is_confirmed_stopped());
}
