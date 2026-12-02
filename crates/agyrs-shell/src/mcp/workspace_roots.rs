//! Gather parallel root checks in client order under one workspace lookup deadline.
use std::path::PathBuf;
use std::time::Instant;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

pub(super) async fn collect_roots(
    receivers: Vec<oneshot::Receiver<Option<PathBuf>>>,
    deadline: Instant,
    cancel: &CancellationToken,
    collect_all: bool,
) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let mut pending = receivers.into_iter();
    for rx in pending.by_ref() {
        if cancel.is_cancelled() {
            return Vec::new();
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        let check = if rem.is_zero() {
            let mut rx = rx;
            rx.try_recv().ok().flatten()
        } else {
            tokio::select! {
                biased;
                () = cancel.cancelled() => return Vec::new(),
                () = tokio::time::sleep(rem) => None,
                res = rx => res.ok().flatten(),
            }
        };
        if let Some(verified_path) = check {
            roots.push(verified_path);
            if !collect_all {
                return roots;
            }
        }
        if Instant::now() >= deadline {
            break;
        }
    }

    // If an earlier root stalled until deadline, salvage the first later root whose
    // parallel stat already completed before timeout.
    if !cancel.is_cancelled() {
        for mut rx in pending {
            if let Ok(Some(verified_path)) = rx.try_recv() {
                roots.push(verified_path);
                if !collect_all {
                    return roots;
                }
            }
        }
    }
    roots
}
