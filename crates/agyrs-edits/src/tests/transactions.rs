//! Phase 2 CAS conflict, best-effort commit, read-only guard, and rollback tests.

use super::{TestDir, default_cfg};
use crate::commit::cas::verify_plans_unchanged_on_disk;
use crate::commit::transaction::commit_planned_writes_with_hook;
use crate::parse::validation::prepare_batch_entries;
use crate::plan::planner::plan_batch_entries;
use crate::run_apply_edits;
use agyrs_core::encoding::{DetectedEncoding, encode_text_buffer};
use agyrs_core::process::find_windows_git_bash;
use serde_json::json;
use std::fs;
use std::io;
use std::path::Path;

#[test]
fn cas_conflict_detection_blocks_stale_disk_writes() {
    let dir = TestDir::new("cas");
    let file = dir.path().join("state.txt");
    fs::write(&file, "version = 1\n").expect("write");

    let args = json!({
        "edits": [{
            "path": "state.txt",
            "hunks": [{ "target": "version = 1", "replacement": "version = 2" }]
        }]
    });
    let batch = prepare_batch_entries(&args, dir.path(), default_cfg()).expect("prepare");
    let (plans, errors) = plan_batch_entries(&batch.all_entries, &Default::default());
    assert!(errors.is_empty());
    assert_eq!(plans.len(), 1);

    // Externally mutate the file on disk between Phase 1 planning and Phase 2 CAS verification.
    fs::write(&file, "version = 9\n").expect("external write");

    let cas = verify_plans_unchanged_on_disk(plans, &Default::default());
    assert_eq!(cas.stale_count, 1);
    assert!(cas.fresh_plans.is_empty());
    assert!(
        cas.errors
            .iter()
            .any(|e| e.contains("changed on disk since planning")),
        "unexpected cas errors: {:?}",
        cas.errors
    );
}

#[test]
fn real_disk_rollback_restores_modified_created_deleted_and_renamed_files() {
    let dir = TestDir::new("rollback");
    let mod_path = dir.path().join("mod.txt");
    let del_path = dir.path().join("del.txt");
    let ren_src = dir.path().join("ren_src.txt");
    let ren_dst = dir.path().join("ren_dst.txt");
    let new_path = dir.path().join("nested").join("new.txt");
    let fail_path = dir.path().join("zzz_fail.txt");

    fs::write(&mod_path, "orig-mod\n").expect("write mod");
    fs::write(&del_path, "orig-del\n").expect("write del");
    fs::write(&ren_src, "orig-ren\n").expect("write ren");
    fs::write(&fail_path, "orig-fail\n").expect("write fail");

    let args = json!({
        "edits": [
            { "path": "del.txt", "delete": true },
            { "path": "ren_src.txt", "renameTo": "ren_dst.txt", "hunks": [{ "target": "orig-ren", "replacement": "moved-ren" }] },
            { "path": "mod.txt", "hunks": [{ "target": "orig-mod", "replacement": "edited-mod" }] },
            { "path": "nested/new.txt", "create": "brand-new\n" },
            { "path": "zzz_fail.txt", "hunks": [{ "target": "orig-fail", "replacement": "edited-fail" }] }
        ]
    });

    let batch = prepare_batch_entries(&args, dir.path(), default_cfg()).expect("prepare");
    let (plans, errors) = plan_batch_entries(&batch.all_entries, &Default::default());
    assert!(errors.is_empty(), "plan errors: {errors:?}");
    assert_eq!(plans.len(), 5);

    // Inject a real Phase 2 I/O failure on the very last write after delete/rename/mod/create hit disk.
    let err = commit_planned_writes_with_hook(&plans, |target| {
        if target
            .file_name()
            .is_some_and(|n| n.to_string_lossy() == "zzz_fail.txt")
        {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "injected disk write failure",
            ))
        } else {
            Ok(())
        }
    })
    .expect_err("expected injected failure");
    assert!(err.rollback_failures.is_empty(), "rollback failed: {err}");

    // Every single file and directory must be back to its exact Phase 1 disk state.
    assert_eq!(fs::read_to_string(&mod_path).expect("mod"), "orig-mod\n");
    assert_eq!(fs::read_to_string(&del_path).expect("del"), "orig-del\n");
    assert_eq!(fs::read_to_string(&ren_src).expect("ren_src"), "orig-ren\n");
    assert!(!ren_dst.exists(), "renamed destination should be removed");
    assert!(!new_path.exists(), "created file should be removed");
    assert!(
        !dir.path().join("nested").exists(),
        "created dir should be removed"
    );
    assert_eq!(fs::read_to_string(&fail_path).expect("fail"), "orig-fail\n");

    // No stray .agy-tmp / .agy-bak files left in workspace.
    for entry in fs::read_dir(dir.path()).expect("read_dir").flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        assert!(
            !name.contains(".agy-tmp-") && !name.contains(".agy-bak-"),
            "stray temp/backup file left behind: {name}"
        );
    }
}

