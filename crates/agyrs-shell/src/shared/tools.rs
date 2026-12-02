//! Canonical MCP tool catalog, runtime tool filter, annotations and guidance text.

use serde::Serialize;

pub const TOOL_NAMES: [&str; 11] = [
    "exec",
    "exec_batch",
    "job_start",
    "log_read",
    "job_wait",
    "job_list",
    "job_kill",
    "doctor",
    "wsl_doctor",
    "port_listeners",
    "file_locks",
];

pub const EAGER_TOOLS: [&str; 3] = ["exec", "exec_batch", "log_read"];

pub const READ_ONLY_TOOLS: [&str; 7] = [
    "log_read",
    "job_wait",
    "job_list",
    "doctor",
    "wsl_doctor",
    "port_listeners",
    "file_locks",
];

pub const INSTRUCTIONS: &str = concat!(
    "Windows native shell (Git Bash, PowerShell 7, Python, WSL 2) and diagnostics MCP server. Runs with full user permissions outside any sandbox.\n",
    "Pass cwd for project commands. Use bash, pwsh or python on Windows drives, and wsl for Linux filesystems or explicit WSL tasks.\n",
    "Chain dependent commands in exec, use exec_batch for 2-8 independent commands, job_start/job_wait/job_kill for background tasks, and log_read for snapshots or paging.\n",
    "MSYS path conversion is off by default (use cygpath -m for native programs). Follow hint and read_hint; use doctor, wsl_doctor, port_listeners and file_locks for diagnostics."
);

pub const EMBEDDED_SKILL_MD: &str = include_str!("../../../../skills/agyrs-shell/SKILL.md");

/// Runtime filter controlling which MCP tools are exposed and which are marked eager (`alwaysLoad`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolFilter {
    enabled: Vec<&'static str>,
    eager: Vec<&'static str>,
}

impl Default for ToolFilter {
    fn default() -> Self {
        Self {
            enabled: TOOL_NAMES.to_vec(),
            eager: EAGER_TOOLS.to_vec(),
        }
    }
}

fn canonical_tool_name(raw: &str) -> Option<&'static str> {
    TOOL_NAMES.iter().copied().find(|&name| name == raw)
}

impl ToolFilter {
    /// Parse optional `--tools` and `--eager-tools` comma-separated tool lists.
    ///
    /// - `tools = None` enables all 11 tools in canonical order.
    /// - `eager_tools = None` marks enabled tools in [`EAGER_TOOLS`] as eager.
    /// - `eager_tools = Some("none")` marks all enabled tools as lazy (on-demand).
    pub fn parse(tools: Option<&str>, eager_tools: Option<&str>) -> Result<Self, String> {
        Self::parse_with_read_only(tools, eager_tools, false)
    }

