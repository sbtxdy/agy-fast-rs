//! Selected page rendering and compact default-snapshot screen fitting (1024..=9800 B,
//! plugin default 9216 B) for `log_read` / `job_wait`.

use crate::jobs::read::{PreparedRead, ReadJobRequest};
use crate::jobs::service::{
    PayloadRenderOptions, ReadTarget, SelectedPages, SelectedStreamPage, StreamSelection,
    build_target_payload,
};
use crate::output::{
    LineSelectParams, OutputChannel, ReadHintArgs, ReadHintHandle, TailSelectionSnapshot,
    build_read_hint, select_log_lines, select_log_lines_with_snapshot,
};
use crate::shared::present::{FIT_SEARCH_TOLERANCE, binary_search_budget, compact_wire_len};
use crate::shared::settings::configured_preview_bytes;
use regex::Regex;
use serde_json::{Map, Value, json};

const DEFAULT_MAX_MATCHES: usize = 100;

struct StreamFitSnapshot {
    snapshot: TailSelectionSnapshot,
    bytes_total: u64,
    readable_bytes: u64,
    log_truncated: bool,
    has_filter: bool,
}

impl StreamFitSnapshot {
    fn render(&self, tail_bytes: usize) -> SelectedStreamPage {
        let res = self.snapshot.render_for_tail_bytes(tail_bytes);
        SelectedStreamPage {
            text: res.text,
            offset: res.offset,
            next_offset: res.next_offset,
            bytes_total: self.bytes_total,
            readable_bytes: self.readable_bytes,
            log_truncated: self.log_truncated || res.spill_error.is_some(),
            error: res.spill_error,
            match_count: self.has_filter.then_some(res.match_count),
            selection_truncated: res.selection_truncated,
            long_lines_skipped: res.long_lines_skipped,
            clipped_line_start: res.clipped_line_start,
        }
    }
}

/// Captured per-stream tail lines from the initial `select_pages` scan so `fit_default_snapshot_in_place`
/// can shrink `tail_bytes` in memory without re-scanning full spilled logs on each bisection step.
pub(crate) struct SelectedPagesSnapshot {
    stdout: Option<StreamFitSnapshot>,
    stderr: Option<StreamFitSnapshot>,
}

impl SelectedPagesSnapshot {
    fn render(&self, tail_bytes: usize) -> SelectedPages {
        SelectedPages {
            stdout: self.stdout.as_ref().map(|s| s.render(tail_bytes)),
            stderr: self.stderr.as_ref().map(|s| s.render(tail_bytes)),
        }
    }
}

pub(crate) fn select_pages_with_snapshot(
    target: &ReadTarget,
    req: &ReadJobRequest,
    filter_pattern: Option<&Regex>,
    offsets: (Option<u64>, Option<u64>),
    tail_bytes: Option<usize>,
    strip_ansi: bool,
    capture_snapshot: bool,
) -> (Option<SelectedPages>, Option<SelectedPagesSnapshot>) {
    let (offset_bytes, stderr_offset_bytes) = offsets;
    if req.options.filter_regex.is_none() && req.options.tail_lines.is_none() {
        return (None, None);
    }
    let Some((stdout_ch, stderr_ch)) = target.channels() else {
        return (None, None);
    };
    let sel = req.stream.unwrap_or(StreamSelection::Both);
    let mut pages = SelectedPages::default();
    let mut snap = SelectedPagesSnapshot {
        stdout: None,
        stderr: None,
    };

    let run_one = |ch: &OutputChannel,
                   offset: Option<u64>|
     -> (SelectedStreamPage, Option<StreamFitSnapshot>) {
        let params = LineSelectParams {
            filter_regex: filter_pattern.cloned(),
            tail_lines: req.options.tail_lines,
            tail_bytes,
            context_lines: req.options.context_lines.unwrap_or(0),
            max_matches: req.options.max_matches.unwrap_or(DEFAULT_MAX_MATCHES),
            offset,
            strip_ansi,
        };
        let (res, tail_snap) = if capture_snapshot {
            select_log_lines_with_snapshot(ch, &params)
        } else {
            (select_log_lines(ch, &params), None)
        };
        let readable = ch.readable_bytes();
        let bytes_total = ch.total_bytes();
        let base_log_truncated = ch.log_truncated();
        let page = SelectedStreamPage {
            text: res.text,
            offset: res.offset,
            next_offset: res.next_offset,
            bytes_total,
            readable_bytes: readable,
            log_truncated: base_log_truncated || res.spill_error.is_some(),
            error: res.spill_error,
            match_count: filter_pattern.map(|_| res.match_count),
            selection_truncated: res.selection_truncated,
            long_lines_skipped: res.long_lines_skipped,
            clipped_line_start: res.clipped_line_start,
        };
        let fit_snap = tail_snap.map(|snapshot| StreamFitSnapshot {
            snapshot,
            bytes_total,
            readable_bytes: readable,
            log_truncated: base_log_truncated,
            has_filter: filter_pattern.is_some(),
        });
        (page, fit_snap)
    };

    if sel.includes_stdout() {
        let (page, s) = run_one(stdout_ch, offset_bytes);
        pages.stdout = Some(page);
        snap.stdout = s;
    }
    if sel.includes_stderr() {
        let (page, s) = run_one(stderr_ch, stderr_offset_bytes);
        pages.stderr = Some(page);
        snap.stderr = s;
    }
    let out_snap = (snap.stdout.is_some() || snap.stderr.is_some()).then_some(snap);
    (Some(pages), out_snap)
}

