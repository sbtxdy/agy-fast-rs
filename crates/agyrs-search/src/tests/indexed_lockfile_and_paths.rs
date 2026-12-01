//! Tests for hot-index ignored/hidden subdir fallback, 2 MiB parity, default lockfile skipping,
//! `type: "glob"` default case-insensitivity, and checked path validation.

use super::TempWorkspace;
use crate::parse::types::DIR_SEARCH_MAX_FILE_BYTES;
use crate::{
    BatchSearchRequest, SearchQuery, SearchQueryType, SearchRuntimeConfig, run_batch_search,
    run_batch_search_request,
};
use agyrs_core::workspace::WorkspaceEngine;
use agyrs_core::{AstAnalyzer, NoopAstAnalyzer};
use serde_json::json;
use std::path::Path;
use std::sync::{Arc, OnceLock};

fn hot_config() -> SearchRuntimeConfig {
    static ENGINE: OnceLock<WorkspaceEngine> = OnceLock::new();
    let engine = ENGINE.get_or_init(WorkspaceEngine::new_default);
    SearchRuntimeConfig::default().with_workspace_engine(Some(engine))
}

fn split_sections(text: &str, count: usize) -> Vec<&str> {
    let starts: Vec<usize> = (1..=count)
        .map(|i| {
            text.find(&format!("## Query {i} "))
                .unwrap_or_else(|| panic!("missing ## Query {i} in:\n{text}"))
        })
        .collect();
    (0..count)
        .map(|idx| {
            let start = starts[idx];
            let end = starts.get(idx + 1).copied().unwrap_or(text.len());
            &text[start..end]
        })
        .collect()
}