#[test]
fn failed_rollback_preserves_agy_bak_backup_on_disk_and_reports_incomplete_rollback() {
    let dir = TestDir::new("rollback-preserve-bak");
    let first_path = dir.path().join("first.txt");
    let second_path = dir.path().join("second.txt");
    fs::write(&first_path, "orig-first\n").expect("write first");
    fs::write(&second_path, "orig-second\n").expect("write second");

    let args = json!({
        "edits": [
            { "path": "first.txt", "hunks": [{ "target": "orig-first", "replacement": "new-first" }] },
            { "path": "second.txt", "hunks": [{ "target": "orig-second", "replacement": "new-second" }] }
        ]
    });
    let batch = prepare_batch_entries(&args, dir.path(), default_cfg()).expect("prepare");
    let (plans, errors) = plan_batch_entries(&batch.all_entries, &Default::default());
    assert!(errors.is_empty(), "plan errors: {errors:?}");
    assert_eq!(plans.len(), 2);

    // After first.txt commits (leaving its sibling .agy-bak backup), replace first.txt
    // with a directory right before second.txt fails so rolling back first.txt cannot
    // rename the backup back nor overwrite the directory.
    let err = commit_planned_writes_with_hook(&plans, |target| {
        if target
            .file_name()
            .is_some_and(|n| n.to_string_lossy() == "second.txt")
        {
            fs::remove_file(&first_path).expect("remove committed first.txt");
            fs::create_dir(&first_path).expect("place blocking dir at first.txt");
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "injected second.txt write failure",
            ))
        } else {
            Ok(())
        }
    })
    .expect_err("expected injected failure");

    assert!(
        !err.rollback_failures.is_empty(),
        "expected rollback failure to be recorded, got: {err}"
    );
    let rendered = err.to_string();
    assert!(
        rendered.contains("incomplete rollback"),
        "expected incomplete rollback message: {rendered}"
    );
    assert!(
        rendered.contains(".agy-bak-"),
        "expected stranded .agy-bak path in rollback error: {rendered}"
    );

    let backups: Vec<_> = fs::read_dir(dir.path())
        .expect("read_dir")
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .contains(".first.txt.agy-bak-")
        })
        .collect();
    assert_eq!(
        backups.len(),
        1,
        "expected exactly one preserved .agy-bak recovery file for first.txt"
    );
    assert_eq!(
        fs::read_to_string(backups[0].path()).expect("read preserved backup"),
        "orig-first\n"
    );
}

#[tokio::test]
async fn best_effort_commits_valid_files_and_reports_failed_ones() {
    let dir = TestDir::new("best-effort");
    let ok_file = dir.path().join("ok.txt");
    let bad_file = dir.path().join("bad.txt");
    fs::write(&ok_file, "alpha = 1\n").expect("write ok");
    fs::write(&bad_file, "beta = 2\n").expect("write bad");

    let out = run_apply_edits(
        json!({
            "bestEffort": true,
            "edits": [
                { "path": "ok.txt", "hunks": [{ "target": "alpha = 1", "replacement": "alpha = 42" }] },
                { "path": "bad.txt", "hunks": [{ "target": "nonexistent", "replacement": "x" }] }
            ]
        }),
        dir.path(),
        default_cfg(),
    )
    .await;

    assert!(out.is_error);
    assert!(out.text.contains("Partial edit applied"));
    assert!(out.text.contains("ok.txt"));
    assert!(out.text.contains("bad.txt"));
    assert_eq!(
        fs::read_to_string(&ok_file).expect("read ok"),
        "alpha = 42\n"
    );
    assert_eq!(
        fs::read_to_string(&bad_file).expect("read bad"),
        "beta = 2\n"
    );
}

