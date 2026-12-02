//! Unit and integration tests for directory scanning, `view: "names"`, and `kinds` filtering.

use super::{TempWorkspace, block_on};
use crate::tool::run_quick_outline_with_dir_cap;
use crate::{OutlineRenderMode, OutlineRuntimeConfig, QuickOutlineRequest, run_quick_outline};
use agyrs_core::encoding::RequestedEncoding;
use serde_json::json;

#[test]
fn directory_paths_expand_respect_ignores_and_deduplicate() {
    let ws = TempWorkspace::new("dir_expand");
    ws.write(".gitignore", "ignored_dir/\n*.gen.rs\n");
    ws.write(
        "src/lib.rs",
        "pub struct Core;\npub fn boot() {}\nfn priv_fn() {}\n",
    );
    ws.write("src/sub/mod.rs", "pub enum Mode { Fast, Safe }\n");
    ws.write("src/ignored_dir/skip.rs", "pub fn should_not_appear() {}\n");
    ws.write("src/auto.gen.rs", "pub fn generated_skip() {}\n");
    ws.write(
        "src/node_modules/pkg/index.ts",
        "export function depSkip() {}\n",
    );
    ws.write("src/.hidden/secret.rs", "pub fn hidden_skip() {}\n");
    ws.write("src/.tmp.agy-tmp-123", "pub fn transient_skip() {}\n");
    ws.write("src/Cargo.lock", "[[package]]\nname = \"x\"\n");
    ws.write("src/image.png", "not-a-supported-file");

    let cfg = OutlineRuntimeConfig::default();

    // Passing directory + explicit duplicate file inside it deduplicates cleanly and respects ignores.
    let out = block_on(run_quick_outline(
        json!({ "paths": ["src", "src/lib.rs"] }),
        &ws.dir,
        cfg,
    ));
    assert!(!out.is_error, "unexpected error: {}", out.text);
    assert!(out.text.contains("Core"), "missing Core:\n{}", out.text);
    assert!(out.text.contains("boot"), "missing boot:\n{}", out.text);
    assert!(out.text.contains("Mode"), "missing Mode:\n{}", out.text);
    assert!(
        !out.text.contains("priv_fn"),
        "auto dir names should default to exported:\n{}",
        out.text
    );
    assert!(
        !out.text.contains("should_not_appear"),
        ".gitignore dir leaked:\n{}",
        out.text
    );
    assert!(
        !out.text.contains("generated_skip"),
        ".gitignore glob leaked:\n{}",
        out.text
    );
    assert!(
        !out.text.contains("depSkip"),
        "node_modules leaked:\n{}",
        out.text
    );
    assert!(
        !out.text.contains("hidden_skip"),
        "hidden dir leaked:\n{}",
        out.text
    );
    assert!(
        !out.text.contains("transient_skip"),
        "transient file leaked:\n{}",
        out.text
    );
    assert!(
        !out.text.contains("Cargo.lock"),
        "lockfile leaked:\n{}",
        out.text
    );
    assert!(
        !out.text.contains("image.png"),
        "unsupported file leaked:\n{}",
        out.text
    );
    assert_eq!(
        out.text.matches("lib.rs").count(),
        1,
        "lib.rs should be deduplicated:\n{}",
        out.text
    );

    // Empty directory returns non-error informative notice.
    std::fs::create_dir_all(ws.dir.join("empty_dir")).expect("mkdir empty_dir");
    let empty_out = block_on(run_quick_outline(
        json!({ "paths": ["empty_dir"] }),
        &ws.dir,
        cfg,
    ));
    assert!(
        !empty_out.is_error,
        "empty dir should not fail: {}",
        empty_out.text
    );
    assert!(
        empty_out.text.contains("no supported source files found"),
        "expected empty dir note:\n{}",
        empty_out.text
    );
}

