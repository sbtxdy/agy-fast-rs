//! Python relative and top-level package import resolution.

use super::{ImportResolver, ResolvedImport, clean_specifier};
use crate::workspace_io::is_posix_path_in_dir;
use agyrs_core::paths::{join_posix, parent_posix};
use std::collections::HashSet;

pub(super) fn discover_python_roots(known_files: &HashSet<String>) -> Vec<String> {
    let mut roots: Vec<String> = known_files
        .iter()
        .filter_map(|rel| {
            let file_name = rel.rsplit('/').next().unwrap_or(rel);
            if matches!(file_name, "pyproject.toml" | "setup.py" | "setup.cfg") {
                Some(parent_posix(rel).to_string())
            } else {
                None
            }
        })
        .collect();
    roots.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    roots.dedup();
    roots
}

fn local_excluding_self(hit: String, source_rel: &str) -> ResolvedImport {
    if hit == source_rel {
        ResolvedImport::Local(Vec::new())
    } else {
        ResolvedImport::Local(vec![hit])
    }
}

impl ImportResolver {
    fn probe_python_module(&self, base_dir: &str, segs: &[&str]) -> Option<String> {
        if segs.is_empty() {
            return ["__init__.py", "__init__.pyi"]
                .into_iter()
                .find_map(|init_name| self.lookup_known(&join_posix(base_dir, init_name)));
        }
        for len in (1..=segs.len()).rev() {
            let sub = segs[..len].join("/");
            for suffix in [".py", ".pyi", "/__init__.py", "/__init__.pyi"] {
                if let Some(hit) =
                    self.lookup_known(&join_posix(base_dir, &format!("{sub}{suffix}")))
                {
                    return Some(hit);
                }
            }
        }
        None
    }

    pub(super) fn resolve_python(&self, source_rel: &str, raw_spec: &str) -> ResolvedImport {
        let cleaned = clean_specifier(raw_spec);
        if cleaned.is_empty() {
            return ResolvedImport::External(String::new());
        }

        let leading_dots = cleaned.bytes().take_while(|&b| b == b'.').count();
        if leading_dots > 0 {
            let rest = &cleaned[leading_dots..];
            let mut dir = parent_posix(source_rel).to_string();
            for _ in 0..leading_dots.saturating_sub(1) {
                if dir.is_empty() {
                    return ResolvedImport::External(cleaned);
                }
                dir = parent_posix(&dir).to_string();
            }
            let segs: Vec<&str> = rest
                .split('.')
                .filter(|s| !s.is_empty() && *s != "*")
                .collect();
            // Fallback for `from . import SYMBOL` where `SYMBOL` is defined in the package's `__init__.py`.
            if let Some(hit) = self.probe_python_module(&dir, &segs).or_else(|| {
                if !segs.is_empty() {
                    self.probe_python_module(&dir, &[])
                } else {
                    None
                }
            }) {
                return local_excluding_self(hit, source_rel);
            }
            return ResolvedImport::External(cleaned);
        }

        let segs: Vec<&str> = cleaned
            .split('.')
            .filter(|s| !s.is_empty() && *s != "*")
            .collect();
        if segs.is_empty() {
            return ResolvedImport::External(cleaned);
        }

        let probe_pkg_root = |pkg_root: &str| -> Option<String> {
            let src_dir = join_posix(pkg_root, "src");
            self.probe_python_module(&src_dir, &segs)
                .or_else(|| self.probe_python_module(pkg_root, &segs))
        };

        // 1. Enclosing discovered Python subpackage roots (longest matching prefix first).
        for pkg_root in self
            .python_roots
            .iter()
            .filter(|r| !r.is_empty() && is_posix_path_in_dir(source_rel, r))
        {
            if let Some(hit) = probe_pkg_root(pkg_root) {
                return local_excluding_self(hit, source_rel);
            }
        }

        // 2. Repository root (`""` and `"src"`).
        if let Some(hit) = self
            .probe_python_module("", &segs)
            .or_else(|| self.probe_python_module("src", &segs))
        {
            return local_excluding_self(hit, source_rel);
        }

        // 3. Remaining discovered subpackage roots for cross-subpackage monorepo imports.
        for pkg_root in self
            .python_roots
            .iter()
            .filter(|r| !r.is_empty() && !is_posix_path_in_dir(source_rel, r))
        {
            if let Some(hit) = probe_pkg_root(pkg_root) {
                return local_excluding_self(hit, source_rel);
            }
        }

        // 4. Normalize non-relative external Python imports (`typing.Optional`, `collections.defaultdict`)
        // to their top-level external package name so symbol-qualified specifiers stay clean.
        ResolvedImport::External(segs[0].to_string())
    }
}