#[tokio::test]
async fn delete_and_rename_respect_readonly_files_without_leaking_backups() {
    let dir = TestDir::new("readonly_vacate");
    let ro_del = dir.path().join("ro_del.txt");
    let ro_ren = dir.path().join("ro_ren.txt");
    fs::write(&ro_del, "locked-delete\n").expect("write ro_del");
    fs::write(&ro_ren, "locked-rename\n").expect("write ro_ren");

    let set_ro = |p: &Path, readonly: bool| {
        let mut perms = fs::metadata(p).expect("meta").permissions();
        perms.set_readonly(readonly);
        fs::set_permissions(p, perms).expect("set_permissions");
    };
    set_ro(&ro_del, true);
    set_ro(&ro_ren, true);

    let del_res = run_apply_edits(
        json!({
            "edits": [{ "path": "ro_del.txt", "delete": true }]
        }),
        dir.path(),
        default_cfg(),
    )
    .await;
    let ren_res = run_apply_edits(
        json!({
            "edits": [{ "path": "ro_ren.txt", "renameTo": "moved.txt" }]
        }),
        dir.path(),
        default_cfg(),
    )
    .await;

    // Restore write permission before assertions so TempDir cleanup always succeeds.
    set_ro(&ro_del, false);
    set_ro(&ro_ren, false);

    assert!(del_res.is_error, "deleting read-only file must fail");
    assert!(ren_res.is_error, "renaming read-only file must fail");
    assert!(
        ro_del.exists(),
        "read-only file must remain after rejected delete"
    );
    assert!(
        ro_ren.exists(),
        "read-only file must remain after rejected rename"
    );
    assert!(!dir.path().join("moved.txt").exists());
    for entry in fs::read_dir(dir.path()).expect("read_dir").flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        assert!(
            !name.contains(".agy-bak-"),
            "must not leak backup file: {name}"
        );
    }
}