#[tokio::test]
async fn indexed_hidden_default_ignored_and_gitignored_subdirs_fallback_cleanly() {
    let ws = TempWorkspace::new("indexed-subdir-fallback");
    std::fs::create_dir_all(ws.root.join(".git")).expect("create .git marker");
    ws.write_file(".gitignore", "gitignored_sub/\n");
    ws.write_file("src/normal.rs", "const FALLBACK_NEEDLE: usize = 0;\n");
    ws.write_file(".github/workflows/ci.yml", "run: echo FALLBACK_NEEDLE_GH\n");
    ws.write_file("dist/sub/bundle.js", "const x = 'FALLBACK_NEEDLE_DIST';\n");
    ws.write_file("target/tmp/artifact.txt", "FALLBACK_NEEDLE_TARGET\n");
    ws.write_file(
        "gitignored_sub/deep/secret.rs",
        "const SECRET: &str = \"FALLBACK_NEEDLE_GI\";\n",
    );

    let analyzer: Arc<dyn AstAnalyzer> = Arc::new(NoopAstAnalyzer);
    let cfg = hot_config();

    // Warm up the hot WorkspaceEngine at repo root and confirm ignored subdirs stay excluded.
    let warmup = run_batch_search(
        json!({
            "queries": [
                { "type": "text", "pattern": "FALLBACK_NEEDLE", "outputMode": "files_with_matches" }
            ]
        }),
        &ws.root,
        cfg,
        Arc::clone(&analyzer),
    )
    .await;
    assert!(!warmup.is_error, "warmup failed: {}", warmup.text);
    assert!(warmup.text.contains("src/normal.rs"), "{}", warmup.text);
    assert!(!warmup.text.contains("ci.yml"), "{}", warmup.text);
    assert!(!warmup.text.contains("bundle.js"), "{}", warmup.text);
    assert!(!warmup.text.contains("artifact.txt"), "{}", warmup.text);
    assert!(!warmup.text.contains("secret.rs"), "{}", warmup.text);

    // Every hidden, DEFAULT_IGNORE_DIRS, or root-.gitignore-excluded subdir must transparently
    // fall back to cold disk scanning whether targeted via `cwd` or `query.path`.
    let cases = [
        (".github/workflows", "ci.yml", "FALLBACK_NEEDLE_GH"),
        ("dist/sub", "bundle.js", "FALLBACK_NEEDLE_DIST"),
        ("target/tmp", "artifact.txt", "FALLBACK_NEEDLE_TARGET"),
        ("gitignored_sub", "deep/secret.rs", "FALLBACK_NEEDLE_GI"),
        ("gitignored_sub/deep", "secret.rs", "FALLBACK_NEEDLE_GI"),
    ];

    for (subdir, expected_file, token) in cases {
        let sub_cwd = ws.root.join(subdir);
        let by_cwd = run_batch_search(
            json!({
                "queries": [
                    { "type": "text", "pattern": token },
                    { "type": "glob", "pattern": "**/*" }
                ]
            }),
            &sub_cwd,
            cfg,
            Arc::clone(&analyzer),
        )
        .await;
        assert!(!by_cwd.is_error, "cwd={subdir} failed:\n{}", by_cwd.text);
        let secs = split_sections(&by_cwd.text, 2);
        assert!(
            secs[0].contains(expected_file) && secs[0].contains(token),
            "hot cwd={subdir} text missed {expected_file}:\n{}",
            secs[0]
        );
        assert!(
            secs[1].contains(expected_file),
            "hot cwd={subdir} glob missed {expected_file}:\n{}",
            secs[1]
        );

        let by_path = run_batch_search(
            json!({
                "queries": [
                    { "type": "text", "pattern": token, "path": subdir },
                    { "type": "glob", "pattern": "**/*", "path": subdir }
                ]
            }),
            &ws.root,
            cfg,
            Arc::clone(&analyzer),
        )
        .await;
        assert!(!by_path.is_error, "path={subdir} failed:\n{}", by_path.text);
        let p_secs = split_sections(&by_path.text, 2);
        assert!(
            p_secs[0].contains(expected_file) && p_secs[0].contains(token),
            "hot path={subdir} text missed {expected_file}:\n{}",
            p_secs[0]
        );
        assert!(
            p_secs[1].contains(expected_file),
            "hot path={subdir} glob missed {expected_file}:\n{}",
            p_secs[1]
        );
    }

    // Normal tracked subdirectory remains searchable via hot index.
    let normal_sub = run_batch_search(
        json!({
            "queries": [
                { "type": "text", "pattern": "FALLBACK_NEEDLE" }
            ]
        }),
        &ws.root.join("src"),
        cfg,
        analyzer,
    )
    .await;
    assert!(!normal_sub.is_error, "{}", normal_sub.text);
    assert!(normal_sub.text.contains("normal.rs"), "{}", normal_sub.text);
}

#[tokio::test]
async fn oversized_2mib_file_consistent_between_hot_index_and_cold_disk() {
    assert_eq!(
        DIR_SEARCH_MAX_FILE_BYTES as u64,
        agyrs_core::workspace::repo::MAX_INDEXED_FILE_BYTES
    );

    let ws = TempWorkspace::new("oversized-hot-cold");
    ws.write_file("src/small.rs", "const OVERSIZED_PARITY_TOKEN: usize = 1;\n");
    let big_content = format!(
        "OVERSIZED_PARITY_TOKEN\n{}",
        format!("{}\n", "a".repeat(100)).repeat(21_500)
    );
    assert!(big_content.len() > DIR_SEARCH_MAX_FILE_BYTES);
    ws.write_file("big/huge.txt", &big_content);

    let analyzer: Arc<dyn AstAnalyzer> = Arc::new(NoopAstAnalyzer);
    let payload = json!({
        "queries": [
            { "type": "text", "pattern": "OVERSIZED_PARITY_TOKEN" },
            { "type": "text", "pattern": "ABSENT_OVER_TOKEN" }
        ]
    });

    let cold = run_batch_search(
        payload.clone(),
        &ws.root,
        SearchRuntimeConfig::default(),
        Arc::clone(&analyzer),
    )
    .await;
    let hot = run_batch_search(payload, &ws.root, hot_config(), analyzer).await;

    assert!(!cold.is_error, "cold error: {}", cold.text);
    assert!(!hot.is_error, "hot error: {}", hot.text);
    assert_eq!(
        hot.text, cold.text,
        "hot indexed search must match cold disk output on >2 MiB files"
    );

    let secs = split_sections(&hot.text, 2);
    assert!(secs[0].contains("src/small.rs"), "q1:\n{}", secs[0]);
    assert!(
        secs[0].contains("[incomplete scan: 1 oversized; matches are a lower bound]"),
        "q1:\n{}",
        secs[0]
    );
    assert!(
        secs[0].contains("skipped 1 oversized file (>2 MiB): big/huge.txt"),
        "q1:\n{}",
        secs[0]
    );
    assert!(
        secs[1].contains("[incomplete scan: 1 oversized; matches are a lower bound]"),
        "q2:\n{}",
        secs[1]
    );
    assert!(
        secs[1].contains("skipped 1 oversized file (>2 MiB): big/huge.txt"),
        "q2:\n{}",
        secs[1]
    );
    assert!(secs[1].contains("(no matches)"), "q2:\n{}", secs[1]);
}

