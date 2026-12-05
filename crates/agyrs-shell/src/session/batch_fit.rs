//! Compact-screen fitting (1024..=9800 B, plugin default 9216 B) for `exec_batch`: deferred log
//! retention, single-item head/tail refit, passing-item compaction, and failure-priority tail shrinking.

use crate::exec::ProcessHandle;
use crate::jobs::JobRegistry;
use crate::session::foreground_result::{
    BatchRefitContext, DeferredScreenLog, MIN_FIT_BUDGET, active_streams, build_hint_for_log,
    captured_streams, render_head_tail_streams, stream_channel,
};
use crate::session::outcomes::{BatchOutcome, BatchSuccessLogRow, ExecOutcome};
use crate::shared::present::{
    binary_search_budget, compact_wire_len, estimate_fit_probe, exceeds_screen_budget,
};
use crate::shared::preview::{clip_json_utf8_bytes, clip_json_utf8_bytes_tail, json_content_len};
use serde_json::{Map, Value, json};

const MIN_SINGLE_REFIT_ITEM_BUDGET: usize = 1_024;
const INLINE_STREAM_KEYS: [&str; 5] = [
    "stdout",
    "stdout_tail",
    "stderr",
    "stderr_tail",
    "verify_summary",
];

/// Fit a completed `exec_batch` outcome within `budget` (compact screen 1024..=9800 B,
/// plugin default 9216 B) while retaining `log_id` handles, preserving
/// `failure_summary`/`success_log_summary`, and keeping failing `stderr` tails readable.
pub(super) fn fit_batch_to_compact_screen(
    outcome: &mut BatchOutcome,
    deferred_entries: &[(usize, DeferredScreenLog)],
    registry: &JobRegistry,
    omit_passing_output: bool,
    budget: usize,
) -> Value {
    let initial =
        serde_json::to_value(&*outcome).expect("BatchOutcome serialization is infallible");
    if !exceeds_screen_budget(&initial, budget, false) {
        return initial;
    }

    // Step 1: Retain log handles for all deferred items and link failure/success summaries.
    retain_deferred_batch_logs(outcome, deferred_entries, registry, omit_passing_output);
    let val = serialize_outcome(outcome);
    let wire_len = compact_wire_len(&val, false);
    if wire_len <= budget {
        return val;
    }

    // Step 1.5: If exactly one item already underwent head+tail screen fitting and refitting it
    // alone fits the full batch cleanly (e.g. one overflowed item + one short sibling), shrink
    // that item's head+tail preview in place to preserve per-item read_hint offsets & stderr.
    if let Some(fitted) =
        try_single_item_refit(outcome, deferred_entries, registry, budget, wire_len)
    {
        return fitted;
    }

    // Step 2: Compact passing items that already have a retained `log_id` (strip inline
    // stdout/stderr and redundant per-item `read_hint`, mark `output_omitted: true`).
    compact_passing_items_with_log(outcome);
    let val = serialize_outcome(outcome);
    if compact_wire_len(&val, false) <= budget {
        return val;
    }

    // Step 3: Shrink remaining failing/handoff inline streams while preserving `failure_summary`,
    // `log_id`, and each failure's `stderr` tail.
    shrink_remaining_items_to_budget(outcome, budget);
    serialize_outcome(outcome)
}

fn serialize_outcome(outcome: &BatchOutcome) -> Value {
    serde_json::to_value(outcome).expect("BatchOutcome serialization is infallible")
}

