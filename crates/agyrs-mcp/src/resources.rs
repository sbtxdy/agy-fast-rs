//! Read-only MCP `resources` provider for embedded `agyrs` skills and live workspace snapshots.

use agyrs_core::budget::truncate_with_byte_notice;
use agyrs_core::limits::{DEFAULT_SNAPSHOT_GIT_TIMEOUT_MS, MAX_SNAPSHOT_BYTES};
use agyrs_core::paths::{canonicalize_best_effort, detect_unsafe_fallback_cwd, rel_posix_under};
use agyrs_snapshot::build_workspace_snapshot;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::LazyLock;

/// JSON-RPC error code for missing or disallowed MCP resources (`Resource not found`).
pub const RESOURCE_NOT_FOUND_CODE: i64 = -32002;

/// URI of the live bounded workspace snapshot resource.
pub const SNAPSHOT_RESOURCE_URI: &str = "agyrs://snapshot";

struct StaticSkillSpec {
    uri: &'static str,
    name: &'static str,
    description: &'static str,
    mime_type: &'static str,
    content: &'static str,
}

struct PreparedSkillResource {
    uri: &'static str,
    name: &'static str,
    description: &'static str,
    mime_type: &'static str,
    content: &'static str,
    size: usize,
    sha256: String,
}

const STATIC_SKILL_SPECS: &[StaticSkillSpec] = &[
    StaticSkillSpec {
        uri: "skill://agyrs-recon/SKILL.md",
        name: "agyrs-recon",
        description: "Token-budgeted codebase reconnaissance and blast-radius mapping using agyrs (MCP or CLI).",
        mime_type: "text/markdown",
        content: include_str!("../../../skills/agyrs-recon/SKILL.md"),
    },
    StaticSkillSpec {
        uri: "skill://agyrs-atomic-refactor/SKILL.md",
        name: "agyrs-atomic-refactor",
        description: "Safe multi-file atomic refactoring and noise-compacted TDD verification loop using agyrs (MCP or CLI).",
        mime_type: "text/markdown",
        content: include_str!("../../../skills/agyrs-atomic-refactor/SKILL.md"),
    },
    StaticSkillSpec {
        uri: "skill://agyrs-cli/SKILL.md",
        name: "agyrs-cli",
        description: "Standalone agyrs CLI playbook for no-MCP environments, subagents, shell sandboxes, and Unix pipelines.",
        mime_type: "text/markdown",
        content: include_str!("../../../skills/agyrs-cli/SKILL.md"),
    },
];

fn compute_sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = gix_hash::hasher(gix_hash::Kind::Sha256);
    hasher.update(bytes);
    match hasher.try_finalize() {
        Ok(oid) => oid.to_hex().to_string(),
        Err(_) => String::new(),
    }
}

static EMBEDDED_SKILLS: LazyLock<Vec<PreparedSkillResource>> = LazyLock::new(|| {
    STATIC_SKILL_SPECS
        .iter()
        .map(|spec| PreparedSkillResource {
            uri: spec.uri,
            name: spec.name,
            description: spec.description,
            mime_type: spec.mime_type,
            content: spec.content,
            size: spec.content.len(),
            sha256: compute_sha256_hex(spec.content.as_bytes()),
        })
        .collect()
});

/// Returns the `resources/list` result payload containing the 3 embedded skills and live snapshot resource.
pub fn list_resources_result() -> Value {
    let mut resources: Vec<Value> = EMBEDDED_SKILLS
        .iter()
        .map(|skill| {
            json!({
                "uri": skill.uri,
                "name": skill.name,
                "description": skill.description,
                "mimeType": skill.mime_type,
                "size": skill.size,
                "_meta": {
                    "sha256": skill.sha256
                }
            })
        })
        .collect();

    resources.push(json!({
        "uri": SNAPSHOT_RESOURCE_URI,
        "name": "Workspace Snapshot",
        "description": "Live read-only workspace briefing (Git status/commits, manifests, docs, 2-level layout; <= 2,800 B).",
        "mimeType": "text/plain"
    }));

    json!({ "resources": resources })
}