#[tokio::test]
async fn lockfiles_skipped_by_default_in_text_regex_across_cold_fused_and_hot_index() {
    let ws = TempWorkspace::new("lockfile-skip");
    ws.write_file("src/app.rs", "const LOCK_NEEDLE: &str = \"app\";\n");
    ws.write_file("Cargo.lock", "name = \"LOCK_NEEDLE\"\n");
    ws.write_file("package-lock.json", "{\"name\": \"LOCK_NEEDLE\"}\n");
    ws.write_file("pnpm-lock.yaml", "importer: LOCK_NEEDLE\n");

    let analyzer: Arc<dyn AstAnalyzer> = Arc::new(NoopAstAnalyzer);

    for (mode, cfg) in [
        ("cold", SearchRuntimeConfig::default()),
        ("hot", hot_config()),
    ] {
        // Single-query text search exercises non-fused `discover.rs` (cold) and `indexed.rs` (hot).
        let single = run_batch_search(
            json!({
                "queries": [
                    { "type": "text", "pattern": "LOCK_NEEDLE" }
                ]
            }),
            &ws.root,
            cfg,
            Arc::clone(&analyzer),
        )
        .await;
        assert!(!single.is_error, "{mode} single error: {}", single.text);
        assert!(
            single.text.contains("src/app.rs"),
            "{mode} single:\n{}",
            single.text
        );
        assert!(
            !single.text.contains("Cargo.lock")
                && !single.text.contains("package-lock.json")
                && !single.text.contains("pnpm-lock.yaml"),
            "{mode} single leaked lockfile:\n{}",
            single.text
        );
        assert!(
            !single.text.contains("[incomplete scan:") && !single.text.contains("skipped"),
            "{mode} single must not report incomplete scan for default lockfile skip:\n{}",
            single.text
        );

        // Multi-query batch exercises fused cold scanner and hot index with all opt-in overrides.
        let batch = run_batch_search(
            json!({
                "queries": [
                    { "type": "text", "pattern": "LOCK_NEEDLE", "outputMode": "files_with_matches" },
                    { "type": "regex", "pattern": "LOCK_NEEDLE", "outputMode": "files_with_matches" },
                    { "type": "text", "pattern": "LOCK_NEEDLE", "glob": "*.json", "outputMode": "files_with_matches" },
                    { "type": "text", "pattern": "LOCK_NEEDLE", "includeIgnored": true, "outputMode": "files_with_matches" },
                    { "type": "text", "pattern": "LOCK_NEEDLE", "glob": "*.lock", "outputMode": "files_with_matches" },
                    { "type": "text", "pattern": "LOCK_NEEDLE", "glob": "Cargo.lock", "outputMode": "files_with_matches" },
                    { "type": "text", "pattern": "LOCK_NEEDLE", "glob": "pnpm-lock.yaml", "outputMode": "files_with_matches" },
                    { "type": "text", "pattern": "LOCK_NEEDLE", "path": "Cargo.lock" },
                    { "type": "glob", "pattern": "**/*" },
                    { "type": "glob", "pattern": "Cargo.lock" }
                ]
            }),
            &ws.root,
            cfg,
            Arc::clone(&analyzer),
        )
        .await;
        assert!(!batch.is_error, "{mode} batch error: {}", batch.text);
        let secs = split_sections(&batch.text, 10);

        for (label, s) in [("text", secs[0]), ("regex", secs[1])] {
            assert!(s.contains("src/app.rs"), "{mode} {label}:\n{s}");
            assert!(
                !s.contains("Cargo.lock")
                    && !s.contains("package-lock.json")
                    && !s.contains("pnpm-lock.yaml"),
                "{mode} {label} leaked lockfile:\n{s}"
            );
            assert!(
                !s.contains("[incomplete scan:") && !s.contains("skipped"),
                "{mode} {label} false incomplete scan:\n{s}"
            );
        }

        // Generic `*.json` must still skip `package-lock.json`.
        assert!(
            secs[2].contains("(no matches)") && !secs[2].contains("package-lock.json"),
            "{mode} generic *.json leaked package-lock.json:\n{}",
            secs[2]
        );

        // `includeIgnored: true` includes all lockfiles.
        for expected in [
            "src/app.rs",
            "Cargo.lock",
            "package-lock.json",
            "pnpm-lock.yaml",
        ] {
            assert!(
                secs[3].contains(expected),
                "{mode} includeIgnored missed {expected}:\n{}",
                secs[3]
            );
        }

        // Explicit lockfile globs match lockfiles.
        assert!(
            secs[4].contains("Cargo.lock"),
            "{mode} glob *.lock:\n{}",
            secs[4]
        );
        assert!(
            secs[5].contains("Cargo.lock"),
            "{mode} glob Cargo.lock:\n{}",
            secs[5]
        );
        assert!(
            secs[6].contains("pnpm-lock.yaml"),
            "{mode} glob pnpm-lock.yaml:\n{}",
            secs[6]
        );

        // Single-file `path: "Cargo.lock"` never skips lockfiles.
        assert!(
            secs[7].contains("Cargo.lock") && secs[7].contains("LOCK_NEEDLE"),
            "{mode} single-file Cargo.lock:\n{}",
            secs[7]
        );

        // `type: "glob"` never skips lockfiles.
        for expected in [
            "Cargo.lock",
            "package-lock.json",
            "pnpm-lock.yaml",
            "src/app.rs",
        ] {
            assert!(
                secs[8].contains(expected),
                "{mode} glob **/* missed {expected}:\n{}",
                secs[8]
            );
        }
        assert!(
            secs[9].contains("Cargo.lock"),
            "{mode} glob Cargo.lock missed Cargo.lock:\n{}",
            secs[9]
        );
    }
}

