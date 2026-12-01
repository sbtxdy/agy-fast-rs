//! Python relative and top-level package import resolution.

use super::{ImportResolver, ResolvedImport, clean_specifier};
use agyrs_core::paths::{join_posix, parent_posix};

impl ImportResolver {
    fn probe_python_module(&self, base_dir: &str, segs: &[&str]) -> Option<String> {
        if segs.is_empty() {
            for init_name in ["__init__.py", "__init__.pyi"] {
                let init = join_posix(base_dir, init_name);
                if let Some(hit) = self.lookup_known(&init) {
                    return Some(hit);
                }
            }
            return None;
        }
        for len in (1..=segs.len()).rev() {
            let sub = segs[..len].join("/");
            for suffix in [".py", ".pyi", "/__init__.py", "/__init__.pyi"] {
                let cand = join_posix(base_dir, &format!("{sub}{suffix}"));
                if let Some(hit) = self.lookup_known(&cand) {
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
            if let Some(hit) = self.probe_python_module(&dir, &segs) {
                return if hit == source_rel {
                    ResolvedImport::Local(Vec::new())
                } else {
                    ResolvedImport::Local(vec![hit])
                };
            }
            // Fallback for `from . import SYMBOL` where `SYMBOL` is defined in the package's `__init__.py`.
            if !segs.is_empty()
                && let Some(hit) = self.probe_python_module(&dir, &[])
            {
                return if hit == source_rel {
                    ResolvedImport::Local(Vec::new())
                } else {
                    ResolvedImport::Local(vec![hit])
                };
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
        if let Some(hit) = self.probe_python_module("", &segs) {
            return if hit == source_rel {
                ResolvedImport::Local(Vec::new())
            } else {
                ResolvedImport::Local(vec![hit])
            };
        }
        if let Some(hit) = self.probe_python_module("src", &segs) {
            return if hit == source_rel {
                ResolvedImport::Local(Vec::new())
            } else {
                ResolvedImport::Local(vec![hit])
            };
        }
        // Normalize non-relative external Python imports (`typing.Optional`, `collections.defaultdict`)
        // to their top-level external package name so symbol-qualified specifiers stay clean.
        ResolvedImport::External(segs[0].to_string())
    }
}
