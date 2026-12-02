//! Tests for `quick_outline` line-range filtering (`startLine` / `endLine`),
//! wide-container ancestor preservation, pagination footers, and directory rejection.

use super::{TempWorkspace, block_on};
use crate::{OutlineRuntimeConfig, parse_quick_outline_from_json, run_quick_outline};
use serde_json::json;

#[test]
fn line_range_filters_overlapping_symbols_and_keeps_wide_container_as_ancestor_only() {
    let ws = TempWorkspace::new("line_range_container");
    let src = "\
pub struct BigServer {
    pub host: String,
    pub port: u16,
}

impl BigServer {
    // padding lines for gap test (L7..L10)
    // gap line 8
    // gap line 9
    // gap line 10

    pub fn early_one(&self) -> usize {
        let early_marker = 1;
        early_marker
    }

    pub fn boundary_span(&self) -> usize {
        let boundary_marker = 2;
        boundary_marker
    }

    /// Middle target A.
    pub fn mid_alpha(&self, x: usize) -> usize {
        let mid_alpha_marker = x + 3;
        mid_alpha_marker
    }

    /// Middle target B.
    pub fn mid_beta(&self, y: usize) -> usize {
        let mid_beta_marker = y + 4;
        mid_beta_marker
    }

    pub fn late_tail(&self) -> usize {
        let late_marker = 5;
        late_marker
    }
}
";
    ws.write("server.rs", src);
    let cfg = OutlineRuntimeConfig::default();

    // 1. Standard mode: L19-L31 overlaps boundary_span (L17-L20), mid_alpha (L22-L26),
    // and mid_beta (L28-L32). Wide `impl BigServer` (decl at L6) stays as structural ancestor.
    let std_out = block_on(run_quick_outline(
        json!({ "paths": ["server.rs"], "startLine": 19, "endLine": 31 }),
        &ws.dir,
        cfg,
    ));
    assert!(!std_out.is_error, "unexpected error: {}", std_out.text);
    assert!(
        std_out.text.contains("L19-L31)"),
        "expected range in header:\n{}",
        std_out.text
    );
    assert!(
        std_out.text.contains("[impl] BigServer"),
        "{}",
        std_out.text
    );
    assert!(std_out.text.contains("boundary_span"), "{}", std_out.text);
    assert!(std_out.text.contains("mid_alpha"), "{}", std_out.text);
    assert!(std_out.text.contains("mid_beta"), "{}", std_out.text);
    assert!(!std_out.text.contains("early_one"), "{}", std_out.text);
    assert!(!std_out.text.contains("late_tail"), "{}", std_out.text);
    assert!(
        !std_out.text.contains("struct] BigServer"),
        "{}",
        std_out.text
    );

    // 2. IncludeBody mode: only in-range methods are expanded, NOT the entire `impl BigServer` block.
    let body_out = block_on(run_quick_outline(
        json!({
            "paths": ["server.rs"],
            "startLine": 22,
            "endLine": 32,
            "includeBody": true
        }),
        &ws.dir,
        cfg,
    ));
    assert!(!body_out.is_error, "unexpected error: {}", body_out.text);
    assert!(
        body_out.text.contains("mid_alpha_marker"),
        "{}",
        body_out.text
    );
    assert!(
        body_out.text.contains("mid_beta_marker"),
        "{}",
        body_out.text
    );
    assert!(!body_out.text.contains("early_marker"), "{}", body_out.text);
    assert!(!body_out.text.contains("late_marker"), "{}", body_out.text);
    assert!(
        !body_out.text.contains("impl BigServer {"),
        "wide ancestor container must not drag whole block into includeBody:\n{}",
        body_out.text
    );

    // 3. Signatures mode: wide ancestor renders concisely; matched methods keep docs & signatures.
    let sig_out = block_on(run_quick_outline(
        json!({
            "paths": ["server.rs"],
            "startLine": 22,
            "endLine": 26,
            "signatures": true
        }),
        &ws.dir,
        cfg,
    ));
    assert!(!sig_out.is_error, "unexpected error: {}", sig_out.text);
    assert!(
        sig_out.text.contains("Middle target A."),
        "{}",
        sig_out.text
    );
    assert!(
        sig_out
            .text
            .contains("pub fn mid_alpha(&self, x: usize) -> usize"),
        "{}",
        sig_out.text
    );
    assert!(!sig_out.text.contains("mid_beta"), "{}", sig_out.text);

    // 4. Names view on a file with line range lists matched nested methods and shows range in header.
    let names_out = block_on(run_quick_outline(
        json!({
            "paths": ["server.rs"],
            "view": "names",
            "startLine": 22,
            "endLine": 32
        }),
        &ws.dir,
        cfg,
    ));
    assert!(!names_out.is_error, "unexpected error: {}", names_out.text);
    assert!(names_out.text.contains("L22-L32)"), "{}", names_out.text);
    assert!(
        names_out.text.contains("BigServer.mid_alpha"),
        "{}",
        names_out.text
    );
    assert!(
        names_out.text.contains("BigServer.mid_beta"),
        "{}",
        names_out.text
    );
    assert!(!names_out.text.contains("early_one"), "{}", names_out.text);

    // 5. Gap inside wide container (L8-L10 has no methods): retains `impl BigServer` as anchor.
    let gap_out = block_on(run_quick_outline(
        json!({ "paths": ["server.rs"], "startLine": 8, "endLine": 10 }),
        &ws.dir,
        cfg,
    ));
    assert!(!gap_out.is_error, "unexpected error: {}", gap_out.text);
    assert!(
        gap_out.text.contains("[impl] BigServer"),
        "{}",
        gap_out.text
    );
    assert!(!gap_out.text.contains("early_one"), "{}", gap_out.text);
}

