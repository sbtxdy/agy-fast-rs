//! Persistent per-session WSL 2 systemd guard daemon multiplexing scope liveness checks,
//! graceful SIGTERM signaling, and forced scope stops over a single warm `wsl.exe` pipe while
//! preserving crash-proof `BindsTo=<session-guard>.service` cleanup on Windows host exit.

use crate::env::{invalidate_wsl_probe_cache, windows_root};
use crate::exec::wsl_process::{
    GRACEFUL_SIGNAL_SCRIPT, WSL_CONTROL_TIMEOUT, WSL_POLL_INTERVAL, WslScopeControl, WslStopResult,
    wsl_exec_prefix,
};
use crate::shared::limits::MAX_GRACEFUL_MS;
use crate::win32::{
    OwnedHandle, SpawnSpec, spawn_process_no_console, terminate_process_handle,
    wait_process_handle, wait_process_handle_timeout,
};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, Weak};
use std::time::{Duration, Instant};
use tokio::sync::{oneshot, watch};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const SESSION_GUARD_READY_TIMEOUT: Duration = Duration::from_secs(5);
const SESSION_GUARD_RELEASE_TIMEOUT: Duration = Duration::from_secs(3);

const SESSION_GUARD_PY: &str = include_str!("../../assets/wsl-session-guard.py");

type SessionDaemonKey = (u64, String);

static WSL_SESSION_DAEMONS: LazyLock<Mutex<HashMap<SessionDaemonKey, Arc<SessionWslGuard>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Multiplexed per-session WSL guard running inside `agyrs-shell-sess-<uuid>.service`.
#[derive(Debug)]
pub(super) struct SessionWslGuard {
    key: SessionDaemonKey,
    service_unit: String,
    stdin: Mutex<Option<File>>,
    guard_proc: Arc<OwnedHandle>,
    ready_state: (Mutex<Option<bool>>, Condvar),
    ended_rx: watch::Receiver<bool>,
    watchers: Mutex<HashMap<String, Weak<WslScopeControl>>>,
    next_seq: AtomicU64,
    pending_replies: Mutex<HashMap<u64, oneshot::Sender<String>>>,
}

impl SessionWslGuard {
    pub(super) fn service_unit(&self) -> &str {
        &self.service_unit
    }

    pub(super) fn ended_rx(&self) -> watch::Receiver<bool> {
        self.ended_rx.clone()
    }

    pub(super) fn is_alive(&self) -> bool {
        !*self.ended_rx.borrow()
    }

    pub(super) fn register_scope(&self, unit_name: &str, control: &Arc<WslScopeControl>) {
        let mut map = self.watchers.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() >= 64 {
            map.retain(|_, weak| weak.strong_count() > 0);
        }
        map.insert(unit_name.to_string(), Arc::downgrade(control));
    }

    pub(super) fn send_watch(&self, unit_name: &str) {
        let _ = self.write_line(&format!("WATCH {unit_name}\n"));
    }

    pub(super) fn fire_stop_best_effort(&self, unit_name: &str) {
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        let _ = self.write_line(&format!("STOP {seq} {unit_name}\n"));
    }

    pub(super) async fn query_active_state(
        &self,
        unit_name: &str,
        timeout: Duration,
    ) -> Option<String> {
        let reply = self.rpc("STATE", unit_name, timeout).await?;
        let mut parts = reply.splitn(2, ' ');
        let rc: i32 = parts.next()?.parse().ok()?;
        let state = parts.next().unwrap_or("").trim();
        (rc == 0).then(|| state.to_string())
    }

    pub(super) async fn send_grace(&self, unit_name: &str, timeout: Duration) -> Option<bool> {
        let reply = self.rpc("GRACE", unit_name, timeout).await?;
        let rc: i32 = reply.split_whitespace().next()?.parse().ok()?;
        Some(rc == 0)
    }

    pub(super) async fn stop_scope(&self, unit_name: &str, timeout: Duration) -> Option<String> {
        let reply = self.rpc("STOP", unit_name, timeout).await?;
        let mut parts = reply.splitn(2, ' ');
        let rc: i32 = parts.next()?.parse().ok()?;
        let state = parts.next().unwrap_or("").trim();
        (rc == 0).then(|| state.to_string())
    }

