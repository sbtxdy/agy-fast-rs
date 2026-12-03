//! Shared execution options, input validation, stream encoding resolution and filter compilation.

use crate::output::{StreamEncoding, compile_log_pattern};
use crate::shared::limits::{MAX_STDIN_BYTES, OUTPUT_CAP_BYTES};
use crate::shared::settings::is_strip_ansi_default;
use regex::Regex;
use serde::{Deserialize, Serialize};

pub use crate::shared::limits::{MAX_CONTEXT_LINES, MAX_TAIL_LINES};

/// Per-execution output decoding, preview, line selection and stderr-merging options.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecOptions {
    #[serde(default)]
    pub output_encoding: Option<StreamEncoding>,
    #[serde(default)]
    pub stdout_encoding: Option<StreamEncoding>,
    #[serde(default)]
    pub stderr_encoding: Option<StreamEncoding>,
    #[serde(default)]
    pub max_output_bytes: Option<usize>,
    #[serde(default)]
    pub tail_bytes: Option<usize>,
    #[serde(default)]
    pub tail_lines: Option<usize>,
    #[serde(default)]
    pub filter_regex: Option<String>,
    #[serde(default)]
    pub context_lines: Option<usize>,
    #[serde(default)]
    pub case_insensitive: Option<bool>,
    #[serde(default)]
    pub strip_ansi: Option<bool>,
    #[serde(default)]
    pub merge_stderr: Option<bool>,
    #[serde(default)]
    pub verify_compact: Option<bool>,
}

/// Validate numeric bounds shared by `ExecOptions` and `ReadOptions`.
pub fn validate_common_option_bounds(
    max_output_bytes: Option<usize>,
    tail_bytes: Option<usize>,
    tail_lines: Option<usize>,
    context_lines: Option<usize>,
) -> Result<(), String> {
    if let Some(n) = max_output_bytes
        && (n == 0 || n > OUTPUT_CAP_BYTES)
    {
        return Err(format!(
            "options.max_output_bytes must be between 1 and {OUTPUT_CAP_BYTES}."
        ));
    }
    if let Some(n) = tail_bytes
        && (n == 0 || n > OUTPUT_CAP_BYTES)
    {
        return Err(format!(
            "options.tail_bytes must be between 1 and {OUTPUT_CAP_BYTES}."
        ));
    }
    if let Some(n) = tail_lines
        && (n == 0 || n > MAX_TAIL_LINES)
    {
        return Err(format!(
            "options.tail_lines must be between 1 and {MAX_TAIL_LINES}."
        ));
    }
    if let Some(n) = context_lines
        && n > MAX_CONTEXT_LINES
    {
        return Err(format!(
            "options.context_lines must be between 0 and {MAX_CONTEXT_LINES}."
        ));
    }
    Ok(())
}

impl ExecOptions {
    /// Effective ANSI stripping flag, falling back to `AGYRS_SHELL_STRIP_ANSI` (default `true`).
    pub fn effective_strip_ansi(&self) -> bool {
        self.strip_ansi.unwrap_or_else(is_strip_ansi_default)
    }

    /// Effective stderr merging flag (default `false`).
    pub fn effective_merge_stderr(&self) -> bool {
        self.merge_stderr.unwrap_or(false)
    }

    /// Validate numeric option bounds only (used for shared `exec_batch.options` before per-item merging).
    pub fn validate_bounds_only(&self) -> Result<(), String> {
        validate_common_option_bounds(
            self.max_output_bytes,
            self.tail_bytes,
            self.tail_lines,
            self.context_lines,
        )
    }

    /// Validate numeric bounds and encoding compatibility without compiling `filter_regex`.
    pub fn validate_without_filter(&self) -> Result<EffectiveEncodings, String> {
        self.validate_bounds_only()?;
        if self.verify_compact == Some(true)
            && (self.filter_regex.is_some()
                || self.tail_lines.is_some()
                || self.tail_bytes.is_some())
        {
            return Err(
                "options.verify_compact cannot be combined with filter_regex, tail_lines, or tail_bytes."
                    .to_string(),
            );
        }
        resolve_effective_encodings(self)
    }

    /// Validate numeric bounds, encoding compatibility and filter regex syntax.
    pub fn validate(&self) -> Result<(EffectiveEncodings, Option<Regex>), String> {
        let encodings = self.validate_without_filter()?;
        let filter = compile_exec_filter(self)?;
        Ok((encodings, filter))
    }
}

/// Final resolved stream decoders for stdout and stderr.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct EffectiveEncodings {
    pub stdout: StreamEncoding,
    pub stderr: StreamEncoding,
}

/// Validate that `command` is non-empty and `stdin` does not exceed `MAX_STDIN_BYTES` (1 MiB UTF-8).
pub fn validate_command_and_stdin(command: &str, stdin: Option<&str>) -> Result<(), String> {
    if command.trim().is_empty() {
        return Err("Expected a non-empty command.".to_string());
    }
    if let Some(input) = stdin
        && input.len() > MAX_STDIN_BYTES
    {
        return Err("stdin exceeds 1 MiB of UTF-8.".to_string());
    }
    Ok(())
}

