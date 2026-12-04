//! Suggest executable tests with the narrowest available static evidence.
mod commands;

use crate::dep_graph::{detect_dep_graph_root, reverse_dependents};
use crate::diff_impact::{DiffImpactRequest, MAX_DIFF_IMPACT_PATHS, run_diff_analysis};
use crate::workspace_io::{
    DualBudget, compute_analyze_budget, read_bounded_text, resolve_canonical_paths,
    validate_checked_cwd, validate_request_paths, walk_repo_files,
};
use agyrs_core::paths::rel_posix_under;
use agyrs_core::rayon_bridge::spawn_rayon;
use agyrs_core::workspace::WorkspaceEngine;
use agyrs_core::{AstAnalyzer, ToolOutput, ToolRuntimeConfig};
use commands::Packages;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

#[derive(Debug, Clone, Copy, Ord, PartialOrd, Eq, PartialEq)]
enum Evidence {
    Graph,
    Package,
    Candidate,
}

impl Evidence {
    fn label(self) -> &'static str {
        match self {
            Self::Graph => "dep-graph",
            Self::Package => "pkg-scope",
            Self::Candidate => "candidate",
        }
    }
}

#[derive(Clone, Ord, PartialOrd, Eq, PartialEq)]
struct Reason {
    broad: bool,
    evidence: Evidence,
    why: String,
}

fn add(checks: &mut BTreeMap<String, Reason>, cmd: Option<String>, why: Reason) {
    if let Some(cmd) = cmd {
        match checks.entry(cmd) {
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(why);
            }
            std::collections::btree_map::Entry::Occupied(mut entry)
                if why.evidence < entry.get().evidence =>
            {
                entry.insert(why);
            }
            _ => {}
        }
    }
}

fn test_base(path: &Path) -> Option<&str> {
    let stem = path.file_stem()?.to_str()?;
    match path.extension()?.to_str()? {
        "rs" => stem
            .strip_suffix("_tests")
            .or_else(|| stem.strip_suffix("_test"))
            .or_else(|| {
                path.components()
                    .any(|c| c.as_os_str() == "tests")
                    .then_some(stem)
            }),
        "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" => stem
            .strip_suffix(".test")
            .or_else(|| stem.strip_suffix(".spec")),
        "py" => stem
            .strip_prefix("test_")
            .or_else(|| stem.strip_suffix("_test")),
        "go" => stem.strip_suffix("_test"),
        _ => None,
    }
}

fn family(path: &Path) -> &str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
    {
        "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" => "js",
        ext => ext,
    }
}

fn rust_has_tests(root: &Path, rel: &str) -> bool {
    read_bounded_text(&root.join(rel), 2 * 1024 * 1024).is_some_and(|text| {
        text.lines().any(|line| {
            let t = line.trim_start();
            t.starts_with("#[test]") || t.starts_with("#[tokio::test") || t.starts_with("#[rstest]")
        })
    })
}