    async fn verify_cwd(
        &self,
        linux_candidate: &str,
        timeout: Duration,
    ) -> Option<Result<String, ()>> {
        let encoded = BASE64_STANDARD.encode(linux_candidate.as_bytes());
        let reply = self.rpc("CWD", &encoded, timeout).await?;
        let mut parts = reply.splitn(2, ' ');
        let rc: i32 = parts.next()?.parse().ok()?;
        if rc != 0 {
            return Some(Err(()));
        }
        let b64 = parts.next()?.trim();
        let bytes = BASE64_STANDARD.decode(b64).ok()?;
        let real = String::from_utf8(bytes).ok()?;
        real.starts_with('/').then_some(Ok(real))
    }

    async fn rpc(&self, verb: &str, unit_name: &str, timeout: Duration) -> Option<String> {
        if !self.is_alive() || timeout.is_zero() {
            return None;
        }
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending_replies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(seq, tx);
        if self
            .write_line(&format!("{verb} {seq} {unit_name}\n"))
            .is_err()
        {
            self.pending_replies
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&seq);
            return None;
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(payload)) => Some(payload),
            _ => {
                self.pending_replies
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&seq);
                None
            }
        }
    }

    fn write_line(&self, line: &str) -> std::io::Result<()> {
        let mut guard = self.stdin.lock().unwrap_or_else(|e| e.into_inner());
        let Some(ref mut file) = *guard else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "WSL session guard stdin closed",
            ));
        };
        file.write_all(line.as_bytes())?;
        file.flush()
    }

    fn close_stdin(&self) {
        let file = self.stdin.lock().unwrap_or_else(|e| e.into_inner()).take();
        drop(file);
    }

    fn set_ready(&self, ok: bool) {
        let (lock, cvar) = &self.ready_state;
        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
        if state.is_none() {
            *state = Some(ok);
            cvar.notify_all();
        }
    }

    fn wait_ready_blocking(&self, timeout: Duration) -> bool {
        let (lock, cvar) = &self.ready_state;
        let deadline = Instant::now() + timeout;
        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
        while state.is_none() {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return false;
            }
            let (guard, wait_res) = cvar
                .wait_timeout(state, rem)
                .unwrap_or_else(|e| e.into_inner());
            state = guard;
            if wait_res.timed_out() && state.is_none() {
                return false;
            }
        }
        *state == Some(true)
    }

    async fn shutdown_and_wait(&self) {
        self.close_stdin();
        let mut rx = self.ended_rx.clone();
        let finished = if *rx.borrow() {
            true
        } else {
            tokio::select! {
                biased;
                res = rx.wait_for(|done| *done) => res.is_ok(),
                () = tokio::time::sleep(SESSION_GUARD_RELEASE_TIMEOUT) => false,
            }
        };
        if !finished && !*rx.borrow() {
            let _ = terminate_process_handle(&self.guard_proc, 1);
            let _ =
                tokio::time::timeout(Duration::from_millis(500), rx.wait_for(|done| *done)).await;
        }
    }

    fn handle_stdout_line(&self, line: &str) {
        if line == "ready" {
            self.set_ready(true);
            return;
        }
        if let Some(unit) = line.strip_prefix("RETAINED ") {
            let weak = self
                .watchers
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(unit)
                .cloned();
            if let Some(ctrl) = weak.and_then(|w| w.upgrade()) {
                ctrl.on_session_guard_retained();
            }
            return;
        }
        if let Some(unit) = line.strip_prefix("STOPPED ") {
            let weak = self
                .watchers
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(unit);
            if let Some(ctrl) = weak.and_then(|w| w.upgrade()) {
                ctrl.on_session_guard_stopped();
            }
            return;
        }
        if let Some(rest) = line.strip_prefix("REPLY ") {
            let mut parts = rest.splitn(2, ' ');
            if let Some(seq_str) = parts.next()
                && let Ok(seq) = seq_str.parse::<u64>()
                && let Some(tx) = self
                    .pending_replies
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&seq)
            {
                let payload = parts.next().unwrap_or("").to_string();
                let _ = tx.send(payload);
            }
        }
    }
}

fn remove_daemon_if_same(key: &SessionDaemonKey, target: &Arc<SessionWslGuard>) {
    let mut map = WSL_SESSION_DAEMONS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if map.get(key).is_some_and(|cur| Arc::ptr_eq(cur, target)) {
        map.remove(key);
    }
}