#[tokio::test]
async fn rollback_on_verify_fail_restores_all_operations_and_keeps_changes_on_pass() {
    let dir = TestDir::new("verify-rollback");
    let mod_path = dir.path().join("mod.txt");
    let utf16_path = dir.path().join("utf16.txt");
    let del_path = dir.path().join("del.txt");
    let ren_src = dir.path().join("ren_src.txt");
    let ren_dst = dir.path().join("ren_dst.txt");
    let ov_src = dir.path().join("ov_src.txt");
    let ov_dst = dir.path().join("ov_dst.txt");
    let new_path = dir.path().join("deep").join("sub").join("new.txt");

    let orig_utf16 = encode_text_buffer("orig-utf16\r\n", DetectedEncoding::Utf16Le, true);
    fs::write(&mod_path, "orig-mod\n").expect("write mod");
    fs::write(&utf16_path, &orig_utf16).expect("write utf16");
    fs::write(&del_path, "orig-del\n").expect("write del");
    fs::write(&ren_src, "orig-ren\n").expect("write ren_src");
    fs::write(&ov_src, "orig-ov-src\n").expect("write ov_src");
    fs::write(&ov_dst, "orig-ov-dst\n").expect("write ov_dst");

    // 1. Invalid rollbackOnVerifyFail value rejected in Phase 0
    let invalid_flag = run_apply_edits(
        json!({
            "rollbackOnVerifyFail": "not-a-bool",
            "edits": [{ "path": "mod.txt", "hunks": [{ "target": "orig-mod", "replacement": "x" }] }]
        }),
        dir.path(),
        default_cfg(),
    )
    .await;
    assert!(invalid_flag.is_error);
    assert!(
        invalid_flag
            .text
            .contains("'rollbackOnVerifyFail' must be a boolean"),
        "unexpected error: {}",
        invalid_flag.text
    );

    let make_edits = || {
        json!([
            { "path": "mod.txt", "hunks": [{ "target": "orig-mod", "replacement": "new-mod" }] },
            { "path": "utf16.txt", "hunks": [{ "target": "orig-utf16", "replacement": "new-utf16" }] },
            { "path": "deep/sub/new.txt", "create": "brand-new\n" },
            { "path": "del.txt", "delete": true },
            { "path": "ren_src.txt", "renameTo": "ren_dst.txt", "hunks": [{ "target": "orig-ren", "replacement": "moved-ren" }] },
            { "path": "ov_src.txt", "renameTo": "ov_dst.txt", "overwrite": true }
        ])
    };

    let fail_cmd = if cfg!(windows) && find_windows_git_bash().is_none() {
        "echo verify-check-failed 1>&2 & exit /b 1"
    } else {
        "echo verify-check-failed >&2; exit 1"
    };

    // 2. Verify failure with rollbackOnVerifyFail: true atomically rolls back every operation
    let failed = run_apply_edits(
        json!({
            "edits": make_edits(),
            "verify": fail_cmd,
            "rollbackOnVerifyFail": true
        }),
        dir.path(),
        default_cfg(),
    )
    .await;
    assert!(
        failed.is_error,
        "expected error on rolled-back verify fail: {}",
        failed.text
    );
    assert!(
        failed
            .text
            .contains("Verify failed — rolled back 6 file(s) to pre-edit state."),
        "missing rollback summary: {}",
        failed.text
    );
    assert!(failed.text.contains("Verify [FAIL"));
    assert!(failed.text.contains("verify-check-failed"));

    assert_eq!(fs::read_to_string(&mod_path).expect("mod"), "orig-mod\n");
    assert_eq!(fs::read(&utf16_path).expect("utf16"), orig_utf16);
    assert_eq!(fs::read_to_string(&del_path).expect("del"), "orig-del\n");
    assert_eq!(fs::read_to_string(&ren_src).expect("ren_src"), "orig-ren\n");
    assert!(!ren_dst.exists(), "renamed destination should be removed");
    assert_eq!(
        fs::read_to_string(&ov_src).expect("ov_src"),
        "orig-ov-src\n"
    );
    assert_eq!(
        fs::read_to_string(&ov_dst).expect("ov_dst"),
        "orig-ov-dst\n"
    );
    assert!(!new_path.exists(), "created file should be removed");
    assert!(
        !dir.path().join("deep").join("sub").exists(),
        "created nested subdir should be removed"
    );
    assert!(
        !dir.path().join("deep").exists(),
        "created top subdir should be removed"
    );
    for entry in fs::read_dir(dir.path()).expect("read_dir").flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        assert!(
            !name.contains(".agy-tmp-")
                && !name.contains(".agy-bak-")
                && !name.contains(".agy-rb-"),
            "stray temp/backup file left behind: {name}"
        );
    }

    // 3. Verify pass with rollbackOnVerifyFail: true keeps all edits on disk
    let passed = run_apply_edits(
        json!({
            "edits": make_edits(),
            "verify": "echo verify-passed",
            "rollbackOnVerifyFail": true
        }),
        dir.path(),
        default_cfg(),
    )
    .await;
    assert!(!passed.is_error, "expected pass: {}", passed.text);
    assert!(passed.text.contains("Verify [PASS"));
    assert_eq!(fs::read_to_string(&mod_path).expect("mod"), "new-mod\n");
    assert_eq!(
        fs::read(&utf16_path).expect("utf16"),
        encode_text_buffer("new-utf16\r\n", DetectedEncoding::Utf16Le, true)
    );
    assert!(!del_path.exists());
    assert!(!ren_src.exists());
    assert_eq!(
        fs::read_to_string(&ren_dst).expect("ren_dst"),
        "moved-ren\n"
    );
    assert!(!ov_src.exists());
    assert_eq!(
        fs::read_to_string(&ov_dst).expect("ov_dst"),
        "orig-ov-src\n"
    );
    assert_eq!(fs::read_to_string(&new_path).expect("new"), "brand-new\n");
}
