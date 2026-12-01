//! SessionStart workspace snapshot builder.

mod git_log_fast;
mod git_summary;
mod manifest;
mod manifest_parsers;
mod rules_limit;
mod sanitize;
mod tree;
mod workspace;

use agy_core::budget::{slice_utf8_bytes, truncate_with_byte_notice};
use agy_core::limits::{DEFAULT_SNAPSHOT_GIT_TIMEOUT_MS, MAX_SNAPSHOT_BYTES};
use serde::Serialize;
use serde_json::Value;
use std::path::Path;
use std::time::Duration;

const DEFAULT_SCAN_TIMEOUT_MS: u64 = 250;

#[derive(Serialize)]
struct SessionStartResponse {
    #[serde(rename = "injectSteps")]
    inject_steps: Vec<InjectStep>,
}

#[derive(Serialize)]
struct InjectStep {
    #[serde(rename = "systemMessage")]
    system_message: SystemMessagePayload,
}

#[derive(Serialize)]
struct SystemMessagePayload {
    #[serde(rename = "systemMessage")]
    system_message: String,
}

fn fit_section_to_bytes(section: &str, budget_bytes: usize, marker: &str) -> String {
    if budget_bytes == 0 || section.is_empty() {
        return String::new();
    }
    if section.len() <= budget_bytes {
        return section.to_string();
    }
    if budget_bytes <= marker.len().saturating_add(1) {
        return slice_utf8_bytes(section, budget_bytes).to_string();
    }
    let cutoff = budget_bytes - marker.len() - 1;
    let mut trimmed = slice_utf8_bytes(section, cutoff);
    if let Some(last_nl) = trimmed.rfind('\n')
        && last_nl > 0
    {
        trimmed = &trimmed[..last_nl];
    }
    let result = format!("{trimmed}\n{marker}");
    if result.len() <= budget_bytes {
        result
    } else {
        slice_utf8_bytes(&result, budget_bytes).to_string()
    }
}

async fn collect_project_and_tree(
    workspace_dir: &Path,
    timeout_ms: u64,
) -> (Option<String>, Option<String>, Option<String>) {
    let budget = Duration::from_millis(timeout_ms.max(1));
    let deadline = std::time::Instant::now() + budget;
    let dir = workspace_dir.to_path_buf();

    match tokio::time::timeout(
        budget,
        tokio::task::spawn_blocking(move || {
            let mut scan = tree::scan_workspace_entries(&dir, deadline);
            let oversized = rules_limit::detect_oversized_workspace_rule_files(
                &dir,
                &scan,
                deadline,
                rules_limit::ANTIGRAVITY_RULE_FILE_MAX_BYTES,
            );
            let rule_warning = rules_limit::format_rule_limit_notice(
                &oversized,
                rules_limit::ANTIGRAVITY_RULE_FILE_MAX_BYTES,
            );
            let project = manifest::build_manifest_summary_from_scan(&dir, &mut scan, deadline);
            let layout = tree::format_two_level_tree_from_scan(&dir, &scan, deadline);
            (rule_warning, project, layout)
        }),
    )
    .await
    {
        Ok(Ok(triple)) => triple,
        Ok(Err(_)) => (None, None, None),
        Err(_) => (
            None,
            None,
            Some("Layout (2 levels):\n  ... (scan timed out)".to_string()),
        ),
    }
}

