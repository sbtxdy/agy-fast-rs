//! Manifest parsers for the four primary ecosystems (`Cargo.toml`, `package.json`,
//! `pyproject.toml`, `go.mod`) in SessionStart snapshots.

use crate::sanitize::sanitize_snapshot_text;
use agyrs_core::toml::{parse_cargo_toml_str, parse_toml_string, strip_toml_comment};
use serde_json::Value;

pub(crate) fn parse_cargo_toml(raw: &str, prefix: &str) -> String {
    let parsed = parse_cargo_toml_str(raw);
    let pkg_name = parsed
        .package_name
        .as_deref()
        .map(|s| sanitize_snapshot_text(s, Some(80)))
        .filter(|s| !s.is_empty());
    let members: Vec<String> = parsed
        .workspace_members
        .iter()
        .map(|m| sanitize_snapshot_text(m, Some(48)))
        .filter(|m| !m.is_empty())
        .collect();

    if parsed.is_workspace {
        let ws_desc = if members.is_empty() {
            "workspace".to_string()
        } else if members.len() > 4 {
            format!(
                "workspace: {}, +{}",
                members[..4].join(", "),
                members.len() - 4
            )
        } else {
            format!("workspace: {}", members.join(", "))
        };
        match pkg_name {
            Some(name) => format!("{prefix}Cargo.toml ({name}, {ws_desc})"),
            None => format!("{prefix}Cargo.toml ({ws_desc})"),
        }
    } else if let Some(name) = pkg_name {
        format!("{prefix}Cargo.toml ({name})")
    } else {
        format!("{prefix}Cargo.toml")
    }
}

pub(crate) fn parse_package_json(raw: &str, prefix: &str) -> Option<String> {
    let val: Value = serde_json::from_str(raw).ok()?;
    let obj = val.as_object()?;
    let pkg_name = obj
        .get("name")
        .and_then(Value::as_str)
        .map(|s| sanitize_snapshot_text(s, Some(80)))
        .filter(|s| !s.is_empty());

    let script_names: Vec<String> = obj
        .get("scripts")
        .and_then(Value::as_object)
        .map(|scripts| {
            let mut keys: Vec<&str> = scripts.keys().map(String::as_str).collect();
            keys.sort_unstable();
            keys.into_iter()
                .take(32)
                .map(|k| sanitize_snapshot_text(k, Some(48)))
                .filter(|k| !k.is_empty())
                .take(12)
                .collect()
        })
        .unwrap_or_default();

    let label = match pkg_name {
        Some(name) => format!("{prefix}package.json ({name})"),
        None => format!("{prefix}package.json"),
    };
    if script_names.is_empty() {
        Some(label)
    } else {
        Some(format!("{label} scripts: {}", script_names.join(", ")))
    }
}

pub(crate) fn parse_pyproject_toml(raw: &str, prefix: &str) -> String {
    const PYPROJECT_TOOLS: [(&str, &str); 6] = [
        ("tool.pytest", "pytest"),
        ("tool.ruff", "ruff"),
        ("tool.mypy", "mypy"),
        ("tool.ty", "ty"),
        ("tool.poetry", "poetry"),
        ("tool.uv", "uv"),
    ];

    let mut section = String::new();
    let mut pkg_name: Option<String> = None;
    let mut tools = Vec::new();
    let mut seen_tools = [false; PYPROJECT_TOOLS.len()];

    for line in raw.lines() {
        let cleaned = strip_toml_comment(line).trim();
        if cleaned.is_empty() {
            continue;
        }
        if let Some(inner) = cleaned.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            let table_name = if let Some(array_table) =
                inner.strip_prefix('[').and_then(|s| s.strip_suffix(']'))
            {
                section.clear();
                array_table.trim()
            } else if !inner.starts_with('[') {
                section = inner.trim().to_string();
                section.as_str()
            } else {
                continue;
            };
            if !table_name.starts_with('[') {
                for (idx, (prefix_key, label)) in PYPROJECT_TOOLS.iter().enumerate() {
                    if !seen_tools[idx]
                        && table_name
                            .strip_prefix(prefix_key)
                            .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
                    {
                        seen_tools[idx] = true;
                        tools.push(*label);
                    }
                }
            }
            continue;
        }
        if section == "project"
            && pkg_name.is_none()
            && let Some((key, val)) = cleaned.split_once('=')
            && key.trim() == "name"
            && let Some(parsed) = parse_toml_string(val)
        {
            let safe = sanitize_snapshot_text(&parsed, Some(80));
            if !safe.is_empty() {
                pkg_name = Some(safe);
            }
        }
    }

    match (pkg_name, tools.is_empty()) {
        (Some(name), false) => format!("{prefix}pyproject.toml ({name}; {})", tools.join(", ")),
        (Some(name), true) => format!("{prefix}pyproject.toml ({name})"),
        (None, false) => format!("{prefix}pyproject.toml ({})", tools.join(", ")),
        (None, true) => format!("{prefix}pyproject.toml"),
    }
}