#[tokio::test]
async fn glob_defaults_to_case_insensitive_and_respects_explicit_case_sensitive_true() {
    let ws = TempWorkspace::new("glob-default-case");
    ws.write_file("README.md", "README_ONLY\n");
    ws.write_file("docs/SubReadme.MD", "sub readme\n");
    ws.write_file("src/Main.RS", "fn main() {}\n");

    let analyzer: Arc<dyn AstAnalyzer> = Arc::new(NoopAstAnalyzer);

    for (mode, cfg) in [
        ("cold", SearchRuntimeConfig::default()),
        ("hot", hot_config()),
    ] {
        let out = run_batch_search(
            json!({
                "queries": [
                    { "type": "glob", "pattern": "*readme*" },
                    { "type": "glob", "pattern": "*readme*", "caseSensitive": true },
                    { "type": "glob", "pattern": "**/*.rs" },
                    { "type": "glob", "pattern": "**/*.rs", "caseSensitive": true },
                    { "type": "text", "pattern": "readme_only" },
                    { "type": "text", "pattern": "README_ONLY" }
                ]
            }),
            &ws.root,
            cfg,
            Arc::clone(&analyzer),
        )
        .await;
        assert!(!out.is_error, "{mode} error: {}", out.text);
        let secs = split_sections(&out.text, 6);

        assert!(
            secs[0].contains("README.md") && secs[0].contains("docs/SubReadme.MD"),
            "{mode} default glob should be case-insensitive:\n{}",
            secs[0]
        );
        assert!(
            secs[1].contains("(no files matched)"),
            "{mode} explicit caseSensitive:true must stay strict:\n{}",
            secs[1]
        );
        assert!(
            secs[2].contains("src/Main.RS"),
            "{mode} default glob **/*.rs should match uppercase extension:\n{}",
            secs[2]
        );
        assert!(
            secs[3].contains("(no files matched)"),
            "{mode} explicit caseSensitive:true **/*.rs must not match .RS:\n{}",
            secs[3]
        );
        assert!(
            secs[4].contains("(no matches)"),
            "{mode} text default should stay case-sensitive:\n{}",
            secs[4]
        );
        assert!(
            secs[5].contains("README.md"),
            "{mode} text exact case should match:\n{}",
            secs[5]
        );
    }

    // Typed SearchQuery::new aligns with JSON defaults.
    let typed_glob = SearchQuery::new(SearchQueryType::Glob, "*readme*");
    assert!(!typed_glob.case_sensitive);
    let typed_text = SearchQuery::new(SearchQueryType::Text, "README_ONLY");
    assert!(typed_text.case_sensitive);

    let typed_out = run_batch_search_request(
        BatchSearchRequest {
            queries: vec![typed_glob, typed_text],
            max_chars: None,
        },
        &ws.root,
        SearchRuntimeConfig::default(),
        analyzer,
    )
    .await;
    assert!(!typed_out.is_error, "{}", typed_out.text);
    let secs = split_sections(&typed_out.text, 2);
    assert!(
        secs[0].contains("README.md") && secs[0].contains("docs/SubReadme.MD"),
        "typed glob:\n{}",
        secs[0]
    );
    assert!(secs[1].contains("README.md"), "typed text:\n{}", secs[1]);
}

