//! Cross-process edit lock, effect-tag semantics, and Windows handle-lock regression tests.

use super::{TestDir, default_cfg};
use crate::commit::file_lock::acquire_for_paths_with_timeout;
use crate::commit::transaction::{CommitWriteError, RollbackFailure};
use crate::render::format::format_write_failure_text;
use crate::run_apply_edits;
use agyrs_core::process::find_windows_git_bash;
use serde_json::json;
use std::fs;
use std::time::Duration;

#[cfg(windows)]
use std::fs::OpenOptions;
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;
#[cfg(windows)]
use std::path::Path;

#[cfg(windows)]
fn set_readonly(path: &Path, readonly: bool) {
    let mut perms = fs::metadata(path).expect("meta").permissions();
    perms.set_readonly(readonly);
    fs::set_permissions(path, perms).expect("set_permissions");
}

#[cfg(windows)]
fn assert_no_temp_residue(dir: &Path) {
    for entry in fs::read_dir(dir).expect("read_dir").flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        assert!(
            !name.contains(".agy-tmp") && !name.contains(".agy-bak") && !name.contains(".agy-rb"),
            "unexpected temp/backup residue left behind: {name}"
        );
    }
}

#[cfg(windows)]
#[tokio::test]
async fn windows_readonly_file_rejected_with_zero_temp_residue() {
    let dir = TestDir::new("win-readonly-w1d");
    let target = dir.path().join("readonly.txt");
    let orig = b"immutable content\r\n";
    fs::write(&target, orig).expect("write readonly target");
    set_readonly(&target, true);

    let out = run_apply_edits(
        json!({
            "edits": [{
                "path": "readonly.txt",
                "hunks": [{ "target": "immutable", "replacement": "mutated" }]
            }]
        }),
        dir.path(),
        default_cfg(),
    )
    .await;

    let still_readonly = fs::metadata(&target)
        .expect("meta after")
        .permissions()
        .readonly();
    let bytes_after = fs::read(&target).expect("read after");
    set_readonly(&target, false);

    assert!(out.is_error, "editing read-only file must fail");
    assert!(
        out.text.contains("[effects: none]"),
        "expected [effects: none] on read-only rejection: {}",
        out.text
    );
    assert_eq!(bytes_after, orig, "read-only file bytes must remain intact");
    assert!(still_readonly, "read-only attribute must be preserved");
    assert_no_temp_residue(dir.path());
}

#[cfg(windows)]
#[tokio::test]
async fn windows_exclusive_handle_lock_rejected_cleanly() {
    let dir = TestDir::new("win-exclusive-w1e1");
    let target = dir.path().join("exclusive.txt");
    let orig = b"exclusive locked payload\r\n";
    fs::write(&target, orig).expect("write target");

    let locked_handle = OpenOptions::new()
        .read(true)
        .write(true)
        .truncate(false)
        .share_mode(0)
        .open(&target)
        .expect("open exclusive handle");

    let out = run_apply_edits(
        json!({
            "edits": [{
                "path": "exclusive.txt",
                "hunks": [{ "target": "exclusive", "replacement": "unlocked" }]
            }]
        }),
        dir.path(),
        default_cfg(),
    )
    .await;

    drop(locked_handle);

    assert!(out.is_error, "editing exclusively locked file must fail");
    assert!(
        out.text.contains("[effects: none]"),
        "expected [effects: none] on exclusive-lock rejection: {}",
        out.text
    );
    assert_eq!(
        fs::read(&target).expect("read after unlock"),
        orig,
        "original bytes must remain intact"
    );
    assert_no_temp_residue(dir.path());
}

#[cfg(windows)]
#[tokio::test]
async fn windows_read_share_without_delete_fails_rename_and_cleans_up() {
    let dir = TestDir::new("win-readshare-w1e2");
    let target = dir.path().join("read_shared.txt");
    let orig = b"read-share without delete\r\n";
    fs::write(&target, orig).expect("write target");

    // FILE_SHARE_READ = 1 (omits FILE_SHARE_DELETE = 4): allows Phase 1 read and Phase 2 CAS,
    // then forces Phase 2 atomic backup rename to fail deterministically.
    let read_handle = OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&target)
        .expect("open FILE_SHARE_READ handle");

    let out = run_apply_edits(
        json!({
            "edits": [{
                "path": "read_shared.txt",
                "hunks": [{ "target": "without delete", "replacement": "mutated" }]
            }]
        }),
        dir.path(),
        default_cfg(),
    )
    .await;

    drop(read_handle);

    assert!(
        out.is_error,
        "atomic rename without FILE_SHARE_DELETE must fail"
    );
    assert!(
        out.text
            .contains("Write failed (changes rolled back) [effects: none]:"),
        "expected clean rollback write-failure header: {}",
        out.text
    );
    assert_eq!(
        fs::read(&target).expect("read after unlock"),
        orig,
        "original bytes must remain intact"
    );
    assert_no_temp_residue(dir.path());
}