/// Returns the `resources/templates/list` result payload (currently empty for `agyrs`).
pub fn list_resource_templates_result() -> Value {
    json!({ "resourceTemplates": [] })
}

/// Returns `true` if `uri` targets the dynamic workspace snapshot resource.
pub fn is_snapshot_uri(uri: &str) -> bool {
    uri == SNAPSHOT_RESOURCE_URI
}

pub(crate) fn unsafe_workspace_reason(dir: &Path, plugin_root: Option<&Path>) -> Option<String> {
    if let Some(reason) = detect_unsafe_fallback_cwd(dir, plugin_root) {
        return Some(reason);
    }
    let canon_dir = canonicalize_best_effort(dir);
    let canon_temp = canonicalize_best_effort(&std::env::temp_dir());
    if canon_dir == canon_temp {
        return Some(format!(
            "the directory ({}) is the system temp root",
            canon_dir.display()
        ));
    }
    #[cfg(windows)]
    {
        if let Some(sys_root) = std::env::var_os("SystemRoot")
            .or_else(|| std::env::var_os("WINDIR"))
            .filter(|v| !v.is_empty())
        {
            let canon_sys = canonicalize_best_effort(Path::new(&sys_root));
            if rel_posix_under(&canon_sys, &canon_dir).is_some() {
                return Some(format!(
                    "the directory ({}) is inside the OS system directory ({})",
                    canon_dir.display(),
                    canon_sys.display()
                ));
            }
        }
    }
    #[cfg(not(windows))]
    {
        for sys in ["/etc", "/proc", "/sys", "/dev", "/usr", "/bin", "/sbin"] {
            let sys_path = Path::new(sys);
            if rel_posix_under(sys_path, &canon_dir).is_some() {
                return Some(format!(
                    "the directory ({}) is inside a system directory ({sys})",
                    canon_dir.display()
                ));
            }
        }
    }
    if let Some(home) = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
    {
        let canon_home = canonicalize_best_effort(&home);
        for sensitive in [".ssh", ".gnupg", ".aws", ".kube"] {
            let sens_dir = canon_home.join(sensitive);
            if rel_posix_under(&sens_dir, &canon_dir).is_some() {
                return Some(format!(
                    "the directory ({}) is inside a sensitive credential directory ({})",
                    canon_dir.display(),
                    sens_dir.display()
                ));
            }
        }
    }
    if let Some(pr) = plugin_root {
        let canon_pr = canonicalize_best_effort(pr);
        if rel_posix_under(&canon_pr, &canon_dir).is_some() {
            return Some(format!(
                "the directory ({}) is inside the plugin directory ({})",
                canon_dir.display(),
                canon_pr.display()
            ));
        }
    }
    None
}

fn format_snapshot_content(text: String) -> Value {
    let bounded = if text.len() > MAX_SNAPSHOT_BYTES {
        truncate_with_byte_notice(&text, MAX_SNAPSHOT_BYTES)
    } else {
        text
    };
    json!({
        "contents": [{
            "uri": SNAPSHOT_RESOURCE_URI,
            "mimeType": "text/plain",
            "text": bounded
        }]
    })
}