/// Resolve the effective stdout/stderr encodings, enforcing identical encodings when `merge_stderr` is enabled.
pub fn resolve_effective_encodings(opts: &ExecOptions) -> Result<EffectiveEncodings, String> {
    let base = opts.output_encoding.unwrap_or(StreamEncoding::Auto);
    let stdout = opts.stdout_encoding.unwrap_or(base);
    let stderr = opts.stderr_encoding.unwrap_or(base);
    if opts.merge_stderr.unwrap_or(false) && stdout != stderr {
        return Err(format!(
            "options.merge_stderr requires matching stdout and stderr encodings (got stdout={stdout}, stderr={stderr})."
        ));
    }
    Ok(EffectiveEncodings { stdout, stderr })
}

/// Compile `options.filter_regex` (checking `MAX_PATTERN_LENGTH` and honoring `case_insensitive`).
pub fn compile_exec_filter(opts: &ExecOptions) -> Result<Option<Regex>, String> {
    let Some(ref pattern) = opts.filter_regex else {
        return Ok(None);
    };
    compile_log_pattern(pattern, opts.case_insensitive.unwrap_or(false)).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared::limits::MAX_PATTERN_LENGTH;

    #[test]
    fn validates_command_and_stdin_limits() {
        assert!(validate_command_and_stdin("echo ok", None).is_ok());
        assert!(validate_command_and_stdin("   \t\r\n ", None).is_err());
        assert!(validate_command_and_stdin("", None).is_err());

        let exact = "a".repeat(MAX_STDIN_BYTES);
        assert!(validate_command_and_stdin("cat", Some(&exact)).is_ok());

        let over = "a".repeat(MAX_STDIN_BYTES + 1);
        assert!(validate_command_and_stdin("cat", Some(&over)).is_err());

        // Multi-byte UTF-8 counts raw UTF-8 bytes, not char count.
        let multibyte_over = "中".repeat(MAX_STDIN_BYTES / 3 + 1);
        assert!(multibyte_over.chars().count() < MAX_STDIN_BYTES);
        assert!(multibyte_over.len() > MAX_STDIN_BYTES);
        assert!(validate_command_and_stdin("cat", Some(&multibyte_over)).is_err());
    }

    #[test]
    fn resolves_effective_encodings_and_rejects_mismatched_merge() {
        let default_enc = resolve_effective_encodings(&ExecOptions::default()).unwrap();
        assert_eq!(
            default_enc,
            EffectiveEncodings {
                stdout: StreamEncoding::Auto,
                stderr: StreamEncoding::Auto,
            }
        );

        let override_out = ExecOptions {
            output_encoding: Some(StreamEncoding::Gb18030),
            stdout_encoding: Some(StreamEncoding::Utf16Le),
            ..ExecOptions::default()
        };
        assert_eq!(
            resolve_effective_encodings(&override_out).unwrap(),
            EffectiveEncodings {
                stdout: StreamEncoding::Utf16Le,
                stderr: StreamEncoding::Gb18030,
            }
        );

        let mismatched_merge = ExecOptions {
            merge_stderr: Some(true),
            ..override_out
        };
        assert!(resolve_effective_encodings(&mismatched_merge).is_err());

        let matching_merge = ExecOptions {
            output_encoding: Some(StreamEncoding::Gb18030),
            stdout_encoding: Some(StreamEncoding::Gb18030),
            merge_stderr: Some(true),
            ..ExecOptions::default()
        };
        assert_eq!(
            resolve_effective_encodings(&matching_merge).unwrap(),
            EffectiveEncodings {
                stdout: StreamEncoding::Gb18030,
                stderr: StreamEncoding::Gb18030,
            }
        );
    }

    #[test]
    fn compiles_exec_filter_with_case_flag_and_length_bound() {
        assert!(
            compile_exec_filter(&ExecOptions::default())
                .unwrap()
                .is_none()
        );

        let ci = ExecOptions {
            filter_regex: Some("error".to_string()),
            case_insensitive: Some(true),
            ..ExecOptions::default()
        };
        let re = compile_exec_filter(&ci).unwrap().unwrap();
        assert!(re.is_match("ERROR happened"));

        let cs = ExecOptions {
            filter_regex: Some("error".to_string()),
            case_insensitive: Some(false),
            ..ExecOptions::default()
        };
        let re_cs = compile_exec_filter(&cs).unwrap().unwrap();
        assert!(!re_cs.is_match("ERROR happened"));
        assert!(re_cs.is_match("error happened"));

        let empty = ExecOptions {
            filter_regex: Some(String::new()),
            ..ExecOptions::default()
        };
        assert!(compile_exec_filter(&empty).is_err());

        let too_long = ExecOptions {
            filter_regex: Some("x".repeat(MAX_PATTERN_LENGTH + 1)),
            ..ExecOptions::default()
        };
        assert!(compile_exec_filter(&too_long).is_err());

        let invalid = ExecOptions {
            filter_regex: Some("[unclosed".to_string()),
            ..ExecOptions::default()
        };
        assert!(compile_exec_filter(&invalid).is_err());
    }
}