pub(crate) fn suggest(
    root: &Path,
    paths: Vec<String>,
    analyzer: &dyn AstAnalyzer,
    engine: Option<&WorkspaceEngine>,
    deadline: Instant,
    budget: DualBudget,
) -> String {
    let paths: BTreeSet<_> = paths.into_iter().collect();
    let dirs: Vec<_> = paths.iter().filter(|p| root.join(p).is_dir()).collect();
    let mut changed: BTreeSet<_> = paths
        .iter()
        .filter(|p| !root.join(p).is_dir())
        .cloned()
        .collect();
    let inventory = if paths.is_empty() {
        Default::default()
    } else {
        walk_repo_files(root, root, 20_000, deadline, |p, rel| {
            test_base(p).is_some()
                || dirs
                    .iter()
                    .any(|d| crate::workspace_io::is_posix_path_in_dir(rel, d))
        })
    };
    for f in &inventory.files {
        if dirs
            .iter()
            .any(|d| crate::workspace_io::is_posix_path_in_dir(&f.rel_path, d))
        {
            changed.insert(f.rel_path.clone());
        }
    }

    let changed: Vec<_> = changed.into_iter().collect();
    let reached = reverse_dependents(root, &changed, analyzer, engine, deadline);
    let names: HashSet<_> = changed
        .iter()
        .filter_map(|p| {
            let p = Path::new(p);
            Some((family(p), p.file_stem()?.to_str()?))
        })
        .collect();
    let parents: HashSet<_> = changed
        .iter()
        .filter_map(|p| {
            let p = Path::new(p);
            Some((family(p), p.parent()?))
        })
        .collect();
    let mut checks = BTreeMap::new();
    let mut packages = Packages::new(root);
    for rel in &changed {
        if Instant::now() >= deadline {
            break;
        }
        let path = Path::new(rel);
        if path.extension().is_some_and(|e| e == "rs")
            || path.file_name().is_some_and(|f| f == "Cargo.toml")
        {
            if let Some((cmd, narrow)) = packages.rust(rel) {
                add(
                    &mut checks,
                    Some(cmd),
                    Reason {
                        broad: !narrow,
                        evidence: Evidence::Package,
                        why: "owning Cargo target".into(),
                    },
                );
            }
        } else if path.extension().is_some_and(|e| e == "go")
            || path.file_name().is_some_and(|f| f == "go.mod")
        {
            add(
                &mut checks,
                packages.go(rel),
                Reason {
                    broad: true,
                    evidence: Evidence::Package,
                    why: "owning Go package".into(),
                },
            );
        }
    }
    if changed
        .iter()
        .any(|p| p == "crates/agyrs-mcp/src/tools.rs" || p.starts_with("plugin/"))
        && root
            .join("crates/agyrs-mcp/src/contract_tests.rs")
            .is_file()
    {
        add(
            &mut checks,
            Some("cargo test -p agyrs-mcp --lib contract_tests".into()),
            Reason {
                broad: false,
                evidence: Evidence::Package,
                why: "MCP schema and plugin contract".into(),
            },
        );
    }
    let possible: BTreeSet<_> = inventory
        .files
        .iter()
        .map(|f| f.rel_path.as_str())
        .chain(reached.iter().map(String::as_str))
        .collect();
    for rel in possible {
        if Instant::now() >= deadline {
            break;
        }
        let path = Path::new(rel);
        let named = test_base(path);
        let graph = reached.contains(rel);
        if named.is_none() && !(graph && rel.ends_with(".rs") && rust_has_tests(root, rel)) {
            continue;
        }
        let (evidence, why) = if graph {
            if changed.binary_search_by(|s| s.as_str().cmp(rel)).is_ok() {
                (Evidence::Graph, "tests in the changed module")
            } else {
                (Evidence::Graph, "reverse dependency within three hops")
            }
        } else if matches!(family(path), "js" | "py")
            && let Some(manifest) = commands::nearest_manifest(
                root,
                &root.join(path),
                if family(path) == "js" {
                    "package.json"
                } else {
                    "pyproject.toml"
                },
            )
            && rel_posix_under(root, &manifest).is_some_and(|p| changed.binary_search(&p).is_ok())
        {
            (Evidence::Package, "owning package manifest changed")
        } else if named.is_some_and(|n| names.contains(&(family(path), n))) {
            (Evidence::Candidate, "matching source and test names")
        } else if path
            .parent()
            .is_some_and(|p| parents.contains(&(family(path), p)))
        {
            (Evidence::Candidate, "test in the changed file's directory")
        } else {
            continue;
        };
        let mut why = why.to_owned();
        let (cmd, broad) = match path.extension().and_then(|s| s.to_str()) {
            Some("rs") => {
                let Some((cmd, narrow)) = packages.rust(rel) else {
                    continue;
                };
                // Helpers under tests/ are not standalone Cargo targets.
                if !narrow && !rust_has_tests(root, rel) {
                    continue;
                }
                (Some(cmd), !narrow)
            }
            Some("py") => (commands::pytest(rel), false),
            Some("go") => (packages.go(rel), true),
            _ => {
                let Some((cmd, name)) = packages.js(rel) else {
                    continue;
                };
                if let Some(name) = name {
                    why.push_str(&format!(" (package {name})"));
                }
                (Some(cmd), false)
            }
        };
        add(
            &mut checks,
            cmd,
            Reason {
                broad,
                evidence,
                why,
            },
        );
    }
    let mut ranked: Vec<_> = checks.into_iter().collect();
    ranked.sort_by(|(cmd_a, a), (cmd_b, b)| a.cmp(b).then_with(|| cmd_a.cmp(cmd_b)));
    let header = "Suggested Checks (run each command from the workspace root)";
    let mut out = String::from(header);
    for (cmd, reason) in ranked.into_iter().take(6) {
        let line = format!("\n- [{}] {} — {}", reason.evidence.label(), cmd, reason.why);
        if budget.fits_joined(&out, "", &line) {
            out.push_str(&line);
        }
    }
    if out == header {
        out.push_str("\nNo matching test command found within the scan and output limits.");
    }
    agyrs_core::budget::enforce_char_and_byte_budget(&out, budget.chars, budget.bytes)
}

pub async fn run_affected_tests(
    paths: Vec<String>,
    base: Option<String>,
    cwd: &Path,
    config: ToolRuntimeConfig,
    analyzer: Arc<dyn AstAnalyzer>,
) -> ToolOutput {
    if paths.is_empty() || base.is_some() {
        return run_diff_analysis(
            DiffImpactRequest {
                paths,
                base,
                with_tests: true,
                with_callers: false,
                ..DiffImpactRequest::default()
            },
            cwd,
            config,
            analyzer,
            true,
        )
        .await;
    }
    let paths = match validate_request_paths(
        &paths,
        MAX_DIFF_IMPACT_PATHS,
        "{\"paths\":[\"src/lib.rs\"]}",
        true,
    ) {
        Ok(paths) => paths,
        Err(err) => return err,
    };
    let cwd = match validate_checked_cwd(cwd) {
        Ok(cwd) => cwd,
        Err(err) => return err,
    };
    let absolute = match resolve_canonical_paths(&paths, &cwd) {
        Ok(v) => v,
        Err(e) => return ToolOutput::err(e),
    };
    let root = detect_dep_graph_root(&cwd, &absolute);
    let mut relative = Vec::with_capacity(paths.len());
    for (raw, abs) in paths.iter().zip(absolute) {
        let Some(rel) = rel_posix_under(&root, &abs) else {
            return ToolOutput::err(format!("Path outside workspace: {raw}"));
        };
        if !abs.exists() {
            return ToolOutput::err(format!("Path does not exist: {raw}"));
        }
        relative.push(rel);
    }
    let (budget, deadline) = compute_analyze_budget(&config, None);
    spawn_rayon(move || {
        suggest(
            &root,
            relative,
            analyzer.as_ref(),
            config.workspace_engine,
            deadline,
            budget,
        )
    })
    .await
    .map_or_else(
        || ToolOutput::err("Test discovery worker failed."),
        ToolOutput::ok,
    )
}
