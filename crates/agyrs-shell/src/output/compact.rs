//! Host-injected build/test output compaction contract and shared budget fitting
//! helpers (`options.verify_compact`) for `exec`, `exec_batch`, `job_wait`, and `log_read`.

use super::channel::OutputChannel;
use super::encoding::decode_bytes;
use super::log_lines_fast::{DecodedLine, LineSelectResult, next_char_index};
use super::sanitize::{detect_binary_decoded_text, format_binary_placeholder};
use crate::shared::limits::OUTPUT_CAP_BYTES;
use crate::shared::preview::{clip_json_utf8_bytes, json_content_len};
use std::collections::VecDeque;
use std::path::Path;

const MAX_COMPACT_TAIL_BYTES: usize = 64 * 1024;
pub const DEFAULT_VERIFY_SUMMARY_BYTES: usize = 3_600;
pub const MIN_VERIFY_SUMMARY_BYTES: usize = 320;

/// Raw captured command output passed to an injected [`BuildOutputCompactor`].
pub struct CompactCommandInput<'a> {
    pub stdout: &'a str,
    pub stderr: &'a str,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub cwd: &'a Path,
    pub max_bytes: usize,
}

/// Optional host-injected compactor used when `options.verify_compact` is enabled.
pub trait BuildOutputCompactor: Send + Sync {
    fn compact(&self, input: &CompactCommandInput<'_>) -> Option<String>;
}

/// Stream channels and execution metadata supplied to [`compact_channels_to_budget`].
pub struct CompactChannelsArgs<'a> {
    pub stdout: &'a OutputChannel,
    pub stderr: &'a OutputChannel,
    pub merge_stderr: bool,
    pub include_stdout: bool,
    pub include_stderr: bool,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub cwd: &'a Path,
    pub compactor: &'a dyn BuildOutputCompactor,
    pub screen_budget: Option<usize>,
}