fn extract_start_line_hint(text: &str) -> Option<usize> {
    let idx = text.find("startLine=")?;
    let rest = &text[idx + "startLine=".len()..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse::<usize>().ok()
}

#[test]
fn line_range_pagination_footers_guide_next_start_line_for_top_level_and_nested() {
    let ws = TempWorkspace::new("line_range_paging");

    // A. Many top-level mixed public/private functions overflowing a tight budget.
    let mut top_src = String::new();
    for i in 0..60 {
        let vis = if i % 5 == 0 { "pub " } else { "" };
        top_src.push_str(&format!(
            "{vis}fn top_handler_{i:02}() {{\n    let x = {i};\n}}\n"
        ));
    }
    ws.write("many_top.rs", &top_src);

    let cap = 650usize;
    let cfg = OutlineRuntimeConfig::with_inline_max_bytes(cap);

    // Unfiltered overflow uses exported-priority sampling and advertises startLine/endLine.
    let initial = block_on(run_quick_outline(
        json!({ "paths": ["many_top.rs"], "maxChars": cap }),
        &ws.dir,
        cfg,
    ));
    assert!(!initial.is_error, "{}", initial.text);
    assert!(initial.text.len() <= cap);
    assert!(
        initial.text.contains("startLine/endLine") || initial.text.contains("omitted"),
        "expected omission footer:\n{}",
        initial.text
    );

    // Sequential pagination starting from startLine=1 skips exported-priority jumping and gives exact next startLine.
    let page1 = block_on(run_quick_outline(
        json!({ "paths": ["many_top.rs"], "startLine": 1, "maxChars": cap }),
        &ws.dir,
        cfg,
    ));
    assert!(!page1.is_error, "{}", page1.text);
    assert!(page1.text.len() <= cap);
    assert!(page1.text.contains("L1+)"), "{}", page1.text);
    assert!(page1.text.contains("top_handler_00"), "{}", page1.text);
    assert!(
        page1.text.contains("top_handler_01"),
        "startLine paging must be sequential, not exported-priority:\n{}",
        page1.text
    );
    let next_start = extract_start_line_hint(&page1.text)
        .unwrap_or_else(|| panic!("expected startLine=<N> hint in page1:\n{}", page1.text));
    assert!(next_start > 1, "next startLine must advance: {next_start}");

    let page2 = block_on(run_quick_outline(
        json!({ "paths": ["many_top.rs"], "startLine": next_start, "maxChars": cap }),
        &ws.dir,
        cfg,
    ));
    assert!(!page2.is_error, "{}", page2.text);
    assert!(page2.text.len() <= cap);
    assert!(
        !page2.text.contains("top_handler_00"),
        "page2 must advance past page1:\n{}",
        page2.text
    );

    // B. Single monolithic `impl` with 60 nested methods overflowing budget.
    let mut giant_impl = String::from("pub struct Monolith;\nimpl Monolith {\n");
    for i in 0..60 {
        giant_impl.push_str(&format!(
            "    pub fn method_{i:02}(&self) -> usize {{\n        {i}\n    }}\n"
        ));
    }
    giant_impl.push_str("}\n");
    ws.write("monolith.rs", &giant_impl);

    let nested_page1 = block_on(run_quick_outline(
        json!({ "paths": ["monolith.rs"], "maxChars": cap }),
        &ws.dir,
        cfg,
    ));
    assert!(!nested_page1.is_error, "{}", nested_page1.text);
    assert!(nested_page1.text.len() <= cap);
    assert!(
        nested_page1.text.contains("method_00"),
        "{}",
        nested_page1.text
    );
    let nested_next = extract_start_line_hint(&nested_page1.text).unwrap_or_else(|| {
        panic!(
            "expected nested startLine=<N> pagination hint:\n{}",
            nested_page1.text
        )
    });
    assert!(nested_next > 3, "nested next startLine={nested_next}");

    let nested_page2 = block_on(run_quick_outline(
        json!({ "paths": ["monolith.rs"], "startLine": nested_next, "maxChars": cap }),
        &ws.dir,
        cfg,
    ));
    assert!(!nested_page2.is_error, "{}", nested_page2.text);
    assert!(nested_page2.text.len() <= cap);
    assert!(
        nested_page2.text.contains("[impl] Monolith"),
        "ancestor container should stay visible on nested page2:\n{}",
        nested_page2.text
    );
    assert!(
        !nested_page2.text.contains("method_00"),
        "nested page2 must advance past method_00:\n{}",
        nested_page2.text
    );
}

#[test]
fn line_range_composes_with_qualified_path_kinds_out_of_bounds_and_rejects_directories() {
    let ws = TempWorkspace::new("line_range_edge");
    ws.write(
        "src/svc.rs",
        "\
pub struct Service;
impl Service {
    pub fn run(&self) -> usize {
        1
    }

    pub fn helper(&self) -> usize {
        2
    }

    pub fn run_async(&self) -> usize {
        3
    }
}
pub const VERSION: &str = \"1.0\";
",
    );
    let cfg = OutlineRuntimeConfig::default();

    // 1. QualifiedPath exact match outside line range must NOT suppress substring match inside range.
    let qpath = block_on(run_quick_outline(
        json!({
            "paths": ["src/svc.rs"],
            "filter": "Service::run",
            "startLine": 10,
            "endLine": 15
        }),
        &ws.dir,
        cfg,
    ));
    assert!(!qpath.is_error, "{}", qpath.text);
    assert!(qpath.text.contains("run_async"), "{}", qpath.text);
    assert!(!qpath.text.contains("fn] run\n"), "{}", qpath.text);

    // 2. Composition with `kinds` and single-sided `endLine`.
    let with_kinds = block_on(run_quick_outline(
        json!({
            "paths": ["src/svc.rs"],
            "kinds": "const",
            "startLine": 10
        }),
        &ws.dir,
        cfg,
    ));
    assert!(!with_kinds.is_error, "{}", with_kinds.text);
    assert!(with_kinds.text.contains("VERSION"), "{}", with_kinds.text);
    assert!(
        !with_kinds.text.contains("run_async"),
        "{}",
        with_kinds.text
    );

    // 3. startLine past EOF returns friendly non-error note with file line count.
    let past_eof = block_on(run_quick_outline(
        json!({ "paths": ["src/svc.rs"], "startLine": 500, "endLine": 800 }),
        &ws.dir,
        cfg,
    ));
    assert!(!past_eof.is_error, "{}", past_eof.text);
    assert!(
        past_eof.text.contains("in L500-L800; file has "),
        "expected friendly EOF note:\n{}",
        past_eof.text
    );

    // 4. Directory path + startLine/endLine is explicitly rejected with clear error.
    let dir_err = block_on(run_quick_outline(
        json!({ "paths": ["src"], "startLine": 1 }),
        &ws.dir,
        cfg,
    ));
    assert!(
        dir_err.is_error,
        "expected directory error: {}",
        dir_err.text
    );
    assert!(
        dir_err
            .text
            .contains("only supports file paths, not directory"),
        "{}",
        dir_err.text
    );

    let mixed_dir_err = block_on(run_quick_outline(
        json!({ "paths": ["src/svc.rs", "src"], "endLine": 20 }),
        &ws.dir,
        cfg,
    ));
    assert!(mixed_dir_err.is_error, "{}", mixed_dir_err.text);
    assert!(
        mixed_dir_err
            .text
            .contains("only supports file paths, not directory"),
        "{}",
        mixed_dir_err.text
    );

    // 5. Strict validation for bounds, types, and snake_case alias hints.
    let zero_start =
        parse_quick_outline_from_json(&json!({ "paths": ["a.rs"], "startLine": 0 })).unwrap_err();
    assert!(
        zero_start.text.contains("'startLine' must be >= 1"),
        "{}",
        zero_start.text
    );

    let zero_end =
        parse_quick_outline_from_json(&json!({ "paths": ["a.rs"], "endLine": 0 })).unwrap_err();
    assert!(
        zero_end.text.contains("'endLine' must be >= 1"),
        "{}",
        zero_end.text
    );

    let inverted = parse_quick_outline_from_json(&json!({
        "paths": ["a.rs"],
        "startLine": 200,
        "endLine": 100
    }))
    .unwrap_err();
    assert!(
        inverted.text.contains("cannot be greater than 'endLine'"),
        "{}",
        inverted.text
    );

    let bad_type = parse_quick_outline_from_json(&json!({
        "paths": ["a.rs"],
        "startLine": "not-a-number"
    }))
    .unwrap_err();
    assert!(bad_type.text.contains("'startLine'"), "{}", bad_type.text);

    let snake_hint = parse_quick_outline_from_json(&json!({
        "paths": ["a.rs"],
        "start_line": 10
    }))
    .unwrap_err();
    assert!(
        snake_hint.text.contains("did you mean 'startLine'"),
        "{}",
        snake_hint.text
    );
}

#[test]
fn nested_omission_suppresses_non_advancing_start_line_hint_and_allows_advancing_one() {
    let ws = TempWorkspace::new("line_range_non_looping");

    // A. Many top-level `impl` containers saturate the budget so 0 nested methods fit.
    // The first omitted nested method is at L2 inside `impl S00`, which would NOT exclude any
    // shown top-level `impl`, so the footer must guide to filter/endLine instead of looping on `startLine=2`.
    let mut multi_impl = String::new();
    for i in 0..16 {
        multi_impl.push_str(&format!(
            "impl S{i:02} {{\n    pub fn handle_request_alpha_{i:02}(&self) -> usize {{ {i} }}\n    pub fn handle_request_beta_{i:02}(&self) -> usize {{ {i} }}\n}}\n"
        ));
    }
    ws.write("multi_impl.rs", &multi_impl);

    let full_top_only = block_on(run_quick_outline(
        json!({ "paths": ["multi_impl.rs"], "kinds": "impl" }),
        &ws.dir,
        OutlineRuntimeConfig::default(),
    ));
    assert!(!full_top_only.is_error, "{}", full_top_only.text);
    // Leave enough headroom above all 16 top-level `impl` lines for the omission footer,
    // without room for a nested method line (~39 B) plus any omission footer.
    let tight_cap = full_top_only.text.len() + 55;
    let tight_cfg = OutlineRuntimeConfig::with_inline_max_bytes(tight_cap);

    let stalled_page = block_on(run_quick_outline(
        json!({ "paths": ["multi_impl.rs"], "maxChars": tight_cap }),
        &ws.dir,
        tight_cfg,
    ));
    assert!(!stalled_page.is_error, "{}", stalled_page.text);
    assert!(stalled_page.text.len() <= tight_cap);
    assert!(
        stalled_page.text.contains("[impl] S00"),
        "{}",
        stalled_page.text
    );
    assert!(
        stalled_page.text.contains("[impl] S15"),
        "{}",
        stalled_page.text
    );
    assert!(
        !stalled_page.text.contains("handle_request_alpha_00"),
        "{}",
        stalled_page.text
    );
    assert!(
        extract_start_line_hint(&stalled_page.text).is_none(),
        "must not emit non-advancing startLine= hint when 0 top-level blocks would drop:\n{}",
        stalled_page.text
    );
    assert!(
        stalled_page.text.contains("filter") && stalled_page.text.contains("endLine"),
        "expected filter/endLine guidance:\n{}",
        stalled_page.text
    );

    // Repeating with explicit startLine=2 must likewise avoid emitting startLine=2.
    let explicit_l2 = block_on(run_quick_outline(
        json!({ "paths": ["multi_impl.rs"], "startLine": 2, "maxChars": tight_cap + 6 }),
        &ws.dir,
        OutlineRuntimeConfig::with_inline_max_bytes(tight_cap + 6),
    ));
    assert!(!explicit_l2.is_error, "{}", explicit_l2.text);
    assert!(
        extract_start_line_hint(&explicit_l2.text).is_none(),
        "must not loop on startLine=2:\n{}",
        explicit_l2.text
    );

    // B. Two-level nesting (`mod root` -> many depth-1 `impl`s -> depth-2 methods):
    // when all depth-1 containers fit and 0 depth-2 methods fit (first depth-2 method is at L3),
    // `startLine=3` would not drop `mod root` or any depth-1 `impl`, so `startLine=` must be suppressed.
    let mut nested_mod = String::from("pub mod root {\n");
    for i in 0..14 {
        nested_mod.push_str(&format!(
            "    impl Inner{i:02} {{\n        pub fn deep_nested_operation_{i:02}(&self) -> usize {{ {i} }}\n    }}\n"
        ));
    }
    nested_mod.push_str("}\n");
    ws.write("nested_mod.rs", &nested_mod);

    let mod_containers = block_on(run_quick_outline(
        json!({ "paths": ["nested_mod.rs"], "kinds": "mod,impl" }),
        &ws.dir,
        OutlineRuntimeConfig::default(),
    ));
    assert!(!mod_containers.is_error, "{}", mod_containers.text);
    let mod_cap = mod_containers.text.len() + 55;
    let mod_out = block_on(run_quick_outline(
        json!({ "paths": ["nested_mod.rs"], "maxChars": mod_cap }),
        &ws.dir,
        OutlineRuntimeConfig::with_inline_max_bytes(mod_cap),
    ));
    assert!(!mod_out.is_error, "{}", mod_out.text);
    assert!(mod_out.text.len() <= mod_cap);
    assert!(mod_out.text.contains("Inner13"), "{}", mod_out.text);
    assert!(
        !mod_out.text.contains("deep_nested_operation_00"),
        "{}",
        mod_out.text
    );
    assert!(
        extract_start_line_hint(&mod_out.text).is_none(),
        "must not emit looping startLine=3 across depth-1 -> depth-2 boundary:\n{}",
        mod_out.text
    );

    // C. When earlier top-level helpers DO end before the first omitted nested method,
    // `startLine=<N>` genuinely frees budget and MUST still be emitted and advance cleanly.
    let mut late_container = String::new();
    for i in 0..14 {
        late_container.push_str(&format!(
            "pub fn helper_{i:02}() -> usize {{\n    {i}\n}}\n"
        ));
    }
    late_container.push_str("impl LateBig {\n");
    for i in 0..12 {
        late_container.push_str(&format!(
            "    pub fn late_method_payload_{i:02}(&self) -> usize {{\n        {i}\n    }}\n"
        ));
    }
    late_container.push_str("}\n");
    ws.write("late_big.rs", &late_container);

    let late_helpers = block_on(run_quick_outline(
        json!({ "paths": ["late_big.rs"], "startLine": 1, "endLine": 42 }),
        &ws.dir,
        OutlineRuntimeConfig::default(),
    ));
    assert!(!late_helpers.is_error, "{}", late_helpers.text);
    // Fit all 14 top-level helpers + `impl LateBig` line + `startLine=` footer, leaving no room for nested methods.
    let late_cap = late_helpers.text.len() + 75;
    let late_cfg = OutlineRuntimeConfig::with_inline_max_bytes(late_cap);

    let late_page1 = block_on(run_quick_outline(
        json!({ "paths": ["late_big.rs"], "maxChars": late_cap }),
        &ws.dir,
        late_cfg,
    ));
    assert!(!late_page1.is_error, "{}", late_page1.text);
    assert!(late_page1.text.contains("helper_00"), "{}", late_page1.text);
    assert!(
        late_page1.text.contains("[impl] LateBig"),
        "{}",
        late_page1.text
    );
    assert!(
        !late_page1.text.contains("late_method_payload_00"),
        "{}",
        late_page1.text
    );
    let late_next = extract_start_line_hint(&late_page1.text).unwrap_or_else(|| {
        panic!(
            "expected advancing startLine=<N> when earlier top-level helpers drop:\n{}",
            late_page1.text
        )
    });
    assert!(late_next >= 43, "expected late_next >= 43, got {late_next}");

    let late_page2 = block_on(run_quick_outline(
        json!({ "paths": ["late_big.rs"], "startLine": late_next, "maxChars": late_cap }),
        &ws.dir,
        late_cfg,
    ));
    assert!(!late_page2.is_error, "{}", late_page2.text);
    assert!(
        !late_page2.text.contains("helper_00"),
        "{}",
        late_page2.text
    );
    assert!(
        late_page2.text.contains("late_method_payload_00"),
        "{}",
        late_page2.text
    );
}

#[test]
fn include_body_on_wide_container_gap_keeps_anchor_without_dumping_container_body() {
    let ws = TempWorkspace::new("line_range_body_gap");
    ws.write(
        "server.rs",
        "\
pub struct BigServer {
    pub host: String,
    pub port: u16,
}

impl BigServer {
    // gap line 7
    // gap line 8
    // gap line 9
    // gap line 10

    pub fn early_one(&self) -> usize {
        let early_marker = 1;
        early_marker
    }

    pub fn late_tail(&self) -> usize {
        let late_marker = 5;
        late_marker
    }
}
",
    );
    let cfg = OutlineRuntimeConfig::default();

    // 1. Gap inside wide `impl BigServer` (L8-L10, decl at L6): includeBody keeps outline anchor
    // and guidance note instead of dumping the entire `impl` block and out-of-range methods.
    let gap_body = block_on(run_quick_outline(
        json!({
            "paths": ["server.rs"],
            "startLine": 8,
            "endLine": 10,
            "includeBody": true
        }),
        &ws.dir,
        cfg,
    ));
    assert!(!gap_body.is_error, "{}", gap_body.text);
    assert!(gap_body.text.contains("L8-L10)"), "{}", gap_body.text);
    assert!(
        gap_body.text.contains("[impl] BigServer"),
        "expected enclosing container outline anchor:\n{}",
        gap_body.text
    );
    assert!(
        gap_body.text.contains("no symbol declarations in L8-L10")
            && gap_body.text.contains("read_file"),
        "expected actionable gap guidance:\n{}",
        gap_body.text
    );
    assert!(
        !gap_body.text.contains("impl BigServer {"),
        "must not dump full container body on gap:\n{}",
        gap_body.text
    );
    assert!(!gap_body.text.contains("early_marker"), "{}", gap_body.text);
    assert!(!gap_body.text.contains("late_marker"), "{}", gap_body.text);

    // 2. Nested wide containers (`mod outer` -> `impl Inner`) preserve full anchor chain on gap.
    ws.write(
        "nested_gap.rs",
        "\
pub mod outer {
    pub struct Inner;
    impl Inner {
        // nested gap line 4
        // nested gap line 5

        pub fn work(&self) -> usize {
            let work_marker = 42;
            work_marker
        }
    }
}
",
    );
    let nested_gap = block_on(run_quick_outline(
        json!({
            "paths": ["nested_gap.rs"],
            "startLine": 4,
            "endLine": 5,
            "includeBody": true
        }),
        &ws.dir,
        cfg,
    ));
    assert!(!nested_gap.is_error, "{}", nested_gap.text);
    assert!(
        nested_gap.text.contains("[mod] outer"),
        "{}",
        nested_gap.text
    );
    assert!(
        nested_gap.text.contains("[impl] Inner"),
        "{}",
        nested_gap.text
    );
    assert!(
        !nested_gap.text.contains("work_marker"),
        "{}",
        nested_gap.text
    );

    // 3. When startLine explicitly covers the container's declaration line (L6), includeBody still expands it.
    let decl_body = block_on(run_quick_outline(
        json!({
            "paths": ["server.rs"],
            "startLine": 6,
            "endLine": 10,
            "includeBody": true
        }),
        &ws.dir,
        cfg,
    ));
    assert!(!decl_body.is_error, "{}", decl_body.text);
    assert!(
        decl_body.text.contains("impl BigServer {"),
        "explicit decl_line hit should still expand container:\n{}",
        decl_body.text
    );
}