#[test]
fn directory_scan_enforces_file_cap_with_incomplete_banner() {
    let ws = TempWorkspace::new("dir_cap");
    for idx in 0..8 {
        ws.write(
            &format!("pkg/f{idx:02}.rs"),
            &format!("pub fn func_{idx:02}() {{}}\n"),
        );
    }

    let cfg = OutlineRuntimeConfig::default();
    let out = block_on(run_quick_outline_with_dir_cap(
        QuickOutlineRequest {
            paths: vec!["pkg".to_string()],
            filter: None,
            kinds: None,
            start_line: None,
            end_line: None,
            exported_only: None,
            mode: OutlineRenderMode::Auto,
            precedence_note: None,
            encoding: RequestedEncoding::Auto,
            max_chars: None,
        },
        &ws.dir,
        cfg,
        3,
    ));
    assert!(!out.is_error, "unexpected error: {}", out.text);
    assert!(
        out.text
            .contains("[incomplete dir scan: capped at 3 supported files (5 more omitted)"),
        "missing honest incomplete dir banner:\n{}",
        out.text
    );
    // Deterministic DFS POSIX order picks f00, f01, f02.
    assert!(out.text.contains("func_00"), "{}", out.text);
    assert!(out.text.contains("func_01"), "{}", out.text);
    assert!(out.text.contains("func_02"), "{}", out.text);
    assert!(
        !out.text.contains("func_03"),
        "capped file should be omitted:\n{}",
        out.text
    );
}

#[test]
fn view_auto_names_and_standard_modes_with_zero_export_fallback() {
    let ws = TempWorkspace::new("views_and_fallback");
    ws.write(
        "mixed/pub_api.rs",
        "pub struct Engine;\npub fn start() {}\nfn helper() {}\n",
    );
    ws.write(
        "mixed/internal.rs",
        "struct InternalState;\nfn compute() {}\n",
    );
    ws.write("internal_only/a.rs", "struct HiddenA;\nfn step_a() {}\n");
    ws.write(
        "internal_only/b.rs",
        "enum HiddenB { One, Two }\nfn step_b() {}\n",
    );

    let cfg = OutlineRuntimeConfig::default();

    // 1. Explicit file with view=auto keeps Standard line-ranged outline (backwards-compatible).
    let file_auto = block_on(run_quick_outline(
        json!({ "paths": ["mixed/pub_api.rs"] }),
        &ws.dir,
        cfg,
    ));
    assert!(!file_auto.is_error);
    assert!(
        file_auto.text.contains("L1 [struct] Engine"),
        "{}",
        file_auto.text
    );
    assert!(
        file_auto.text.contains("L3 [fn] helper"),
        "{}",
        file_auto.text
    );

    // 2. Explicit file with view=names renders grouped names.
    let file_names = block_on(run_quick_outline(
        json!({ "paths": ["mixed/pub_api.rs"], "view": "names" }),
        &ws.dir,
        cfg,
    ));
    assert!(!file_names.is_error);
    assert!(
        file_names.text.contains("## mixed/pub_api.rs"),
        "{}",
        file_names.text
    );
    assert!(
        file_names.text.contains("struct: Engine"),
        "{}",
        file_names.text
    );
    assert!(
        file_names.text.contains("fn: start, helper"),
        "{}",
        file_names.text
    );

    // 3. Mixed dir with view=auto focuses on exported and folds internal-only files into footer.
    let dir_auto = block_on(run_quick_outline(
        json!({ "paths": ["mixed"] }),
        &ws.dir,
        cfg,
    ));
    assert!(!dir_auto.is_error);
    assert!(dir_auto.text.contains("Engine"), "{}", dir_auto.text);
    assert!(
        !dir_auto.text.contains("InternalState"),
        "{}",
        dir_auto.text
    );
    assert!(
        dir_auto
            .text
            .contains("1 files with no exported symbols omitted"),
        "expected internal-only footer:\n{}",
        dir_auto.text
    );

    // 4. Directory with exportedOnly=false shows private symbols too.
    let dir_all = block_on(run_quick_outline(
        json!({ "paths": ["mixed"], "exportedOnly": false }),
        &ws.dir,
        cfg,
    ));
    assert!(!dir_all.is_error);
    assert!(dir_all.text.contains("InternalState"), "{}", dir_all.text);
    assert!(dir_all.text.contains("helper"), "{}", dir_all.text);

    // 5. Internal-only directory with omitted exportedOnly auto-falls back to all symbols.
    let dir_fallback = block_on(run_quick_outline(
        json!({ "paths": ["internal_only"] }),
        &ws.dir,
        cfg,
    ));
    assert!(!dir_fallback.is_error);
    assert!(
        dir_fallback
            .text
            .contains("no exported symbols matched in directory; showing all symbols"),
        "expected auto-fallback note:\n{}",
        dir_fallback.text
    );
    assert!(
        dir_fallback.text.contains("HiddenA"),
        "{}",
        dir_fallback.text
    );
    assert!(
        dir_fallback.text.contains("HiddenB"),
        "{}",
        dir_fallback.text
    );

    // 6. Explicit exportedOnly=true on internal-only directory does NOT fall back.
    let dir_strict_exp = block_on(run_quick_outline(
        json!({ "paths": ["internal_only"], "exportedOnly": true }),
        &ws.dir,
        cfg,
    ));
    assert!(!dir_strict_exp.is_error);
    assert!(
        !dir_strict_exp.text.contains("HiddenA"),
        "{}",
        dir_strict_exp.text
    );
    assert!(
        dir_strict_exp
            .text
            .contains("0 exported symbols across 2 files"),
        "{}",
        dir_strict_exp.text
    );

    // 7. Directory with view=standard forces line-ranged outline.
    let dir_std = block_on(run_quick_outline(
        json!({ "paths": ["mixed"], "view": "standard" }),
        &ws.dir,
        cfg,
    ));
    assert!(!dir_std.is_error);
    assert!(
        dir_std.text.contains("L1 [struct] Engine"),
        "{}",
        dir_std.text
    );
    assert!(
        dir_std.text.contains("L1 [struct] InternalState"),
        "{}",
        dir_std.text
    );

    // 8. Precedence note when signatures + view=names are both passed.
    let prec = block_on(run_quick_outline(
        json!({ "paths": ["mixed/pub_api.rs"], "signatures": true, "view": "names" }),
        &ws.dir,
        cfg,
    ));
    assert!(!prec.is_error);
    assert!(
        prec.text
            .contains("[note: signatures takes precedence over view]"),
        "{}",
        prec.text
    );
}

