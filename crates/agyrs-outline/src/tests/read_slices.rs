use super::{TempWorkspace, block_on};
use crate::{parse_read_slices_from_json, run_read_slices};
use agyrs_core::encoding::{DetectedEncoding, encode_text_buffer};
use agyrs_core::{ToolOutput, ToolRuntimeConfig, rev::content_rev};
use serde_json::{Value, json};

fn read(ws: &TempWorkspace, args: Value) -> ToolOutput {
    block_on(run_read_slices(args, &ws.dir, ToolRuntimeConfig::default()))
}

#[test]
fn mixed_ranges_merge_gap_lines_and_keep_original_priority() {
    let ws = TempWorkspace::new("read-mixed");
    ws.write(
        "a",
        "one\r\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten",
    );
    ws.write("b", "first\nsecond");
    let out = read(
        &ws,
        json!({"slices":[
        {"path":"a","line":9,"radius":0},{"path":"b","line":2,"radius":0},
        {"path":"./a","startLine":1,"endLine":1},{"path":"a","line":4,"radius":0}]}),
    );
    assert!(!out.is_error, "{}", out.text);
    let expected_rev = content_rev("one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten");
    assert!(
        out.text
            .contains(&format!("== a [rev:{expected_rev}, 10L] ==")),
        "{}",
        out.text
    );
    assert!(
        out.text.contains("L1-L4 (L1-L1, around L4)"),
        "{}",
        out.text
    );
    assert!(out.text.contains(" 3 | three\n>4 | four"), "{}", out.text);
    assert!(out.text.find(">9 | nine") < out.text.find(">2 | second"));
    assert!(out.text.find(">2 | second") < out.text.find(" 1 | one"));
}

#[test]
fn revision_is_identical_for_bom_crlf_utf16_and_gb18030() {
    let ws = TempWorkspace::new("read-encoding");
    let body = "你好\r\n終\n";
    for (i, encoding) in [
        DetectedEncoding::Utf8,
        DetectedEncoding::Utf16Le,
        DetectedEncoding::Utf16Be,
        DetectedEncoding::Gb18030,
    ]
    .into_iter()
    .enumerate()
    {
        let path = format!("file{i}.txt");
        ws.write_bytes(
            &path,
            &encode_text_buffer(body, encoding, encoding != DetectedEncoding::Gb18030),
        );
        let out = read(&ws, json!({"slices":[{"path":path,"line":2}]}));
        assert!(
            !out.is_error
                && out.text.contains(&content_rev("你好\n終\n"))
                && out.text.contains(">2 | 終"),
            "{}",
            out.text
        );
    }
}

#[test]
fn qualified_symbol_selects_body_and_context() {
    let ws = TempWorkspace::new("read-symbol");
    ws.write("x.ts","class A {\n  foo() {\n    return 1;\n  }\n}\nclass B {\n  foo() {\n    return 2;\n  }\n}\n");
    for symbol in ["B::foo", "B.foo"] {
        let out = read(
            &ws,
            json!({"slices":[{"path":"x.ts","symbol":symbol,"contextLines":1}]}),
        );
        assert!(
            !out.is_error
                && out.text.contains("return 2")
                && out.text.contains("class B")
                && !out.text.contains("return 1"),
            "{}",
            out.text
        );
    }
    let out = read(&ws, json!({"slices":[{"path":"x.ts","symbol":"foo"}]}));
    assert!(out.is_error && out.text.contains("ambiguous"));
}

#[test]
fn cold_stream_validates_entire_file_and_hashes_across_chunk_boundaries() {
    let ws = TempWorkspace::new("read-stream");
    let normalized = format!("{}\n{}\nlast\n", "x".repeat(32767), "字".repeat(750_000));
    let raw = normalized.replacen('\n', "\r\n", 1);
    ws.write("large.txt", &raw);
    let out = read(
        &ws,
        json!({"slices":[{"path":"large.txt","line":3,"radius":0}]}),
    );
    assert!(
        !out.is_error
            && out.text.contains(&content_rev(&normalized))
            && out.text.contains(">3 | last"),
        "{}",
        out.text
    );
    ws.write("large.txt", &format!("{raw}\0"));
    let bad = read(
        &ws,
        json!({"slices":[{"path":"large.txt","startLine":1,"endLine":1}]}),
    );
    assert!(bad.is_error && bad.text.contains("NUL"));
}

#[test]
fn truncation_is_line_aligned_and_matches_resume_position() {
    let ws = TempWorkspace::new("read-limit");
    let source = (1..60)
        .map(|n| format!("abc-你好-{n}\n"))
        .collect::<String>();
    ws.write("long", &source);
    let out = read(
        &ws,
        json!({"slices":[{"path":"long","startLine":1,"endLine":99}],"maxChars":300}),
    );
    assert!(
        !out.is_error && out.text.chars().count() <= 300,
        "{}",
        out.text
    );
    let next = out
        .text
        .rsplit_once("startLine=")
        .expect("continuation")
        .1
        .trim_end_matches(']')
        .parse::<usize>()
        .expect("line");
    assert!(next > 1 && next < 60);
    assert!(out.text.contains(&format!(" | abc-你好-{}\n", next - 1)));
    assert!(!out.text.contains(&format!(" | abc-你好-{next}\n")));
}

#[test]
fn cached_lossy_text_cannot_supply_an_edit_revision() {
    use agyrs_core::workspace::{FileFingerprint, WorkspaceEngine};
    use std::sync::Arc;
    let ws = TempWorkspace::new("lossy-cache");
    ws.write_bytes("bad.rs", b"abc\xff");
    let path = agyrs_core::paths::canonicalize_best_effort(&ws.dir.join("bad.rs"));
    let engine = WorkspaceEngine::global();
    engine.ast_cache().put_outline_canonical(
        &path,
        FileFingerprint::from_path(&path).expect("fingerprint"),
        Arc::from("abc\u{fffd}"),
        Arc::new(Vec::new()),
    );
    let cfg = ToolRuntimeConfig {
        workspace_engine: Some(engine),
        ..ToolRuntimeConfig::default()
    };
    let out = block_on(run_read_slices(
        json!({"slices":[{"path":"bad.rs","line":1}]}),
        &ws.dir,
        cfg,
    ));
    assert!(out.is_error, "{}", out.text);
}

#[test]
fn invalid_selector_combinations_and_bounds_fail_clearly() {
    for item in [
        json!({"line":1,"symbol":"f"}),
        json!({"line":1,"radius":101}),
        json!({"startLine":1}),
        json!({"line":0}),
        json!({"line":2,"contextLines":3}),
        json!({"startLine":2,"endLine":1}),
    ] {
        let mut item = item;
        item["path"] = json!("a");
        let error =
            parse_read_slices_from_json(&json!({"slices":[item]})).expect_err("invalid selector");
        assert!(error.text.contains("slices[0]"), "{}", error.text);
    }
}
