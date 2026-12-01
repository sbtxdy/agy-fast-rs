//! Go package import resolution and multi-module `go.mod` discovery.

use super::{ImportResolver, MAX_CONFIG_BYTES, ResolvedImport, clean_specifier};
use crate::workspace_io::read_bounded_text;
use agyrs_core::paths::{join_posix, normalize_rel_posix, parent_posix};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

const MAX_GO_MOD_FILES: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct GoModuleEntry {
    pub mod_dir: String,
    pub module_prefix: String,
}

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

fn parse_go_mod_file(path: &Path) -> Option<String> {
    let content = read_bounded_text(path, MAX_CONFIG_BYTES)?;
    for raw_line in content.lines() {
        let line = raw_line.split("//").next().unwrap_or(raw_line).trim();
        if let Some(rest) = line
            .strip_prefix("module")
            .filter(|r| r.starts_with([' ', '\t']))
        {
            let mod_path = clean_specifier(rest.trim());
            if !mod_path.is_empty() {
                return Some(mod_path);
            }
        }
    }
    None
}

pub(super) fn load_go_modules(root: &Path, known_files: &HashSet<String>) -> Vec<GoModuleEntry> {
    let mut mod_dirs: BTreeSet<String> = known_files
        .iter()
        .filter(|rel| rel.rsplit('/').next() == Some("go.mod"))
        .map(|rel| parent_posix(rel).to_string())
        .collect();

    if !mod_dirs.contains("") && root.join("go.mod").is_file() {
        mod_dirs.insert(String::new());
    }

    let mut ordered_dirs: Vec<String> = mod_dirs.into_iter().collect();
    ordered_dirs.sort_by(|a, b| {
        let depth_a = a.bytes().filter(|&c| c == b'/').count() + usize::from(!a.is_empty());
        let depth_b = b.bytes().filter(|&c| c == b'/').count() + usize::from(!b.is_empty());
        depth_a.cmp(&depth_b).then_with(|| a.cmp(b))
    });

    let mut entries = Vec::new();
    for mod_dir in ordered_dirs.into_iter().take(MAX_GO_MOD_FILES) {
        let mod_path = if mod_dir.is_empty() {
            root.join("go.mod")
        } else {
            root.join(&mod_dir).join("go.mod")
        };
        if let Some(module_prefix) = parse_go_mod_file(&mod_path) {
            entries.push(GoModuleEntry {
                mod_dir,
                module_prefix,
            });
        }
    }

    entries.sort_by(|a, b| {
        b.mod_dir
            .len()
            .cmp(&a.mod_dir.len())
            .then_with(|| b.module_prefix.len().cmp(&a.module_prefix.len()))
            .then_with(|| a.mod_dir.cmp(&b.mod_dir))
    });
    entries
}

fn is_in_mod_dir(mod_dir: &str, source_rel: &str) -> bool {
    mod_dir.is_empty()
        || source_rel == mod_dir
        || source_rel
            .strip_prefix(mod_dir)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn match_go_module_dir(entry: &GoModuleEntry, spec: &str) -> Option<String> {
    let sub_pkg = if spec == entry.module_prefix {
        ""
    } else {
        spec.strip_prefix(entry.module_prefix.as_str())?
            .strip_prefix('/')?
    };
    Some(join_posix(&entry.mod_dir, sub_pkg))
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

        if !self.go_modules.is_empty() {
            let mut candidates: Vec<(usize, bool, usize, String)> = self
                .go_modules
                .iter()
                .filter_map(|entry| {
                    let dir = match_go_module_dir(entry, &cleaned)?;
                    let enclosing = is_in_mod_dir(&entry.mod_dir, source_rel);
                    Some((
                        entry.module_prefix.len(),
                        enclosing,
                        entry.mod_dir.len(),
                        dir,
                    ))
                })
                .collect();
            candidates.sort_by(|a, b| {
                b.0.cmp(&a.0)
                    .then_with(|| b.1.cmp(&a.1))
                    .then_with(|| b.2.cmp(&a.2))
                    .then_with(|| a.3.cmp(&b.3))
            });
            for (_, _, _, dir) in candidates {
                if let Some(targets) = self.resolve_go_dir(&dir, source_rel) {
                    return ResolvedImport::Local(targets);
                }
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
