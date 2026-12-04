//! Glob discovery/stats, sorting, hardened read-only git, and byte-ceiling budget tests.

use super::TempWorkspace;
use crate::{SearchRuntimeConfig, run_batch_search};
use agyrs_core::{AstAnalyzer, NoopAstAnalyzer};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

#[tokio::test]
async fn glob_negation_with_stats_fallback_and_ignored_penetration() {
    let ws = TempWorkspace::new("glob-stats");
    ws.write_file(".gitignore", "ignored_dir/\n*.log\n");
    ws.write_file("src/alpha.ts", "a\nb\nc\n");
    ws.write_file("src/alpha.test.ts", "test\n");
    ws.write_file("src/proxy-client.ts", "export const p = 1;\n");
    ws.write_bytes(
        "assets/logo.bin",
        &[0x89, 0x50, 0x4E, 0x47, 0x00, 0x01, 0x02],
    );
    ws.write_file("dist/bundle.js", "console.log('dist-hit');\n");
    ws.write_file("ignored_dir/secret.ts", "const secret = 'hidden';\n");

    let analyzer = Arc::new(NoopAstAnalyzer);
    let out = run_batch_search(
        json!({
            "queries": [
                { "type": "glob", "pattern": "*.ts,!*.test.ts", "withStats": true },
                { "type": "glob", "pattern": "assets/*", "withStats": true },
                { "type": "glob", "pattern": "proxy" },
                { "type": "glob", "pattern": "alpha|bundle" },
                { "type": "text", "pattern": "dist-hit", "path": "dist" },
                { "type": "text", "pattern": "hidden", "includeIgnored": true }
            ]
        }),
        &ws.root,
        SearchRuntimeConfig::default(),
        analyzer,
    )
    .await;

    assert!(!out.is_error, "unexpected error: {}", out.text);
    let q1_section = out
        .text
        .split("## Query 2 ")
        .next()
        .unwrap_or(out.text.as_str());
    assert!(q1_section.contains("src/alpha.ts (3 lines, "));
    assert!(!q1_section.contains("src/alpha.test.ts"));
    assert!(out.text.contains("assets/logo.bin (binary, "));
    assert!(
        out.text.contains("try \"*proxy*\" for substring matches"),
        "expected bare-word glob hint:\n{}",
        out.text
    );
    assert!(
        out.text
            .contains("hint: glob uses * and {a,b}, not regex |"),
        "expected regex '|' glob syntax hint:\n{}",
        out.text
    );
    assert!(out.text.contains("dist/bundle.js"));
    assert!(out.text.contains("ignored_dir/secret.ts"));
}

#[tokio::test]
async fn glob_sort_by_mtime_orders_newest_first() {
    let ws = TempWorkspace::new("mtime");
    ws.write_file("a_old.txt", "old\n");
    std::thread::sleep(Duration::from_millis(30));
    ws.write_file("z_new.txt", "new\n");

    let analyzer = Arc::new(NoopAstAnalyzer);
    let out = run_batch_search(
        json!({
            "queries": [
                { "type": "glob", "pattern": "*.txt", "sortBy": "mtime" }
            ]
        }),
        &ws.root,
        SearchRuntimeConfig::default(),
        analyzer,
    )
    .await;

    assert!(!out.is_error, "{}", out.text);
    let pos_new = out.text.find("z_new.txt").expect("z_new present");
    let pos_old = out.text.find("a_old.txt").expect("a_old present");
    assert!(
        pos_new < pos_old,
        "expected newer file first:\n{}",
        out.text
    );
}

#[tokio::test]
async fn git_security_blocks_hostile_payloads() {
    let ws = TempWorkspace::new("git-sec");
    let hostile = [
        "commit -m evil",
        "push origin main",
        "branch new-branch",
        "branch -D main",
        "tag v1.0",
        "stash pop",
        "stash drop",
        "worktree add ../x",
        "remote add evil https://x",
        "diff --output=/tmp/x",
        "log --config=core.pager=evil",
        "status && rm -rf /",
    ];
    let queries: Vec<_> = hostile
        .iter()
        .map(|p| json!({ "type": "git", "pattern": p }))
        .collect();

    let analyzer = Arc::new(NoopAstAnalyzer);
    let out = run_batch_search(
        json!({ "queries": queries }),
        &ws.root,
        SearchRuntimeConfig::default(),
        analyzer,
    )
    .await;

    assert!(out.is_error, "all hostile git queries must fail");
    assert!(out.text.contains("ERROR:"));
    assert!(!out.text.contains("(empty output)"));
}