/// Builds a bounded UTF-8 workspace snapshot by concurrently collecting Git summary,
/// project manifests / key docs, oversized rule-file warnings, and a 2-level directory tree.
pub async fn build_workspace_snapshot(
    workspace_dir: &Path,
    max_bytes: usize,
    git_timeout_ms: u64,
) -> Option<String> {
    if max_bytes == 0 {
        return None;
    }

    let meta = tokio::time::timeout(
        Duration::from_millis(DEFAULT_SCAN_TIMEOUT_MS),
        tokio::fs::metadata(workspace_dir),
    )
    .await
    .ok()?
    .ok()?;
    if !meta.is_dir() {
        return None;
    }

    let (git_summary, (rule_warning, project_summary, tree_summary)) = tokio::join!(
        git_summary::collect_git_summary(workspace_dir, git_timeout_ms),
        collect_project_and_tree(workspace_dir, DEFAULT_SCAN_TIMEOUT_MS),
    );

    if rule_warning.is_none()
        && git_summary.is_none()
        && project_summary.is_none()
        && tree_summary.is_none()
    {
        return None;
    }

    let clean_ws = sanitize::sanitize_snapshot_text(&workspace_dir.to_string_lossy(), None);
    let header = format!("[agy-fast startup snapshot] Workspace: {clean_ws}");

    let mut sections: Vec<&str> = vec![header.as_str()];
    if let Some(ref warn) = rule_warning {
        sections.push(warn.as_str());
    }
    if let Some(ref git) = git_summary {
        sections.push(git.as_str());
    }
    if let Some(ref project) = project_summary {
        sections.push(project.as_str());
    }
    if let Some(ref layout) = tree_summary {
        sections.push(layout.as_str());
    }

    let full = sections.join("\n");
    if full.len() <= max_bytes {
        return Some(full);
    }

    let suffix = "... [snapshot capped]";
    if max_bytes <= header.len().saturating_add(suffix.len()).saturating_add(4) {
        return Some(truncate_with_byte_notice(&full, max_bytes));
    }

    let remaining_after_header = max_bytes - header.len();
    let non_empty_count = usize::from(rule_warning.is_some())
        + usize::from(git_summary.is_some())
        + usize::from(project_summary.is_some())
        + usize::from(tree_summary.is_some());
    let available_for_bodies = remaining_after_header.saturating_sub(non_empty_count);

    let mut warn_part = String::new();
    let mut project_part = String::new();
    let mut git_part = String::new();
    let mut tree_part = String::new();
    let mut budget_left = available_for_bodies;

    if let Some(ref warn) = rule_warning {
        let other_present =
            git_summary.is_some() || project_summary.is_some() || tree_summary.is_some();
        let warn_cap = if other_present {
            warn.len().min((available_for_bodies / 4).max(120))
        } else {
            budget_left
        };
        warn_part = fit_section_to_bytes(warn, budget_left.min(warn_cap), "...");
        budget_left = budget_left.saturating_sub(warn_part.len());
    }

    if let Some(ref project) = project_summary
        && budget_left > 0
    {
        let other_present = git_summary.is_some() || tree_summary.is_some();
        let project_cap = if other_present {
            project.len().min((available_for_bodies / 4).max(80))
        } else {
            budget_left
        };
        project_part = fit_section_to_bytes(
            project,
            budget_left.min(project_cap),
            "  ... [project capped]",
        );
        budget_left = budget_left.saturating_sub(project_part.len());
    }

    if let Some(ref git) = git_summary
        && budget_left > 0
    {
        let git_cap = if tree_summary.is_some() {
            git.len().min(((budget_left * 48) / 100).max(100))
        } else {
            budget_left
        };
        git_part = fit_section_to_bytes(git, budget_left.min(git_cap), "  ... [git capped]");
        budget_left = budget_left.saturating_sub(git_part.len());
    }

    if let Some(ref layout) = tree_summary
        && budget_left > 0
    {
        tree_part = fit_section_to_bytes(layout, budget_left, suffix);
    }

    let mut assembled_parts: Vec<&str> = vec![header.as_str()];
    if !warn_part.is_empty() {
        assembled_parts.push(warn_part.as_str());
    }
    if !git_part.is_empty() {
        assembled_parts.push(git_part.as_str());
    }
    if !project_part.is_empty() {
        assembled_parts.push(project_part.as_str());
    }
    if !tree_part.is_empty() {
        assembled_parts.push(tree_part.as_str());
    }

    let mut assembled = assembled_parts.join("\n");
    if assembled.len() > max_bytes {
        assembled = fit_section_to_bytes(&assembled, max_bytes, suffix);
    }
    if assembled.len() > max_bytes {
        assembled = slice_utf8_bytes(&assembled, max_bytes).to_string();
    }
    Some(assembled)
}

