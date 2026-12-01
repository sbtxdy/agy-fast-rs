use super::{TempDirGuard, run_git_sync};
use crate::{AnalyzeRuntimeConfig, run_dep_graph};
use agy_outline::TreeSitterAstAnalyzer;
use serde_json::json;
use std::sync::Arc;

#[tokio::test]
async fn dep_graph_honors_subproject_cwd_and_keeps_enclosing_cargo_workspace() {
    let mono = TempDirGuard::new("dep-graph-polyglot-subproject");
    run_git_sync(mono.path(), &["init"]);
    mono.write("backend/go.mod", "module example.com/backend\n\ngo 1.22\n");
    mono.write("backend/main.go", "package main\nfunc main() {}\n");
    mono.write(
        "frontend/tsconfig.json",
        r#"{
  "compilerOptions": {
    "baseUrl": ".",
    "paths": {
      "@/*": ["src/*"]
    }
  }
}
"#,
    );
    mono.write("frontend/src/util.ts", "export const hi = () => 'hi';\n");
    mono.write(
        "frontend/src/app.ts",
        "import { hi } from '@/util';\nexport const msg = hi();\n",
    );

    let analyzer = Arc::new(TreeSitterAstAnalyzer);
    let fe_out = run_dep_graph(
        json!({
            "paths": ["src/app.ts"],
            "direction": "deps",
            "includeExternal": true
        }),
        &mono.path().join("frontend"),
        AnalyzeRuntimeConfig::default(),
        analyzer.clone(),
    )
    .await;
    assert!(!fe_out.is_error, "unexpected error: {}", fe_out.text);
    assert!(
        fe_out.text.contains("Upstream (deps) (1): src/util.ts"),
        "expected frontend tsconfig @/util to resolve locally:\n{}",
        fe_out.text
    );
    assert!(
        !fe_out.text.contains("@/util"),
        "@/util must not degrade to External:\n{}",
        fe_out.text
    );

    let ws = TempDirGuard::new("dep-graph-cargo-ws-member");
    run_git_sync(ws.path(), &["init"]);
    ws.write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"crates/*\"]\n",
    );
    ws.write(
        "crates/my_core/Cargo.toml",
        "[package]\nname = \"my_core\"\nversion = \"0.1.0\"\n",
    );
    ws.write("crates/my_core/src/lib.rs", "pub fn ping() -> u32 { 1 }\n");
    ws.write(
        "crates/my_app/Cargo.toml",
        "[package]\nname = \"my_app\"\nversion = \"0.1.0\"\n",
    );
    ws.write(
        "crates/my_app/src/lib.rs",
        "use my_core::ping;\npub fn run() -> u32 { ping() }\n",
    );

    let rust_out = run_dep_graph(
        json!({
            "paths": ["src/lib.rs"],
            "direction": "deps"
        }),
        &ws.path().join("crates/my_app"),
        AnalyzeRuntimeConfig::default(),
        analyzer,
    )
    .await;
    assert!(!rust_out.is_error, "unexpected error: {}", rust_out.text);
    assert!(
        rust_out
            .text
            .contains("Upstream (deps) (1): crates/my_core/src/lib.rs"),
        "expected Cargo workspace member cwd to resolve sibling workspace crate:\n{}",
        rust_out.text
    );
}

#[tokio::test]
async fn dep_graph_filters_single_non_code_file() {
    let dir = TempDirGuard::new("dep-graph-non-code-file");
    dir.write("README.md", "# Docs\n");
    dir.write("src/app.ts", "export const ok = true;\n");

    let out = run_dep_graph(
        json!({ "paths": ["README.md"], "direction": "both" }),
        dir.path(),
        AnalyzeRuntimeConfig::default(),
        Arc::new(TreeSitterAstAnalyzer),
    )
    .await;

    assert!(!out.is_error, "unexpected error: {}", out.text);
    assert!(
        out.text
            .contains("No supported source files found under the provided path(s)."),
        "expected unsupported single file to be filtered:\n{}",
        out.text
    );
    assert!(
        !out.text.contains("README.md"),
        "must not emit bogus README.md node:\n{}",
        out.text
    );
}

