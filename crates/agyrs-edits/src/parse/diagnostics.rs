//! Strict unknown-key rejection with `did you mean` suggestions for `apply_edits` parsing.

use agyrs_core::args::HOST_TOP_LEVEL_EXTRA_KEYS;
pub(crate) use agyrs_core::args::collect_unknown_key_errors;
use serde_json::{Map, Value};

pub const TOP_LEVEL_KEYS: &[&str] = &[
    "cwd",
    "edits",
    "dryRun",
    "bestEffort",
    "showDiff",
    "syntaxCheck",
    "rollbackOnVerifyFail",
    "verify",
    "verifyCwd",
    "verifyTimeoutSec",
    "maxVerifyChars",
];

// Host-injected metadata allowed silently on top-level MCP tool calls.
pub(crate) const TOP_LEVEL_EXTRA_ALLOWED: &[&str] = HOST_TOP_LEVEL_EXTRA_KEYS;

pub const VERIFY_SPEC_KEYS: &[&str] = &["command", "cwd", "timeoutSec"];

pub const EDIT_ENTRY_KEYS: &[&str] = &[
    "path",
    "expectedRev",
    "patch",
    "hunks",
    "create",
    "overwrite",
    "delete",
    "renameTo",
    "target",
    "replacement",
    "endTarget",
    "insert",
    "startLine",
    "endLine",
    "replaceAll",
    "ignoreIndentation",
    "regex",
    "regexFlags",
];

pub const HUNK_KEYS: &[&str] = &[
    "target",
    "replacement",
    "endTarget",
    "insert",
    "startLine",
    "endLine",
    "replaceAll",
    "ignoreIndentation",
    "regex",
    "regexFlags",
];

// Preserves accepted legacy aliases (`oldText`/`old_string`, `newText`/`new_string`).
const HUNK_EXTRA_ALLOWED: &[&str] = &["oldText", "old_string", "newText", "new_string"];

const HUNK_ALIAS_FOLDED_HINTS: &[(&str, &str)] = &[
    ("oldtext", "target"),
    ("oldstring", "target"),
    ("newtext", "replacement"),
    ("newstring", "replacement"),
];

pub(crate) fn is_flat_hunk_key(key: &str) -> bool {
    HUNK_KEYS.contains(&key) || HUNK_EXTRA_ALLOWED.contains(&key)
}

pub(crate) fn collect_unknown_edit_entry_key_errors(obj: &Map<String, Value>) -> Vec<String> {
    collect_unknown_key_errors(
        obj,
        EDIT_ENTRY_KEYS,
        HUNK_EXTRA_ALLOWED,
        HUNK_ALIAS_FOLDED_HINTS,
        "",
    )
}

pub(crate) fn collect_unknown_hunk_key_errors(obj: &Map<String, Value>) -> Vec<String> {
    collect_unknown_key_errors(
        obj,
        HUNK_KEYS,
        HUNK_EXTRA_ALLOWED,
        HUNK_ALIAS_FOLDED_HINTS,
        "",
    )
}
