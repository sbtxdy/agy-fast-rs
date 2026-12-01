//! Regression tests for regex `\1`..`\9` backreferences (Bug #7) and edit failure
//! diagnostics/disambiguation: EOF trailing newline (12a), startLine-only disambiguation (12b),
//! and original-content multi-hunk notes (12c).

use super::{TestDir, default_cfg};
use crate::run_apply_edits;
use serde_json::json;
use std::fs;

#[tokio::test]
async fn regex_backslash_backreferences_expand_safely_and_preserve_paths() {
    let dir = TestDir::new("regex-backslash-backref");
    let file = dir.path().join("sample.js");
    fs::write(
        &file,
        "var count = 5;\nvar limit = 9;\ndir=docs\nwrap(item)\nno_group_target\n",
    )
    .expect("seed sample.js");

    // 1. \1..\9 expand capture groups; \\1 emits literal \1; \\\1 emits \ + group 1;
    //    Windows paths and non-digit escapes are preserved untouched; no-group regex preserves \1.
    let out = run_apply_edits(
        json!({
            "edits": [{
                "path": "sample.js",
                "hunks": [
                    {
                        "target": r"var (\w+) = (\d+);",
                        "replacement": r"let \1 = \2 * 2;",
                        "regex": true,
                        "startLine": 1,
                        "endLine": 1
                    },
                    {
                        "target": r"var (\w+) = (\d+);",
                        "replacement": r"let \\1 = \1 + \2 + \\3;",
                        "regex": true,
                        "startLine": 2,
                        "endLine": 2
                    },
                    {
                        "target": r"dir=(\w+)",
                        "replacement": r"C:\Users\name\foo\bar\\\1|C:\\keep\\path",
                        "regex": true
                    },
                    {
                        "target": r"wrap\((pre_)?(\w+)\)",
                        "replacement": r"[\1|\2]",
                        "regex": true
                    },
                    {
                        "target": r"no_group_target",
                        "replacement": r"C:\1\foo\\2\n",
                        "regex": true
                    }
                ]
            }]
        }),
        dir.path(),
        default_cfg(),
    )
    .await;
    assert!(!out.is_error, "regex backref err: {}", out.text);
    assert_eq!(
        fs::read_to_string(&file).expect("read updated"),
        "let count = 5 * 2;\nlet \\1 = limit + 9 + \\\\3;\nC:\\Users\\name\\foo\\bar\\docs|C:\\\\keep\\\\path\n[|item]\nC:\\1\\foo\\\\2\\n\n"
    );

    // 2. Out-of-range backreference (\3 with only 2 groups) fails cleanly without modifying disk.
    let before_err = fs::read_to_string(&file).expect("read before err");
    let oob = run_apply_edits(
        json!({
            "edits": [{
                "path": "sample.js",
                "hunks": [{
                    "target": r"let (\w+) = (\d+)",
                    "replacement": r"const \1 = \3",
                    "regex": true
                }]
            }]
        }),
        dir.path(),
        default_cfg(),
    )
    .await;
    assert!(oob.is_error, "out-of-range backref must fail");
    assert!(
        oob.text.contains("out-of-range backreference '\\3'")
            && oob.text.contains("2 capture group(s)")
            && oob.text.contains("$1..$2"),
        "unexpected out-of-range backref error: {}",
        oob.text
    );
    assert_eq!(fs::read_to_string(&file).expect("unchanged"), before_err);
}

