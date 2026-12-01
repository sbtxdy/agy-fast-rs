//! Go package import resolution and `go.mod` module prefix loading.

use super::{ImportResolver, MAX_CONFIG_BYTES, ResolvedImport, clean_specifier};
use crate::common::read_bounded_text;
use agy_core::paths::{join_posix, normalize_rel_posix, parent_posix};
use std::collections::{HashMap, HashSet};
use std::path::Path;

pub(super) fn index_go_files(known_files: &HashSet<String>) -> HashMap<String, Vec<String>> {
    let mut go_non_test: HashMap<String, Vec<String>> = HashMap::new();
    let mut go_all: HashMap<String, Vec<String>> = HashMap::new();

    for rel in known_files {
        if rel.ends_with(".go") {
            let dir = parent_posix(rel).to_string();
            go_all.entry(dir.clone()).or_default().push(rel.clone());
            if !rel.ends_with("_test.go") {
                go_non_test.entry(dir).or_default().push(rel.clone());
            }
        }
    }

    go_all
        .into_iter()
        .map(|(dir, all_files)| {
            let mut chosen = go_non_test.remove(&dir).unwrap_or(all_files);
            chosen.sort();
            (dir, chosen)
        })
        .collect()
}

pub(super) fn load_go_module(root: &Path) -> Option<String> {
    let content = read_bounded_text(&root.join("go.mod"), MAX_CONFIG_BYTES)?;
    for raw_line in content.lines() {
        let line = raw_line.split("//").next().unwrap_or(raw_line).trim();
        if let Some(rest) = line.strip_prefix("module ") {
            let mod_path = clean_specifier(rest.trim());
            if !mod_path.is_empty() {
                return Some(mod_path);
            }
        }
    }
    None
}

impl ImportResolver {
    fn resolve_go_dir(&self, dir: &str, source_rel: &str) -> Option<Vec<String>> {
        let targets: Vec<String> = self
            .dir_go_files
            .get(dir)?
            .iter()
            .filter(|f| f.as_str() != source_rel)
            .cloned()
            .collect();
        (!targets.is_empty()).then_some(targets)
    }

    pub(super) fn resolve_go(&self, source_rel: &str, raw_spec: &str) -> ResolvedImport {
        let cleaned = clean_specifier(raw_spec);
        if cleaned.is_empty() {
            return ResolvedImport::External(String::new());
        }

        if let Some(ref module_prefix) = self.go_module {
            let pkg_dir = if cleaned == *module_prefix {
                Some("")
            } else {
                cleaned
                    .strip_prefix(module_prefix.as_str())
                    .and_then(|rest| rest.strip_prefix('/'))
            };
            if let Some(dir) = pkg_dir
                && let Some(targets) = self.resolve_go_dir(dir, source_rel)
            {
                return ResolvedImport::Local(targets);
            }
        }

        if (cleaned.starts_with("./") || cleaned.starts_with("../"))
            && let Some(dir) = normalize_rel_posix(&join_posix(parent_posix(source_rel), &cleaned))
            && let Some(targets) = self.resolve_go_dir(&dir, source_rel)
        {
            return ResolvedImport::Local(targets);
        }

        ResolvedImport::External(cleaned)
    }
}