#[tokio::test]
async fn git_readonly_check_ignore_and_grep_exit_1() {
    let ws = TempWorkspace::new("git-readonly");
    let ci_active = std::env::var_os("CI").is_some_and(|v| !v.is_empty());
    let init_status = match std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&ws.root)
        .status()
    {
        Ok(status) => status,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound && !ci_active => {
            eprintln!("[SKIP] git_readonly_check_ignore_and_grep_exit_1: `git` not found in PATH");
            return;
        }
        Err(err) => panic!("failed to launch `git init`: {err}"),
    };
    assert!(
        init_status.success(),
        "`git init -q` failed with status: {init_status}"
    );
    ws.write_file(".gitignore", "ignored.log\n");
    ws.write_file("tracked.txt", "hello git\n");
    let add_status = std::process::Command::new("git")
        .args(["add", ".gitignore", "tracked.txt"])
        .current_dir(&ws.root)
        .status()
        .expect("spawn `git add` after `git init` succeeded");
    assert!(
        add_status.success(),
        "`git add` failed with status: {add_status}"
    );

    let analyzer = Arc::new(NoopAstAnalyzer);
    let out = run_batch_search(
        json!({
            "queries": [
                { "type": "git", "pattern": "status --short" },
                { "type": "git", "pattern": "check-ignore tracked.txt" },
                { "type": "git", "pattern": "grep nonexistent_token_xyz" }
            ]
        }),
        &ws.root,
        SearchRuntimeConfig::default(),
        analyzer,
    )
    .await;

    assert!(!out.is_error, "{}", out.text);
    assert!(out.text.contains("tracked.txt"));
    assert!(out.text.contains("(not ignored)"));
    assert!(out.text.contains("(no matches)"));
}

#[tokio::test]
async fn enforces_hard_byte_ceiling_and_broad_scan_tip() {
    let ws = TempWorkspace::new("byte-cap");
    let mut big = String::new();
    for i in 0..80 {
        big.push_str(&format!(
            "line {i:03}: 🚀中文测试匹配行 needle_token {}\n",
            "x".repeat(120)
        ));
    }
    ws.write_file("src/big_a.txt", &big);
    ws.write_file("src/big_b.txt", &big);

    let analyzer = Arc::new(NoopAstAnalyzer);
    let default_cfg = SearchRuntimeConfig::default();
    let out_9800 = run_batch_search(
        json!({
            "queries": [
                { "type": "text", "pattern": "needle_token", "maxResults": 100 },
                { "type": "text", "pattern": "中文测试", "maxResults": 100 }
            ]
        }),
        &ws.root,
        default_cfg,
        Arc::clone(&analyzer) as Arc<dyn AstAnalyzer>,
    )
    .await;

    assert!(!out_9800.is_error);
    assert!(
        out_9800.text.len() <= default_cfg.inline_max_bytes,
        "output {}B exceeded ceiling {}B",
        out_9800.text.len(),
        default_cfg.inline_max_bytes
    );

    let tight_cfg = SearchRuntimeConfig {
        inline_max_bytes: 1_200,
        call_timeout_secs: 30,
        workspace_engine: None,
    };
    let out_tight = run_batch_search(
        json!({
            "queries": [
                { "type": "text", "pattern": "needle_token", "maxResults": 80 }
            ]
        }),
        &ws.root,
        tight_cfg,
        analyzer,
    )
    .await;

    assert!(!out_tight.is_error);
    assert!(
        out_tight.text.len() <= tight_cfg.inline_max_bytes,
        "tight output {}B exceeded {}B",
        out_tight.text.len(),
        tight_cfg.inline_max_bytes
    );
    assert!(
        out_tight.text.contains("outputMode:"),
        "expected broad-scan or inline outputMode hint: {}",
        out_tight.text
    );
}

#[tokio::test]
async fn git_query_rejects_regular_file_path_with_actionable_error() {
    let ws = TempWorkspace::new("git-file-path-err");
    ws.write_file("src/main.rs", "fn main() {}\n");

    let analyzer = Arc::new(NoopAstAnalyzer);
    let out = run_batch_search(
        json!({
            "queries": [
                { "type": "git", "pattern": "log -n 5", "path": "src/main.rs" }
            ]
        }),
        &ws.root,
        SearchRuntimeConfig::default(),
        analyzer,
    )
    .await;

    assert!(out.is_error, "expected git file path error:\n{}", out.text);
    assert!(
        out.text.contains("-- <file>") && out.text.contains("src/main.rs"),
        "expected actionable '-- <file>' instruction:\n{}",
        out.text
    );
}