#[cfg(windows)]
#[test]
fn windows_file_lock_does_not_block_concurrent_reads() {
    let dir = TestDir::new("win-lock-reads-w1h");
    let target = dir.path().join("shared.txt");
    let orig = b"readable while edit lock held\r\n";
    fs::write(&target, orig).expect("write target");

    let guard = acquire_for_paths_with_timeout(&[target.as_path()], Duration::from_secs(5))
        .expect("acquire initial file lock");

    let read_while_locked =
        fs::read(&target).expect("concurrent read must succeed while file lock is held");
    assert_eq!(read_while_locked, orig);

    let contended = acquire_for_paths_with_timeout(&[target.as_path()], Duration::from_millis(80));
    assert!(
        contended.is_err(),
        "second lock on same path must time out while first guard is held"
    );

    drop(guard);

    let _reacquired = acquire_for_paths_with_timeout(&[target.as_path()], Duration::from_secs(5))
        .expect("lock must succeed immediately after releasing first guard");
}

#[tokio::test]
async fn file_lock_contention_timeout_recovery_and_dry_run_bypass() {
    let dir = TestDir::new("lock-contention");
    let target_a = dir.path().join("alpha.txt");
    let target_b = dir.path().join("beta.txt");
    fs::write(&target_a, "alpha = 1\n").expect("write alpha");
    fs::write(&target_b, "beta = 1\n").expect("write beta");

    // Empty path list returns immediately without touching disk.
    let empty_guard = acquire_for_paths_with_timeout(&[], Duration::from_millis(10));
    assert!(empty_guard.is_ok());

    let guard = acquire_for_paths_with_timeout(
        &[target_a.as_path(), target_b.as_path()],
        Duration::from_secs(5),
    )
    .expect("acquire lock on alpha + beta");

    // Reversed path order still contends cleanly on the same sorted slot set and times out.
    let err = acquire_for_paths_with_timeout(
        &[target_b.as_path(), target_a.as_path()],
        Duration::from_millis(80),
    )
    .expect_err("contended lock acquisition must time out");
    assert!(
        err.contains("another process is currently editing target file(s)"),
        "unexpected lock timeout error: {err}"
    );

    // dryRun: true must never acquire write locks or modify disk.
    let dry = run_apply_edits(
        json!({
            "dryRun": true,
            "edits": [{
                "path": "alpha.txt",
                "hunks": [{ "target": "alpha = 1", "replacement": "alpha = 2" }]
            }]
        }),
        dir.path(),
        default_cfg(),
    )
    .await;
    assert!(
        !dry.is_error,
        "dryRun must not block on write lock: {}",
        dry.text
    );
    assert!(dry.text.contains("Dry run validated 1 file(s)"));
    assert_eq!(
        fs::read_to_string(&target_a).expect("read alpha"),
        "alpha = 1\n"
    );

    drop(guard);

    // Lock acquisition and live apply recover immediately after guard release.
    let reacquired = acquire_for_paths_with_timeout(&[target_a.as_path()], Duration::from_secs(5))
        .expect("reacquire after drop must succeed");
    drop(reacquired);

    let live = run_apply_edits(
        json!({
            "edits": [{
                "path": "alpha.txt",
                "hunks": [{ "target": "alpha = 1", "replacement": "alpha = 2" }]
            }]
        }),
        dir.path(),
        default_cfg(),
    )
    .await;
    assert!(
        !live.is_error,
        "live edit after unlock failed: {}",
        live.text
    );
    assert_eq!(
        fs::read_to_string(&target_a).expect("read alpha"),
        "alpha = 2\n"
    );
}

