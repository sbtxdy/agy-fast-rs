//! Profile selection, dispatch ownership and CLI/schema metadata for one host.
use agyrs_core::limits::resolve_inline_max_bytes;
use agyrs_mcp::cli::CliOutcome;
use agyrs_mcp::protocol::CodeTools;
use agyrs_mcp::tools::{TOOL_SPECS, ToolSpec};
use agyrs_shell::shared::schemas::tool_definition_by_name;
use agyrs_shell::shared::tools::{READ_ONLY_TOOLS, TOOL_NAMES, ToolFilter};
use serde_json::{Value, json};
use std::collections::HashSet;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Profile {
    #[default]
    All,
    Code,
    Shell,
}

impl Profile {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "all" => Ok(Self::All),
            "code" => Ok(Self::Code),
            "shell" => Ok(Self::Shell),
            _ => Err(format!(
                "Unknown --profile '{value}'. Expected all, code or shell."
            )),
        }
    }
}

#[derive(Clone, Copy)]
pub enum Engine {
    Code(&'static ToolSpec),
    Shell,
}

#[derive(Clone, Copy)]
pub struct Entry {
    pub name: &'static str,
    pub cli: Option<&'static str>,
    pub engine: Engine,
    read_only: bool,
    default_enabled: bool,
    default_eager: bool,
}

impl Entry {
    fn apply_eager_meta(value: &mut Value, eager: bool) {
        if let Some(map) = value.as_object_mut() {
            if eager {
                map.insert("_meta".into(), json!({"anthropic/alwaysLoad": true}));
            } else {
                map.remove("_meta");
            }
        }
    }

    fn definition(self, eager: bool, inline_max_bytes: usize) -> Value {
        let mut value = match self.engine {
            Engine::Code(spec) => (spec.build_definition)(inline_max_bytes),
            Engine::Shell => {
                tool_definition_by_name(self.name).expect("shell catalog entry has a schema")
            }
        };
        Self::apply_eager_meta(&mut value, eager);
        value
    }

