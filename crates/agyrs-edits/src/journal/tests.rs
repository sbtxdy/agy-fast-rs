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