fn retain_deferred_batch_logs(
    outcome: &mut BatchOutcome,
    deferred_entries: &[(usize, DeferredScreenLog)],
    registry: &JobRegistry,
    omit_passing_output: bool,
) {
    for (idx, retainer) in deferred_entries {
        let item = &mut outcome.results[*idx];
        let keep_omitted_passing_compact = omit_passing_output
            && item.get("log_id").and_then(Value::as_str).is_some()
            && item.get("read_hint").is_none()
            && item.get("stdout").is_none()
            && item.get("stderr").is_none()
            && item.get("verify_summary").is_none();
        if !keep_omitted_passing_compact {
            retainer.retain_into(registry, item);
        }
        if let Some(log_id) = item
            .get("log_id")
            .and_then(Value::as_str)
            .map(str::to_string)
        {
            if let Some(fail_row) = outcome
                .failure_summary
                .iter_mut()
                .find(|row| row.index == Some(*idx as u64))
            {
                fail_row.log_id = Some(log_id);
            } else if !outcome
                .success_log_summary
                .iter()
                .any(|row| row.index == *idx)
            {
                outcome.success_log_summary.push(BatchSuccessLogRow {
                    index: *idx,
                    log_id,
                });
            }
        }
    }
}

fn try_single_item_refit(
    outcome: &mut BatchOutcome,
    deferred_entries: &[(usize, DeferredScreenLog)],
    registry: &JobRegistry,
    budget: usize,
    initial_wire_len: usize,
) -> Option<Value> {
    let refittable: Vec<(usize, BatchRefitContext<'_>)> = deferred_entries
        .iter()
        .filter_map(|(idx, retainer)| retainer.refit_context().map(|ctx| (*idx, ctx)))
        .collect();
    if refittable.len() != 1 {
        return None;
    }
    let (idx, refit_ctx) = &refittable[0];
    let original = outcome.results[*idx].clone();
    let cur_item_len = compact_wire_len(&original, false);
    let mut excess = initial_wire_len.saturating_sub(budget);
    let mut target_budget = cur_item_len.saturating_sub(excess + 32);

    for _ in 0..2 {
        if target_budget < MIN_SINGLE_REFIT_ITEM_BUDGET {
            break;
        }
        let mut trial = original.clone();
        if !refit_item_to_budget(refit_ctx, registry, &mut trial, target_budget) {
            break;
        }
        outcome.results[*idx] = trial;
        let val = serialize_outcome(outcome);
        let new_len = compact_wire_len(&val, false);
        if new_len <= budget {
            return Some(val);
        }
        excess = new_len.saturating_sub(budget);
        target_budget = target_budget.saturating_sub(excess + 16);
    }
    outcome.results[*idx] = original;
    None
}

fn refit_item_to_budget(
    ctx: &BatchRefitContext<'_>,
    registry: &JobRegistry,
    target: &mut Value,
    item_budget: usize,
) -> bool {
    let Some(existing_id) = target.get("log_id").and_then(Value::as_str) else {
        return false;
    };
    let Some(log_rec) = registry.get_log(existing_id) else {
        return false;
    };
    let streams = active_streams(ctx.handle.merge_stderr());
    let max_stream_bytes = streams
        .iter()
        .map(|&s| stream_channel(ctx.handle, s).total_bytes())
        .max()
        .unwrap_or(0) as usize;
    let mut hi = max_stream_bytes.min(ctx.preview_budget).saturating_sub(1);
    if hi < MIN_FIT_BUDGET {
        return false;
    }

    let try_cand = |fit_budget: usize| -> Option<(Value, usize)> {
        let mut cand = target.clone();
        let obj = cand.as_object_mut()?;
        let (head_offsets, gap_unread) = render_head_tail_into_map(
            ctx.handle,
            streams,
            fit_budget,
            ctx.failed,
            ctx.strip_ansi,
            obj,
        );
        let fallback_streams;
        let hint_streams: &[&str] = if !gap_unread.is_empty() {
            gap_unread.as_slice()
        } else {
            fallback_streams = captured_streams(ctx.handle);
            fallback_streams.as_slice()
        };
        if ctx.reachable_log_read && !hint_streams.is_empty() {
            let hint = build_hint_for_log(
                &log_rec,
                hint_streams,
                head_offsets,
                (None, None),
                ctx.fit_screen_budget,
                ctx.strip_ansi,
            );
            obj.insert("read_hint".to_string(), json!(hint));
        }
        let wire_len = compact_wire_len(&cand, false);
        (wire_len <= item_budget).then_some((cand, wire_len))
    };

    let mut lo = MIN_FIT_BUDGET;
    let Some(best_lo) = try_cand(lo) else {
        return false;
    };
    let est = estimate_fit_probe(
        lo,
        hi,
        item_budget,
        best_lo.1,
        captured_streams(ctx.handle).len(),
    );
    let best = binary_search_budget(&mut lo, &mut hi, best_lo, est, try_cand);
    *target = best.0;
    true
}

fn render_head_tail_into_map(
    handle: &ProcessHandle,
    streams: &[&'static str],
    budget: usize,
    failed: bool,
    strip_ansi_out: bool,
    obj: &mut Map<String, Value>,
) -> ((Option<u64>, Option<u64>), Vec<&'static str>) {
    let mut temp = ExecOutcome::default();
    let rendered = render_head_tail_streams(
        handle,
        streams,
        budget,
        failed,
        strip_ansi_out,
        &mut temp,
        None,
    );
    obj.insert("stdout".to_string(), json!(temp.stdout));
    obj.insert("stderr".to_string(), json!(temp.stderr));
    for (key, val) in [
        ("stdout_tail", temp.stdout_tail),
        ("stderr_tail", temp.stderr_tail),
    ] {
        if let Some(text) = val {
            obj.insert(key.to_string(), json!(text));
        } else {
            obj.remove(key);
        }
    }
    if let Some(ov) = rendered.overlap.into_option() {
        obj.insert("previewOverlap".to_string(), json!(ov));
    } else {
        obj.remove("previewOverlap");
    }
    if rendered.truncated {
        obj.insert("truncated".to_string(), json!(true));
    }
    (rendered.head_next_offsets, rendered.gap_unread_streams)
}

fn is_passing_item_with_log(item: &Value) -> bool {
    item.get("exit_code").and_then(Value::as_i64) == Some(0)
        && item.get("timed_out").and_then(Value::as_bool) != Some(true)
        && item.get("kill_failed").and_then(Value::as_bool) != Some(true)
        && item.get("still_running").and_then(Value::as_bool) != Some(true)
        && item.get("log_id").and_then(Value::as_str).is_some()
}

fn compact_passing_items_with_log(outcome: &mut BatchOutcome) {
    for item in &mut outcome.results {
        if !is_passing_item_with_log(item) {
            continue;
        }
        let Some(obj) = item.as_object_mut() else {
            continue;
        };
        let had_inline = INLINE_STREAM_KEYS.iter().any(|k| {
            obj.get(*k)
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
        }) || obj.contains_key("read_hint");
        if !had_inline {
            continue;
        }
        for key in INLINE_STREAM_KEYS {
            obj.remove(key);
        }
        obj.remove("previewOverlap");
        obj.remove("read_hint");
        obj.remove("truncated");
        obj.insert("output_omitted".to_string(), json!(true));
    }
}

fn non_empty_str_len(item: &Value, key: &str) -> usize {
    item.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map_or(0, json_content_len)
}

fn shrink_remaining_items_to_budget(outcome: &mut BatchOutcome, budget: usize) {
    // Phase 3a: On items with head + tail on the same stream, keep only the tail first so
    // test failure assertions in `stdout_tail` aren't dropped while redundant heads remain.
    for item in &mut outcome.results {
        let Some(obj) = item.as_object_mut() else {
            continue;
        };
        let mut changed = false;
        for (stream, tail_key) in [("stderr", "stderr_tail"), ("stdout", "stdout_tail")] {
            if obj
                .get(tail_key)
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
                && obj.remove(stream).is_some()
            {
                drop_overlap_stream(obj, stream);
                changed = true;
            }
        }
        if changed {
            obj.insert("truncated".to_string(), json!(true));
            drop_stale_log_read_hint(obj);
        }
    }
    if compact_wire_len(&serialize_outcome(outcome), false) <= budget {
        return;
    }

    // Phase 3b: Drop stdout/stdout_tail on items that also have stderr/stderr_tail (largest first).
    let mut with_both: Vec<(usize, usize)> = outcome
        .results
        .iter()
        .enumerate()
        .filter_map(|(i, item)| {
            let has_stderr =
                non_empty_str_len(item, "stderr") > 0 || non_empty_str_len(item, "stderr_tail") > 0;
            let stdout_len =
                non_empty_str_len(item, "stdout") + non_empty_str_len(item, "stdout_tail");
            (has_stderr && stdout_len > 0).then_some((i, stdout_len))
        })
        .collect();
    with_both.sort_by_key(|a| std::cmp::Reverse(a.1));
    for (idx, _) in with_both {
        if let Some(obj) = outcome.results[idx].as_object_mut() {
            obj.remove("stdout");
            obj.remove("stdout_tail");
            drop_overlap_stream(obj, "stdout");
            obj.insert("truncated".to_string(), json!(true));
            drop_stale_log_read_hint(obj);
        }
        if compact_wire_len(&serialize_outcome(outcome), false) <= budget {
            return;
        }
    }

    // Phase 3c: Measure skeleton (without inline stream text); drop redundant per-item `read_hint`
    // when items already have `log_id` and skeleton leaves too little room for inline tails.
    let active_slots = collect_primary_text_slots(&outcome.results);
    let mut skeleton_len = measure_skeleton_len(outcome);
    if skeleton_len + active_slots.len() * 48 > budget {
        for item in &mut outcome.results {
            if let Some(obj) = item.as_object_mut()
                && obj.get("log_id").and_then(Value::as_str).is_some()
            {
                obj.remove("read_hint");
            }
        }
        skeleton_len = measure_skeleton_len(outcome);
    }

    let avail = budget.saturating_sub(skeleton_len);
    if active_slots.is_empty() || avail < active_slots.len() * 24 {
        for item in &mut outcome.results {
            clear_inline_streams(item);
        }
        shrink_skeleton_to_budget(outcome, budget);
        return;
    }

    let usable = avail.saturating_sub(active_slots.len() * 20);
    let slot_budgets = water_fill_budgets(&active_slots, usable);
    for ((idx, key, _), slot_cap) in active_slots.iter().zip(slot_budgets) {
        if let Some(obj) = outcome.results[*idx].as_object_mut() {
            let mut dropped_other = false;
            for other in INLINE_STREAM_KEYS {
                if other != *key
                    && obj
                        .remove(other)
                        .and_then(|v| v.as_str().map(|s| !s.is_empty()))
                        .unwrap_or(false)
                {
                    dropped_other = true;
                }
            }
            obj.remove("previewOverlap");
            let mut invalidated = dropped_other;
            if let Some(text) = obj.get(*key).and_then(Value::as_str) {
                let (clipped, did_clip) = clip_batch_slot_text(key, text, slot_cap);
                if did_clip {
                    obj.insert((*key).to_string(), json!(clipped));
                    invalidated = true;
                }
            }
            if invalidated {
                obj.insert("truncated".to_string(), json!(true));
                drop_stale_log_read_hint(obj);
            }
        }
    }

    // Final bounded safety pass in case key deltas slightly overshoot `budget`.
    for _ in 0..4 {
        let cur = compact_wire_len(&serialize_outcome(outcome), false);
        if cur <= budget {
            break;
        }
        let overshoot = cur - budget;
        let Some((idx, key, len)) = collect_primary_text_slots(&outcome.results)
            .into_iter()
            .max_by_key(|(_, _, l)| *l)
        else {
            break;
        };
        if let Some(obj) = outcome.results[idx].as_object_mut() {
            let new_cap = len.saturating_sub(overshoot + 16);
            if new_cap <= 8 {
                obj.remove(key);
            } else if let Some(text) = obj.get(key).and_then(Value::as_str) {
                let (clipped, _) = clip_batch_slot_text(key, text, new_cap);
                obj.insert(key.to_string(), json!(clipped));
            }
            obj.insert("truncated".to_string(), json!(true));
            drop_stale_log_read_hint(obj);
        }
    }
    shrink_skeleton_to_budget(outcome, budget);
}

/// Phase 3d: When the streamless skeleton alone exceeds `budget` (e.g., 16 failing commands with
/// long CJK names/hints under a 9.2 KiB compact screen), trim redundant per-item metadata while
/// preserving `index`, `exit_code`, `log_id`, and `failure_summary`, then proportionally tighten
/// `failure_summary[].diagnostic` as a final floor.
fn shrink_skeleton_to_budget(outcome: &mut BatchOutcome, budget: usize) {
    if compact_wire_len(&serialize_outcome(outcome), false) <= budget {
        return;
    }
    for item in &mut outcome.results {
        if let Some(obj) = item.as_object_mut()
            && obj.get("log_id").and_then(Value::as_str).is_some()
        {
            obj.remove("read_hint");
        }
    }
    if compact_wire_len(&serialize_outcome(outcome), false) <= budget {
        return;
    }
    for item in &mut outcome.results {
        if let Some(obj) = item.as_object_mut() {
            obj.remove("hint");
        }
    }
    if compact_wire_len(&serialize_outcome(outcome), false) <= budget {
        return;
    }
    let summarized: std::collections::HashSet<usize> = outcome
        .failure_summary
        .iter()
        .filter_map(|row| row.index.and_then(|v| usize::try_from(v).ok()))
        .chain(outcome.handoff_summary.iter().map(|row| row.index))
        .chain(outcome.not_started_summary.iter().map(|row| row.index))
        .collect();
    for item in &mut outcome.results {
        if let Some(obj) = item.as_object_mut() {
            let idx = obj
                .get("index")
                .and_then(Value::as_u64)
                .and_then(|v| usize::try_from(v).ok());
            if idx.is_some_and(|i| summarized.contains(&i)) {
                obj.remove("name");
            } else if let Some(name) = obj.get("name").and_then(Value::as_str) {
                let (clipped, did_clip) = clip_json_utf8_bytes(name, 48);
                if did_clip {
                    obj.insert("name".to_string(), json!(clipped));
                }
            }
        }
    }
    if compact_wire_len(&serialize_outcome(outcome), false) <= budget {
        return;
    }
    for _ in 0..4 {
        let cur = compact_wire_len(&serialize_outcome(outcome), false);
        if cur <= budget {
            return;
        }
        let overshoot = cur - budget;
        let active_rows = outcome
            .failure_summary
            .iter()
            .filter(|r| r.diagnostic.is_some())
            .count();
        if active_rows == 0 {
            break;
        }
        let total_diag: usize = outcome
            .failure_summary
            .iter()
            .filter_map(|r| r.diagnostic.as_deref())
            .map(json_content_len)
            .sum();
        let target_total = total_diag.saturating_sub(overshoot + active_rows * 8);
        let per_row_cap = target_total / active_rows;
        for row in &mut outcome.failure_summary {
            if let Some(diag) = row.diagnostic.take()
                && per_row_cap >= 16
            {
                let (clipped, _) = clip_json_utf8_bytes(&diag, per_row_cap);
                row.diagnostic = Some(clipped);
            }
        }
    }
    // Step 5: Extreme low-budget floor (e.g., 16 long CJK names under 4 KiB): tighten
    // `failure_summary[].name` while keeping `index`, `exit_code`, and `log_id` intact.
    for _ in 0..4 {
        let cur = compact_wire_len(&serialize_outcome(outcome), false);
        if cur <= budget {
            return;
        }
        let overshoot = cur - budget;
        let active_names = outcome
            .failure_summary
            .iter()
            .filter(|r| r.name.is_some())
            .count();
        if active_names == 0 {
            break;
        }
        let total_name: usize = outcome
            .failure_summary
            .iter()
            .filter_map(|r| r.name.as_deref())
            .map(json_content_len)
            .sum();
        let target_total = total_name.saturating_sub(overshoot + active_names * 8);
        let per_row_cap = target_total / active_names;
        for row in &mut outcome.failure_summary {
            if let Some(name) = row.name.take()
                && per_row_cap >= 12
            {
                let (clipped, _) = clip_json_utf8_bytes(&name, per_row_cap);
                row.name = Some(clipped);
            }
        }
    }
}

fn drop_stale_log_read_hint(obj: &mut Map<String, Value>) {
    if obj.get("log_id").and_then(Value::as_str).is_some() {
        obj.remove("read_hint");
    }
}

fn drop_overlap_stream(obj: &mut serde_json::Map<String, Value>, stream: &str) {
    let empty_after = if let Some(ov) = obj.get_mut("previewOverlap").and_then(Value::as_object_mut)
    {
        ov.remove(stream);
        ov.is_empty()
    } else {
        false
    };
    if empty_after {
        obj.remove("previewOverlap");
    }
}

fn clear_inline_streams(item: &mut Value) {
    let Some(obj) = item.as_object_mut() else {
        return;
    };
    let mut cleared = false;
    for key in INLINE_STREAM_KEYS {
        if obj
            .remove(key)
            .and_then(|v| v.as_str().map(|s| !s.is_empty()))
            .unwrap_or(false)
        {
            cleared = true;
        }
    }
    obj.remove("previewOverlap");
    if cleared {
        obj.insert("truncated".to_string(), json!(true));
        drop_stale_log_read_hint(obj);
    }
}

fn clip_batch_slot_text(key: &str, text: &str, cap: usize) -> (String, bool) {
    if key == "verify_summary" {
        clip_json_utf8_bytes(text, cap)
    } else {
        clip_json_utf8_bytes_tail(text, cap)
    }
}

fn collect_primary_text_slots(results: &[Value]) -> Vec<(usize, &'static str, usize)> {
    const PRIORITY: [&str; 5] = [
        "verify_summary",
        "stderr_tail",
        "stderr",
        "stdout_tail",
        "stdout",
    ];
    let mut slots = Vec::new();
    for (idx, item) in results.iter().enumerate() {
        for key in PRIORITY {
            let len = non_empty_str_len(item, key);
            if len > 0 {
                slots.push((idx, key, len));
                break;
            }
        }
    }
    slots
}

fn measure_skeleton_len(outcome: &BatchOutcome) -> usize {
    let mut clone = outcome.clone();
    for item in &mut clone.results {
        if let Some(obj) = item.as_object_mut() {
            for key in INLINE_STREAM_KEYS {
                obj.remove(key);
            }
            obj.remove("previewOverlap");
        }
    }
    compact_wire_len(&serialize_outcome(&clone), false)
}

fn water_fill_budgets(slots: &[(usize, &'static str, usize)], total_budget: usize) -> Vec<usize> {
    let n = slots.len();
    let mut caps = vec![0usize; n];
    let mut remaining_budget = total_budget;
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by_key(|&i| slots[i].2);

    for (pos, &idx) in order.iter().enumerate() {
        let left = n - pos;
        let share = remaining_budget / left;
        let want = slots[idx].2;
        if want <= share {
            caps[idx] = want;
            remaining_budget = remaining_budget.saturating_sub(want);
        } else {
            caps[idx] = share;
            remaining_budget = remaining_budget.saturating_sub(share);
        }
    }
    caps
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared::limits::COMPACT_SCREEN_BYTES;

    #[test]
    fn shrink_phase3_strips_redundant_head_before_dropping_stdout_tail_assertions() {
        let mut outcome = BatchOutcome {
            ok: false,
            total: 1,
            succeeded: 0,
            failed: 1,
            handed_off: 0,
            not_started: 0,
            duration_ms: 15,
            handoff_summary: Vec::new(),
            not_started_summary: Vec::new(),
            failure_summary: Vec::new(),
            success_log_summary: Vec::new(),
            results: vec![json!({
                "index": 0,
                "exit_code": 101,
                "still_running": false,
                "log_id": "log-batch-head-tail",
                "stdout": "running 200 passing tests...\n".repeat(160),
                "stdout_tail": "FAILED tests::my_assert - assertion failed: left == right\n",
                "stderr": "compiling crate...\n".repeat(60),
                "stderr_tail": "error: test failed, to rerun pass `--lib`\n",
            })],
        };
        shrink_remaining_items_to_budget(&mut outcome, COMPACT_SCREEN_BYTES);
        let item = outcome.results[0].as_object().unwrap();
        assert!(item.get("stdout").is_none());
        assert!(item.get("stderr").is_none());
        assert_eq!(
            item.get("stdout_tail").and_then(Value::as_str),
            Some("FAILED tests::my_assert - assertion failed: left == right\n")
        );
        assert_eq!(
            item.get("stderr_tail").and_then(Value::as_str),
            Some("error: test failed, to rerun pass `--lib`\n")
        );
        assert!(compact_wire_len(&serialize_outcome(&outcome), false) <= COMPACT_SCREEN_BYTES);
    }

    #[test]
    fn shrink_phase3_drops_stale_read_hint_across_head_drop_stdout_drop_and_slot_drop() {
        let stale_hint = r#"log_read {"log_id":"log-a","stream":"stdout","offset_bytes":2048,"options":{"tail_bytes":1536}}"#;

        // Phase 3a: dropping head (`stdout`/`stderr`) while retaining tail invalidates offset read_hint.
        let mut p3a = BatchOutcome {
            ok: false,
            total: 1,
            succeeded: 0,
            failed: 1,
            handed_off: 0,
            not_started: 0,
            duration_ms: 10,
            handoff_summary: Vec::new(),
            not_started_summary: Vec::new(),
            failure_summary: Vec::new(),
            success_log_summary: Vec::new(),
            results: vec![json!({
                "index": 0,
                "exit_code": 1,
                "still_running": false,
                "log_id": "log-p3a",
                "read_hint": stale_hint,
                "stdout": "head line\n".repeat(450),
                "stdout_tail": "FAILED: final assertion\n",
            })],
        };
        shrink_remaining_items_to_budget(&mut p3a, COMPACT_SCREEN_BYTES);
        assert!(p3a.results[0].get("stdout").is_none());
        assert_eq!(
            p3a.results[0]["stdout_tail"],
            json!("FAILED: final assertion\n")
        );
        assert_eq!(p3a.results[0]["log_id"], json!("log-p3a"));
        assert!(
            p3a.results[0].get("read_hint").is_none(),
            "Phase 3a head removal must drop stale read_hint: {}",
            p3a.results[0]
        );

        // Phase 3b: dropping stdout when stderr is present invalidates stale read_hint.
        let mut p3b = BatchOutcome {
            ok: false,
            total: 1,
            succeeded: 0,
            failed: 1,
            handed_off: 0,
            not_started: 0,
            duration_ms: 10,
            handoff_summary: Vec::new(),
            not_started_summary: Vec::new(),
            failure_summary: Vec::new(),
            success_log_summary: Vec::new(),
            results: vec![json!({
                "index": 0,
                "exit_code": 1,
                "still_running": false,
                "log_id": "log-p3b",
                "read_hint": stale_hint,
                "stdout": "verbose stdout line\n".repeat(250),
                "stderr": "fatal error on stderr\n",
            })],
        };
        shrink_remaining_items_to_budget(&mut p3b, COMPACT_SCREEN_BYTES);
        assert!(p3b.results[0].get("stdout").is_none());
        assert_eq!(p3b.results[0]["stderr"], json!("fatal error on stderr\n"));
        assert_eq!(p3b.results[0]["log_id"], json!("log-p3b"));
        assert!(
            p3b.results[0].get("read_hint").is_none(),
            "Phase 3b stdout removal must drop stale read_hint: {}",
            p3b.results[0]
        );

        // Phase 3c: dropping a non-primary stream (`stderr`) even without clipping primary `verify_summary`
        // must still drop stale read_hint.
        let summary_text = "FAIL src/lib.rs:12 - expected 1, got 2\n";
        let mut p3c = BatchOutcome {
            ok: false,
            total: 2,
            succeeded: 0,
            failed: 2,
            handed_off: 0,
            not_started: 0,
            duration_ms: 10,
            handoff_summary: Vec::new(),
            not_started_summary: Vec::new(),
            failure_summary: Vec::new(),
            success_log_summary: Vec::new(),
            results: vec![
                json!({
                    "index": 0,
                    "exit_code": 1,
                    "still_running": false,
                    "log_id": "log-p3c-0",
                    "read_hint": stale_hint,
                    "verify_summary": summary_text,
                    "stderr": "secondary stderr payload\n".repeat(45),
                }),
                json!({
                    "index": 1,
                    "exit_code": 1,
                    "still_running": false,
                    "log_id": "log-p3c-1",
                    "read_hint": stale_hint,
                    "verify_summary": summary_text,
                    "stderr": "secondary stderr payload\n".repeat(45),
                }),
            ],
        };
        shrink_remaining_items_to_budget(&mut p3c, 2_000);
        for item in &p3c.results {
            assert_eq!(item["verify_summary"], json!(summary_text));
            assert!(item.get("stderr").is_none());
            assert_eq!(item["truncated"], json!(true));
            assert!(
                item.get("read_hint").is_none(),
                "Phase 3c non-primary stream drop must drop stale read_hint: {item}"
            );
        }
    }

    #[test]
    fn shrink_phase3d_fits_16_maximal_cjk_failures_with_full_results_under_budgets() {
        use crate::session::batch::summarize_failure_row;
        use crate::shared::limits::{DEFAULT_PLUGIN_COMPACT_SCREEN_BYTES, MAX_BATCH_COMMANDS};

        let long_name = "测试命令名称".repeat(20);
        let long_diag = format!(
            "\x1b[31merror line 1\n\x07{}\x1b[0m",
            "错误详情\"\\".repeat(30)
        );
        let stale_hint = r#"log_read {"log_id":"log-0123456789abcdef01234567","stream":"stderr","offset_bytes":0,"options":{"tail_bytes":4096}}"#;

        let make_outcome = || {
            let results: Vec<Value> = (0..MAX_BATCH_COMMANDS)
                .map(|idx| {
                    json!({
                        "index": idx,
                        "name": long_name,
                        "exit_code": 1,
                        "still_running": false,
                        "log_id": format!("log-0123456789abcdef012345{idx:02x}"),
                        "hint": "Command exited non-zero; inspect stderr or call log_read for full details.",
                        "read_hint": stale_hint,
                        "stderr": long_diag,
                    })
                })
                .collect();
            let failure_summary = results.iter().map(summarize_failure_row).collect();
            BatchOutcome {
                ok: false,
                total: MAX_BATCH_COMMANDS,
                succeeded: 0,
                failed: MAX_BATCH_COMMANDS,
                handed_off: 0,
                not_started: 0,
                duration_ms: 123,
                handoff_summary: Vec::new(),
                not_started_summary: Vec::new(),
                failure_summary,
                success_log_summary: Vec::new(),
                results,
            }
        };

        for budget in [DEFAULT_PLUGIN_COMPACT_SCREEN_BYTES, COMPACT_SCREEN_BYTES] {
            let mut outcome = make_outcome();
            shrink_remaining_items_to_budget(&mut outcome, budget);
            let wire = compact_wire_len(&serialize_outcome(&outcome), false);
            assert!(
                wire <= budget,
                "full {MAX_BATCH_COMMANDS}-failure BatchOutcome exceeded {budget}B budget: got {wire}B"
            );
            assert_eq!(outcome.failure_summary.len(), MAX_BATCH_COMMANDS);
            assert_eq!(outcome.results.len(), MAX_BATCH_COMMANDS);
            for (idx, item) in outcome.results.iter().enumerate() {
                assert_eq!(item["index"], json!(idx));
                assert_eq!(item["exit_code"], json!(1));
                assert!(item.get("log_id").and_then(Value::as_str).is_some());
            }
        }
    }
}