pub(crate) fn parse_go_mod(raw: &str, prefix: &str) -> String {
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("module")
            && rest.starts_with([' ', '\t'])
        {
            let mod_name = rest.split_whitespace().next().unwrap_or("");
            let safe = sanitize_snapshot_text(mod_name, Some(80));
            if !safe.is_empty() {
                return format!("{prefix}go.mod ({safe})");
            }
        }
    }
    format!("{prefix}go.mod")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_primary_ecosystem_manifests() {
        let single = "[package]\nname = \"demo-crate\" # inline comment\nversion = \"0.1.0\"\n";
        assert_eq!(parse_cargo_toml(single, ""), "Cargo.toml (demo-crate)");

        let ws = "[workspace]\nmembers = [\n  \"crates/a\",\n  \"crates/b\",\n  \"crates/c\",\n  \"crates/d\",\n  \"crates/e\",\n]\n";
        assert_eq!(
            parse_cargo_toml(ws, ""),
            "Cargo.toml (workspace: crates/a, crates/b, crates/c, crates/d, +1)"
        );

        let py = "[project]\nname = \"demo-py\"\n[tool.pytest.ini_options]\n[tool.ruff]\n";
        assert_eq!(
            parse_pyproject_toml(py, "svc/"),
            "svc/pyproject.toml (demo-py; pytest, ruff)"
        );

        let py_authors =
            "[project]\ndynamic = [\"name\"]\n\n[[project.authors]]\nname = \"Alice\"\n";
        assert_eq!(parse_pyproject_toml(py_authors, ""), "pyproject.toml");

        let pkg = r#"{"name":"web-app","scripts":{"dev":"vite","build":"tsc","test":"vitest"}}"#;
        assert_eq!(
            parse_package_json(pkg, "web/").as_deref(),
            Some("web/package.json (web-app) scripts: build, dev, test")
        );
        assert_eq!(parse_package_json("{invalid", ""), None);

        assert_eq!(
            parse_go_mod("module github.com/acme/demo\n\ngo 1.22\n", ""),
            "go.mod (github.com/acme/demo)"
        );
    }

    #[test]
    fn parses_pyproject_ty_sections_without_false_prefix_matches() {
        let py_ty = "[project]\nname = \"typed-app\"\n[tool.ty]\n[tool.ty.rules]\n[tool.typer]\n[tool.uv]\n";
        assert_eq!(
            parse_pyproject_toml(py_ty, ""),
            "pyproject.toml (typed-app; ty, uv)"
        );

        let py_ty_overrides = "[project]\ndynamic = [\"name\"]\n[[project.authors]]\nname = \"Bob\"\n[[tool.ty.overrides]]\n";
        assert_eq!(
            parse_pyproject_toml(py_ty_overrides, ""),
            "pyproject.toml (ty)"
        );

        let py_similar = "[project]\nname = \"cli\"\n[tool.typer]\n[tool.typedoc]\n";
        assert_eq!(parse_pyproject_toml(py_similar, ""), "pyproject.toml (cli)");
    }
}
