//! Stop orchestration for session-bound WSL 2 scopes using the warm guard pipe
//! with direct `wsl.exe` fallback when RPC fails or times out.

use crate::exec::wsl_process::{
    GRACEFUL_SIGNAL_SCRIPT, WSL_CONTROL_TIMEOUT, WSL_POLL_INTERVAL, WslScopeControl, WslStopResult,
};
use crate::exec::wsl_session_guard::SessionWslGuard;
use crate::shared::limits::MAX_GRACEFUL_MS;
use std::time::{Duration, Instant};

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
