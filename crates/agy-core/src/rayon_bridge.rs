//! Lightweight async bridge for running CPU-bound work on Rayon without blocking Tokio workers.

use std::panic::{AssertUnwindSafe, catch_unwind};

/// Spawns `f` onto the global Rayon thread pool and returns `Some(T)`, or `None` if `f` panicked.
pub async fn spawn_rayon<F, T>(f: F) -> Option<T>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let (tx, rx) = tokio::sync::oneshot::channel();
    rayon::spawn(move || {
        let outcome = catch_unwind(AssertUnwindSafe(f)).ok();
        let _ = tx.send(outcome);
    });
    rx.await.ok().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rayon_job_returns_value_and_catches_panic() {
        let ok = spawn_rayon(|| 40 + 2).await;
        assert_eq!(ok, Some(42));

        let panicked = spawn_rayon(|| -> usize { panic!("boom") }).await;
        assert_eq!(panicked, None);
    }
}
