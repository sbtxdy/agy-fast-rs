use super::{TempDirGuard, run_git_sync};
use crate::{DiffImpactRequest, run_affected_tests, run_diff_impact_request};
use agyrs_core::ToolRuntimeConfig;
use agyrs_outline::TreeSitterAstAnalyzer;
use std::sync::Arc;

#[tokio::test]
async fn follows_three_reverse_edges_and_separates_package_and_name_evidence() {
    let ws = TempDirGuard::new("affected");
    ws.write(
        "Cargo.toml",
        "[package]\nname=\"local-lib\"\nversion=\"0.1.0\"\n",
    );
    ws.write(
        "src/lib.rs",
        "pub fn local() {}\n#[test]\nfn has_test() {}\n",
    );
    ws.write(
        "web/package.json",
        r#"{"name":"web","devDependencies":{"vitest":"1"}}"#,
    );
    ws.write("web/src/a b.ts", "export const a = 1;");
    ws.write("web/src/b.ts", "export {a} from './a b';");
    ws.write("web/src/c.ts", "export {a} from './b';");
    ws.write("web/test/client.spec.ts", "import {a} from '../src/c';");
    ws.write("web/test/a b.test.ts", "export const noImport = 0;");
    ws.write("web/test/bad$(x).spec.ts", "import {a} from '../src/c';");
    let out = run_affected_tests(
        vec!["web/src/a b.ts".into(), "src/lib.rs".into()],
        None,
        ws.path(),
        ToolRuntimeConfig::default(),
        Arc::new(TreeSitterAstAnalyzer),
    )
    .await;
    assert!(!out.is_error, "{}", out.text);
    assert!(
        out.text.contains("[dep-graph]") && out.text.contains("client.spec.ts"),
        "{}",
        out.text
    );
    assert!(
        out.text
            .lines()
            .any(|line| line.contains("[candidate]") && line.contains("a b.test.ts")),
        "{}",
        out.text
    );
    assert!(
        out.text.contains("cargo test -p local-lib --lib"),
        "{}",
        out.text
    );
    assert!(!out.text.contains("bad$(x)"), "{}", out.text);
}

#[tokio::test]
async fn diff_test_recommendations_are_opt_in_with_the_same_default_budget() {
    let ws = TempDirGuard::new("affected-diff");
    ws.write("src/alpha.py", "def alpha(): return 1\n");
    ws.write("tests/test_alpha.py", "from src.alpha import alpha\n");
    run_git_sync(ws.path(), &["init", "-q"]);
    run_git_sync(ws.path(), &["add", "."]);
    run_git_sync(ws.path(), &["commit", "-qm", "base"]);
    ws.write("src/alpha.py", "def alpha(): return 2\n");
    for with_tests in [false, true] {
        let out = run_diff_impact_request(
            DiffImpactRequest {
                with_tests,
                ..DiffImpactRequest::default()
            },
            ws.path(),
            ToolRuntimeConfig::default(),
            Arc::new(TreeSitterAstAnalyzer),
        )
        .await;
        assert!(!out.is_error, "{}", out.text);
        assert_eq!(
            out.text.contains("Suggested Checks"),
            with_tests,
            "{}",
            out.text
        );
        assert_eq!(out.text.contains("pytest"), with_tests, "{}", out.text);
    }
}

#[tokio::test]
async fn identifies_go_package_rust_integration_and_js_manifest_targets_without_git() {
    let ws = TempDirGuard::new("affected-packages");
    ws.write(
        "crates/a/Cargo.toml",
        "[package]\nname=\"my-crate\"\nversion=\"0.1.0\"\n",
    );
    ws.write("crates/a/tests/flow/main.rs", "#[test]\nfn contract() {}\n");
    ws.write("svc/go.mod", "module example.com/svc\n");
    ws.write("svc/adder/lib.go", "package adder\n");
    ws.write(
        "web/package.json",
        r#"{"name":"app","scripts":{"test":"node --test"}}"#,
    );
    ws.write("web/tests/app.test.js", "console.log('ok');");
    let out = run_affected_tests(
        vec![
            "crates/a/tests/flow/main.rs".into(),
            "svc/adder/lib.go".into(),
            "web/package.json".into(),
        ],
        None,
        ws.path(),
        ToolRuntimeConfig::default(),
        Arc::new(TreeSitterAstAnalyzer),
    )
    .await;
    assert!(!out.is_error, "{}", out.text);
    assert!(
        out.text.contains("cargo test -p my-crate --test flow"),
        "{}",
        out.text
    );
    assert!(out.text.contains("go test ./adder/..."), "{}", out.text);
    assert!(
        out.text
            .lines()
            .any(|l| l.contains("[pkg-scope]") && l.contains("node --test ./tests/app.test.js")),
        "{}",
        out.text
    );
}