#[tokio::test]
async fn eof_missing_trailing_newline_reports_clear_diff_and_hint() {
    let dir = TestDir::new("eof-trailing-nl");
    let no_nl_file = dir.path().join("no_nl.txt");
    let orig_no_nl = "a = 1\nb = 2";
    fs::write(&no_nl_file, orig_no_nl).expect("seed no_nl.txt");

    // 1. Unranged target with trailing `\n` on EOF without `\n` explains the mismatch clearly.
    let miss = run_apply_edits(
        json!({
            "edits": [{
                "path": "no_nl.txt",
                "hunks": [{ "target": "b = 2\n", "replacement": "b = 3\n" }]
            }]
        }),
        dir.path(),
        default_cfg(),
    )
    .await;
    assert!(miss.is_error);
    assert!(
        miss.text.contains("Diff L2: trailing newline mismatch")
            && miss.text.contains("<no trailing newline at EOF>")
            && miss.text.contains(
                "Hint: target has a trailing newline ('\\n') but the file ends without a trailing newline at EOF; omit the trailing '\\n' in target."
            ),
        "expected clear EOF newline diagnostic, got: {}",
        miss.text
    );
    assert_eq!(fs::read_to_string(&no_nl_file).expect("unchanged"), orig_no_nl);

    // 2. Bounded range path (`Nearby lines`) also surfaces the EOF trailing newline diff & hint.
    let ranged_miss = run_apply_edits(
        json!({
            "edits": [{
                "path": "no_nl.txt",
                "hunks": [{
                    "target": "b = 2\n",
                    "replacement": "b = 3\n",
                    "startLine": 1,
                    "endLine": 2
                }]
            }]
        }),
        dir.path(),
        default_cfg(),
    )
    .await;
    assert!(ranged_miss.is_error);
    assert!(
        ranged_miss
            .text
            .contains("Diff L2: trailing newline mismatch")
            && ranged_miss
                .text
                .contains("Hint: target has a trailing newline ('\\n')"),
        "expected ranged EOF newline diagnostic, got: {}",
        ranged_miss.text
    );

    // 3. Following the hint (omitting trailing `\n`) succeeds and preserves EOF style.
    let fixed = run_apply_edits(
        json!({
            "edits": [{
                "path": "no_nl.txt",
                "hunks": [{ "target": "b = 2", "replacement": "b = 3" }]
            }]
        }),
        dir.path(),
        default_cfg(),
    )
    .await;
    assert!(!fixed.is_error, "fixed edit failed: {}", fixed.text);
    assert_eq!(fs::read_to_string(&no_nl_file).expect("read"), "a = 1\nb = 3");

    // 4. Extra trailing blank newline at EOF (`\n\n` vs `\n`) emits non-empty Diff + Hint.
    let with_nl_file = dir.path().join("with_nl.txt");
    fs::write(&with_nl_file, "a = 1\nb = 2\n").expect("seed with_nl.txt");
    let extra_nl = run_apply_edits(
        json!({
            "edits": [{
                "path": "with_nl.txt",
                "hunks": [{ "target": "b = 2\n\n", "replacement": "b = 3\n" }]
            }]
        }),
        dir.path(),
        default_cfg(),
    )
    .await;
    assert!(extra_nl.is_error);
    assert!(
        extra_nl.text.contains("extra trailing newline")
            && extra_nl.text.contains("Diff L3: {-\\n-}"),
        "expected extra trailing newline diagnostic, got: {}",
        extra_nl.text
    );
}

