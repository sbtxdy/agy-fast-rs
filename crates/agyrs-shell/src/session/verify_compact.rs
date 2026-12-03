//! Dependency-inverted build/test output compactor hook for `exec` (`options.verify_compact`).
//!
//! `agyrs-shell` intentionally stays free of code-engine crate dependencies; the unified
//! `agyrs-app` host injects an [`agyrs_verify`]-backed [`BuildOutputCompactor`] via
//! [`crate::session::ExecutionServiceConfig::output_compactor`].

use crate::exec::{ExitSnapshot, ProcessHandle};
use crate::output::{OutputChannel, decode_bytes};
use crate::session::foreground_result::CompletedResultContext;
use crate::session::outcomes::ExecOutcome;
use crate::shared::present::compact_wire_len;
use crate::shared::preview::{clip_json_utf8_bytes, json_content_len};
use std::path::Path;

const MAX_COMPACT_TAIL_BYTES: usize = 64 * 1024;
const DEFAULT_VERIFY_SUMMARY_BYTES: usize = 3_600;
const MIN_VERIFY_SUMMARY_BYTES: usize = 320;

/// Raw captured command output passed to an injected [`BuildOutputCompactor`].
pub struct CompactCommandInput<'a> {
    pub stdout: &'a str,
    pub stderr: &'a str,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub cwd: &'a Path,
    pub max_bytes: usize,
}

/// Optional host-injected compactor used when `options.verify_compact` is enabled on `exec`.
pub trait BuildOutputCompactor: Send + Sync {
    fn compact(&self, input: &CompactCommandInput<'_>) -> Option<String>;
}

fn capture_channel_for_compact(ch: &OutputChannel) -> String {
    if ch.total_bytes() == 0 {
        return String::new();
    }
    let mut head = ch.memory_head();
    let enc = ch.encoding();
    if ch.total_bytes() <= head.len() as u64 {
        return decode_bytes(&head, enc, true);
    }
    let (start, tail) = ch.tail_raw_with_offset(MAX_COMPACT_TAIL_BYTES);
    if start <= head.len() as u64 {
        let overlap = head.len() - start as usize;
        head.extend_from_slice(&tail[overlap..]);
        return decode_bytes(&head, enc, true);
    }
    let skipped = start - head.len() as u64;
    let head_txt = decode_bytes(&head, enc, true);
    let tail_txt = decode_bytes(&tail, enc, false);
    format!("{head_txt}\n...[truncated {skipped} bytes]...\n{tail_txt}")
}

/// Apply host-injected build/test output compaction onto `outcome`.
///
/// Returns `true` when compaction produced `outcome.verify_summary` (raw `stdout`/`stderr`
/// previews are cleared while the full streams remain retained behind `log_id`).
pub(crate) fn apply_verify_compact(
    handle: &ProcessHandle,
    snapshot: &ExitSnapshot,
    ctx: &CompletedResultContext<'_>,
    outcome: &mut ExecOutcome,
) -> bool {
    let Some(compactor) = ctx.compactor else {
        outcome.warnings.push(
            "options.verify_compact requires the unified agyrs binary; returning standard preview."
                .to_string(),
        );
        return false;
    };

    let stdout_raw = capture_channel_for_compact(handle.stdout());
    let stderr_raw = if handle.merge_stderr() {
        String::new()
    } else {
        capture_channel_for_compact(handle.stderr())
    };
    let screen_budget = ctx.compact_screen_budget();
    let initial_cap = match screen_budget {
        Some(budget) => {
            let upper = budget.saturating_sub(384).max(MIN_VERIFY_SUMMARY_BYTES);
            ((budget * 70) / 100).clamp(MIN_VERIFY_SUMMARY_BYTES, upper)
        }
        None => DEFAULT_VERIFY_SUMMARY_BYTES,
    };

    let call = |max_bytes: usize| {
        compactor.compact(&CompactCommandInput {
            stdout: &stdout_raw,
            stderr: &stderr_raw,
            exit_code: Some(snapshot.exit_code),
            timed_out: snapshot.timed_out,
            cwd: &ctx.admitted.cwd,
            max_bytes,
        })
    };

    let Some(mut summary) = call(initial_cap) else {
        return false;
    };

    if let Some(budget) = screen_budget {
        // Reserve ~384 bytes for `log_id`, `read_hint`, and envelope JSON overhead.
        let target_envelope = budget.saturating_sub(384).max(MIN_VERIFY_SUMMARY_BYTES);
        let mut probe_cap = initial_cap;
        for _ in 0..3 {
            let mut probe = outcome.clone();
            probe.stdout.clear();
            probe.stderr.clear();
            probe.stdout_tail = None;
            probe.stderr_tail = None;
            probe.verify_summary = Some(summary.clone());
            let wire_len = compact_wire_len(&probe.into_value(), false);
            if wire_len <= target_envelope || probe_cap <= MIN_VERIFY_SUMMARY_BYTES {
                break;
            }
            let ratio = target_envelope as f64 / wire_len.max(1) as f64;
            probe_cap = ((probe_cap as f64) * ratio * 0.90)
                .floor()
                .max(MIN_VERIFY_SUMMARY_BYTES as f64) as usize;
            if let Some(smaller) = call(probe_cap) {
                summary = smaller;
            } else {
                break;
            }
        }
    }

    outcome.stdout.clear();
    outcome.stderr.clear();
    outcome.stdout_tail = None;
    outcome.stderr_tail = None;
    outcome.verify_summary = Some(summary);
    true
}

/// Secondary safety trim for `outcome.verify_summary` after `log_id`/`read_hint`/`hint`
/// fields have been attached, ensuring single-command compact envelopes stay <= `budget`.
pub(super) fn shrink_verify_summary_to_budget(outcome: &mut ExecOutcome, budget: usize) {
    for _ in 0..4 {
        let cur = compact_wire_len(&outcome.clone().into_value(), false);
        if cur <= budget {
            return;
        }
        let overshoot = cur - budget;
        let Some(ref summary) = outcome.verify_summary else {
            return;
        };
        let cur_json_len = json_content_len(summary);
        let new_cap = cur_json_len.saturating_sub(overshoot + 16);
        if new_cap <= 32 {
            outcome.verify_summary = None;
            outcome.truncated = true;
            return;
        }
        let (clipped, did_clip) = clip_json_utf8_bytes(summary, new_cap);
        if !did_clip {
            return;
        }
        outcome.verify_summary = Some(clipped);
        outcome.truncated = true;
    }
}
