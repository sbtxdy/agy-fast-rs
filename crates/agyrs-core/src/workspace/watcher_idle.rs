//! Release inactive directory watches while the workspace stays open. Registry leases cover
//! the complete search, including the interval between synchronization and consumption.
use super::RepoRegistry;
use std::sync::{Arc, mpsc};
use std::time::Duration;

pub(super) const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10 * 60);

pub(super) fn configured_timeout() -> Duration {
    std::env::var("AGYRS_WATCHER_IDLE_SECS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|&secs| secs > 0)
        .map(Duration::from_secs)
        .unwrap_or(DEFAULT_TIMEOUT)
}

impl RepoRegistry {
    pub(super) fn start_watcher_reaper(self: &Arc<Self>) {
        self.watcher_reaper.get_or_init(|| {
            let (shutdown, receiver) = mpsc::channel();
            let registry = Arc::downgrade(self);
            let interval = (self.watcher_idle_timeout / 4)
                .clamp(Duration::from_millis(10), Duration::from_secs(5));
            std::thread::spawn(move || {
                while let Err(mpsc::RecvTimeoutError::Timeout) = receiver.recv_timeout(interval) {
                    let Some(registry) = registry.upgrade() else {
                        break;
                    };
                    registry.release_idle_watchers();
                }
            });
            shutdown
        });
    }

    fn release_idle_watchers(&self) {
        let released = {
            // An exclusive registry lock closes the race between the last-lease check and
            // another caller acquiring an Arc. Drop OS handles after unlocking the registry.
            let repos = self.repos.write();
            repos
                .values()
                .filter(|handle| Arc::strong_count(handle) == 1)
                .filter_map(|handle| handle.take_idle_watcher(self.watcher_idle_timeout))
                .collect::<Vec<_>>()
        };
        drop(released);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::{DEFAULT_MAX_ENGINE_BYTES, FileFingerprint, WorkspaceEngine};
    use std::fs;
    use std::path::Path;
    use std::time::Instant;

    #[test]
    fn idle_watcher_waits_for_leases_and_refreshes_files_with_preserved_timestamps() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .join(format!("agyrs-idle-watch-{}", std::process::id()));
        fs::create_dir_all(root.join(".git")).expect("create fixture root");
        let file = root.join("alpha.rs");
        fs::write(&file, "fn alpha() {}").expect("write");
        let original_time = fs::metadata(&file)
            .expect("stat")
            .modified()
            .expect("mtime");
        let idle = Duration::from_millis(80);
        let engine = WorkspaceEngine::with_watcher_idle_timeout(DEFAULT_MAX_ENGINE_BYTES, idle);
        let repo = engine.get_or_create_repo(&root);
        repo.sync_if_needed(true);
        assert!(repo.read_state().watcher_active);
        let fp = FileFingerprint::from_path(&file).expect("fingerprint");
        engine
            .ast_cache()
            .put_outline(&file, fp, Arc::from("fn alpha() {}"), Arc::new(Vec::new()));
        std::thread::sleep(idle * 2);
        assert!(
            repo.read_state().watcher_active,
            "checkout is an active search lease"
        );
        let weak = Arc::downgrade(&repo);
        drop(repo);
        let deadline = Instant::now() + Duration::from_secs(3);
        while weak
            .upgrade()
            .expect("registry owns repo")
            .read_state()
            .watcher_active
        {
            assert!(Instant::now() < deadline, "idle watcher remained active");
            std::thread::sleep(Duration::from_millis(10));
        }
        // Identical size and mtime exercise stale-content, trigram and AST caches across the gap.
        fs::write(&file, "fn bravo() {}").expect("replace");
        fs::File::options()
            .write(true)
            .open(&file)
            .expect("open")
            .set_modified(original_time)
            .expect("restore mtime");
        let repo = engine.sync_tracked_path(&file).expect("resume watcher");
        repo.sync_if_needed(true);
        let state = repo.read_state();
        assert!(state.watcher_active);
        assert_eq!(state.files[0].text.as_deref(), Some("fn bravo() {}"));
        assert!(engine.ast_cache().get_outline(&file, fp).is_none());
        drop(state);
        repo.stop_watcher();
        drop(repo);
        drop(engine);
        fs::remove_dir_all(root).expect("remove fixture root");
    }
}