#[test]
fn names_view_respects_tight_char_and_byte_budget() {
    let ws = TempWorkspace::new("names_budget");
    for idx in 0..30 {
        ws.write(
            &format!("mod_中文_{idx:02}.rs"),
            &format!(
                "pub struct Record_{idx:02};\npub enum State_{idx:02} {{ A, B }}\npub fn process_item_{idx:02}() {{}}\npub fn validate_item_{idx:02}() {{}}\n"
            ),
        );
    }

    let cfg = OutlineRuntimeConfig {
        inline_max_bytes: 1_400,
        ..OutlineRuntimeConfig::default()
    };
    let out = block_on(run_quick_outline(
        json!({ "paths": ["."], "view": "names", "maxChars": 1_100 }),
        &ws.dir,
        cfg,
    ));
    assert!(!out.is_error, "unexpected error: {}", out.text);
    assert!(
        out.text.chars().count() <= 1_100,
        "char ceiling violated: {}",
        out.text.chars().count()
    );
    assert!(
        out.text.len() <= 1_400,
        "byte ceiling violated: {}",
        out.text.len()
    );
    assert!(
        out.text.contains("[truncated:") && out.text.contains("files omitted to fit budget"),
        "expected clean file-boundary truncation footer:\n{}",
        out.text
    );
}