#[tokio::test]
async fn dep_graph_resolves_diamond_tsconfig_extends_and_isolates_sibling_aliases() {
    let dir = TempDirGuard::new("dep-graph-ts-diamond-sibling");
    dir.write(
        "tsconfig.json",
        r#"{
  "files": [],
  "references": [
    { "path": "./packages/a" },
    { "path": "./packages/b" }
  ]
}
"#,
    );
    dir.write(
        "tsconfig.base.json",
        r#"{
  "compilerOptions": {
    "paths": {
      "@shared/*": ["shared/*"]
    }
  }
}
"#,
    );
    dir.write(
        "packages/a/tsconfig.json",
        r#"{
  "extends": "../../tsconfig.base.json",
  "compilerOptions": {
    "paths": {
      "@/*": ["./src/*"]
    }
  }
}
"#,
    );
    dir.write(
        "packages/b/tsconfig.json",
        r#"{
  "extends": "../../tsconfig.base.json"
}
"#,
    );
    dir.write("shared/common.ts", "export const sharedVal = 42;\n");
    dir.write("packages/a/src/only_a.ts", "export const aSecret = 1;\n");
    dir.write(
        "packages/a/src/a.ts",
        "import { sharedVal } from '@shared/common';\nimport { aSecret } from '@/only_a';\nexport const a = sharedVal + aSecret;\n",
    );
    dir.write(
        "packages/b/src/b.ts",
        "import { sharedVal } from '@shared/common';\nimport { missing } from '@/only_a';\nexport const b = sharedVal + missing;\n",
    );

    let analyzer = Arc::new(TreeSitterAstAnalyzer);
    let out_a = run_dep_graph(
        json!({
            "paths": ["packages/a/src/a.ts"],
            "direction": "deps",
            "includeExternal": true
        }),
        dir.path(),
        AnalyzeRuntimeConfig::default(),
        analyzer.clone(),
    )
    .await;
    assert!(!out_a.is_error, "unexpected error: {}", out_a.text);
    assert!(
        out_a.text.contains("packages/a/src/only_a.ts") && out_a.text.contains("shared/common.ts"),
        "expected package A to resolve both @/only_a and @shared/common:\n{}",
        out_a.text
    );

    let out_b = run_dep_graph(
        json!({
            "paths": ["packages/b/src/b.ts"],
            "direction": "deps",
            "includeExternal": true
        }),
        dir.path(),
        AnalyzeRuntimeConfig::default(),
        analyzer.clone(),
    )
    .await;
    assert!(!out_b.is_error, "unexpected error: {}", out_b.text);
    assert!(
        out_b.text.contains("Upstream (deps) (1): shared/common.ts"),
        "expected package B to inherit @shared/* via diamond extends:\n{}",
        out_b.text
    );
    assert!(
        !out_b.text.contains("packages/a/src/only_a.ts")
            && out_b.text.contains("- External (1): @/only_a"),
        "package A's @/* alias must not leak into package B:\n{}",
        out_b.text
    );

    // Array diamond extends: root extends [left, right], both extending base with baseUrl "src".
    let arr = TempDirGuard::new("dep-graph-ts-array-diamond");
    arr.write(
        "tsconfig.base.json",
        r#"{ "compilerOptions": { "baseUrl": "src" } }"#,
    );
    arr.write("tsconfig.left.json", r#"{ "extends": "./tsconfig.base.json" }"#);
    arr.write(
        "tsconfig.right.json",
        r#"{
  "extends": "./tsconfig.base.json",
  "compilerOptions": {
    "paths": { "@r/*": ["right/*"] }
  }
}"#,
    );
    arr.write(
        "tsconfig.json",
        r#"{ "extends": ["./tsconfig.left.json", "./tsconfig.right.json"] }"#,
    );
    arr.write("src/right/item.ts", "export const item = 7;\n");
    arr.write(
        "src/entry.ts",
        "import { item } from '@r/item';\nexport const x = item;\n",
    );

    let out_arr = run_dep_graph(
        json!({ "paths": ["src/entry.ts"], "direction": "deps" }),
        arr.path(),
        AnalyzeRuntimeConfig::default(),
        analyzer,
    )
    .await;
    assert!(!out_arr.is_error, "unexpected error: {}", out_arr.text);
    assert!(
        out_arr
            .text
            .contains("Upstream (deps) (1): src/right/item.ts"),
        "expected array diamond extends to preserve inherited baseUrl on second branch:\n{}",
        out_arr.text
    );
}

#[tokio::test]
async fn dep_graph_resolves_rust_custom_lib_name() {
    let dir = TempDirGuard::new("dep-graph-rust-lib-name");
    dir.write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"crates/*\"]\n",
    );
    dir.write(
        "crates/my-pkg/Cargo.toml",
        "\
[package]
name = \"my-pkg\"
version = \"0.1.0\"

[lib]
name = \"custom_core\"
",
    );
    dir.write("crates/my-pkg/src/lib.rs", "pub fn answer() -> i32 { 42 }\n");
    dir.write(
        "crates/app/Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    );
    dir.write(
        "crates/app/src/lib.rs",
        "use custom_core::answer;\npub fn main_val() -> i32 { answer() }\n",
    );

    let out = run_dep_graph(
        json!({ "paths": ["crates/app/src/lib.rs"], "direction": "deps" }),
        dir.path(),
        AnalyzeRuntimeConfig::default(),
        Arc::new(TreeSitterAstAnalyzer),
    )
    .await;

    assert!(!out.is_error, "unexpected error: {}", out.text);
    assert!(
        out.text
            .contains("Upstream (deps) (1): crates/my-pkg/src/lib.rs"),
        "expected [lib] name = \"custom_core\" to resolve to crates/my-pkg/src/lib.rs:\n{}",
        out.text
    );
}