/// Obtain or lazily start the persistent `SessionWslGuard` for `(session_id, distro)`.
/// Returns `None` if session is closing or guard startup fails (caller falls back to per-job guard).
pub(super) fn acquire_session_guard(
    session_id: u64,
    executable: &Path,
    distro: &str,
    launcher_env: &[(String, String)],
    session_close: Option<&CancellationToken>,
) -> Option<Arc<SessionWslGuard>> {
    if session_close.is_some_and(CancellationToken::is_cancelled) {
        return None;
    }
    let key: SessionDaemonKey = (session_id, distro.to_ascii_lowercase());
    let existing = {
        let map = WSL_SESSION_DAEMONS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.get(&key).filter(|g| g.is_alive()).cloned()
    };
    if let Some(guard) = existing {
        let ready = guard.wait_ready_blocking(SESSION_GUARD_READY_TIMEOUT);
        if !ready || !guard.is_alive() || session_close.is_some_and(CancellationToken::is_cancelled)
        {
            return None;
        }
        return Some(guard);
    }

    let service_unit = format!("agyrs-shell-sess-{}.service", Uuid::new_v4().simple());
    let mut args = wsl_exec_prefix(distro);
    args.extend(
        [
            "/usr/bin/systemd-run",
            "--user",
            "--quiet",
            "--collect",
            "--expand-environment=no",
            "--wait",
            "--pipe",
        ]
        .into_iter()
        .map(str::to_string),
    );
    args.push(format!("--unit={service_unit}"));
    args.extend(
        ["--", "/usr/bin/python3", "-I", "-S", "-c", SESSION_GUARD_PY]
            .into_iter()
            .map(str::to_string),
    );

    let spec = SpawnSpec {
        executable: executable.to_path_buf(),
        args,
        cwd: windows_root(),
        env: launcher_env.to_vec(),
        has_stdin: true,
        merge_stderr: false,
        use_job: false,
    };
    let mut spawned = match spawn_process_no_console(&spec) {
        Ok(proc) => proc,
        Err(_) => {
            invalidate_wsl_probe_cache();
            return None;
        }
    };
    let (ended_tx, ended_rx) = watch::channel(false);
    let guard_proc = Arc::new(spawned.process_handle);
    let guard = Arc::new(SessionWslGuard {
        key: key.clone(),
        service_unit,
        stdin: Mutex::new(spawned.stdin.take()),
        guard_proc: Arc::clone(&guard_proc),
        ready_state: (Mutex::new(None), Condvar::new()),
        ended_rx,
        watchers: Mutex::new(HashMap::new()),
        next_seq: AtomicU64::new(1),
        pending_replies: Mutex::new(HashMap::new()),
    });

    // Race check: another concurrent batch worker may have inserted an alive daemon first,
    // or the session may have closed before registration.
    enum InsertOutcome {
        Inserted,
        UseExisting(Arc<SessionWslGuard>),
        Aborted,
    }
    let outcome = {
        let mut map = WSL_SESSION_DAEMONS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if session_close.is_some_and(CancellationToken::is_cancelled) {
            InsertOutcome::Aborted
        } else if let Some(cur) = map.get(&key).filter(|g| g.is_alive()) {
            InsertOutcome::UseExisting(Arc::clone(cur))
        } else {
            map.insert(key.clone(), Arc::clone(&guard));
            InsertOutcome::Inserted
        }
    };
    match outcome {
        InsertOutcome::Aborted => {
            guard.close_stdin();
            let _ = terminate_process_handle(&guard.guard_proc, 1);
            return None;
        }
        InsertOutcome::UseExisting(other) => {
            guard.close_stdin();
            let _ = terminate_process_handle(&guard.guard_proc, 1);
            let ready = other.wait_ready_blocking(SESSION_GUARD_READY_TIMEOUT);
            if !ready
                || !other.is_alive()
                || session_close.is_some_and(CancellationToken::is_cancelled)
            {
                return None;
            }
            return Some(other);
        }
        InsertOutcome::Inserted => {}
    }

    if let Some(mut stderr) = spawned.stderr.take() {
        let _ = std::thread::Builder::new()
            .name("gitbash-wsl-sguard-err".to_string())
            .spawn(move || {
                let mut sink = [0u8; 1024];
                while let Ok(n) = stderr.read(&mut sink) {
                    if n == 0 {
                        break;
                    }
                }
            });
    }

    let monitor_guard = Arc::clone(&guard);
    let stdout = spawned.stdout;
    if std::thread::Builder::new()
        .name("gitbash-wsl-sguard".to_string())
        .spawn(move || run_session_guard_monitor(monitor_guard, stdout, ended_tx))
        .is_err()
    {
        remove_daemon_if_same(&key, &guard);
        guard.set_ready(false);
        guard.close_stdin();
        let _ = terminate_process_handle(&guard.guard_proc, 1);
        return None;
    }

    if !guard.wait_ready_blocking(SESSION_GUARD_READY_TIMEOUT) || !guard.is_alive() {
        invalidate_wsl_probe_cache();
        remove_daemon_if_same(&key, &guard);
        guard.close_stdin();
        let _ = terminate_process_handle(&guard.guard_proc, 1);
        return None;
    }
    if session_close.is_some_and(CancellationToken::is_cancelled) {
        remove_daemon_if_same(&key, &guard);
        guard.close_stdin();
        if !wait_process_handle_timeout(&guard.guard_proc, 200) {
            let _ = terminate_process_handle(&guard.guard_proc, 1);
        }
        return None;
    }
    Some(guard)
}

