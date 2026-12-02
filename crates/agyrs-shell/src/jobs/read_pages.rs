//! Selected page rendering and 4 KiB default-snapshot screen fitting for `log_read` / `job_wait`.

use crate::jobs::read::{PreparedRead, ReadJobRequest};
use crate::jobs::service::{
    PayloadRenderOptions, ReadTarget, SelectedPages, SelectedStreamPage, StreamSelection,
    build_target_payload,
};
use crate::output::{
    LineSelectParams, OutputChannel, ReadHintArgs, ReadHintHandle, build_read_hint,
    select_log_lines,
};
use crate::shared::present::compact_wire_len;
use crate::shared::settings::configured_preview_bytes;
use regex::Regex;
use serde_json::{Map, Value, json};

const DEFAULT_MAX_MATCHES: usize = 100;

pub(crate) fn select_pages(
    target: &ReadTarget,
    req: &ReadJobRequest,
    filter_pattern: Option<&Regex>,
    offset_bytes: Option<u64>,
    stderr_offset_bytes: Option<u64>,
    tail_bytes: Option<usize>,
    strip_ansi: bool,
) -> Option<SelectedPages> {
    if req.options.filter_regex.is_none() && req.options.tail_lines.is_none() {
        return None;
    }
    let (stdout_ch, stderr_ch) = target.channels()?;
    let sel = req.stream.unwrap_or(StreamSelection::Both);
    let mut pages = SelectedPages::default();

    let run_one = |ch: &OutputChannel, offset: Option<u64>| -> SelectedStreamPage {
        let params = LineSelectParams {
            filter_regex: filter_pattern.cloned(),
            tail_lines: req.options.tail_lines,
            tail_bytes,
            context_lines: req.options.context_lines.unwrap_or(0),
            max_matches: req.options.max_matches.unwrap_or(DEFAULT_MAX_MATCHES),
            offset,
            strip_ansi,
        };
        let res = select_log_lines(ch, &params);
        let readable = ch.readable_bytes();
        SelectedStreamPage {
            text: res.text,
            offset: res.offset,
            next_offset: res.next_offset,
            bytes_total: ch.total_bytes(),
            readable_bytes: readable,
            log_truncated: ch.log_truncated() || res.spill_error.is_some(),
            error: res.spill_error,
            match_count: filter_pattern.map(|_| res.match_count),
            selection_truncated: res.selection_truncated,
            long_lines_skipped: res.long_lines_skipped,
            clipped_line_start: res.clipped_line_start,
        }
    };

    if sel.includes_stdout() {
        pages.stdout = Some(run_one(stdout_ch, offset_bytes));
    }
    if sel.includes_stderr() {
        pages.stderr = Some(run_one(stderr_ch, stderr_offset_bytes));
    }
    Some(pages)
}

pub(crate) struct SnapshotFitCtx<'a> {
    pub(crate) target: &'a ReadTarget,
    pub(crate) req: &'a ReadJobRequest,
    pub(crate) prepared: &'a PreparedRead,
    pub(crate) render_opts: &'a PayloadRenderOptions,
    pub(crate) observation: &'a Map<String, Value>,
    pub(crate) handle: &'a ReadHintHandle,
    pub(crate) streams: &'a [&'static str],
    pub(crate) effective_page: usize,
    pub(crate) screen_budget: usize,
}

fn render_snapshot_candidate(ctx: &SnapshotFitCtx<'_>, tail_bytes: usize) -> (Value, usize, usize) {
    let mut opts = ctx.render_opts.clone();
    opts.tail_bytes = Some(tail_bytes);
    let pages = select_pages(
        ctx.target,
        ctx.req,
        ctx.prepared.filter_pattern.as_ref(),
        None,
        None,
        Some(tail_bytes),
        opts.strip_ansi,
    );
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
    let include_stdout = ctx.streams.contains(&"stdout");
    let include_stderr = ctx.streams.contains(&"stderr");
    let hint = build_read_hint(&ReadHintArgs {
        handle: ctx.handle.clone(),
        include_stdout,
        include_stderr,
        stdout_offset: include_stdout.then_some(0),
        stderr_offset: include_stderr.then_some(0),
        stdout_clipped_line_start: include_stdout.then_some(stdout_clipped).flatten(),
        stderr_clipped_line_start: include_stderr.then_some(stderr_clipped).flatten(),
        page_bytes: Some(ctx.effective_page),
        strip_ansi: opts.strip_ansi,
        compact: ctx.req.compact,
    });
    map.insert("read_hint".to_string(), json!(hint));
    let val = Value::Object(map);
    let strict_len = compact_wire_len(&val, false);
    let omitted_len = compact_wire_len(&val, true);
    (val, strict_len, omitted_len)
}

/// Re-read and shrink a default-snapshot (`offset_bytes == None && stderr_offset_bytes == None`)
/// `log_read` / `job_wait` response in place so the rendered payload (including `read_hint`)
/// fits within `ctx.screen_budget` (4 KiB).
pub(crate) fn fit_default_snapshot_in_place(ctx: &SnapshotFitCtx<'_>, result: &mut Value) {
    const FIT_TOLERANCE: usize = 32;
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
    let (mut best, strict_lo, omitted_lo) = render_snapshot_candidate(ctx, lo);
    let use_strict = if strict_lo <= ctx.screen_budget {
        true
    } else if omitted_lo <= ctx.screen_budget {
        false
    } else {
        lo = 1;
        let (min_val, min_strict, min_omitted) = render_snapshot_candidate(ctx, lo);
        if min_strict <= ctx.screen_budget {
            best = min_val;
            true
        } else if min_omitted <= ctx.screen_budget {
            best = min_val;
            false
        } else {
            return;
        }
    };

    let try_tail = |tail_bytes: usize| -> Option<Value> {
        let (val, strict_len, omitted_len) = render_snapshot_candidate(ctx, tail_bytes);
        let measured = if use_strict { strict_len } else { omitted_len };
        (measured <= ctx.screen_budget).then_some(val)
    };

    if hi.saturating_sub(lo) > FIT_TOLERANCE {
        let probe = ctx.effective_page.clamp(lo + 1, hi);
        if let Some(val) = try_tail(probe) {
            best = val;
            lo = probe;
        } else {
            hi = probe.saturating_sub(1);
        }
    }
    while hi.saturating_sub(lo) > FIT_TOLERANCE {
        let mid = lo + (hi - lo) / 2;
        if let Some(val) = try_tail(mid) {
            best = val;
            lo = mid;
        } else {
            hi = mid.saturating_sub(1);
        }
    }
    if hi > lo
        && let Some(val) = try_tail(hi)
    {
        best = val;
    }
    *result = best;
}
