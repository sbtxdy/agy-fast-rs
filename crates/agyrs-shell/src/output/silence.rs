//! Silence and interactive-prompt diagnosis for still-running pipe-backed commands.
//! This module only inspects captured output and reports a hint; it never stops a command.

use crate::output::channel::OutputChannel;
use crate::output::window_read::read_retained_tail_text;
use crate::shared::limits::PROMPT_SILENCE_MS;
use regex::Regex;
use serde::Serialize;
use std::sync::LazyLock;
use std::time::Instant;

const PROMPT_TAIL_BYTES: usize = 4096;

struct PromptRule {
    kind: &'static str,
    label: &'static str,
    pattern: Regex,
}

static PROMPT_RULES: LazyLock<Vec<PromptRule>> = LazyLock::new(|| {
    vec![
        PromptRule {
            kind: "confirm",
            label: "a yes/no question",
            pattern: Regex::new(
                r"(?:\[(?:y/n|Y/n|y/N|Y/N|yes/no|YES/NO)\]|\((?:y/n|Y/n|y/N)\))[\s:?]*$|\[Y,N\]\?$",
            )
            .expect("confirm prompt regex must compile"),
        },
        PromptRule {
            kind: "press_key",
            label: "a keypress prompt",
            pattern: Regex::new(
                r"(?i)^\s*[^\r\n]{0,40}(?:press (?:any )?key to continue|按任意键继续)[\s.。…!?！？]*$",
            )
            .expect("press_key prompt regex must compile"),
        },
        PromptRule {
            kind: "password",
            label: "a password prompt",
            pattern: Regex::new(
                r"(?i)^\s*[^\r\n:]{0,80}(?:password|passphrase|passwd)\s*(?:for [^\r\n]{1,80})?\s*:\s*$",
            )
            .expect("password prompt regex must compile"),
        },
        PromptRule {
            kind: "username",
            label: "a user name prompt",
            pattern: Regex::new(
                r"(?i)^\s*[^\r\n:]{0,80}(?:username|user name|login)\s*(?:for [^\r\n]{1,80})?\s*:\s*$",
            )
            .expect("username prompt regex must compile"),
        },
        PromptRule {
            kind: "input",
            label: "an input prompt",
            pattern: Regex::new(
                r"(?i)^\s*[^\r\n]{0,120}?(?:enter|input|type|provide|specify)[^\r\n]{0,120}:\s*$",
            )
            .expect("input prompt regex must compile"),
        },
    ]
});

/// Diagnostic emitted when a running process has gone quiet on an interactive prompt line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SilenceDiagnosis {
    pub kind: &'static str,
    pub last_output_age_ms: u64,
    pub hint: String,
}

fn prompt_rule(text: &str) -> Option<&'static PromptRule> {
    if text.is_empty() {
        return None;
    }
    let tail = text.trim_end();
    let line = match tail.rfind(['\n', '\r']) {
        Some(idx) => &tail[idx + 1..],
        None => tail,
    };
    PROMPT_RULES.iter().find(|rule| rule.pattern.is_match(line))
}

/// Probe silence duration and interactive prompt state across live stdout/stderr channels.
pub fn probe_silence(
    stdout: &OutputChannel,
    stderr: Option<&OutputChannel>,
    merged: bool,
) -> (Option<u64>, Option<SilenceDiagnosis>) {
    probe_silence_at(stdout, stderr, merged, Instant::now(), PROMPT_SILENCE_MS)
}