    fn admitted(self, profile: Profile) -> bool {
        match self.engine {
            Engine::Code(_) => profile != Profile::Shell,
            Engine::Shell => profile != Profile::Code,
        }
    }
}

fn catalog() -> impl Iterator<Item = Entry> {
    let code = TOOL_SPECS.iter().map(|spec| Entry {
        name: spec.name,
        cli: Some(spec.cli_subcommand),
        engine: Engine::Code(spec),
        read_only: spec.read_only,
        default_enabled: true,
        default_eager: matches!(spec.name, "batch_search" | "apply_edits"),
    });
    let shell = TOOL_NAMES.into_iter().map(|name| {
        let cli = match name {
            "exec" | "doctor" => Some(name),
            "wsl_doctor" => Some("wsl-doctor"),
            "port_listeners" => Some("port-listeners"),
            "file_locks" => Some("file-locks"),
            _ => None,
        };
        let diagnostic = cli.is_some() && name != "exec";
        Entry {
            name,
            cli,
            engine: Engine::Shell,
            read_only: READ_ONLY_TOOLS.contains(&name),
            default_enabled: !diagnostic,
            default_eager: name == "exec",
        }
    });
    code.chain(shell)
}

fn selection(flag: &str, csv: &str) -> Result<HashSet<String>, String> {
    csv.split(',')
        .map(|part| {
            let name = part.trim();
            catalog()
                .find(|entry| entry.name == name)
                .map(|entry| entry.name.to_owned())
                .ok_or_else(|| {
                    format!(
                        "Unknown or empty tool '{name}' in {flag}. Valid tools: {}",
                        catalog()
                            .map(|entry| entry.name)
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                })
        })
        .collect()
}

pub struct Registry {
    enabled: Vec<Entry>,
    eager: HashSet<String>,
}

impl Registry {
    pub fn select(
        profile: Profile,
        tools: Option<&str>,
        eager: Option<&str>,
        read_only: bool,
    ) -> Result<Self, String> {
        let filter = tools.map(|csv| selection("--tools", csv)).transpose()?;
        let enabled: Vec<_> = catalog()
            .filter(|entry| {
                entry.admitted(profile)
                    && (!read_only || entry.read_only)
                    && filter
                        .as_ref()
                        .map_or(entry.default_enabled, |names| names.contains(entry.name))
            })
            .collect();
        if enabled.is_empty() {
            return Err(
                "No enabled tools after applying --tools, --profile and --read-only.".into(),
            );
        }
        let eager = match eager {
            Some(raw) if raw.trim().eq_ignore_ascii_case("none") => HashSet::new(),
            Some(raw) => {
                let names = selection("--eager-tools", raw)?;
                if let Some(name) = names
                    .iter()
                    .find(|name| !enabled.iter().any(|entry| entry.name == name.as_str()))
                {
                    return Err(format!("Tool '{name}' in --eager-tools is not enabled."));
                }
                names
            }
            None => enabled
                .iter()
                .filter(|e| e.default_eager)
                .map(|e| e.name.to_owned())
                .collect(),
        };
        Ok(Self { enabled, eager })
    }

    pub fn find(&self, raw: &str) -> Option<Entry> {
        self.enabled.iter().copied().find(|entry| {
            // Antigravity namespaces the unified server as `agyrs_agyrs_<tool>`,
            // while pre-merger installs exposed `agyrs_code_` / `agyrs_shell_`.
            let legacy_prefix = match entry.engine {
                Engine::Code(_) => "agyrs_code_",
                Engine::Shell => "agyrs_shell_",
            };
            raw == entry.name
                || raw.strip_prefix("agyrs_agyrs_") == Some(entry.name)
                || raw.strip_prefix(legacy_prefix) == Some(entry.name)
        })
    }

    pub fn is_shell_name(raw: &str) -> bool {
        let name = raw
            .strip_prefix("agyrs_agyrs_")
            .or_else(|| raw.strip_prefix("agyrs_shell_"))
            .unwrap_or(raw);
        TOOL_NAMES.contains(&name) || matches!(name, "job_output" | "request_status")
    }

    pub fn cli_entry(name: &str) -> Option<Entry> {
        let canonical = if name == "run" { "exec" } else { name };
        catalog().find(|entry| {
            entry.cli == Some(canonical) || entry.cli.is_some() && entry.name == canonical
        })
    }

    pub fn can_execute(&self) -> bool {
        ["exec", "exec_batch", "job_start"]
            .iter()
            .any(|name| self.find(name).is_some())
    }

    pub fn code_names(&self) -> HashSet<String> {
        self.enabled
            .iter()
            .filter(|e| matches!(e.engine, Engine::Code(_)))
            .map(|e| e.name.to_owned())
            .collect()
    }

    pub fn shell_filter(&self) -> ToolFilter {
        ToolFilter::select(
            |name| self.find(name).is_some(),
            |name| self.eager.contains(name),
        )
    }

    pub fn tool_names(&self) -> Vec<&'static str> {
        self.enabled.iter().map(|entry| entry.name).collect()
    }

    #[cfg(test)]
    pub fn definitions(&self) -> Vec<Value> {
        let inline_max_bytes = resolve_inline_max_bytes(None);
        self.enabled
            .iter()
            .map(|entry| entry.definition(self.eager.contains(entry.name), inline_max_bytes))
            .collect()
    }

    pub fn definitions_reusing_code(&self, code: &CodeTools) -> Vec<Value> {
        let mut fallback_max_bytes: Option<usize> = None;
        self.enabled
            .iter()
            .map(|entry| {
                let eager = self.eager.contains(entry.name);
                if matches!(entry.engine, Engine::Code(_))
                    && let Some(def) = code.tool_definition(entry.name)
                {
                    let mut value = def.clone();
                    Entry::apply_eager_meta(&mut value, eager);
                    return value;
                }
                let max_bytes =
                    *fallback_max_bytes.get_or_insert_with(|| resolve_inline_max_bytes(None));
                entry.definition(eager, max_bytes)
            })
            .collect()
    }

    pub fn schema(&self, args: &[String]) -> CliOutcome {
        let mut pretty = false;
        let mut target = None;
        let mut literal = false;
        for arg in args {
            match arg.as_str() {
                "--" if !literal => literal = true,
                "--pretty" if !literal => pretty = true,
                "-h" | "--help" if !literal => {
                    return CliOutcome::ok("Usage: agyrs schema [TOOL] [--pretty]");
                }
                s if !literal && s.starts_with('-') => {
                    return CliOutcome::usage_err(format!("Unknown schema option '{s}'."));
                }
                s if target.is_none() => target = Some(s),
                s => return CliOutcome::usage_err(format!("Unexpected schema argument '{s}'.")),
            }
        }
        let inline_max_bytes = resolve_inline_max_bytes(None);
        let build = |e: &Entry| {
            let mut value = e.definition(self.eager.contains(e.name), inline_max_bytes);
            if let Some(name) = e.cli {
                value["cli_subcommand"] = json!(name);
            }
            value
        };
        let value = match target {
            Some(raw) => {
                let normalized = raw.replace('-', "_");
                // Keep diagnostics discoverable by name, including CLI-only diagnostics in the default profile.
                let Some(entry) = catalog().find(|e| e.name == normalized || e.cli == Some(raw))
                else {
                    return CliOutcome::usage_err(format!(
                        "Unknown tool or subcommand '{raw}'. Valid tools: {}",
                        catalog().map(|e| e.name).collect::<Vec<_>>().join(", ")
                    ));
                };
                build(&entry)
            }
            None => json!({"tools": self.enabled.iter().map(build).collect::<Vec<_>>()}),
        };
        if pretty {
            CliOutcome::ok(serde_json::to_string_pretty(&value).expect("JSON serialization"))
        } else {
            CliOutcome::ok(value.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn combined_default_index_and_output_buffers_stay_bounded() {
        use agyrs_core::workspace::DEFAULT_MAX_ENGINE_BYTES;
        use agyrs_shell::jobs::RegistryLimits;
        use agyrs_shell::output::ChannelConfig;
        use agyrs_shell::shared::limits::{
            INLINE_VERIFY_CONCURRENCY, MAX_INLINE_VERIFY_STREAM_BYTES,
        };

        let limits = RegistryLimits::default();
        let channel = ChannelConfig::default();
        // Completed jobs and standalone log handles each have their own retention queue.
        // OutputChannel clones share storage; handing a live job or log to the registry
        // does not allocate another pair of buffers for that handle.
        let ordinary_handles = limits.max_active_processes + 2 * limits.max_retained_jobs;
        let bytes_per_handle = 2 * (channel.memory_cap + channel.tail_capacity);

        // Verification can run beside a full ordinary queue. It owns regular stdout/stderr
        // channels for paging, and a separate bounded head+tail preview per stream.
        let verify_bytes =
            INLINE_VERIFY_CONCURRENCY * (bytes_per_handle + 2 * MAX_INLINE_VERIFY_STREAM_BYTES);
        let total = DEFAULT_MAX_ENGINE_BYTES + ordinary_handles * bytes_per_handle + verify_bytes;
        const DEFAULT_MANAGED_BUFFER_CEILING: usize = 372 * 1024 * 1024 + 32 * 1024;
        assert!(
            total <= DEFAULT_MANAGED_BUFFER_CEILING,
            "managed index and output buffer capacities total {total} B (limit {DEFAULT_MANAGED_BUFFER_CEILING} B)"
        );
    }

    #[test]
    fn unified_catalog_preserves_full_schemas_and_filters_aliases() {
        let defaults = Registry::select(Profile::All, None, None, false).expect("defaults");
        assert_eq!(defaults.enabled.len(), 13);
        assert_eq!(defaults.eager.len(), 3);
        let definitions = defaults.definitions();
        for (entry, schema) in defaults.enabled.iter().zip(definitions) {
            let original = match entry.engine {
                Engine::Code(spec) => (spec.build_definition)(resolve_inline_max_bytes(None)),
                Engine::Shell => tool_definition_by_name(entry.name).expect("shell schema"),
            };
            for field in ["inputSchema", "description", "annotations"] {
                assert_eq!(schema[field], original[field]);
            }
        }
        let names = catalog().map(|e| e.name).collect::<Vec<_>>().join(",");
        assert_eq!(
            Registry::select(Profile::All, Some(&names), None, false)
                .expect("all")
                .enabled
                .len(),
            17
        );
        let subset = Registry::select(
            Profile::All,
            Some("apply_edits,log_read"),
            Some("none"),
            false,
        )
        .expect("subset");
        assert_eq!(
            subset.find("apply_edits").map(|e| e.name),
            Some("apply_edits")
        );
        assert_eq!(
            subset.find("agyrs_agyrs_apply_edits").map(|e| e.name),
            Some("apply_edits")
        );
        assert_eq!(
            subset.find("agyrs_code_apply_edits").map(|e| e.name),
            Some("apply_edits")
        );
        assert!(subset.find("agyrs_shell_apply_edits").is_none());
        assert_eq!(subset.find("log_read").map(|e| e.name), Some("log_read"));
        assert_eq!(
            subset.find("agyrs_agyrs_log_read").map(|e| e.name),
            Some("log_read")
        );
        assert_eq!(
            subset.find("agyrs_shell_log_read").map(|e| e.name),
            Some("log_read")
        );
        assert!(subset.find("agyrs_code_log_read").is_none());
        assert!(subset.find("agyrs_agyrs_exec").is_none());
        assert!(subset.find("agyrs_shell_exec").is_none());
        assert!(subset.find("agyrs_agyrs_batch_search").is_none());
        assert!(subset.find("agyrs_agyrs_doctor").is_none());
        assert!(Registry::is_shell_name("exec"));
        assert!(Registry::is_shell_name("agyrs_agyrs_exec"));
        assert!(Registry::is_shell_name("agyrs_shell_exec"));
        assert!(Registry::is_shell_name("agyrs_agyrs_doctor"));
        assert!(Registry::is_shell_name("agyrs_agyrs_job_output"));
        assert!(Registry::is_shell_name("agyrs_agyrs_request_status"));
        assert!(!Registry::is_shell_name("apply_edits"));
        assert!(!Registry::is_shell_name("agyrs_agyrs_apply_edits"));
        assert!(!Registry::is_shell_name("agyrs_code_exec"));
        assert!(!Registry::is_shell_name("agyrs_agyrs_unknown"));
        assert!(!subset.can_execute());
        assert!(
            !Registry::select(Profile::Code, None, None, false)
                .expect("code")
                .can_execute()
        );
        assert!(
            !Registry::select(Profile::All, None, None, true)
                .expect("read only")
                .can_execute()
        );
    }

    #[test]
    fn windows_plugin_template_matches_the_public_default_surface() {
        let template: Value =
            serde_json::from_str(include_str!("../../../plugin/mcp_config.template.json"))
                .expect("valid Windows plugin template");
        let servers = template["mcpServers"].as_object().expect("server map");
        assert_eq!(servers.len(), 1);
        let server = &servers["agyrs"];
        assert_eq!(server["command"], "__AGYRS_BIN__");
        let args = server["args"]
            .as_array()
            .expect("MCP args")
            .iter()
            .map(|v| v.as_str().expect("string flag").to_owned())
            .collect();
        let options = crate::options::Options::parse(args).expect("configured flags");
        let configured = Registry::select(
            options.profile,
            options.tools.as_deref(),
            options.eager.as_deref(),
            options.read_only,
        )
        .expect("configured registry");
        let defaults = Registry::select(Profile::All, None, None, false).expect("default registry");
        assert_eq!(configured.definitions(), defaults.definitions());
        let eager: HashSet<_> = server["tools"]
            .as_object()
            .expect("eager tools")
            .iter()
            .filter(|(_, cfg)| cfg["eager"] == true)
            .map(|(name, _)| name.clone())
            .collect();
        assert_eq!(eager, defaults.eager);
    }

    #[test]
    fn unified_default_schema_byte_budgets_stay_bounded() {
        const MAX_UNIFIED_EAGER_SCHEMA_BYTES: usize = 11_500;
        const MAX_UNIFIED_ALL_SCHEMA_BYTES: usize = 32_000;

        let defaults = Registry::select(Profile::All, None, None, false).expect("defaults");
        let definitions = defaults.definitions();
        let mut eager_bytes = 0usize;
        let mut all_bytes = 0usize;
        for (entry, def) in defaults.enabled.iter().zip(&definitions) {
            let bytes = serde_json::to_string(def).expect("serialize tool").len();
            all_bytes += bytes;
            if defaults.eager.contains(entry.name) {
                eager_bytes += bytes;
            }
        }
        assert!(
            eager_bytes <= MAX_UNIFIED_EAGER_SCHEMA_BYTES,
            "unified eager 3-tool schema grew to {eager_bytes} B (limit {MAX_UNIFIED_EAGER_SCHEMA_BYTES} B)"
        );
        assert!(
            all_bytes <= MAX_UNIFIED_ALL_SCHEMA_BYTES,
            "unified default 12-tool schema grew to {all_bytes} B (limit {MAX_UNIFIED_ALL_SCHEMA_BYTES} B)"
        );
    }
}