#[tokio::test]
async fn apply_edits_effects_tags_on_abort_rollback_and_forward_verify_failure() {
    let dir = TestDir::new("effects-tags");
    let file = dir.path().join("app.txt");
    fs::write(&file, "alpha = 1\n").expect("write app.txt");

    // 1. Atomic abort (bestEffort = false)
    let atomic_abort = run_apply_edits(
        json!({
            "edits": [{
                "path": "app.txt",
                "hunks": [{ "target": "missing", "replacement": "x" }]
            }]
        }),
        dir.path(),
        default_cfg(),
    )
    .await;
    assert!(atomic_abort.is_error);
    assert!(
        atomic_abort
            .text
            .starts_with("Atomic edit aborted (0 files modified) [effects: none]:"),
        "unexpected atomic abort header: {}",
        atomic_abort.text
    );
    assert_eq!(fs::read_to_string(&file).expect("read"), "alpha = 1\n");

    // 2. Best-effort abort when all files fail
    let best_effort_abort = run_apply_edits(
        json!({
            "bestEffort": true,
            "edits": [{
                "path": "app.txt",
                "hunks": [{ "target": "missing", "replacement": "x" }]
            }]
        }),
        dir.path(),
        default_cfg(),
    )
    .await;
    assert!(best_effort_abort.is_error);
    assert!(
        best_effort_abort
            .text
            .starts_with("Edit aborted (0 files modified) [effects: none]:"),
        "unexpected best-effort abort header: {}",
        best_effort_abort.text
    );
    assert_eq!(fs::read_to_string(&file).expect("read"), "alpha = 1\n");

    let fail_cmd = if cfg!(windows) && find_windows_git_bash().is_none() {
        "echo check-failed 1>&2 & exit /b 1"
    } else {
        "echo check-failed >&2; exit 1"
    };

    // 3. Inline verify failure with rollbackOnVerifyFail = true
    let rolled_back = run_apply_edits(
        json!({
            "edits": [{
                "path": "app.txt",
                "hunks": [{ "target": "alpha = 1", "replacement": "alpha = 2" }]
            }],
            "verify": fail_cmd,
            "rollbackOnVerifyFail": true
        }),
        dir.path(),
        default_cfg(),
    )
    .await;
    assert!(rolled_back.is_error);
    assert!(
        rolled_back
            .text
            .contains("Verify failed — rolled back 1 file(s) to pre-edit state. [effects: none]"),
        "missing clean rollback effects tag: {}",
        rolled_back.text
    );
    assert!(!rolled_back.text.contains("[effects: applied"));
    assert_eq!(fs::read_to_string(&file).expect("read"), "alpha = 1\n");

    // 4. Inline verify failure with rollbackOnVerifyFail = false keeps is_error == false
    let fix_forward = run_apply_edits(
        json!({
            "edits": [{
                "path": "app.txt",
                "hunks": [{ "target": "alpha = 1", "replacement": "alpha = 2" }]
            }],
            "verify": fail_cmd
        }),
        dir.path(),
        default_cfg(),
    )
    .await;
    assert!(
        !fix_forward.is_error,
        "committed edit with failed inline verify must keep is_error == false: {}",
        fix_forward.text
    );
    let first_line = fix_forward.text.lines().next().unwrap_or("");
    assert!(
        first_line.contains("[VERIFY FAIL") && first_line.contains("— fix before proceeding]"),
        "expected prominent line-1 VERIFY FAIL badge, got first line: {first_line:?}\nfull:\n{}",
        fix_forward.text
    );
    assert!(fix_forward.text.contains("Verify [FAIL"));
    assert!(
        fix_forward
            .text
            .contains("[effects: applied — edits committed; do NOT re-apply, fix forward]:"),
        "missing fix-forward effects tag: {}",
        fix_forward.text
    );
    assert_eq!(fs::read_to_string(&file).expect("read"), "alpha = 2\n");

    // 5. Passing inline verify keeps standard Verify header without fix-forward tag or fail badge
    let passed = run_apply_edits(
        json!({
            "edits": [{
                "path": "app.txt",
                "hunks": [{ "target": "alpha = 2", "replacement": "alpha = 3" }]
            }],
            "verify": "echo check-ok"
        }),
        dir.path(),
        default_cfg(),
    )
    .await;
    assert!(!passed.is_error, "expected pass: {}", passed.text);
    assert!(passed.text.contains("Verify [PASS"));
    assert!(!passed.text.contains("[effects: applied"));
    assert!(!passed.text.contains("fix before proceeding"));
    assert_eq!(fs::read_to_string(&file).expect("read"), "alpha = 3\n");
}

#[test]
fn write_failure_effects_tags_clean_and_incomplete_rollback() {
    let clean = CommitWriteError {
        primary_message: "disk full".to_string(),
        rollback_failures: Vec::new(),
    };
    let clean_text = format_write_failure_text(&clean, 9_800);
    assert_eq!(
        clean_text,
        "Write failed (changes rolled back) [effects: none]: disk full"
    );

    let incomplete = CommitWriteError {
        primary_message: "a".repeat(200),
        rollback_failures: vec![
            RollbackFailure {
                path: "first.txt".to_string(),
                reason: "permission denied".to_string(),
            },
            RollbackFailure {
                path: "second.txt".to_string(),
                reason: "access denied".to_string(),
            },
        ],
    };
    let expected_prefix = "Write failed (incomplete rollback; 2 rollback failure(s); workspace may be partially modified) [effects: unknown — inspect disk state before retrying]: ";
    assert!(incomplete.to_string().starts_with(expected_prefix));
    assert!(format_write_failure_text(&incomplete, 9_800).starts_with(expected_prefix));

    let tight = format_write_failure_text(&incomplete, 320);
    assert!(tight.len() <= 320);
    assert!(
        tight.starts_with(expected_prefix),
        "truncated write-failure header drifted: {tight}"
    );
}