#[tokio::test]
async fn finds_js_directory_tests_and_cargo_contracts_without_project_specific_names() {
    let ws = TempDirGuard::new("affected-contracts");
    ws.write("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\n");
    ws.write(
        "crates/app/Cargo.toml",
        "[package]\nname=\"demo\"\nversion=\"0.1.0\"\n",
    );
    ws.write(
        "crates/app/src/lib.rs",
        "pub mod schemas;\n#[cfg(test)] mod contract_tests;\n",
    );
    ws.write("crates/app/src/schemas.rs", "pub const COUNT: usize = 2;\n");
    ws.write(
        "crates/app/src/contract_tests.rs",
        "#[test]\nfn reads_template() { assert_ne!(\"assets/data.json\", \"\"); }",
    );
    ws.write(
        "crates/app/tests/contract_snapshot.rs",
        "#[test]\nfn snapshot() {}",
    );
    ws.write("assets/data.json", "{}");
    ws.write("web/package.json", r#"{"scripts":{"test":"vitest"}}"#);
    ws.write("web/__tests__/check.ts", "export const check = 1;");
    ws.write("web/tests/check.mjs", "export const check = 1;");
    for (path, expected) in [
        (
            "assets/data.json",
            &["cargo test -p demo --lib contract_tests"][..],
        ),
        (
            "crates/app/src/schemas.rs",
            &["cargo test -p demo --test contract_snapshot"][..],
        ),
        (
            "web/package.json",
            &["./__tests__/check.ts", "./tests/check.mjs"][..],
        ),
    ] {
        let out = run_affected_tests(
            vec![path.into()],
            None,
            ws.path(),
            ToolRuntimeConfig::default(),
            Arc::new(TreeSitterAstAnalyzer),
        )
        .await;
        for target in expected {
            assert!(out.text.contains(target), "{path}: {}", out.text);
        }
        assert!(!out.text.contains("cd ./crates/app"), "{}", out.text);
    }
}

#[tokio::test]
async fn deleted_integration_targets_do_not_generate_stale_cargo_commands() {
    let ws = TempDirGuard::new("affected-deleted");
    ws.write(
        "Cargo.toml",
        "[package]\nname=\"sample\"\nversion=\"0.1.0\"\n",
    );
    ws.write("src/lib.rs", "pub fn api() {}\n");
    ws.write("tests/old.rs", "#[test]\nfn old() {}\n");
    run_git_sync(ws.path(), &["init", "-q"]);
    run_git_sync(ws.path(), &["add", "."]);
    run_git_sync(ws.path(), &["commit", "-qm", "base"]);
    std::fs::remove_file(ws.path().join("tests/old.rs")).expect("remove old target");
    let out = run_affected_tests(
        Vec::new(),
        Some("HEAD".into()),
        ws.path(),
        ToolRuntimeConfig::default(),
        Arc::new(TreeSitterAstAnalyzer),
    )
    .await;
    assert!(!out.is_error, "{}", out.text);
    assert!(out.text.contains("cargo test -p sample"), "{}", out.text);
    assert!(!out.text.contains("--test old"), "{}", out.text);
}

#[tokio::test]
async fn verified_warm_graph_answers_do_not_cross_with_tests_modes() {
    let ws = TempDirGuard::new("affected-warm");
    ws.write("web/a.ts", "export const a=1;\n");
    ws.write("web/consumer.test.ts", "import {a} from './a';\n");
    ws.write("web/package.json", r#"{"devDependencies":{"jest":"1"}}"#);
    run_git_sync(ws.path(), &["init", "-q"]);
    run_git_sync(ws.path(), &["add", "."]);
    run_git_sync(ws.path(), &["commit", "-qm", "base"]);
    ws.write("web/a.ts", "export const a=2;\n");
    for with_tests in [false, true, false, true] {
        let out = run_diff_impact_request(
            DiffImpactRequest {
                with_tests,
                ..DiffImpactRequest::default()
            },
            ws.path(),
            ToolRuntimeConfig {
                workspace_engine: Some(agyrs_core::workspace::WorkspaceEngine::global()),
                ..Default::default()
            },
            Arc::new(TreeSitterAstAnalyzer),
        )
        .await;
        assert!(!out.is_error, "{}", out.text);
        assert_eq!(
            out.text.contains("jest --runTestsByPath"),
            with_tests,
            "{}",
            out.text
        );
    }
}