#[test]
fn kinds_filter_normalizes_aliases_and_composes_with_filter_and_modes() {
    let ws = TempWorkspace::new("kinds_filter");
    ws.write(
        "rust_mod.rs",
        "pub struct Config { pub port: u16 }\npub enum Mode { A, B }\npub fn init_app() {}\nimpl Config {\n    pub fn load() -> Self { Self { port: 80 } }\n}\n",
    );
    ws.write(
        "ts_mod.ts",
        "export interface ApiOpts { host: string }\nexport class Client {\n  connect() { return true; }\n  close() { return false; }\n}\nexport function createClient() { return new Client(); }\n",
    );

    let cfg = OutlineRuntimeConfig::default();

    // 1. Cross-language synonym: "function" matches BOTH Rust [fn] and TS [function], excluding struct/enum/class/interface.
    let funcs = block_on(run_quick_outline(
        json!({ "paths": ["rust_mod.rs", "ts_mod.ts"], "kinds": "function" }),
        &ws.dir,
        cfg,
    ));
    assert!(!funcs.is_error, "{}", funcs.text);
    assert!(funcs.text.contains("init_app"), "{}", funcs.text);
    assert!(funcs.text.contains("createClient"), "{}", funcs.text);
    assert!(!funcs.text.contains("[struct] Config"), "{}", funcs.text);
    assert!(!funcs.text.contains("[enum] Mode"), "{}", funcs.text);
    assert!(
        !funcs.text.contains("[interface] ApiOpts"),
        "{}",
        funcs.text
    );

    // 2. Synonym "iface" + "struct" matches TS interface and Rust struct.
    let data_types = block_on(run_quick_outline(
        json!({ "paths": ["rust_mod.rs", "ts_mod.ts"], "kinds": ["iface", "STRUCT"] }),
        &ws.dir,
        cfg,
    ));
    assert!(!data_types.is_error, "{}", data_types.text);
    assert!(data_types.text.contains("Config"), "{}", data_types.text);
    assert!(data_types.text.contains("ApiOpts"), "{}", data_types.text);
    assert!(!data_types.text.contains("init_app"), "{}", data_types.text);

    // 3. Nested member kind ("method") preserves enclosing class in standard mode and extracts only method body in includeBody mode.
    let methods_std = block_on(run_quick_outline(
        json!({ "paths": ["ts_mod.ts"], "kinds": "method", "filter": "connect" }),
        &ws.dir,
        cfg,
    ));
    assert!(!methods_std.is_error, "{}", methods_std.text);
    assert!(
        methods_std.text.contains("[class] Client"),
        "ancestor should remain:\n{}",
        methods_std.text
    );
    assert!(
        methods_std.text.contains("[method] connect"),
        "{}",
        methods_std.text
    );
    assert!(!methods_std.text.contains("close"), "{}", methods_std.text);

    let methods_body = block_on(run_quick_outline(
        json!({ "paths": ["ts_mod.ts"], "kinds": "method", "filter": "connect", "includeBody": true }),
        &ws.dir,
        cfg,
    ));
    assert!(!methods_body.is_error, "{}", methods_body.text);
    assert!(
        methods_body.text.contains("connect() { return true; }"),
        "{}",
        methods_body.text
    );
    assert!(
        !methods_body.text.contains("close()"),
        "{}",
        methods_body.text
    );

    // 4. Nested member kind in view=names renders Parent.member cleanly.
    let methods_names = block_on(run_quick_outline(
        json!({ "paths": ["."], "kinds": "method", "exportedOnly": false }),
        &ws.dir,
        cfg,
    ));
    assert!(!methods_names.is_error, "{}", methods_names.text);
    assert!(
        methods_names.text.contains("Client.connect"),
        "{}",
        methods_names.text
    );
    assert!(
        methods_names.text.contains("Client.close"),
        "{}",
        methods_names.text
    );
}

