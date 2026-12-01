//! Phase 1.5 syntax preflight and Phase 3 inline verify log compaction tests.

use super::{TestDir, default_cfg, run_with_syntax};
use crate::{EditsRuntimeConfig, run_apply_edits};
use agyrs_core::encoding::{DetectedEncoding, encode_text_buffer};
use agyrs_core::process::find_windows_git_bash;
use agyrs_verify::{prepare_compact_command_output, render_prepared_to_bytes};
use serde_json::json;
use std::fs;

#[tokio::test]
async fn two_mb_noisy_verify_log_is_compacted_preserving_errors_and_exit_code() {
    let dir = TestDir::new("verify-2mb");
    let src = dir.path().join("lib.rs");
    fs::write(&src, "pub fn answer() -> u32 { 41 }\n").expect("write src");

    // Build a > 2 MiB noisy log with critical error/FAIL/panic/file:line entries embedded.
    let mut noisy = String::with_capacity(2_200_000);
    for i in 0..24_000 {
        noisy.push_str(&format!(
            "Compiling noise-crate-{i:05} v0.1.0 (padding padding padding padding padding padding)\n"
        ));
    }
    noisy.push_str("thread 'worker_tests::parse' panicked at src/parser.rs:142:9:\n");
    noisy.push_str("error[E0308]: mismatched types in src/parser.rs:142:9\n");
    noisy.push_str("FAIL: integration suite assertion failed\n");
    for i in 0..6_000 {
        noisy.push_str(&format!(
            "test unit_suite::case_{i:04} ... ok (padding padding padding padding padding)\n"
        ));
    }
    noisy.push_str("test result: FAILED. 5999 passed; 1 failed; 0 ignored\n");
    assert!(noisy.len() > 2 * 1024 * 1024);

    // 1. Direct compactor unit check on >2 MiB log
    let prepared = prepare_compact_command_output(&noisy, "", Some(7), false, None);
    let compact = render_prepared_to_bytes(&prepared, 800, 800);
    assert!(compact.chars().count() <= 800);
    assert!(compact.len() <= 800);
    assert!(
        compact.contains("panicked at src/parser.rs:142:9")
            || compact.contains("error[E0308]")
            || compact.contains("test result: FAILED"),
        "critical failure diagnostics missing from compacted output:\n{compact}"
    );

    // 2. End-to-end run_apply_edits with real verify command outputting >2 MiB and exiting 7
    fs::write(dir.path().join("big.log"), &noisy).expect("write big.log");
    let verify_cmd = if cfg!(windows) && find_windows_git_bash().is_none() {
        "type big.log && exit /b 7"
    } else {
        "cat big.log && exit 7"
    };
    let cfg = EditsRuntimeConfig {
        inline_max_bytes: 2_400,
        call_timeout_secs: 30,
        workspace_engine: None,
    };
    let out = run_apply_edits(
        json!({
            "edits": [{
                "path": "lib.rs",
                "hunks": [{ "target": "41", "replacement": "42" }]
            }],
            "verify": verify_cmd,
            "maxVerifyChars": 700
        }),
        dir.path(),
        cfg,
    )
    .await;

    assert!(
        !out.is_error,
        "committed edit with non-zero verify must keep is_error = false (status reported inline)"
    );
    assert!(out.text.len() <= cfg.inline_max_bytes);
    assert!(
        out.text.contains("FAIL (exit 7)"),
        "expected real exit code 7 in badge: {}",
        out.text
    );
    assert!(
        out.text.contains("src/parser.rs:142:9") || out.text.contains("test result: FAILED"),
        "expected compacted failure diagnostic in verify output: {}",
        out.text
    );
}