/// Processes SessionStart hook stdin JSON and always returns valid fail-open JSON (`{}` on failure).
pub async fn run_session_start_from_stdin(raw_stdin: &str) -> String {
    let trimmed = raw_stdin.trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        return "{}".to_string();
    }

    let Ok(Value::Object(payload)) = serde_json::from_str::<Value>(trimmed) else {
        return "{}".to_string();
    };

    let Some(workspace_dir) = workspace::resolve_session_workspace(&payload) else {
        return "{}".to_string();
    };

    let Some(mut snapshot) = build_workspace_snapshot(
        &workspace_dir,
        MAX_SNAPSHOT_BYTES,
        DEFAULT_SNAPSHOT_GIT_TIMEOUT_MS,
    )
    .await
    else {
        return "{}".to_string();
    };

    if snapshot.len() > MAX_SNAPSHOT_BYTES {
        snapshot = truncate_with_byte_notice(&snapshot, MAX_SNAPSHOT_BYTES);
    }

    let response = SessionStartResponse {
        inject_steps: vec![InjectStep {
            system_message: SystemMessagePayload {
                system_message: snapshot,
            },
        }],
    };

    serde_json::to_string(&response).unwrap_or_else(|_| "{}".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use agy_core::paths::{get_home_dir, to_posix_path};
    use serde_json::json;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDirGuard {
        path: PathBuf,
    }

    impl TempDirGuard {
        fn new(prefix: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "agy-snapshot-{prefix}-{}-{seq}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).expect("create temp dir");
            Self { path: dir }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn extract_system_message(raw_json: &str) -> Option<String> {
        let parsed: Value = serde_json::from_str(raw_json).ok()?;
        parsed
            .get("injectSteps")?
            .as_array()?
            .first()?
            .get("systemMessage")?
            .get("systemMessage")?
            .as_str()
            .map(str::to_string)
    }

    fn path_to_file_uri(path: &Path) -> String {
        let posix = to_posix_path(&path.to_string_lossy()).replace(' ', "%20");
        if cfg!(windows) {
            format!("file:///{posix}")
        } else {
            format!("file://{posix}")
        }
    }

    #[tokio::test]
    async fn fails_open_on_empty_malformed_and_non_object_stdin() {
        let cases = [
            "",
            "   \n\t ",
            "{not-valid-json",
            "[]",
            "123",
            "null",
            "\"plain string\"",
            r#"{"cwd":"/nonexistent/path/for/agy-snapshot-test"}"#,
        ];

        for input in cases {
            let out = run_session_start_from_stdin(input).await;
            assert_eq!(out, "{}", "expected fail-open {{}} for input: {input:?}");
        }
    }

    #[tokio::test]
    async fn rejects_filesystem_root_home_and_installed_plugin_dirs() {
        let fs_root = std::env::temp_dir()
            .ancestors()
            .last()
            .expect("filesystem root")
            .to_path_buf();

        let root_cwd_in = json!({ "cwd": fs_root }).to_string();
        assert_eq!(run_session_start_from_stdin(&root_cwd_in).await, "{}");

        let root_ws_in = json!({ "workspacePaths": [fs_root] }).to_string();
        assert_eq!(run_session_start_from_stdin(&root_ws_in).await, "{}");

        if let Some(home) = get_home_dir()
            && home.is_dir()
        {
            let home_cwd_in = json!({ "cwd": home }).to_string();
            assert_eq!(run_session_start_from_stdin(&home_cwd_in).await, "{}");

            let home_ws_in = json!({ "workspace_roots": [home] }).to_string();
            assert_eq!(run_session_start_from_stdin(&home_ws_in).await, "{}");
        }

        let sandbox = TempDirGuard::new("plugin-reject");
        let plugin_dir = sandbox
            .path()
            .join(".gemini")
            .join("config")
            .join("plugins")
            .join("agy-fast");
        std::fs::create_dir_all(&plugin_dir).expect("create fake plugin dir");
        std::fs::write(plugin_dir.join("plugin.json"), r#"{"name":"agy-fast"}"#)
            .expect("write plugin.json");

        let plugin_in = json!({ "cwd": plugin_dir }).to_string();
        assert_eq!(run_session_start_from_stdin(&plugin_in).await, "{}");

        // When an unsafe root is followed by a valid project directory, skips unsafe and picks valid.
        let valid_proj = sandbox.path().join("my-app");
        std::fs::create_dir_all(&valid_proj).expect("create valid project");
        std::fs::write(valid_proj.join("README.md"), "# My App\n").expect("write readme");

        let mixed_in = json!({
            "cwd": plugin_dir,
            "workspacePaths": [fs_root, path_to_file_uri(&valid_proj)],
        })
        .to_string();
        let mixed_out = run_session_start_from_stdin(&mixed_in).await;
        let msg = extract_system_message(&mixed_out).expect("expected valid snapshot");
        assert!(msg.contains("Docs: README.md"), "snapshot: {msg}");
    }

    #[tokio::test]
    async fn builds_project_snapshot_with_manifests_tree_and_ignores_noisy_dirs() {
        let ws = TempDirGuard::new("project");
        let root = ws.path();

        std::fs::create_dir_all(root.join("src").join("utils")).expect("mkdir src/utils");
        std::fs::create_dir_all(root.join("node_modules").join("noisy"))
            .expect("mkdir node_modules");
        std::fs::create_dir_all(root.join("target").join("debug")).expect("mkdir target");
        std::fs::create_dir_all(root.join("tmp")).expect("mkdir tmp");

        std::fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"sample-rust-app\"\nversion = \"0.1.0\"\n",
        )
        .expect("write Cargo.toml");
        std::fs::write(
            root.join("package.json"),
            r#"{"name":"sample-web","scripts":{"build":"vite build","test":"vitest"}}"#,
        )
        .expect("write package.json");
        std::fs::write(root.join("Dockerfile"), "FROM scratch\n").expect("write Dockerfile");
        std::fs::write(root.join("AGENTS.md"), "# Agent rules\n").expect("write AGENTS.md");
        std::fs::write(root.join("README.md"), "# Sample\n").expect("write README.md");
        std::fs::write(root.join("src").join("main.rs"), "fn main() {}\n").expect("write main.rs");
        std::fs::write(
            root.join("src").join("utils").join("helper.rs"),
            "pub fn ok() {}\n",
        )
        .expect("write helper.rs");
        std::fs::write(
            root.join("node_modules").join("noisy").join("junk.js"),
            "module.exports = {};\n",
        )
        .expect("write junk.js");
        std::fs::write(
            root.join("target").join("debug").join("artifact.bin"),
            "bin",
        )
        .expect("write artifact");
        std::fs::write(root.join("tmp").join("scratch.txt"), "x\n").expect("write scratch");

        let payload = json!({
            "workspace_paths": [root],
            "cwd": root,
        })
        .to_string();
        let raw_out = run_session_start_from_stdin(&format!("\u{feff}{payload}")).await;
        let msg = extract_system_message(&raw_out).expect("expected snapshot json");

        assert!(msg.len() <= MAX_SNAPSHOT_BYTES);
        assert!(msg.starts_with("[agy-fast startup snapshot] Workspace: "));
        assert!(msg.contains("Cargo.toml (sample-rust-app)"), "msg: {msg}");
        assert!(
            msg.contains("package.json (sample-web) scripts: build, test"),
            "msg: {msg}"
        );
        assert!(msg.contains("Dockerfile"), "msg: {msg}");
        assert!(msg.contains("Docs: AGENTS.md, README.md"), "msg: {msg}");
        assert!(msg.contains("Layout (2 levels):"), "msg: {msg}");
        assert!(msg.contains("src/ (utils/, main.rs)"), "msg: {msg}");
        assert!(msg.contains("tmp/ (1 entries)"), "msg: {msg}");
        assert!(
            !msg.contains("node_modules"),
            "must ignore node_modules: {msg}"
        );
        assert!(!msg.contains("target/"), "must ignore target/: {msg}");
    }

    #[tokio::test]
    async fn enforces_utf8_byte_budget_under_heavy_cjk_and_emoji_filenames() {
        let ws = TempDirGuard::new("cjk-budget");
        let root = ws.path();

        std::fs::write(
            root.join("package.json"),
            r#"{"name":"中文项目🚀测试名称","scripts":{"build":"tsc","test":"cargo test","lint":"clippy"}}"#,
        )
        .expect("write package.json");

        for d in 0..16 {
            let sub = root.join(format!("中文目录模块_{d:02}_🚀"));
            std::fs::create_dir_all(&sub).expect("mkdir cjk sub");
            for f in 0..12 {
                std::fs::write(
                    sub.join(format!("超长中文业务文件名称_{f:02}_🚀数据.rs")),
                    "pub const X: usize = 1;\n",
                )
                .expect("write cjk file");
            }
        }
        for i in 0..25 {
            std::fs::write(
                root.join(format!("顶层中文配置文件名称很长_{i:02}_🚀.toml")),
                "k = 1\n",
            )
            .expect("write top cjk file");
        }

        let payload = json!({ "workspacePaths": [root] }).to_string();
        let raw_out = run_session_start_from_stdin(&payload).await;
        let msg = extract_system_message(&raw_out).expect("expected cjk snapshot");

        assert!(
            msg.len() <= MAX_SNAPSHOT_BYTES,
            "snapshot exceeded {MAX_SNAPSHOT_BYTES} UTF-8 bytes: got {}",
            msg.len()
        );
        assert!(msg.contains("[agy-fast startup snapshot] Workspace: "));
        assert!(
            msg.contains("Project:"),
            "Project section should survive budget cap: {msg}"
        );

        // Small and zero byte ceilings must also stay strictly within budget.
        let small = build_workspace_snapshot(root, 120, DEFAULT_SNAPSHOT_GIT_TIMEOUT_MS)
            .await
            .expect("small budget snapshot");
        assert!(small.len() <= 120, "small len={}", small.len());

        let tiny = build_workspace_snapshot(root, 40, DEFAULT_SNAPSHOT_GIT_TIMEOUT_MS)
            .await
            .expect("tiny budget snapshot");
        assert!(tiny.len() <= 40, "tiny len={}", tiny.len());

        assert!(
            build_workspace_snapshot(root, 0, DEFAULT_SNAPSHOT_GIT_TIMEOUT_MS)
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn collects_git_summary_in_real_repo_when_git_available() {
        let git_ok = Command::new("git")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success());
        if !git_ok {
            return;
        }

        let ws = TempDirGuard::new("git-repo");
        let root = ws.path();
        std::fs::write(root.join("init.rs"), "fn main() {}\n").expect("write init.rs");

        let run_git = |args: &[&str]| {
            let status = Command::new("git")
                .args(args)
                .current_dir(root)
                .env("GIT_TERMINAL_PROMPT", "0")
                .status()
                .expect("spawn git");
            assert!(status.success(), "git {args:?} failed");
        };

        run_git(&["init", "-q", "-b", "main"]);
        run_git(&["config", "user.email", "test@example.com"]);
        run_git(&["config", "user.name", "Test"]);
        run_git(&["add", "init.rs"]);
        run_git(&["commit", "-q", "-m", "feat: initial snapshot test"]);

        std::fs::write(root.join("中文改动.rs"), "pub fn zh() {}\n").expect("write cjk dirty");

        let snap_untracked = build_workspace_snapshot(root, MAX_SNAPSHOT_BYTES, 2_000)
            .await
            .expect("git repo snapshot");
        assert!(
            snap_untracked.contains("Git: branch `main`"),
            "snap: {snap_untracked}"
        );
        assert!(
            snap_untracked.contains("Untracked (1): 中文改动.rs"),
            "expected untracked CJK path separated from Modified: {snap_untracked}"
        );
        assert!(
            !snap_untracked.contains("Modified ("),
            "untracked-only repo must not report Modified: {snap_untracked}"
        );
        assert!(
            snap_untracked.contains("feat: initial snapshot test"),
            "snap: {snap_untracked}"
        );

        std::fs::write(root.join("init.rs"), "fn main() { let _ = 1; }\n")
            .expect("modify tracked init.rs");
        let snap_both = build_workspace_snapshot(root, MAX_SNAPSHOT_BYTES, 2_000)
            .await
            .expect("git repo snapshot with modified and untracked");
        assert!(
            snap_both.contains("Modified (1): M init.rs | Untracked (1): 中文改动.rs"),
            "expected separated Modified and Untracked: {snap_both}"
        );
    }

    #[tokio::test]
    async fn warns_only_when_workspace_rule_files_exceed_24kb_cap() {
        let ws = TempDirGuard::new("rule-cap");
        let root = ws.path();
        std::fs::create_dir_all(root.join(".agent/rules")).expect("mkdir .agent/rules");
        std::fs::create_dir_all(root.join(".gemini/rules")).expect("mkdir .gemini/rules");

        // 1. Exactly at 24,000 B cap -> zero warning bytes emitted.
        std::fs::write(root.join("AGENTS.md"), "a".repeat(24_000)).expect("write AGENTS.md");
        std::fs::write(root.join(".agent/rules/style.md"), "b".repeat(24_000))
            .expect("write style.md");
        let under = build_workspace_snapshot(root, MAX_SNAPSHOT_BYTES, 500)
            .await
            .expect("snapshot at exact cap");
        assert!(
            !under.contains("Warning: rule file exceeds"),
            "must not warn at or below 24,000 B: {under}"
        );

        // 2. Exceeding 24,000 B triggers descending size-ordered warning within byte budget.
        std::fs::write(root.join("AGENTS.md"), "a".repeat(24_001)).expect("write oversized AGENTS");
        std::fs::write(root.join(".gemini/rules/big.md"), "c".repeat(30_000))
            .expect("write oversized big.md");
        let over = build_workspace_snapshot(root, MAX_SNAPSHOT_BYTES, 500)
            .await
            .expect("snapshot above cap");
        assert!(over.len() <= MAX_SNAPSHOT_BYTES);
        assert!(
            over.contains(
                "Warning: rule file exceeds 24,000 B Antigravity truncation cap: .gemini/rules/big.md (30,000 B), AGENTS.md (24,001 B)"
            ),
            "expected descending oversized rule-file warning: {over}"
        );
    }
}