#[tokio::test]
async fn start_line_only_disambiguates_multiple_matches_without_weakening_bounded_ranges() {
    let dir = TestDir::new("start-line-disambig");
    let file = dir.path().join("dup.py");
    let orig = "def f():\n    x = 1\n    y = 2\ndef g():\n    x = 1\n    return x\n";
    fs::write(&file, orig).expect("seed dup.py");

    // 1. Without startLine, multiple matches still fail.
    let no_line = run_apply_edits(
        json!({
            "edits": [{
                "path": "dup.py",
                "hunks": [{ "target": "    x = 1", "replacement": "    x = 9" }]
            }]
        }),
        dir.path(),
        default_cfg(),
    )
    .await;
    assert!(no_line.is_error);
    assert!(no_line.text.contains("matched 2 times (lines: 2, 5)"));

    // 2. Bounded startLine + endLine covering both matches STILL fails.
    let bounded = run_apply_edits(
        json!({
            "edits": [{
                "path": "dup.py",
                "hunks": [{
                    "target": "    x = 1",
                    "replacement": "    x = 9",
                    "startLine": 1,
                    "endLine": 6
                }]
            }]
        }),
        dir.path(),
        default_cfg(),
    )
    .await;
    assert!(bounded.is_error);
    assert!(bounded.text.contains("matched 2 times (lines: 2, 5)"));

    // 3. startLine-only exactly on line 2 disambiguates and edits only line 2.
    let exact_line = run_apply_edits(
        json!({
            "edits": [{
                "path": "dup.py",
                "hunks": [{
                    "target": "    x = 1",
                    "replacement": "    x = 20",
                    "startLine": 2
                }]
            }]
        }),
        dir.path(),
        default_cfg(),
    )
    .await;
    assert!(!exact_line.is_error, "startLine=2 err: {}", exact_line.text);
    assert_eq!(
        fs::read_to_string(&file).expect("read after exact"),
        "def f():\n    x = 20\n    y = 2\ndef g():\n    x = 1\n    return x\n"
    );

    // 4. startLine-only before first match picks the first match >= startLine (line 2).
    fs::write(&file, orig).expect("reset dup.py");
    let first_after = run_apply_edits(
        json!({
            "edits": [{
                "path": "dup.py",
                "hunks": [{
                    "target": "    x = 1",
                    "replacement": "    x = 30",
                    "startLine": 1
                }]
            }]
        }),
        dir.path(),
        default_cfg(),
    )
    .await;
    assert!(
        !first_after.is_error,
        "startLine=1 err: {}",
        first_after.text
    );
    assert!(
        first_after.text.contains("first match from L1 at L2"),
        "expected note in summary: {}",
        first_after.text
    );
    assert_eq!(
        fs::read_to_string(&file).expect("read after first_after"),
        "def f():\n    x = 30\n    y = 2\ndef g():\n    x = 1\n    return x\n"
    );

    // 5. Intra-line ambiguity on the chosen startLine still fails cleanly.
    let intra_file = dir.path().join("intra.txt");
    fs::write(&intra_file, "header\nx = 1; x = 1;\nx = 1;\n").expect("seed intra");
    let intra_err = run_apply_edits(
        json!({
            "edits": [{
                "path": "intra.txt",
                "hunks": [{
                    "target": "x = 1",
                    "replacement": "x = 2",
                    "startLine": 2
                }]
            }]
        }),
        dir.path(),
        default_cfg(),
    )
    .await;
    assert!(
        intra_err.is_error,
        "two matches on the same startLine must remain ambiguous: {}",
        intra_err.text
    );

    // 6. regex and ignoreIndentation also disambiguate multiple matches with startLine-only.
    fs::write(&file, orig).expect("reset dup.py for regex");
    let re_disambig = run_apply_edits(
        json!({
            "edits": [{
                "path": "dup.py",
                "hunks": [{
                    "target": r"x = (\d+)",
                    "replacement": r"x = ${1}0",
                    "regex": true,
                    "startLine": 2
                }]
            }]
        }),
        dir.path(),
        default_cfg(),
    )
    .await;
    assert!(
        !re_disambig.is_error,
        "regex startLine err: {}",
        re_disambig.text
    );
    assert_eq!(
        fs::read_to_string(&file).expect("read after regex disambig"),
        "def f():\n    x = 10\n    y = 2\ndef g():\n    x = 1\n    return x\n"
    );

    fs::write(&file, orig).expect("reset dup.py for ignoreIndentation");
    let indent_disambig = run_apply_edits(
        json!({
            "edits": [{
                "path": "dup.py",
                "hunks": [{
                    "target": "x = 1",
                    "replacement": "x = 55",
                    "ignoreIndentation": true,
                    "startLine": 2
                }]
            }]
        }),
        dir.path(),
        default_cfg(),
    )
    .await;
    assert!(
        !indent_disambig.is_error,
        "ignoreIndentation startLine err: {}",
        indent_disambig.text
    );
    assert_eq!(
        fs::read_to_string(&file).expect("read final dup.py"),
        "def f():\n    x = 55\n    y = 2\ndef g():\n    x = 1\n    return x\n"
    );
}