fn probe_silence_at(
    stdout: &OutputChannel,
    stderr: Option<&OutputChannel>,
    merged: bool,
    now: Instant,
    threshold_ms: u64,
) -> (Option<u64>, Option<SilenceDiagnosis>) {
    let pair = [Some(stdout), stderr.filter(|_| !merged)];
    let channels = || pair.into_iter().flatten();
    let age_ms = channels()
        .filter_map(OutputChannel::last_output_at)
        .max()
        .map(|latest| now.saturating_duration_since(latest).as_millis() as u64);

    let diag = (|| {
        // Silence means nothing once every selected output channel has ended.
        if channels().all(OutputChannel::is_finished) {
            return None;
        }
        let age = age_ms.filter(|&ms| ms >= threshold_ms)?;
        // Pick the channel that received the newest non-empty chunk by global arrival sequence.
        let latest = channels()
            .filter(|c| c.last_output_at().is_some())
            .max_by_key(|c| c.last_sequence())?;
        let tail_visible = read_retained_tail_text(latest, PROMPT_TAIL_BYTES, true)?;
        let rule = prompt_rule(&tail_visible)?;
        Some(SilenceDiagnosis {
            kind: rule.kind,
            last_output_age_ms: age,
            hint: format!(
                "The last output line resembles {}. The process is still running. Check subsequent output with log_read.",
                rule.label
            ),
        })
    })();

    (age_ms, diag)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::output::encoding::StreamEncoding;
    use std::time::Duration;

    fn prompt_kind(text: &str) -> Option<&'static str> {
        prompt_rule(text).map(|r| r.kind)
    }

    #[test]
    fn matches_all_expected_interactive_prompt_patterns() {
        assert_eq!(prompt_kind("Proceed? [y/N] "), Some("confirm"));
        assert_eq!(prompt_kind("Continue [Y,N]?"), Some("confirm"));
        assert_eq!(
            prompt_kind("Press any key to continue . . . "),
            Some("press_key")
        );
        assert_eq!(prompt_kind("请按任意键继续..."), Some("press_key"));
        assert_eq!(prompt_kind("[sudo] password for alice: "), Some("password"));
        assert_eq!(
            prompt_kind("Username for 'https://github.com': "),
            Some("username")
        );
        assert_eq!(prompt_kind("Enter destination folder: "), Some("input"));

        // Non-terminal prompt text in earlier lines must not trigger
        assert_eq!(prompt_kind("Proceed? [y/N]\nContinuing build...\n"), None);
        assert_eq!(prompt_kind("normal log output"), None);
    }

    #[test]
    fn selects_latest_channel_by_sequence_and_enforces_silence_threshold() {
        let stdout = OutputChannel::new(StreamEncoding::Auto, true);
        let stderr = OutputChannel::new(StreamEncoding::Auto, true);

        stdout.push(b"normal stdout line\n");
        stderr.push(b"\x1b[33mOverwrite file? [Y,N]?\x1b[0m");

        // Below 4s threshold -> reports silence age without diagnosis
        let too_early = Instant::now() + Duration::from_millis(PROMPT_SILENCE_MS - 100);
        let (age_early, diag_early) =
            probe_silence_at(&stdout, Some(&stderr), false, too_early, PROMPT_SILENCE_MS);
        assert!(age_early.is_some());
        assert!(diag_early.is_none());

        // At/above 4s threshold -> detects confirm from stderr (newer sequence)
        let after_threshold = Instant::now() + Duration::from_millis(PROMPT_SILENCE_MS + 50);
        let (_, diag) = probe_silence_at(
            &stdout,
            Some(&stderr),
            false,
            after_threshold,
            PROMPT_SILENCE_MS,
        );
        let diag = diag.expect("should detect confirm prompt on stderr");
        assert_eq!(diag.kind, "confirm");
        assert!(diag.last_output_age_ms >= PROMPT_SILENCE_MS);
        assert!(diag.hint.contains("log_read"));

        // Merged mode only inspects stdout
        assert!(
            probe_silence_at(
                &stdout,
                Some(&stderr),
                true,
                after_threshold,
                PROMPT_SILENCE_MS
            )
            .1
            .is_none()
        );

        // Newer stdout output supersedes stderr prompt
        stdout.push(b"actually still working...\n");
        let later = Instant::now() + Duration::from_millis(PROMPT_SILENCE_MS + 50);
        assert!(
            probe_silence_at(&stdout, Some(&stderr), false, later, PROMPT_SILENCE_MS)
                .1
                .is_none()
        );

        // Finished channels never report silence diagnosis
        stderr.push(b"Password: ");
        stdout.finish();
        stderr.finish();
        let finished_now = Instant::now() + Duration::from_millis(PROMPT_SILENCE_MS + 500);
        assert!(
            probe_silence_at(
                &stdout,
                Some(&stderr),
                false,
                finished_now,
                PROMPT_SILENCE_MS
            )
            .1
            .is_none()
        );
    }
}