async fn read_snapshot_resource_with_cwd(
    default_root: Option<&Path>,
    fallback_cwd: Option<&Path>,
    plugin_root: Option<&Path>,
) -> Value {
    let target_dir = match default_root {
        Some(root) => {
            if let Some(reason) = unsafe_workspace_reason(root, plugin_root) {
                return format_snapshot_content(format!(
                    "[agyrs snapshot unavailable] Reported workspace root is unsafe to scan because {reason}."
                ));
            }
            root
        }
        None => match fallback_cwd {
            Some(cwd) => {
                if let Some(reason) = unsafe_workspace_reason(cwd, plugin_root) {
                    return format_snapshot_content(format!(
                        "[agyrs snapshot unavailable] No safe workspace root is active: this MCP host did not report a workspace root via roots/list and {reason}."
                    ));
                }
                cwd
            }
            None => {
                return format_snapshot_content(
                    "[agyrs snapshot unavailable] Unable to determine the current working directory and no MCP workspace root was reported via roots/list."
                        .to_string(),
                );
            }
        },
    };

    match build_workspace_snapshot(
        target_dir,
        MAX_SNAPSHOT_BYTES,
        DEFAULT_SNAPSHOT_GIT_TIMEOUT_MS,
    )
    .await
    {
        Some(snapshot) => format_snapshot_content(snapshot),
        None => format_snapshot_content(format!(
            "[agyrs snapshot unavailable] Workspace directory is empty or inaccessible: {}",
            target_dir.display()
        )),
    }
}