#[test]
fn review_regressions_cap_dedup_empty_dir_impl_exports_and_external_dirs() {
    let ws = TempWorkspace::new("review_regressions");
    for idx in 0..5 {
        ws.write(
            &format!("big/f{idx:02}.rs"),
            &format!("pub fn f_{idx:02}() {{}}\n"),
        );
    }
    std::fs::create_dir_all(ws.dir.join("empty_sibling")).expect("mkdir empty_sibling");

    let cfg = OutlineRuntimeConfig::default();

    // P1-1 & P1-2a: capped file passed explicitly afterwards is NOT swallowed by seen_canon,
    // AND real empty sibling directory after a capped directory still reports EmptyDir.
    let cap_plus_explicit = block_on(run_quick_outline_with_dir_cap(
        QuickOutlineRequest {
            paths: vec![
                "big".to_string(),
                "big/f04.rs".to_string(),
                "empty_sibling".to_string(),
            ],
            filter: None,
            kinds: None,
            start_line: None,
            end_line: None,
            exported_only: None,
            mode: OutlineRenderMode::Auto,
            precedence_note: None,
            encoding: RequestedEncoding::Auto,
            max_chars: None,
        },
        &ws.dir,
        cfg,
        2,
    ));
    assert!(!cap_plus_explicit.is_error, "{}", cap_plus_explicit.text);
    assert!(
        cap_plus_explicit.text.contains("f_04"),
        "explicit file past dir cap must not be swallowed:\n{}",
        cap_plus_explicit.text
    );
    assert!(
        cap_plus_explicit
            .text
            .contains("no supported source files found"),
        "real empty sibling dir must still emit EmptyDir notice:\n{}",
        cap_plus_explicit.text
    );

    // P1-2b: duplicate / overlapping directories must NOT emit bogus EmptyDir notice.
    ws.write("overlap/sub/a.rs", "pub fn alpha() {}\n");
    let dup_dir = block_on(run_quick_outline(
        json!({ "paths": ["overlap", "overlap/sub", "overlap"] }),
        &ws.dir,
        cfg,
    ));
    assert!(!dup_dir.is_error, "{}", dup_dir.text);
    assert!(dup_dir.text.contains("alpha"), "{}", dup_dir.text);
    assert!(
        !dup_dir.text.contains("no supported source files found"),
        "overlapping dir must not emit bogus EmptyDir:\n{}",
        dup_dir.text
    );

    // P1-4a: zero-match kinds/filter must NOT emit misleading auto-fallback note.
    let zero_match = block_on(run_quick_outline(
        json!({ "paths": ["big"], "kinds": "struct", "filter": "NoSuchSymbol" }),
        &ws.dir,
        cfg,
    ));
    assert!(!zero_match.is_error, "{}", zero_match.text);
    assert!(
        !zero_match
            .text
            .contains("no exported symbols matched in directory; showing all symbols"),
        "must not emit fallback banner when fallback also yields 0 matches:\n{}",
        zero_match.text
    );

    // P1-4b: Rust inherent impl pub methods surface in default directory names view.
    ws.write(
        "impl_only/service.rs",
        "struct Svc;\nimpl Svc {\n    pub fn serve() {}\n    fn secret() {}\n}\n",
    );
    let impl_dir = block_on(run_quick_outline(
        json!({ "paths": ["impl_only"] }),
        &ws.dir,
        cfg,
    ));
    assert!(!impl_dir.is_error, "{}", impl_dir.text);
    assert!(
        impl_dir.text.contains("Svc.serve"),
        "inherent impl pub method must surface in dir names view:\n{}",
        impl_dir.text
    );
    assert!(
        !impl_dir.text.contains("secret"),
        "private inherent impl method must stay hidden in default exported dir view:\n{}",
        impl_dir.text
    );

    // P2-1: external directory outside base_cwd preserves distinct subdirectory paths.
    let external_ws = TempWorkspace::new("external_dir_outline");
    external_ws.write("a/mod.rs", "pub fn mod_a() {}\n");
    external_ws.write("b/mod.rs", "pub fn mod_b() {}\n");
    let ext_out = block_on(run_quick_outline(
        json!({ "paths": [external_ws.dir.to_string_lossy().to_string()] }),
        &ws.dir,
        cfg,
    ));
    assert!(!ext_out.is_error, "{}", ext_out.text);
    assert!(
        ext_out.text.contains("a/mod.rs") && ext_out.text.contains("b/mod.rs"),
        "external dir must preserve subdir paths:\n{}",
        ext_out.text
    );

    // P2-2: single oversized file in names view under tight budget emits truncation marker.
    let mut wide_src = String::new();
    for i in 0..40 {
        wide_src.push_str(&format!(
            "pub fn very_long_exported_symbol_name_number_{i:02}() {{}}\n"
        ));
    }
    ws.write("wide.rs", &wide_src);
    let tight_single = block_on(run_quick_outline(
        json!({ "paths": ["wide.rs"], "view": "names", "maxChars": 120 }),
        &ws.dir,
        OutlineRuntimeConfig {
            inline_max_bytes: 160,
            ..OutlineRuntimeConfig::default()
        },
    ));
    assert!(!tight_single.is_error, "{}", tight_single.text);
    assert!(tight_single.text.chars().count() <= 120);
    assert!(tight_single.text.len() <= 160);
    assert!(
        tight_single.text.contains("truncated"),
        "single oversized section must emit explicit truncation marker:\n{}",
        tight_single.text
    );
}