fn run_session_guard_monitor(
    guard: Arc<SessionWslGuard>,
    mut stdout: File,
    ended_tx: watch::Sender<bool>,
) {
    let mut buf = [0u8; 1024];
    let mut pending = String::new();
    while let Ok(n) = stdout.read(&mut buf) {
        if n == 0 {
            break;
        }
        pending.push_str(&String::from_utf8_lossy(&buf[..n]));
        while let Some(nl) = pending.find('\n') {
            let line = pending[..nl].trim_end_matches('\r').to_string();
            pending.drain(..=nl);
            if !line.is_empty() {
                guard.handle_stdout_line(&line);
            }
        }
    }
    let _ = wait_process_handle(&guard.guard_proc);
    let was_ready = *guard
        .ready_state
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        == Some(true);
    if !was_ready {
        invalidate_wsl_probe_cache();
    }
    guard.set_ready(false);
    guard.close_stdin();
    guard
        .pending_replies
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    let watchers: Vec<Weak<WslScopeControl>> = guard
        .watchers
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .drain()
        .map(|(_, weak)| weak)
        .collect();
    for weak in watchers {
        if let Some(ctrl) = weak.upgrade() {
            ctrl.on_session_guard_exited();
        }
    }
    remove_daemon_if_same(&guard.key, &guard);
    let _ = ended_tx.send(true);
}

/// Verify and canonicalize a Linux directory inside an already-warm per-session WSL guard via
/// real Linux `os.chdir` + `os.getcwd()`, avoiding a cold `wsl-probe.py` spawn while preserving
/// exact symlink, case-sensitivity, and POSIX permission semantics.
pub async fn probe_wsl_cwd_via_session_guard(
    session_id: u64,
    distro: &str,
    linux_candidate: &str,
    timeout: Duration,
) -> Option<Result<String, ()>> {
    let key: SessionDaemonKey = (session_id, distro.to_ascii_lowercase());
    let guard = {
        let map = WSL_SESSION_DAEMONS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.get(&key).filter(|g| g.is_alive()).cloned()
    }?;
    if *guard
        .ready_state
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        != Some(true)
    {
        return None;
    }
    guard.verify_cwd(linux_candidate, timeout).await
}

async fn query_or_fallback(
    sg: &SessionWslGuard,
    ctrl: &WslScopeControl,
    timeout: Duration,
) -> Option<String> {
    match sg.query_active_state(ctrl.unit_name(), timeout).await {
        Some(state) => Some(state),
        None => ctrl.query_active_state(timeout).await,
    }
}

async fn stop_or_fallback(sg: &SessionWslGuard, ctrl: &WslScopeControl) -> Option<String> {
    match sg.stop_scope(ctrl.unit_name(), WSL_CONTROL_TIMEOUT).await {
        Some(st) => Some(st),
        None => {
            let stop_args = ["/usr/bin/systemctl", "--user", "stop", ctrl.scope_unit()];
            let _ = ctrl
                .run_guest_capture(&stop_args, WSL_CONTROL_TIMEOUT)
                .await;
            ctrl.query_active_state(WSL_CONTROL_TIMEOUT).await
        }
    }
}

