use super::*;
use crate::tests::TestDir;
use serde_json::json;

fn cfg() -> ToolRuntimeConfig {
    ToolRuntimeConfig {
        workspace_engine: Some(agyrs_core::workspace::WorkspaceEngine::global()),
        ..Default::default()
    }
}
async fn checkpoint(root: &Path, args: Value) -> String {
    let out = run_checkpoint(args, root, cfg()).await;
    assert!(!out.is_error, "{}", out.text);
    out.text
}
async fn apply(root: &Path, edits: Value) -> String {
    let out = crate::run_apply_edits(json!({"edits":edits}), root, cfg()).await;
    assert!(!out.is_error, "{}", out.text);
    assert!(
        out.text
            .lines()
            .next()
            .is_some_and(|h| h.contains("[tx: t")),
        "{}",
        out.text
    );
    out.text
}

#[tokio::test]
async fn checkpoint_rollback_guards_entire_batch_and_preserves_bytes() {
    let dir = TestDir::new("checkpoint-conflict");
    let root = dir.path();
    fs::write(root.join("a"), b"\xef\xbb\xbfalpha\r\n").expect("seed");
    checkpoint(root, json!({"action":"mark","label":"start"})).await;
    apply(
        root,
        json!([{"path":"a","target":"alpha","replacement":"beta"},{"path":"b","create":"child"}]),
    )
    .await;
    let diff = checkpoint(root, json!({"action":"diff","target":"start"})).await;
    assert!(
        diff.contains("alpha") && diff.contains("beta") && diff.contains("child"),
        "{diff}"
    );
    // Simulate the user saving unchanged decoded text with different raw bytes.
    fs::write(root.join("a"), b"beta\n").expect("manual");
    let args = json!({"action":"rollback","target":"start"});
    let err = run_checkpoint(args, root, cfg()).await;
    assert!(
        err.is_error && err.text.contains("conflict"),
        "{}",
        err.text
    );
    assert_eq!(fs::read(root.join("b")).expect("intact"), b"child");
    checkpoint(
        root,
        json!({"action":"rollback","target":"start","paths":["b"],"dryRun":true}),
    )
    .await;
    assert!(root.join("b").exists());
    checkpoint(
        root,
        json!({"action":"rollback","target":"start","paths":["b"]}),
    )
    .await;
    assert!(!root.join("b").exists());
    checkpoint(
        root,
        json!({"action":"rollback","target":"start","paths":["a"],"force":true}),
    )
    .await;
    assert_eq!(
        fs::read(root.join("a")).expect("restored"),
        b"\xef\xbb\xbfalpha\r\n"
    );
}

#[tokio::test]
async fn renames_restore_overwritten_destinations_and_checkpoint_history() {
    let dir = TestDir::new("checkpoint-rename");
    let root = dir.path();
    fs::write(root.join("a"), "left").expect("seed a");
    fs::write(root.join("b"), "right").expect("seed b");
    checkpoint(root, json!({"action":"mark","label":"start"})).await;
    let tx = apply(root, json!([{"path":"a","renameTo":"b","overwrite":true}])).await;
    let id = tx
        .split("[tx: ")
        .nth(1)
        .expect("badge")
        .split(']')
        .next()
        .expect("id");
    apply(
        root,
        json!([{"path":"b","renameTo":"c","target":"left","replacement":"final"}]),
    )
    .await;
    checkpoint(root, json!({"action":"rollback","target":id})).await;
    assert_eq!(fs::read(root.join("b")).expect("after first tx"), b"left");
    assert!(!root.join("a").exists() && !root.join("c").exists());
    checkpoint(root, json!({"action":"rollback","target":"start"})).await;
    assert_eq!(fs::read(root.join("a")).expect("original a"), b"left");
    assert_eq!(fs::read(root.join("b")).expect("original b"), b"right");
}

#[test]
fn blobs_deduplicate_and_oldest_eviction_invalidates_old_marks() {
    let dir = TestDir::new("checkpoint-storage");
    let root = dir.path().join("workspace");
    let mut session = Session::open_in(&dir.path().join("private/tx"), 5000).expect("open");
    let stored = session.dir.clone();
    let mut p = PlannedWrite::new(crate::types::PlanKind::Write, root.join("a"), "a".into());
    p.existed = false;
    p.new_bytes = vec![7; 3000];
    let mut q = p.clone();
    q.write_target_path = root.join("b");
    session
        .record(&root, &[p.clone(), q], &[], &[])
        .expect("dedup");
    assert_eq!(session.blobs.len(), 1);
    assert!(session.check_workspace(&root).is_ok());
    assert!(session.check_workspace(dir.path()).is_err());
    let mut duplicated = session.records[0].changes.clone();
    for change in &mut duplicated {
        change.before = change.after.clone();
    }
    assert!(super::restore::preflight_restore_size(&session, &duplicated, 5000).is_err());
    session.labels.insert((root.clone(), "start".into()), 0);
    p.new_bytes = vec![8; 3000];
    session.record(&root, &[p], &[], &[]).expect("evict");
    assert_eq!(session.records.len(), 1);
    assert!(session.resolve(&root, "start").is_err());
    assert!(session.bytes <= session.limit);
    assert_eq!(fs::read_dir(&stored).expect("blobs").count(), 3);
    drop(session);
    assert!(!stored.exists());
}

