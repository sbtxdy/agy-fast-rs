//! Output decoding, ANSI stripping, circular tail buffering, disk spilling,
//! character-aligned window paging, regex line selection, silence diagnosis,
//! and compact `log_read` continuation hints.

mod ansi;
mod channel;
mod encoding;
mod line_scan;
mod log_lines;
mod log_lines_fast;
mod read_hint;
mod silence;
mod spill;
mod tail_ring;
mod window_read;

pub use ansi::{AnsiMode, AnsiState, VisibleText, strip_ansi, visible_line_with_byte_map};
pub use channel::{ChannelConfig, OutputChannel, RawByteTap};
pub use encoding::{
    StreamEncoding, bytes_through_text, bytes_through_text_with_fallback, decode_bytes,
    decode_bytes_with_fallback, legacy_fallback_encoding, legacy_fallback_encoding_name,
    starts_with_utf8_bom, starts_with_utf16_bom,
};
pub use line_scan::{
    RawReader, index_at_byte, newline_backward, newline_forward, rewind_to_line_start,
    strip_line_ending,
};
pub use log_lines::{LineSelectParams, compile_log_pattern, select_log_lines};
pub use read_hint::{
    ReadHintArgs, ReadHintHandle, build_read_hint, screen_page_bytes_for_budget,
    screen_page_bytes_for_channels,
};
pub use silence::{SilenceDiagnosis, probe_silence};
pub use spill::{
    SpillCleanReport, clean_orphaned_spill_dir, clean_spill_dir, clean_spill_dir_at,
    write_command_script,
};
pub(crate) use window_read::ansi_state_at_with_fallback;
pub use window_read::{ansi_state_at, preview_head_and_tail, read_retained_tail_text, read_window};

/// Human-readable description for well-known fatal POSIX / Windows crash exit codes.
pub fn describe_fatal_exit_code(exit_code: Option<i32>) -> Option<&'static str> {
    match exit_code {
        Some(137) => Some("exit 137 / SIGKILL - possible OOM"),
        Some(139) => Some("exit 139 / SIGSEGV - segmentation fault"),
        Some(134) => Some("exit 134 / SIGABRT - process aborted"),
        Some(-1073741819) => Some("exit 0xC0000005 / STATUS_ACCESS_VIOLATION"),
        Some(-1073741571) => Some("exit 0xC00000FD / STATUS_STACK_OVERFLOW"),
        Some(-1073740791) => Some("exit 0xC0000409 / STATUS_STACK_BUFFER_OVERRUN"),
        Some(-1073741502) => {
            Some("exit 0xC0000142 / STATUS_DLL_INIT_FAILED - DLL or MSYS initialization failed")
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_known_posix_and_windows_fatal_exit_codes() {
        assert!(describe_fatal_exit_code(Some(137)).is_some());
        assert!(describe_fatal_exit_code(Some(139)).is_some());
        assert!(describe_fatal_exit_code(Some(-1_073_741_502)).is_some());
        assert_eq!(describe_fatal_exit_code(Some(0)), None);
        assert_eq!(describe_fatal_exit_code(Some(1)), None);
        assert_eq!(describe_fatal_exit_code(None), None);
    }
}