/// Capture bounded head+tail UTF-8 output from an [`OutputChannel`] for [`BuildOutputCompactor`].
pub fn capture_channel_for_compact(ch: &OutputChannel) -> String {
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

/// Invoke `args.compactor` on captured streams and shrink `max_bytes` up to 3 times if
/// `measure_wire_len(&candidate)` exceeds the target compact envelope.
pub fn compact_channels_to_budget(
    args: &CompactChannelsArgs<'_>,
    mut measure_wire_len: impl FnMut(&str) -> usize,
) -> Option<String> {
    let stdout_raw = if args.include_stdout {
        capture_channel_for_compact(args.stdout)
    } else {
        String::new()
    };
    let stderr_raw = if args.merge_stderr || !args.include_stderr {
        String::new()
    } else {
        capture_channel_for_compact(args.stderr)
    };
    let initial_cap = match args.screen_budget {
        Some(budget) => {
            let upper = budget.saturating_sub(384).max(MIN_VERIFY_SUMMARY_BYTES);
            ((budget * 70) / 100).clamp(MIN_VERIFY_SUMMARY_BYTES, upper)
        }
        None => DEFAULT_VERIFY_SUMMARY_BYTES,
    };

    let call = |max_bytes: usize| {
        args.compactor.compact(&CompactCommandInput {
            stdout: &stdout_raw,
            stderr: &stderr_raw,
            exit_code: args.exit_code,
            timed_out: args.timed_out,
            cwd: args.cwd,
            max_bytes,
        })
    };

    let mut summary = call(initial_cap)?;
    if let Some(budget) = args.screen_budget {
        // Reserve ~384 bytes for `log_id`/`job_id`, `read_hint`, and envelope JSON overhead.
        let target_envelope = budget.saturating_sub(384).max(MIN_VERIFY_SUMMARY_BYTES);
        let mut probe_cap = initial_cap;
        for _ in 0..3 {
            let wire_len = measure_wire_len(&summary);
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
    Some(summary)
}

/// Secondary safety trim for `verify_summary` after `log_id`/`read_hint`/`hint` fields have
/// been attached, returning `Some(next_opt)` if `summary` was clipped or cleared to fit `budget`.
pub fn shrink_verify_summary_with(
    summary: &str,
    budget: usize,
    mut measure_wire_len: impl FnMut(Option<&str>) -> usize,
) -> Option<Option<String>> {
    let mut current: Option<String> = None;
    let mut changed = false;
    for _ in 0..4 {
        let active = current.as_deref().unwrap_or(summary);
        let cur = measure_wire_len(Some(active));
        if cur <= budget {
            break;
        }
        let overshoot = cur - budget;
        let new_cap = json_content_len(active).saturating_sub(overshoot + 16);
        if new_cap <= 32 {
            return Some(None);
        }
        let (clipped, did_clip) = clip_json_utf8_bytes(active, new_cap);
        if !did_clip {
            break;
        }
        current = Some(clipped);
        changed = true;
    }
    changed.then_some(current)
}

pub(super) struct SnapshotMeta {
    pub(super) base: LineSelectResult,
    pub(super) binary_override: bool,
    pub(super) from_end: bool,
    pub(super) has_filter: bool,
    pub(super) strip_ansi: bool,
    pub(super) total_bytes: u64,
}

/// Retained lines for in-memory `tail_bytes` re-rendering without rescanning the log.
pub struct TailSelectionSnapshot {
    kept_lines: Vec<DecodedLine>,
    kept_matches: Vec<bool>,
    base: LineSelectResult,
    binary_override: bool,
    from_end: bool,
    has_filter: bool,
    strip_ansi: bool,
    total_bytes: u64,
}

impl TailSelectionSnapshot {
    pub(super) fn new(
        kept_lines: Vec<DecodedLine>,
        kept_matches: Vec<bool>,
        meta: SnapshotMeta,
    ) -> Self {
        Self {
            kept_lines,
            kept_matches,
            base: meta.base,
            binary_override: meta.binary_override,
            from_end: meta.from_end,
            has_filter: meta.has_filter,
            strip_ansi: meta.strip_ansi,
            total_bytes: meta.total_bytes,
        }
    }

    /// Re-render retained lines under a smaller `tail_bytes` budget purely in memory.
    pub fn render_for_tail_bytes(&self, tail_bytes: usize) -> LineSelectResult {
        if self.binary_override {
            return self.base.clone();
        }
        let limit = tail_bytes.clamp(1, OUTPUT_CAP_BYTES);
        let (mut text, mut selection_truncated, clipped_line_start, next_offset, match_count) =
            if self.from_end {
                let mut kept = VecDeque::with_capacity(self.kept_lines.len());
                let (mut bytes, mut clipped) = (0usize, self.base.selection_truncated);
                for line in &self.kept_lines {
                    let (vf, sz, hc) = line.clip_tail_to_limit(limit);
                    clipped |= hc;
                    while !kept.is_empty() && bytes + sz > limit {
                        bytes = bytes.saturating_sub(kept.pop_front().map_or(0, |(_, _, s, _)| s));
                        clipped = true;
                    }
                    kept.push_back((&line.visible.text[vf..], line.start, sz, hc));
                    bytes += sz;
                }
                let start = kept.front().and_then(|&(_, s, _, hc)| hc.then_some(s));
                let txt: String = kept.into_iter().map(|(s, ..)| s).collect();
                (
                    txt,
                    clipped,
                    start,
                    self.base.next_offset,
                    self.base.match_count,
                )
            } else {
                let (mut txt, mut bytes, mut matches, mut clipped) =
                    (String::new(), 0usize, 0usize, self.base.selection_truncated);
                let mut next = self.base.next_offset;
                for (idx, line) in self.kept_lines.iter().enumerate() {
                    let Some(rem) = limit.checked_sub(bytes).map(|v| v as u64) else {
                        next = self.base.offset.max(line.begin);
                        clipped = true;
                        break;
                    };
                    let span = line.end.saturating_sub(line.begin);
                    let to = if span > rem {
                        if bytes > 0 {
                            next = self.base.offset.max(line.begin);
                            clipped = true;
                            break;
                        }
                        next_char_index(&line.raw_line, line.from)
                            .max(line.index_at_byte(line.begin + rem))
                    } else {
                        line.raw_line.len()
                    };
                    let v = &line.visible;
                    txt.push_str(&v.text[v.visible_at_source(line.from)..v.visible_at_source(to)]);
                    bytes += line.byte_at(to).saturating_sub(line.begin) as usize;
                    matches += usize::from(self.kept_matches.get(idx).copied().unwrap_or(false));
                    if to < line.raw_line.len() {
                        next = self.base.offset.max(line.byte_at(to));
                        clipped = true;
                        break;
                    }
                }
                let mc = if self.has_filter { matches } else { 0 };
                (txt, clipped, None, next, mc)
            };
        if self.strip_ansi
            && let Some(report) = detect_binary_decoded_text(&text)
        {
            text = format_binary_placeholder(self.total_bytes, report);
            selection_truncated = true;
        }
        LineSelectResult {
            text,
            next_offset,
            match_count,
            selection_truncated,
            clipped_line_start,
            ..self.base.clone()
        }
    }
}
