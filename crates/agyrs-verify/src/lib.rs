//! Bounded shell verification and noise-compacted build/test log extractor.
//!
//! Shared by standalone `agyrs verify` and `agyrs-edits` inline post-commit verification.

pub mod compactor;
pub mod log_rules;
mod root_cause;
pub mod runner;
pub mod source_context;
mod template_fold;
mod terminal_norm;

pub use compactor::{
    PreparedCommandOutput, PreparedKind, compact_long_failure_lines, describe_fatal_exit_code,
    format_exit_failure_label, prepare_compact_command_output, render_prepared_to_bytes,
};
pub use runner::{
    ExecutedVerify, StandaloneVerifyConfig, VERIFY_MAX_CAPTURE_BYTES, cap_verify_command_display,
    detect_watch_mode_hint, execute_and_prepare_verify, execute_verify_shell, format_status_badge,
    prepare_executed_verify, prepare_executed_verify_in_dir, run_standalone_verify,
};
pub use source_context::{extract_first_error_source_context, extract_top_error_contexts};
