//! End-to-end tests for revision guards and line-anchored unified patches.
use super::{TestDir, default_cfg};
use crate::run_apply_edits;
use serde_json::{Value, json};
use std::fs;

async fn apply(dir: &TestDir, entry: Value) -> agyrs_core::ToolOutput {
    run_apply_edits(json!({"edits":[entry]}), dir.path(), default_cfg()).await
}

#[tokio::test]
async fn stale_edits_require_exact_unique_anchors_and_return_latest_context() {
    let dir = TestDir::new("rev");
    let path = dir.path().join("a.txt");
    fs::write(&path, "header\r\nold\r\n").expect("write");
    let out = apply(
        &dir,
        json!({"path":"a.txt","target":"old","replacement":"new","expectedRev":"000000000000"}),
    )
    .await;
    assert!(
        !out.is_error
            && out.text.contains("[rebased: 000000000000 -> ")
            && out.text.contains("[rev:"),
        "{}",
        out.text
    );
    assert_eq!(fs::read(&path).expect("read"), b"header\r\nnew\r\n");
    let current_rev = out
        .text
        .split("[rev:")
        .nth(1)
        .expect("rev")
        .split(']')
        .next()
        .expect("end");
    let miss = apply(
        &dir,
        json!({"path":"a.txt","target":"gone","replacement":"else","expectedRev":"111111111111"}),
    )
    .await;
    assert!(
        miss.is_error
            && miss.text.contains(current_rev)
            && miss.text.contains("header")
            && miss.text.contains("new"),
        "{}",
        miss.text
    );
    for extra in [
        json!({"target":"^new","regex":true}),
        json!({"target":"new   \n"}),
    ] {
        let mut entry = json!({"path":"a.txt","expectedRev":"000000000000","replacement":"bad"});
        entry
            .as_object_mut()
            .expect("map")
            .extend(extra.as_object().expect("map").clone());
        assert!(apply(&dir, entry).await.is_error);
    }
}

#[tokio::test]
async fn stale_line_hints_never_identify_a_repeated_target() {
    let dir = TestDir::new("stale-bounds");
    let path = dir.path().join("a.txt");
    fs::write(&path, "old\nold\n").expect("write");
    let edit = json!({"path":"a.txt","startLine":1,"endLine":1,"target":"old","replacement":"changed","expectedRev":"000000000000"});
    assert!(apply(&dir, edit.clone()).await.is_error);
    assert_eq!(fs::read_to_string(&path).expect("read"), "old\nold\n");
    fs::write(&path, "inserted\nold\n").expect("write");
    assert!(!apply(&dir, edit).await.is_error);
    assert_eq!(
        fs::read_to_string(&path).expect("read"),
        "inserted\nchanged\n"
    );
}

#[tokio::test]
async fn unified_patches_are_line_anchored_and_never_fuzzy() {
    let dir = TestDir::new("patch");
    let path = dir.path().join("a.txt");
    fs::write(&path, b"prefixtail\r\ntail\r\nlast").expect("write");
    let patch = "--- a/a.txt\n+++ b/a.txt\n@@ -50 +50 @@\n-tail\n+changed\n@@ -70 +70 @@\n-last\n\\ No newline at end of file\n+done\n";
    let out = apply(&dir, json!({"path":"a.txt","patch":patch})).await;
    assert!(!out.is_error, "{}", out.text);
    assert_eq!(
        fs::read(&path).expect("read"),
        b"prefixtail\r\nchanged\r\ndone\r\n"
    );
    for bad in [
        "@@ -1 +1 @@\n-tail\n+oops\n",
        "@@ -1 +1 @@\n-changed   \n+oops\n",
        "@@ -0,0 +1 @@\n+oops\n",
        "@@ -1,2 +1 @@\n-changed\n+oops\n",
        "@@ -1 +1 @@\n-changed\n+oops\n--- a/z\n+++ b/z\n@@ -1 +1 @@\n-z\n+w\n",
    ] {
        assert!(
            apply(&dir, json!({"path":"a.txt","patch":bad}))
                .await
                .is_error,
            "{bad}"
        );
    }
}

#[tokio::test]
async fn patch_uses_line_hint_only_for_ambiguity_and_preserves_unedited_eols() {
    let dir = TestDir::new("patch-hints");
    let path = dir.path().join("a.txt");
    fs::write(&path, format!("copy\n{}copy\n", "space\n".repeat(61))).expect("write");
    let out = apply(
        &dir,
        json!({"path":"a.txt","patch":"@@ -64 +64 @@\n-copy\n+right\n"}),
    )
    .await;
    assert!(
        !out.is_error
            && fs::read_to_string(&path)
                .expect("read")
                .ends_with("right\n"),
        "{}",
        out.text
    );
    fs::write(&path, b"keep\r\nalso\nold\r\nend\n").expect("write");
    let out = apply(
        &dir,
        json!({"path":"a.txt","patch":"@@ -1,4 +1,4 @@\n keep\n also\n-old\n+new\n end\n"}),
    )
    .await;
    assert!(!out.is_error, "{}", out.text);
    assert_eq!(
        fs::read(&path).expect("read"),
        b"keep\r\nalso\nnew\r\nend\n"
    );

    fs::write(&path, "same\nsame\n").expect("write");
    let out = apply(
        &dir,
        json!({"path":"a.txt","patch":"@@ -1 +1 @@\n-same\n+wrong\n"}),
    )
    .await;
    assert!(
        out.is_error && out.text.contains("ambiguous"),
        "{}",
        out.text
    );
}