#[tokio::test]
async fn checked_path_rejects_drive_relative_and_control_char_paths() {
    let ws = TempWorkspace::new("checked-paths");
    ws.write_file("src/ok.rs", "const OK: usize = 1;\n");
    let analyzer: Arc<dyn AstAnalyzer> = Arc::new(NoopAstAnalyzer);

    let ctrl_out = run_batch_search(
        json!({
            "queries": [
                { "type": "text", "pattern": "OK", "path": "src/ok\0.rs" }
            ]
        }),
        &ws.root,
        SearchRuntimeConfig::default(),
        Arc::clone(&analyzer),
    )
    .await;
    assert!(
        ctrl_out.is_error,
        "expected control-char rejection:\n{}",
        ctrl_out.text
    );
    assert!(
        ctrl_out.text.contains("control characters"),
        "unexpected error:\n{}",
        ctrl_out.text
    );

    if cfg!(windows) {
        for bad in ["C:foo", "\\foo", "/foo/bar"] {
            let bad_path = run_batch_search(
                json!({
                    "queries": [
                        { "type": "text", "pattern": "OK", "path": bad }
                    ]
                }),
                &ws.root,
                SearchRuntimeConfig::default(),
                Arc::clone(&analyzer),
            )
            .await;
            assert!(
                bad_path.is_error,
                "expected query.path drive-relative rejection for {bad}:\n{}",
                bad_path.text
            );
            assert!(
                bad_path.text.contains("Windows drive-relative path"),
                "unexpected query.path error for {bad}:\n{}",
                bad_path.text
            );

            let bad_cwd = run_batch_search(
                json!({
                    "queries": [
                        { "type": "text", "pattern": "OK" }
                    ]
                }),
                Path::new(bad),
                SearchRuntimeConfig::default(),
                Arc::clone(&analyzer),
            )
            .await;
            assert!(
                bad_cwd.is_error,
                "expected cwd drive-relative rejection for {bad}:\n{}",
                bad_cwd.text
            );
            assert!(
                bad_cwd.text.contains("Windows drive-relative path"),
                "unexpected cwd error for {bad}:\n{}",
                bad_cwd.text
            );
        }
    }
}