#[tokio::test]
async fn multi_hunk_diagnostics_explain_original_content_matching_and_merge_advice() {
    let dir = TestDir::new("multi-hunk-orig-note");
    let file = dir.path().join("chain.rs");
    let orig = "fn main() {\n    let a = 1;\n    let b = 2;\n    let c = 3;\n    let outside = 99;\n}\n";
    fs::write(&file, orig).expect("seed chain.rs");

    // 1. Hunk #2 targets text introduced by Hunk #1's replacement -> explains non-sequential matching.
    let chained = run_apply_edits(
        json!({
            "edits": [{
                "path": "chain.rs",
                "hunks": [
                    { "target": "let a = 1;", "replacement": "let a = 10;" },
                    { "target": "let a = 10;", "replacement": "let a = 20;" }
                ]
            }]
        }),
        dir.path(),
        default_cfg(),
    )
    .await;
    assert!(chained.is_error);
    assert!(
        chained.text.contains(
            "Note: all hunks match against the original file content (not sequentially); merge dependent edits into a single hunk."
        ),
        "expected non-sequential hunk note, got: {}",
        chained.text
    );
    assert_eq!(fs::read_to_string(&file).expect("unchanged"), orig);

    // 2. Cross-boundary match spanning Hunk #1 replacement and adjacent original line also triggers note.
    let cross_boundary = run_apply_edits(
        json!({
            "edits": [{
                "path": "chain.rs",
                "hunks": [
                    { "target": "let a = 1;", "replacement": "let a = 10;" },
                    { "target": "    let a = 10;\n    let b = 2;", "replacement": "    let ab = 12;" }
                ]
            }]
        }),
        dir.path(),
        default_cfg(),
    )
    .await;
    assert!(cross_boundary.is_error);
    assert!(
        cross_boundary.text.contains(
            "Note: all hunks match against the original file content (not sequentially); merge dependent edits into a single hunk."
        ),
        "expected cross-boundary note, got: {}",
        cross_boundary.text
    );

    // 3. Regex Hunk #2 matching Hunk #1 replacement also triggers note.
    let regex_chain = run_apply_edits(
        json!({
            "edits": [{
                "path": "chain.rs",
                "hunks": [
                    { "target": "let a = 1;", "replacement": "let alpha_new = 10;" },
                    { "target": r"let (alpha_new) = \d+;", "replacement": r"let \1 = 20;", "regex": true }
                ]
            }]
        }),
        dir.path(),
        default_cfg(),
    )
    .await;
    assert!(regex_chain.is_error);
    assert!(
        regex_chain.text.contains(
            "Note: all hunks match against the original file content (not sequentially); merge dependent edits into a single hunk."
        ),
        "expected regex chain note, got: {}",
        regex_chain.text
    );

    // 4. Unrelated missing target and outside-range original text must NOT falsely trigger the note.
    let unrelated = run_apply_edits(
        json!({
            "edits": [{
                "path": "chain.rs",
                "hunks": [
                    { "target": "let a = 1;", "replacement": "let a = 10;" },
                    { "target": "does_not_exist_anywhere", "replacement": "x" },
                    { "target": "let outside = 99;", "replacement": "let outside = 100;", "startLine": 1, "endLine": 3 }
                ]
            }]
        }),
        dir.path(),
        default_cfg(),
    )
    .await;
    assert!(unrelated.is_error);
    assert!(
        !unrelated.text.contains("not sequentially"),
        "unrelated miss/outside-range must not emit sequential-hunk note: {}",
        unrelated.text
    );

    // 5. Overlapping hunks include original-content + merge single hunk advice.
    let overlap = run_apply_edits(
        json!({
            "edits": [{
                "path": "chain.rs",
                "hunks": [
                    { "target": "    let a = 1;\n    let b = 2;", "replacement": "    let x = 1;" },
                    { "target": "    let b = 2;", "replacement": "    let y = 2;" }
                ]
            }]
        }),
        dir.path(),
        default_cfg(),
    )
    .await;
    assert!(overlap.is_error);
    assert!(
        overlap.text.contains("overlap")
            && overlap.text.contains(
                "Note: all hunks match against the original file content; merge overlapping edits into a single hunk."
            ),
        "expected overlap merge note, got: {}",
        overlap.text
    );
    assert_eq!(fs::read_to_string(&file).expect("unchanged"), orig);
}
