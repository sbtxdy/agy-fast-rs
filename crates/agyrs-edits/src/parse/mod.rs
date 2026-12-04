//! Phase 0 argument parsing, hunk normalization, path safety, batch merging, and diagnostics.

pub(crate) mod batch_merge;
pub(crate) mod diagnostics;
pub(crate) mod hunk_parse;
pub(crate) mod patch_parse;
pub(crate) mod validation;