pub(crate) struct SnapshotFitCtx<'a> {
    pub(crate) target: &'a ReadTarget,
    pub(crate) req: &'a ReadJobRequest,
    pub(crate) prepared: &'a PreparedRead,
    pub(crate) render_opts: &'a PayloadRenderOptions,
    pub(crate) observation: &'a Map<String, Value>,
    pub(crate) pages_snapshot: Option<&'a SelectedPagesSnapshot>,
    pub(crate) handle: &'a ReadHintHandle,
    pub(crate) streams: &'a [&'static str],
    pub(crate) effective_page: usize,
    pub(crate) screen_budget: usize,
}

fn render_snapshot_value(ctx: &SnapshotFitCtx<'_>, tail_bytes: usize) -> Value {
    let mut opts = ctx.render_opts.clone();
    opts.tail_bytes = Some(tail_bytes);
    let pages = match ctx.pages_snapshot {
        Some(snap) => Some(snap.render(tail_bytes)),
        None => {
            select_pages_with_snapshot(
                ctx.target,
                ctx.req,
                ctx.prepared.filter_pattern.as_ref(),
                (None, None),
                Some(tail_bytes),
                opts.strip_ansi,
                false,
            )
            .0
        }
    };
    let stdout_clipped = pages
        .as_ref()
        .and_then(|p| p.stdout.as_ref())
        .and_then(|s| s.clipped_line_start);
    let stderr_clipped = pages
        .as_ref()
        .and_then(|p| p.stderr.as_ref())
        .and_then(|s| s.clipped_line_start);
    let mut map = build_target_payload(ctx.target, &opts, pages.as_ref());
    for (k, v) in ctx.observation {
        map.insert(k.clone(), v.clone());
    }
    let hint = build_read_hint(
        &ReadHintArgs::for_streams(
            ctx.handle.clone(),
            (
                ctx.streams.contains(&"stdout"),
                ctx.streams.contains(&"stderr"),
            ),
            (Some(0), Some(0)),
            (stdout_clipped, stderr_clipped),
            Some(ctx.effective_page),
            opts.strip_ansi,
            ctx.req.compact,
        )
        .with_filter(
            ctx.req.options.filter_regex.as_deref(),
            ctx.req.options.case_insensitive,
            ctx.req.options.context_lines,
            ctx.req.options.max_matches,
        ),
    );
    map.insert("read_hint".to_string(), json!(hint));
    Value::Object(map)
}

/// Re-read and shrink a default-snapshot (`offset_bytes == None && stderr_offset_bytes == None`)
/// `log_read` / `job_wait` response in place so the rendered payload (including `read_hint`)
/// fits within `ctx.screen_budget` (1024..=9800 B, plugin default 9216 B).
pub(crate) fn fit_default_snapshot_in_place(ctx: &SnapshotFitCtx<'_>, result: &mut Value) {
    let max_readable = ctx
        .streams
        .iter()
        .filter_map(|s| {
            result
                .get(format!("{s}_readable_bytes"))
                .and_then(Value::as_u64)
        })
        .max()
        .unwrap_or(0) as usize;
    let initial_tail = ctx
        .render_opts
        .tail_bytes
        .unwrap_or_else(configured_preview_bytes);
    let mut hi = max_readable
        .min(initial_tail)
        .min(ctx.screen_budget.saturating_mul(2))
        .saturating_sub(1);
    if hi == 0 {
        return;
    }

    let mut lo = 64.min(hi);
    let mut best = render_snapshot_value(ctx, lo);
    let use_strict = if compact_wire_len(&best, false) <= ctx.screen_budget {
        true
    } else if compact_wire_len(&best, true) <= ctx.screen_budget {
        false
    } else {
        lo = 1;
        let min_val = render_snapshot_value(ctx, lo);
        if compact_wire_len(&min_val, false) <= ctx.screen_budget {
            best = min_val;
            true
        } else if compact_wire_len(&min_val, true) <= ctx.screen_budget {
            best = min_val;
            false
        } else {
            return;
        }
    };

    let omit_redundant = !use_strict;
    let try_tail = |tail_bytes: usize| -> Option<Value> {
        let val = render_snapshot_value(ctx, tail_bytes);
        (compact_wire_len(&val, omit_redundant) <= ctx.screen_budget).then_some(val)
    };

    let probe = (hi.saturating_sub(lo) > FIT_SEARCH_TOLERANCE)
        .then(|| ctx.effective_page.clamp(lo + 1, hi));
    *result = binary_search_budget(&mut lo, &mut hi, best, probe, try_tail);
}