#[tokio::test]
async fn syntax_check_strict_blocks_writes_and_best_effort_skips_only_bad_files() {
    let dir = TestDir::new("syntax-strict");
    let good_path = dir.path().join("good.rs");
    let bad_path = dir.path().join("bad.rs");
    let orig_good = "fn good() {\n    let a = 1;\n}\n";
    let orig_bad = "fn bad() {\n    let b = 2;\n}\n";
    fs::write(&good_path, orig_good).expect("write good");
    fs::write(&bad_path, orig_bad).expect("write bad");

    // 1. Invalid syntaxCheck argument rejected in Phase 0
    let invalid = run_with_syntax(
        json!({
            "syntaxCheck": "bogus",
            "edits": [{ "path": "good.rs", "hunks": [{ "target": "a = 1", "replacement": "a = 2" }] }]
        }),
        &dir,
        default_cfg(),
    )
    .await;
    assert!(invalid.is_error);
    assert!(
        invalid.text.contains("Invalid 'syntaxCheck' value")
            && invalid
                .text
                .contains(r#"expected "off", "warn", or "strict""#),
        "unexpected invalid syntaxCheck error: {}",
        invalid.text
    );

    // 2. strict + bestEffort=false aborts entire batch with 0 files modified
    let strict_fail = run_with_syntax(
        json!({
            "syntaxCheck": "strict",
            "edits": [
                { "path": "good.rs", "hunks": [{ "target": "let a = 1;", "replacement": "let a = 10;" }] },
                { "path": "bad.rs", "hunks": [{ "target": "    let b = 2;\n}", "replacement": "    let b = 20;" }] }
            ]
        }),
        &dir,
        default_cfg(),
    )
    .await;
    assert!(strict_fail.is_error);
    assert!(
        strict_fail
            .text
            .contains("Syntax check failed (strict) [effects: none]:"),
        "expected strict header: {}",
        strict_fail.text
    );
    assert!(
        strict_fail.text.contains("bad.rs:1:1 [missing }]"),
        "expected diagnostic location: {}",
        strict_fail.text
    );
    assert_eq!(fs::read_to_string(&good_path).expect("good"), orig_good);
    assert_eq!(fs::read_to_string(&bad_path).expect("bad"), orig_bad);

    // 3. strict also catches syntax errors during dryRun
    let dry_fail = run_with_syntax(
        json!({
            "dryRun": true,
            "syntaxCheck": "strict",
            "edits": [{ "path": "bad.rs", "hunks": [{ "target": "let b = 2;", "replacement": "let b = SYNTAX_ERR;" }] }]
        }),
        &dir,
        default_cfg(),
    )
    .await;
    assert!(dry_fail.is_error);
    assert!(
        dry_fail
            .text
            .contains("Syntax check failed (strict) [effects: none]:")
    );

    // 4. strict + bestEffort=true commits good.rs and skips bad.rs
    let partial = run_with_syntax(
        json!({
            "syntaxCheck": "strict",
            "bestEffort": true,
            "edits": [
                { "path": "good.rs", "hunks": [{ "target": "let a = 1;", "replacement": "let a = 10;" }] },
                { "path": "bad.rs", "hunks": [{ "target": "    let b = 2;\n}", "replacement": "    let b = 20;" }] }
            ]
        }),
        &dir,
        default_cfg(),
    )
    .await;
    assert!(partial.is_error);
    assert!(
        partial.text.contains("Partial edit applied"),
        "expected partial summary: {}",
        partial.text
    );
    assert!(partial.text.contains("bad.rs:1:1 [missing }]"));
    assert_eq!(
        fs::read_to_string(&good_path).expect("good after partial"),
        "fn good() {\n    let a = 10;\n}\n"
    );
    assert_eq!(
        fs::read_to_string(&bad_path).expect("bad after partial"),
        orig_bad
    );

    // 5. UTF-16LE BOM file is properly decoded for syntaxCheck
    let utf16_path = dir.path().join("win_code.rs");
    let orig_utf16 = encode_text_buffer(
        "fn win() {\r\n    let ok = 1;\r\n}\r\n",
        DetectedEncoding::Utf16Le,
        true,
    );
    fs::write(&utf16_path, &orig_utf16).expect("write utf16");
    let utf16_fail = run_with_syntax(
        json!({
            "syntaxCheck": "strict",
            "edits": [{ "path": "win_code.rs", "hunks": [{ "target": "let ok = 1;", "replacement": "let bad = SYNTAX_ERR;" }] }]
        }),
        &dir,
        default_cfg(),
    )
    .await;
    assert!(utf16_fail.is_error);
    assert!(utf16_fail.text.contains("win_code.rs:2:1 [syntax_error]"));
    assert_eq!(fs::read(&utf16_path).expect("read utf16"), orig_utf16);

    // 6. Rename changing extension (.txt -> .rs) checks syntax against destination path
    let draft_path = dir.path().join("draft.txt");
    fs::write(
        &draft_path,
        "fn promoted() {\n    let broken = SYNTAX_ERR;\n}\n",
    )
    .expect("write draft");
    let ren_fail = run_with_syntax(
        json!({
            "syntaxCheck": "strict",
            "edits": [{ "path": "draft.txt", "renameTo": "promoted.rs" }]
        }),
        &dir,
        default_cfg(),
    )
    .await;
    assert!(ren_fail.is_error);
    assert!(ren_fail.text.contains("promoted.rs:2:1 [syntax_error]"));
    assert!(draft_path.exists());
    assert!(!dir.path().join("promoted.rs").exists());
}

#[tokio::test]
async fn syntax_check_warn_and_off_modes_preserve_output_budget() {
    let dir = TestDir::new("syntax-warn-off");
    let file = dir.path().join("warn.rs");
    let clean = "fn main() {\n    let x = 1;\n}\n";
    let warn_edits = json!([{
        "path": "warn.rs",
        "hunks": [{ "target": "let x = 1;", "replacement": "let x = SYNTAX_ERR;" }]
    }]);

    // 1. Default mode with analyzer is Warn: writes to disk and appends Syntax warnings
    fs::write(&file, clean).expect("seed clean");
    let warn_default = run_with_syntax(json!({ "edits": warn_edits }), &dir, default_cfg()).await;
    assert!(
        !warn_default.is_error,
        "unexpected err: {}",
        warn_default.text
    );
    assert!(
        warn_default.text.starts_with("Applied edits to 1 file(s):"),
        "first line broken: {}",
        warn_default.text
    );
    assert!(
        warn_default.text.contains(
            "Syntax warnings (1 issue(s)):\n- warn.rs:2:1 [syntax_error]: let x = SYNTAX_ERR;"
        ),
        "missing syntax warning block: {}",
        warn_default.text
    );
    assert!(
        fs::read_to_string(&file)
            .expect("read")
            .contains("SYNTAX_ERR")
    );

    // 2. Warn with showDiff + tight byte budget preserves first line and Syntax warnings
    fs::write(&file, clean).expect("reset clean");
    let tight_cfg = EditsRuntimeConfig {
        inline_max_bytes: 500,
        call_timeout_secs: 30,
        workspace_engine: None,
    };
    let warn_diff = run_with_syntax(
        json!({ "syntaxCheck": true, "showDiff": true, "edits": warn_edits }),
        &dir,
        tight_cfg,
    )
    .await;
    assert!(!warn_diff.is_error, "warn_diff err: {}", warn_diff.text);
    assert!(warn_diff.text.len() <= tight_cfg.inline_max_bytes);
    assert!(warn_diff.text.starts_with("Applied edits to 1 file(s):"));
    assert!(
        warn_diff.text.contains("Syntax warnings (1 issue(s)):"),
        "warnings dropped under diff budget: {}",
        warn_diff.text
    );

    // 3. Warn with inline verify preserves first line, PASS badge, and Syntax warnings within budget
    fs::write(&file, clean).expect("reset clean");
    let verify_cfg = EditsRuntimeConfig {
        inline_max_bytes: 800,
        call_timeout_secs: 30,
        workspace_engine: None,
    };
    let warn_verify = run_with_syntax(
        json!({ "syntaxCheck": "warn", "verify": "echo warn-verify-ok", "edits": warn_edits }),
        &dir,
        verify_cfg,
    )
    .await;
    assert!(
        !warn_verify.is_error,
        "warn_verify err: {}",
        warn_verify.text
    );
    assert!(warn_verify.text.len() <= verify_cfg.inline_max_bytes);
    assert!(warn_verify.text.starts_with("Applied edits to 1 file(s):"));
    assert!(warn_verify.text.contains("Verify [PASS"));
    assert!(
        warn_verify.text.contains("Syntax warnings (1 issue(s)):"),
        "warnings dropped under verify budget: {}",
        warn_verify.text
    );

    // 4. Warn with dryRun surfaces warnings without touching disk or breaking Dry run header
    fs::write(&file, clean).expect("reset clean");
    let warn_dry = run_with_syntax(
        json!({ "dryRun": true, "syntaxCheck": "warn", "edits": warn_edits }),
        &dir,
        default_cfg(),
    )
    .await;
    assert!(!warn_dry.is_error);
    assert!(warn_dry.text.starts_with("Dry run validated 1 file(s)"));
    assert!(warn_dry.text.contains("Syntax warnings (1 issue(s)):"));
    assert_eq!(fs::read_to_string(&file).expect("unchanged"), clean);

    // 5. Off mode ("off" and false) emits no syntax warnings
    let off_str = run_with_syntax(
        json!({ "syntaxCheck": "off", "edits": warn_edits }),
        &dir,
        default_cfg(),
    )
    .await;
    assert!(!off_str.is_error);
    assert!(!off_str.text.contains("Syntax warnings"));

    fs::write(&file, clean).expect("reset clean");
    let off_bool = run_with_syntax(
        json!({ "syntaxCheck": false, "edits": warn_edits }),
        &dir,
        default_cfg(),
    )
    .await;
    assert!(!off_bool.is_error);
    assert!(!off_bool.text.contains("Syntax warnings"));
}

#[tokio::test]
async fn syntax_check_delta_avoids_false_positives_on_preexisting_errors() {
    let dir = TestDir::new("syntax-delta");
    let file = dir.path().join("legacy.rs");
    let orig = "fn a() {}\nlet ok = 1;\nlet broken = SYNTAX_ERR_OLD;\n";
    fs::write(&file, orig).expect("write legacy");

    // 1. Clean edit shifting pre-existing syntax error to another line must NOT trigger strict failure
    let clean_edit = run_with_syntax(
        json!({
            "syntaxCheck": "strict",
            "edits": [{
                "path": "legacy.rs",
                "hunks": [{ "target": "fn a() {}", "replacement": "fn a() {\n    let added = 0;\n}" }]
            }]
        }),
        &dir,
        default_cfg(),
    )
    .await;
    assert!(
        !clean_edit.is_error,
        "pre-existing error must not fail delta check: {}",
        clean_edit.text
    );
    assert!(!clean_edit.text.contains("Syntax warnings"));

    // 2. Adding a duplicate error increases multiset count (1 -> 2) and reports only the 1 net-new issue
    let dup_err = run_with_syntax(
        json!({
            "syntaxCheck": "strict",
            "edits": [{
                "path": "legacy.rs",
                "hunks": [{ "target": "let ok = 1;", "replacement": "let ok = 1;\nlet broken = SYNTAX_ERR_OLD;" }]
            }]
        }),
        &dir,
        default_cfg(),
    )
    .await;
    assert!(dup_err.is_error);
    assert!(
        dup_err
            .text
            .contains("Syntax check failed (strict) [effects: none]:")
    );
    assert_eq!(
        dup_err.text.matches("[syntax_error]").count(),
        1,
        "expected only 1 net-new error, got: {}",
        dup_err.text
    );

    // 3. Adding a distinct new error in warn mode warns ONLY about the new error
    let new_err = run_with_syntax(
        json!({
            "syntaxCheck": "warn",
            "edits": [{
                "path": "legacy.rs",
                "hunks": [{ "target": "let ok = 1;", "replacement": "let ok = SYNTAX_ERR_NEW;" }]
            }]
        }),
        &dir,
        default_cfg(),
    )
    .await;
    assert!(!new_err.is_error);
    assert!(
        new_err.text.contains("Syntax warnings (1 issue(s)):"),
        "expected 1 net-new warning: {}",
        new_err.text
    );
    assert!(new_err.text.contains("SYNTAX_ERR_NEW"));
    assert!(!new_err.text.contains("SYNTAX_ERR_OLD"));
}
