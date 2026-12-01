//! C/C++ `#include` header path resolution.

use super::{ImportResolver, ResolvedImport, clean_specifier};
use agyrs_core::ImportedModule;
use agyrs_core::paths::{join_posix, normalize_rel_posix, parent_posix};

impl ImportResolver {
    pub(super) fn resolve_c_cpp(&self, source_rel: &str, imp: &ImportedModule) -> ResolvedImport {
        let raw = imp.specifier.trim();
        if (raw.starts_with('<') && raw.ends_with('>')) || imp.kind == "system_include" {
            return ResolvedImport::External(raw.to_string());
        }
        let cleaned = clean_specifier(raw);
        if cleaned.is_empty() {
            return ResolvedImport::External(String::new());
        }

        let candidates = [
            join_posix(parent_posix(source_rel), &cleaned),
            cleaned.clone(),
            join_posix("include", &cleaned),
            join_posix("src", &cleaned),
        ];
        for cand in candidates {
            if let Some(norm) = normalize_rel_posix(&cand)
                && let Some(hit) = self.lookup_known(&norm)
            {
                return ResolvedImport::Local(vec![hit]);
            }
        }
        ResolvedImport::External(cleaned)
    }
}