/// Reads an embedded skill resource or the live workspace snapshot resource.
/// Rejects unknown or arbitrary filesystem URIs with `RESOURCE_NOT_FOUND_CODE` (`-32002`).
pub async fn read_resource(
    uri: &str,
    default_root: Option<&Path>,
    plugin_root: Option<&Path>,
) -> Result<Value, (i64, String)> {
    if let Some(skill) = EMBEDDED_SKILLS.iter().find(|s| s.uri == uri) {
        return Ok(json!({
            "contents": [{
                "uri": skill.uri,
                "mimeType": skill.mime_type,
                "text": skill.content
            }]
        }));
    }

    if is_snapshot_uri(uri) {
        let cwd = std::env::current_dir().ok();
        return Ok(
            read_snapshot_resource_with_cwd(default_root, cwd.as_deref(), plugin_root).await,
        );
    }

    Err((
        RESOURCE_NOT_FOUND_CODE,
        format!("Resource not found: {uri}"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use agyrs_core::paths::get_home_dir;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDirGuard {
        path: PathBuf,
    }

    impl TempDirGuard {
        fn new(prefix: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir()
                .join(format!("agyrs-res-{prefix}-{}-{id}", std::process::id()));
            std::fs::create_dir_all(&dir).expect("create temp dir");
            Self { path: dir }
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn list_resources_exposes_three_skills_with_size_sha256_and_snapshot() {
        let listed = list_resources_result();
        let items = listed["resources"].as_array().expect("resources array");
        assert_eq!(items.len(), 4);

        let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("crates")
            .parent()
            .expect("repo root");

        let expected_skills = [
            (
                "skill://agyrs-recon/SKILL.md",
                "skills/agyrs-recon/SKILL.md",
            ),
            (
                "skill://agyrs-atomic-refactor/SKILL.md",
                "skills/agyrs-atomic-refactor/SKILL.md",
            ),
            ("skill://agyrs-cli/SKILL.md", "skills/agyrs-cli/SKILL.md"),
        ];

        for (idx, (uri, rel_path)) in expected_skills.iter().enumerate() {
            let item = &items[idx];
            assert_eq!(item["uri"], *uri);
            assert_eq!(item["mimeType"], "text/markdown");

            let raw = std::fs::read(repo_root.join(rel_path)).expect("read skill file");
            assert_eq!(item["size"].as_u64(), Some(raw.len() as u64));

            let sha = item["_meta"]["sha256"].as_str().expect("sha256 hex string");
            assert_eq!(sha.len(), 64, "sha256 must be 64 hex chars: {sha}");
            assert!(
                sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
                "sha256 must be lowercase hex: {sha}"
            );
            assert_eq!(sha, compute_sha256_hex(&raw));
        }

        let snap = &items[3];
        assert_eq!(snap["uri"], SNAPSHOT_RESOURCE_URI);
        assert_eq!(snap["name"], "Workspace Snapshot");
        assert_eq!(snap["mimeType"], "text/plain");
    }

    #[tokio::test]
    async fn read_resource_serves_skills_and_rejects_unknown_or_traversal_uris() {
        let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("crates")
            .parent()
            .expect("repo root");

        for (uri, rel_path) in [
            (
                "skill://agyrs-recon/SKILL.md",
                "skills/agyrs-recon/SKILL.md",
            ),
            (
                "skill://agyrs-atomic-refactor/SKILL.md",
                "skills/agyrs-atomic-refactor/SKILL.md",
            ),
            ("skill://agyrs-cli/SKILL.md", "skills/agyrs-cli/SKILL.md"),
        ] {
            let res = read_resource(uri, None, None)
                .await
                .unwrap_or_else(|e| panic!("failed reading {uri}: {e:?}"));
            let content = &res["contents"][0];
            assert_eq!(content["uri"], uri);
            assert_eq!(content["mimeType"], "text/markdown");
            let expected =
                std::fs::read_to_string(repo_root.join(rel_path)).expect("read skill text");
            assert_eq!(content["text"].as_str(), Some(expected.as_str()));
        }

        for bad_uri in [
            "skill://unknown/SKILL.md",
            "skill://../AGENTS.md",
            "skill://agyrs-recon/../agyrs-cli/SKILL.md",
            "file:///etc/passwd",
            "file:///C:/Windows/win.ini",
            "agyrs://other",
        ] {
            let err = read_resource(bad_uri, None, None)
                .await
                .expect_err("must reject unknown or arbitrary URI");
            assert_eq!(err.0, RESOURCE_NOT_FOUND_CODE);
            assert!(err.1.contains(bad_uri), "err: {}", err.1);
        }
    }

    #[tokio::test]
    async fn snapshot_resource_builds_bounded_briefing_and_guards_unsafe_cwds() {
        let ws = TempDirGuard::new("valid");
        std::fs::write(ws.path.join("README.md"), "# Demo\n").expect("write readme");
        std::fs::write(
            ws.path.join("Cargo.toml"),
            "[package]\nname = \"demo-res\"\nversion = \"0.1.0\"\n",
        )
        .expect("write Cargo.toml");

        let ok = read_resource(SNAPSHOT_RESOURCE_URI, Some(&ws.path), None)
            .await
            .expect("snapshot result");
        let text = ok["contents"][0]["text"].as_str().expect("snapshot text");
        assert!(text.len() <= MAX_SNAPSHOT_BYTES);
        assert!(text.contains("Cargo.toml (demo-res)"), "snapshot: {text}");
        assert!(text.contains("Docs: README.md"), "snapshot: {text}");

        // Unsafe fallback cwds must return a read-only notice without scanning root/home/plugin.
        let fs_root = std::env::temp_dir()
            .ancestors()
            .last()
            .expect("fs root")
            .to_path_buf();
        let root_res = read_snapshot_resource_with_cwd(None, Some(&fs_root), None).await;
        let root_text = root_res["contents"][0]["text"]
            .as_str()
            .expect("root notice");
        assert!(
            root_text.contains("[agyrs snapshot unavailable]"),
            "root_text: {root_text}"
        );

        if let Some(home) = get_home_dir()
            && home.is_dir()
        {
            let home_res = read_snapshot_resource_with_cwd(None, Some(&home), None).await;
            let home_text = home_res["contents"][0]["text"]
                .as_str()
                .expect("home notice");
            assert!(
                home_text.contains("[agyrs snapshot unavailable]"),
                "home_text: {home_text}"
            );
        }

        let plugin_guard = TempDirGuard::new("plugin");
        let plugin_sub = plugin_guard.path.join("bin");
        std::fs::create_dir_all(&plugin_sub).expect("mkdir plugin/bin");
        let plugin_res =
            read_snapshot_resource_with_cwd(None, Some(&plugin_sub), Some(&plugin_guard.path))
                .await;
        let plugin_text = plugin_res["contents"][0]["text"]
            .as_str()
            .expect("plugin notice");
        assert!(
            plugin_text.contains("[agyrs snapshot unavailable]"),
            "plugin_text: {plugin_text}"
        );
    }
}
