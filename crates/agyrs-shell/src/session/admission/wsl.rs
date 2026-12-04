//! WSL admission probe helper ensuring session-guard elapsed time is deducted from
//! the remaining admission budget before falling back to a cold `wsl.exe` probe.

use crate::env::{
    CachedWslDistroInfo, WslContext, WslError, WslProbeResult, cached_wsl_distro_info, probe_wsl,
    translate_wsl_cwd_candidate,
};
use crate::exec::probe_wsl_cwd_via_session_guard;
use crate::shared::error_code::ErrorCode;
use std::future::Future;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

pub(super) async fn probe_wsl_with_guard_then_fallback<F, Fut>(
    session_id: Option<u64>,
    cached: Option<CachedWslDistroInfo>,
    cwd_req: &str,
    budget: Duration,
    tok: CancellationToken,
    fallback_probe: F,
) -> Result<WslProbeResult, WslError>
where
    F: FnOnce(Duration, CancellationToken) -> Fut,
    Fut: Future<Output = Result<WslProbeResult, WslError>>,
{
    let started = Instant::now();
    if let Some(sid) = session_id
        && let Some(cached) = cached
        && let Ok(candidate) = translate_wsl_cwd_candidate(cwd_req, &cached.drives)
        && let Some(verified) =
            probe_wsl_cwd_via_session_guard(sid, &cached.distro, &candidate, budget).await
    {
        return match verified {
            Ok(linux_cwd) => Ok(WslProbeResult {
                context: WslContext {
                    distro: cached.distro,
                    linux_cwd,
                    home: cached.home,
                    mount_root: cached.mount_root,
                },
                executable: cached.executable,
                doctor: None,
            }),
            Err(()) => Err(WslError::new(
                ErrorCode::InvalidCwd,
                "Set cwd to an existing, accessible directory in the selected WSL distribution.",
            )),
        };
    }

    let remaining_budget = budget.saturating_sub(started.elapsed());
    if remaining_budget.is_zero() {
        return Err(WslError::new(
            ErrorCode::WslDetectionTimeout,
            "WSL probe budget exhausted after session guard check.",
        ));
    }
    fallback_probe(remaining_budget, tok).await
}

pub(super) async fn resolve_wsl_probe(
    session_id: Option<u64>,
    cwd_req: &str,
    budget: Duration,
    tok: CancellationToken,
) -> Result<WslProbeResult, WslError> {
    probe_wsl_with_guard_then_fallback(
        session_id,
        cached_wsl_distro_info(),
        cwd_req,
        budget,
        tok,
        |remaining_budget, cancel| probe_wsl(cwd_req, false, remaining_budget, cancel),
    )
    .await
}