/// Stop one session-bound WSL scope using the warm guard pipe (with direct `wsl.exe` fallback).
pub(super) async fn stop_session_bound_scope(
    ctrl: &WslScopeControl,
    sg: &SessionWslGuard,
    grace_ms: u64,
    shell_exited: bool,
) -> WslStopResult {
    let unit_name = ctrl.unit_name();
    let session_aborted = ctrl.is_session_aborted();
    let initial = query_or_fallback(sg, ctrl, WSL_CONTROL_TIMEOUT).await;

    let mut stopped_gracefully = false;
    if initial.as_deref() == Some("active") && grace_ms > 0 && !session_aborted {
        let grace = Duration::from_millis(grace_ms.min(MAX_GRACEFUL_MS));
        let deadline = Instant::now() + grace;
        let signaled = match sg.send_grace(unit_name, grace).await {
            Some(ok) => ok,
            None => ctrl
                .run_guest_capture(
                    &[
                        "/bin/bash",
                        "-p",
                        "-c",
                        GRACEFUL_SIGNAL_SCRIPT,
                        "stop",
                        unit_name,
                    ],
                    grace,
                )
                .await
                .is_ok_and(|(code, _)| code == Some(0)),
        };
        if signaled {
            loop {
                if ctrl.is_session_aborted() {
                    break;
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                let observed =
                    query_or_fallback(sg, ctrl, remaining.min(WSL_CONTROL_TIMEOUT)).await;
                if observed
                    .as_deref()
                    .is_some_and(|s| matches!(s, "inactive" | "failed"))
                {
                    stopped_gracefully = true;
                    break;
                }
                let sleep_for = deadline
                    .saturating_duration_since(Instant::now())
                    .min(WSL_POLL_INTERVAL);
                if sleep_for.is_zero() {
                    break;
                }
                tokio::time::sleep(sleep_for).await;
            }
        }
    }

    let mut did_stop = initial.as_deref() != Some("inactive");
    let mut final_state = if did_stop && !stopped_gracefully {
        stop_or_fallback(sg, ctrl).await
    } else {
        query_or_fallback(sg, ctrl, WSL_CONTROL_TIMEOUT).await
    };

    // If `systemd-run --scope` finished registering right after `initial` saw `inactive`, stop it now.
    if final_state.as_deref() == Some("active") {
        did_stop = true;
        final_state = stop_or_fallback(sg, ctrl).await;
    }

    if !matches!(final_state.as_deref(), Some("inactive" | "failed")) {
        return WslStopResult {
            confirmed: None,
            method: None,
        };
    }

    // While `wsl.exe` is still alive during startup without `LAUNCH_GATE`, do not seal
    // `confirmed_stopped` yet — caller kills `wsl.exe` first and re-verifies no late scope started.
    if !did_stop && !shell_exited {
        return WslStopResult {
            confirmed: Some(false),
            method: None,
        };
    }

    ctrl.finish_session_stop(did_stop, stopped_gracefully)
}

fn take_session_daemons(session_id: u64) -> Vec<Arc<SessionWslGuard>> {
    let mut map = WSL_SESSION_DAEMONS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let keys: Vec<SessionDaemonKey> = map
        .keys()
        .filter(|(sid, _)| *sid == session_id)
        .cloned()
        .collect();
    keys.into_iter().filter_map(|k| map.remove(&k)).collect()
}

/// Synchronously close and terminate all persistent WSL session guards for `session_id` (for `Drop`).
pub fn drain_session_daemons_sync(session_id: u64) {
    for daemon in take_session_daemons(session_id) {
        daemon.close_stdin();
        if !wait_process_handle_timeout(&daemon.guard_proc, 200) {
            let _ = terminate_process_handle(&daemon.guard_proc, 1);
        }
    }
}

/// Shut down and drain all persistent WSL session guards belonging to `session_id`.
pub(super) async fn drain_session_daemons(session_id: u64) {
    let daemons = take_session_daemons(session_id);
    let mut tasks = Vec::with_capacity(daemons.len());
    for daemon in daemons {
        tasks.push(tokio::spawn(async move {
            daemon.shutdown_and_wait().await;
        }));
    }
    for task in tasks {
        let _ = task.await;
    }
}

#[cfg(test)]
#[path = "wsl_session_guard_tests.rs"]
mod tests;