    /// Parse optional `--tools`, `--eager-tools`, and `--read-only` (keeps only [`READ_ONLY_TOOLS`]).
    pub fn parse_with_read_only(
        tools: Option<&str>,
        eager_tools: Option<&str>,
        read_only: bool,
    ) -> Result<Self, String> {
        let mut enabled: Vec<&'static str> = match tools {
            None => TOOL_NAMES.to_vec(),
            Some(raw) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    return Err(format!(
                        "--tools requires at least one valid tool name. Valid tools: {}",
                        TOOL_NAMES.join(", ")
                    ));
                }
                let mut requested: Vec<&'static str> = Vec::new();
                for part in trimmed.split(',') {
                    let token = part.trim();
                    if token.is_empty() {
                        return Err(format!(
                            "Empty tool entry in --tools `{raw}`. Valid tools: {}",
                            TOOL_NAMES.join(", ")
                        ));
                    }
                    let Some(canon) = canonical_tool_name(token) else {
                        return Err(format!(
                            "Unknown tool `{token}` in --tools. Valid tools: {}",
                            TOOL_NAMES.join(", ")
                        ));
                    };
                    if !requested.contains(&canon) {
                        requested.push(canon);
                    }
                }
                TOOL_NAMES
                    .iter()
                    .copied()
                    .filter(|name| requested.contains(name))
                    .collect()
            }
        };

        if read_only {
            enabled.retain(|name| READ_ONLY_TOOLS.contains(name));
            if enabled.is_empty() {
                return Err(format!(
                    "--read-only left no enabled tools after filtering --tools. Read-only tools: {}",
                    READ_ONLY_TOOLS.join(", ")
                ));
            }
        }

        let eager: Vec<&'static str> = match eager_tools {
            None => EAGER_TOOLS
                .iter()
                .copied()
                .filter(|name| enabled.contains(name))
                .collect(),
            Some(raw) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    return Err(
                        "--eager-tools requires at least one enabled tool name or `none`."
                            .to_string(),
                    );
                }
                if trimmed.eq_ignore_ascii_case("none") {
                    Vec::new()
                } else {
                    let mut requested: Vec<&'static str> = Vec::new();
                    for part in trimmed.split(',') {
                        let token = part.trim();
                        if token.is_empty() {
                            return Err(format!(
                                "Empty tool entry in --eager-tools `{raw}`. Valid tools: {} (or `none`)",
                                TOOL_NAMES.join(", ")
                            ));
                        }
                        let Some(canon) = canonical_tool_name(token) else {
                            return Err(format!(
                                "Unknown tool `{token}` in --eager-tools. Valid tools: {} (or `none`)",
                                TOOL_NAMES.join(", ")
                            ));
                        };
                        if !enabled.contains(&canon) {
                            return Err(format!(
                                "Tool `{canon}` in --eager-tools is not enabled by --tools ({})",
                                enabled.join(", ")
                            ));
                        }
                        if !requested.contains(&canon) {
                            requested.push(canon);
                        }
                    }
                    TOOL_NAMES
                        .iter()
                        .copied()
                        .filter(|name| requested.contains(name))
                        .collect()
                }
            }
        };

        Ok(Self { enabled, eager })
    }

    pub fn is_enabled(&self, name: &str) -> bool {
        self.enabled.contains(&name)
    }

    pub fn is_eager(&self, name: &str) -> bool {
        self.eager.contains(&name)
    }

    pub fn enabled_tools(&self) -> &[&'static str] {
        &self.enabled
    }

    pub fn eager_tools(&self) -> &[&'static str] {
        &self.eager
    }

    pub fn is_default(&self) -> bool {
        self.enabled.as_slice() == TOOL_NAMES && self.eager.as_slice() == EAGER_TOOLS
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolAnnotations {
    pub read_only_hint: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destructive_hint: Option<bool>,
    pub idempotent_hint: bool,
    pub open_world_hint: bool,
}

pub const READ_ONLY_ANNOTATIONS: ToolAnnotations = ToolAnnotations {
    read_only_hint: true,
    destructive_hint: Some(false),
    idempotent_hint: true,
    open_world_hint: false,
};

pub const MUTATING_ANNOTATIONS: ToolAnnotations = ToolAnnotations {
    read_only_hint: false,
    destructive_hint: Some(true),
    idempotent_hint: false,
    open_world_hint: false,
};

pub const MUTATING_OPEN_WORLD_ANNOTATIONS: ToolAnnotations = ToolAnnotations {
    read_only_hint: false,
    destructive_hint: Some(true),
    idempotent_hint: false,
    open_world_hint: true,
};

/// Strip leading YAML frontmatter (`---` ... `---`), supporting both LF and CRLF line endings.
fn strip_frontmatter(raw: &str) -> &str {
    let trimmed = raw.trim_start();
    let Some(after_open) = trimmed
        .strip_prefix("---\r\n")
        .or_else(|| trimmed.strip_prefix("---\n"))
    else {
        return trimmed.trim();
    };
    let mut offset = 0usize;
    for line in after_open.split_inclusive('\n') {
        if line.trim_end_matches(['\r', '\n']) == "---" {
            return after_open[offset + line.len()..].trim();
        }
        offset += line.len();
    }
    trimmed.trim()
}

/// Strip YAML frontmatter from the embedded SKILL.md for `prompts/get` (`agyrs-shell-guide`).
pub fn shell_guide_body() -> &'static str {
    strip_frontmatter(EMBEDDED_SKILL_MD)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_frontmatter_for_shell_guide() {
        let body = shell_guide_body();
        assert!(body.starts_with("# agyrs-shell"));
        assert!(!body.contains("\nname: agyrs-shell"));

        let crlf_sample =
            "---\r\nname: agyrs-shell\r\ndescription: demo\r\n---\r\n\r\n# agyrs-shell\r\nbody\r\n";
        assert_eq!(strip_frontmatter(crlf_sample), "# agyrs-shell\r\nbody");
    }

    #[test]
    fn eager_set_matches_contract() {
        let default = ToolFilter::default();
        assert!(default.is_eager("exec"));
        assert!(default.is_eager("exec_batch"));
        assert!(default.is_eager("log_read"));
        assert!(!default.is_eager("job_start"));
        assert_eq!(TOOL_NAMES.len(), 11);
    }

    #[test]
    fn tool_filter_parses_subsets_eager_none_and_rejects_invalid() {
        let default = ToolFilter::parse(None, None).unwrap();
        assert!(default.is_default());
        assert_eq!(default.enabled_tools(), TOOL_NAMES);
        assert_eq!(default.eager_tools(), EAGER_TOOLS);

        let diag_only = ToolFilter::parse(
            Some("file_locks, port_listeners, doctor, doctor"),
            Some("NONE"),
        )
        .unwrap();
        assert_eq!(
            diag_only.enabled_tools(),
            &["doctor", "port_listeners", "file_locks"]
        );
        assert!(diag_only.eager_tools().is_empty());
        assert!(diag_only.is_enabled("file_locks"));
        assert!(!diag_only.is_enabled("exec"));

        let subset_default_eager = ToolFilter::parse(Some("exec,doctor"), None).unwrap();
        assert_eq!(subset_default_eager.enabled_tools(), &["exec", "doctor"]);
        assert_eq!(subset_default_eager.eager_tools(), &["exec"]);

        let custom_eager = ToolFilter::parse(Some("exec,doctor"), Some("doctor,doctor")).unwrap();
        assert_eq!(custom_eager.eager_tools(), &["doctor"]);

        // Invalid inputs: empty, whitespace, case mismatch, retired tool, empty segments, disabled eager
        assert!(ToolFilter::parse(Some(""), None).is_err());
        assert!(ToolFilter::parse(Some("   "), None).is_err());
        assert!(ToolFilter::parse(Some("EXEC"), None).is_err());
        assert!(ToolFilter::parse(Some("exec,,log_read"), None).is_err());
        assert!(ToolFilter::parse(Some("exec,"), None).is_err());
        assert!(ToolFilter::parse(Some("request_status"), None).is_err());
        assert!(ToolFilter::parse(Some("doctor"), Some("exec")).is_err());
        assert!(ToolFilter::parse(None, Some("")).is_err());
        assert!(ToolFilter::parse(None, Some("exec,")).is_err());

        // --read-only filtering keeps only read-only tools and intersects with --tools.
        let ro_all = ToolFilter::parse_with_read_only(None, None, true).unwrap();
        assert_eq!(ro_all.enabled_tools(), READ_ONLY_TOOLS);
        assert_eq!(ro_all.eager_tools(), &["log_read"]);
        assert!(!ro_all.is_enabled("exec"));
        assert!(!ro_all.is_enabled("job_kill"));

        let ro_sub =
            ToolFilter::parse_with_read_only(Some("exec,doctor,log_read"), None, true).unwrap();
        assert_eq!(ro_sub.enabled_tools(), &["log_read", "doctor"]);
        assert_eq!(ro_sub.eager_tools(), &["log_read"]);

        assert!(ToolFilter::parse_with_read_only(Some("exec,job_kill"), None, true).is_err());
        assert!(ToolFilter::parse_with_read_only(None, Some("exec"), true).is_err());
    }
}
