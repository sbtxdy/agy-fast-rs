//! Zero-Tokio `agyrs schema` CLI subcommand for single-source MCP tool schema introspection.

use super::help::subcommand_help_text;
use super::options::{CliOutcome, split_flag, unknown_option_error};
use crate::tools::{TOOL_SPECS, ToolSpec};
use agyrs_core::limits::resolve_inline_max_bytes;
use serde_json::{Value, json};

fn build_tool_schema_entry(spec: &ToolSpec, inline_max_bytes: usize) -> Value {
    let def = (spec.build_definition)(inline_max_bytes);
    json!({
        "name": spec.name,
        "cli_subcommand": spec.cli_subcommand,
        "description": def["description"],
        "inputSchema": def["inputSchema"],
        "annotations": def["annotations"],
    })
}

fn format_valid_tool_names() -> String {
    TOOL_SPECS
        .iter()
        .map(|spec| format!("{} ({})", spec.name, spec.cli_subcommand))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Purely synchronous, zero-Tokio handler for `agyrs schema [TOOL] [--pretty]`.
pub fn run_schema_cli(args: &[String]) -> CliOutcome {
    let mut pretty = false;
    let mut target: Option<&str> = None;
    let mut after_double_dash = false;

    for raw in args {
        if after_double_dash {
            if target.is_some() {
                return CliOutcome::usage_err(format!(
                    "Error: unexpected extra argument '{raw}' for `schema` (accepts at most 1 tool or subcommand name)."
                ));
            }
            target = Some(raw.as_str());
            continue;
        }
        if raw == "--" {
            after_double_dash = true;
            continue;
        }

        let (flag, inline_val) = split_flag(raw);
        match flag {
            "-h" | "--help" => {
                return CliOutcome::ok(subcommand_help_text("schema").unwrap_or(""));
            }
            "--pretty" => {
                if inline_val.is_some() {
                    return CliOutcome::usage_err(
                        "Error: --pretty does not take a value. Run `agyrs schema --help`.",
                    );
                }
                pretty = true;
            }
            other if other.starts_with('-') => {
                return unknown_option_error("schema", other);
            }
            pos => {
                if target.is_some() {
                    return CliOutcome::usage_err(format!(
                        "Error: unexpected extra argument '{pos}' for `schema` (accepts at most 1 tool or subcommand name)."
                    ));
                }
                target = Some(pos);
            }
        }
    }

    let inline_max_bytes = resolve_inline_max_bytes(None);
    let payload = match target {
        None => {
            let tools: Vec<Value> = TOOL_SPECS
                .iter()
                .map(|spec| build_tool_schema_entry(spec, inline_max_bytes))
                .collect();
            json!({ "tools": tools })
        }
        Some(query) => {
            let Some(spec) = TOOL_SPECS
                .iter()
                .find(|spec| spec.name == query || spec.cli_subcommand == query)
            else {
                return CliOutcome::usage_err(format!(
                    "Error: unknown tool or subcommand '{query}' for `schema`. Valid tools (CLI subcommands): {}.",
                    format_valid_tool_names()
                ));
            };
            build_tool_schema_entry(spec, inline_max_bytes)
        }
    };

    let serialized = if pretty {
        serde_json::to_string_pretty(&payload)
    } else {
        serde_json::to_string(&payload)
    };
    match serialized {
        Ok(text) => CliOutcome::ok(text),
        Err(err) => CliOutcome::tool_err(format!("Error: failed to serialize schema JSON: {err}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn to_args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn schema_lists_all_tools_in_order_as_compact_json() {
        let out = run_schema_cli(&[]);
        assert_eq!(out.exit_code, 0, "stderr: {}", out.stderr);
        assert!(
            !out.stdout.contains('\n'),
            "default output should be compact single-line JSON"
        );
        let parsed: Value = serde_json::from_str(&out.stdout).expect("valid json");
        let tools = parsed["tools"].as_array().expect("tools array");
        assert_eq!(tools.len(), TOOL_SPECS.len());
        for (entry, spec) in tools.iter().zip(TOOL_SPECS.iter()) {
            assert_eq!(entry["name"], spec.name);
            assert_eq!(entry["cli_subcommand"], spec.cli_subcommand);
            assert!(entry["description"].is_string());
            assert!(entry["inputSchema"].is_object());
        }
    }

    #[test]
    fn schema_resolves_both_mcp_tool_name_and_cli_subcommand() {
        let by_mcp = run_schema_cli(&to_args(&["batch_search"]));
        let by_cli = run_schema_cli(&to_args(&["search", "--pretty"]));
        assert_eq!(by_mcp.exit_code, 0);
        assert_eq!(by_cli.exit_code, 0);
        assert!(by_cli.stdout.contains('\n'), "--pretty must indent JSON");
        let v1: Value = serde_json::from_str(&by_mcp.stdout).expect("mcp json");
        let v2: Value = serde_json::from_str(&by_cli.stdout).expect("cli json");
        assert_eq!(v1, v2);
        assert_eq!(v1["name"], "batch_search");
        assert_eq!(v1["cli_subcommand"], "search");
    }

    #[test]
    fn schema_rejects_unknown_name_extra_args_and_unknown_flags() {
        let unk = run_schema_cli(&to_args(&["nonexistent"]));
        assert_eq!(unk.exit_code, 2);
        for spec in TOOL_SPECS {
            assert!(
                unk.stderr.contains(spec.name) && unk.stderr.contains(spec.cli_subcommand),
                "stderr missing {}/{}: {}",
                spec.name,
                spec.cli_subcommand,
                unk.stderr
            );
        }

        let extra = run_schema_cli(&to_args(&["search", "outline"]));
        assert_eq!(extra.exit_code, 2);
        assert!(extra.stderr.contains("unexpected extra argument"));

        let bad_flag = run_schema_cli(&to_args(&["--unknown"]));
        assert_eq!(bad_flag.exit_code, 2);
        assert!(bad_flag.stderr.contains("unknown option"));

        let bad_pretty = run_schema_cli(&to_args(&["--pretty=true"]));
        assert_eq!(bad_pretty.exit_code, 2);
    }
}