#[tokio::test]
async fn stale_whole_file_operations_fail_closed_and_bom_revision_round_trips() {
    let dir = TestDir::new("rev-file-ops");
    let path = dir.path().join("a.txt");
    fs::write(&path, b"\xef\xbb\xbfhi\r\n").expect("write");
    for entry in [
        json!({"path":"a.txt","renameTo":"b.txt","expectedRev":"000000000000"}),
        json!({"path":"a.txt","delete":true,"expectedRev":"000000000000"}),
        json!({"path":"a.txt","create":"oops","overwrite":true,"expectedRev":"000000000000"}),
    ] {
        assert!(apply(&dir, entry).await.is_error);
        assert_eq!(fs::read(&path).expect("read"), b"\xef\xbb\xbfhi\r\n");
    }
    let out = apply(&dir,json!({"path":"a.txt","target":"hi","replacement":"hey","expectedRev":agyrs_core::rev::content_rev("hi\n")})).await;
    assert!(
        !out.is_error
            && !out.text.contains("rebased:")
            && out
                .text
                .contains(&format!("[rev:{}]", agyrs_core::rev::content_rev("hey\n"))),
        "{}",
        out.text
    );
    assert_eq!(fs::read(&path).expect("read"), b"\xef\xbb\xbfhey\r\n");
}

#[tokio::test]
async fn stale_replace_all_requires_fresh_revision_even_for_one_hit() {
    let dir = TestDir::new("stale-replace-all");
    let path = dir.path().join("a.txt");
    for original in ["old", "old old"] {
        fs::write(&path, original).expect("write");
        let mut entry = json!({"path":"a.txt","target":"old","replacement":"new","replaceAll":true,"expectedRev":"000000000000"});
        let latest = agyrs_core::rev::content_rev(original);
        let failure = apply(&dir, entry.clone()).await;
        assert!(
            failure.is_error
                && failure.text.contains("replaceAll")
                && failure.text.contains(&latest),
            "{}",
            failure.text
        );
        assert_eq!(fs::read_to_string(&path).expect("read"), original);
        entry["expectedRev"] = json!(latest);
        assert!(!apply(&dir, entry).await.is_error);
        assert_eq!(
            fs::read_to_string(&path).expect("read"),
            original.replace("old", "new")
        );
    }
}

#[tokio::test]
async fn patch_reports_unprefixed_blank_context_line_and_tolerates_empty_hunks_array() {
    let dir = TestDir::new("patch-blank-and-empty-hunks");
    let path = dir.path().join("a.txt");
    fs::write(&path, "old\n\nend\n").expect("write");

    // 1. Unprefixed empty line inside a hunk produces an actionable leading-space hint.
    let unprefixed = apply(
        &dir,
        json!({"path": "a.txt", "patch": "@@ -1,3 +1,3 @@\n-old\n+new\n\n end\n"}),
    )
    .await;
    assert!(
        unprefixed.is_error
            && unprefixed.text.contains("[effects: none]")
            && unprefixed.text.contains("unprefixed empty line")
            && unprefixed.text.contains("leading space ' '"),
        "unexpected blank context error: {}",
        unprefixed.text
    );
    assert_eq!(
        fs::read_to_string(&path).expect("unchanged"),
        "old\n\nend\n"
    );

    // 2. Properly prefixed blank context line succeeds alongside default empty `"hunks": []`.
    let ok = apply(
        &dir,
        json!({
            "path": "a.txt",
            "patch": "@@ -1,3 +1,3 @@\n-old\n+new\n \n end\n",
            "hunks": []
        }),
    )
    .await;
    assert!(
        !ok.is_error,
        "patch with empty hunks should succeed: {}",
        ok.text
    );
    assert_eq!(fs::read_to_string(&path).expect("updated"), "new\n\nend\n");

    // 3. Non-empty `hunks` array and non-array corrupted `hunks` remain rejected with `patch`.
    let non_empty = apply(
        &dir,
        json!({
            "path": "a.txt",
            "patch": "@@ -1 +1 @@\n-new\n+again\n",
            "hunks": [{"target": "new", "replacement": "other"}]
        }),
    )
    .await;
    assert!(
        non_empty.is_error && non_empty.text.contains("'patch' is exclusive"),
        "expected exclusivity error: {}",
        non_empty.text
    );

    let corrupted = apply(
        &dir,
        json!({
            "path": "a.txt",
            "patch": "@@ -1 +1 @@\n-new\n+again\n",
            "hunks": true
        }),
    )
    .await;
    assert!(
        corrupted.is_error
            && corrupted
                .text
                .contains("nested argument serialization corruption"),
        "expected corruption error: {}",
        corrupted.text
    );
    assert_eq!(
        fs::read_to_string(&path).expect("still new"),
        "new\n\nend\n"
    );
}