#[tokio::test]
async fn rollback_restores_file_directory_transitions_without_touching_foreign_children() {
    let root = TestDir::new("journal-directories");
    let root = root.path();
    fs::write(root.join("config"), "old").expect("seed file");
    checkpoint(root, json!({"action":"mark","label":"start"})).await;
    apply(
        root,
        json!([
            {"path":"config","delete":true},{"path":"config/sub/file","create":"agent"},
            {"path":"other","create":"second file"}
        ]),
    )
    .await;
    checkpoint(root, json!({"action":"mark","label":"directory"})).await;
    fs::write(root.join("config/sub/manual"), "manual").expect("external write");
    let args = json!({"action":"rollback","target":"start","force":true});
    let out = run_checkpoint(args.clone(), root, cfg()).await;
    assert!(out.is_error && out.text.contains("manual"), "{}", out.text);
    assert_eq!(
        fs::read(root.join("config/sub/file")).expect("unchanged"),
        b"agent"
    );
    assert!(root.join("other").exists());
    fs::remove_file(root.join("config/sub/manual")).expect("remove foreign file");
    checkpoint(root, args).await;
    assert_eq!(fs::read(root.join("config")).expect("restored"), b"old");
    assert!(!root.join("other").exists());
    checkpoint(root, json!({"action":"rollback","target":"directory"})).await;
    assert_eq!(
        fs::read(root.join("config/sub/file")).expect("redo directory"),
        b"agent"
    );
}

#[test]
fn failed_blob_cleanup_releases_all_references_and_retries() {
    let dir = TestDir::new("checkpoint-locked-blob");
    let root = dir.path().join("workspace");
    let mut session = Session::open_in(&dir.path().join("private/tx"), 5000).expect("open");
    let mut a = PlannedWrite::new(crate::types::PlanKind::Write, root.join("a"), "a".into());
    let mut b = PlannedWrite::new(crate::types::PlanKind::Write, root.join("b"), "b".into());
    a.new_bytes = vec![1; 128];
    b.new_bytes = vec![2; 128];
    let id = session
        .record(&root, &[a.clone(), b.clone()], &[], &[])
        .expect("write");
    let first_hash = session.records[0]
        .blob_hashes()
        .into_iter()
        .next()
        .expect("blob")
        .to_owned();
    let blocked = session.dir.join(first_hash);
    // remove_file fails on a directory on both Windows and Unix.
    fs::remove_file(&blocked).expect("unlink");
    fs::create_dir(&blocked).expect("block cleanup");
    session.remove_record(id);
    assert!(session.records.is_empty() && session.blobs.is_empty());
    assert_eq!(session.bytes, 128, "charge pending deletion to disk quota");
    fs::remove_dir(&blocked).expect("allow cleanup");
    let id = session
        .record(&root, &[a, b], &[], &[])
        .expect("write again");
    session.remove_record(id);
    assert!(session.blobs.is_empty());
    assert_eq!(session.bytes, 0);
}

#[tokio::test]
async fn directory_only_rollback_lists_and_counts_removed_and_recreated_directories() {
    let dir = TestDir::new("checkpoint-directories-only");
    let root = dir.path();
    let parent = root.join("nested");
    checkpoint(root, json!({"action":"mark","label":"before"})).await;
    apply(root, json!([{"path":"nested/file","create":"new"}])).await;
    checkpoint(
        root,
        json!({"action":"rollback","target":"before","paths":["nested/file"]}),
    )
    .await;
    checkpoint(root, json!({"action":"mark","label":"empty-dir"})).await;
    for (target, should_exist) in [("before", false), ("empty-dir", true)] {
        let dry = checkpoint(
            root,
            json!({"action":"rollback","target":target,"dryRun":true}),
        )
        .await;
        assert!(
            dry.contains("Would restore 1 path(s)") && dry.contains("nested"),
            "{dry}"
        );
        assert_ne!(parent.is_dir(), should_exist);
        let actual = checkpoint(root, json!({"action":"rollback","target":target})).await;
        assert!(
            actual.contains("Restored 1 path(s)") && actual.contains("nested"),
            "{actual}"
        );
        assert_eq!(parent.is_dir(), should_exist);
    }
    let noop_dry = checkpoint(
        root,
        json!({"action":"rollback","target":"empty-dir","dryRun":true}),
    )
    .await;
    assert_eq!(noop_dry, "No changes to restore.");
}

#[test]
fn check_workspace_rejects_aliased_workspace_root_containing_journal() {
    use crate::commit::fs_ops::{create_dir_alias, remove_dir_alias};

    let dir = TestDir::new("checkpoint-aliased-root");
    let real_root = dir.path().join("real_root");
    let outside_real = dir.path().join("outside_real");
    let alias_root = dir.path().join("alias_root");
    let outside_alias = dir.path().join("outside_alias");
    fs::create_dir_all(&real_root).expect("mkdir real_root");
    fs::create_dir_all(&outside_real).expect("mkdir outside_real");
    create_dir_alias(&real_root, &alias_root);
    create_dir_alias(&outside_real, &outside_alias);

    let session1 = Session::open_in(&real_root.join("private/tx"), 5000).expect("open session1");
    assert!(session1.check_workspace(&alias_root).is_err());
    assert!(session1.check_workspace(&outside_alias).is_ok());
    drop(session1);

    let session2 = Session::open_in(&alias_root.join("private/tx2"), 5000).expect("open session2");
    assert!(session2.check_workspace(&real_root).is_err());
    drop(session2);

    remove_dir_alias(&alias_root);
    remove_dir_alias(&outside_alias);
}
