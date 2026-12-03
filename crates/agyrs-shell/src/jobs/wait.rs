//! Readiness validation (`ready.text` / `ready.port`), text/port wait orchestration,
//! forward byte-cursor output waiting, and running-job heartbeat notifications.

use crate::exec::{Heartbeat, ProcessHandle};
use crate::jobs::outcomes::to_json_map;
use crate::jobs::port_wait::{ReadyPortSpec, wait_for_port};
use crate::jobs::registry::{JobRecord, OutputSnapshot, wait_for_job_event_since};
use crate::jobs::service::{ReadySpec, StreamSelection};
use crate::jobs::text_wait::{ReadyTextSpec, WaitOptions, wait_for_abort, wait_for_text};
use crate::output::{compile_log_pattern, read_window};
use crate::shared::limits::{HEARTBEAT_MS, MAX_ABORT_TEXT_ITEMS, MAX_PATTERN_LENGTH};
use regex::Regex;
use serde_json::{Map, Value};
use std::future::Future;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

pub(crate) fn validate_merged_readiness(ready: &ReadySpec) -> Result<(), String> {
    if (ready.text.is_some() || ready.abort_on_text.is_some() || ready.abort_on_error)
        && ready.stream == Some(StreamSelection::Stderr)
    {
        return Err(
            "stderr is merged into stdout. Use ready.stream \"stdout\" or \"both\".".to_string(),
        );
    }
    Ok(())
}

/// Validate a [`ReadySpec`] (text/port exclusivity, pure abort-only mode, pattern lengths,
/// abort markers, merged stderr, and RE2 regex compilation).
pub fn validate_readiness(ready: &ReadySpec, merged: bool) -> Result<Option<Regex>, String> {
    if ready.text.is_some() && ready.port.is_some() {
        return Err("Choose either ready.text or ready.port, not both.".to_string());
    }
    let has_abort = ready.abort_on_text.is_some() || ready.abort_on_error;
    if ready.text.is_none() && ready.port.is_none() && !has_abort {
        return Err(
            "Choose ready.text, ready.port, ready.abort_on_text, or ready.abort_on_error."
                .to_string(),
        );
    }
    if ready.text.is_none() && (ready.regex || ready.line_end.is_some()) {
        return Err("ready.regex and ready.line_end require ready.text.".to_string());
    }
    if let Some(ref text) = ready.text {
        let len = text.encode_utf16().count();
        if text.is_empty() || len > MAX_PATTERN_LENGTH {
            return Err(format!(
                "ready.text must be a string of 1 to {MAX_PATTERN_LENGTH} characters."
            ));
        }
    }
    if let Some(port) = ready.port
        && port == 0
    {
        return Err("ready.port must be between 1 and 65535.".to_string());
    }
    if let Some(ref aborts) = ready.abort_on_text {
        if aborts.is_empty() || aborts.len() > MAX_ABORT_TEXT_ITEMS {
            return Err(format!(
                "ready.abort_on_text must contain 1 to {MAX_ABORT_TEXT_ITEMS} strings."
            ));
        }
        for item in aborts {
            let len = item.encode_utf16().count();
            if item.is_empty() || len > MAX_PATTERN_LENGTH {
                return Err(format!(
                    "each ready.abort_on_text entry must be 1 to {MAX_PATTERN_LENGTH} characters."
                ));
            }
        }
    }
    if merged {
        validate_merged_readiness(ready)?;
    }
    if ready.regex
        && let Some(ref text) = ready.text
    {
        let compiled = compile_log_pattern(text, ready.case_insensitive)
            .map_err(|e| e.replacen("log regex", "ready.text", 1))?;
        return Ok(Some(compiled));
    }
    Ok(None)
}

pub(crate) async fn observe_readiness(
    job: &JobRecord,
    ready: &ReadySpec,
    ready_pattern: Option<&Regex>,
    opts: &WaitOptions,
    cancel: CancellationToken,
) -> Map<String, Value> {
    if let Some(ref text) = ready.text {
        let spec = ReadyTextSpec {
            pattern: text.clone(),
            is_regex: ready.regex,
            case_insensitive: ready.case_insensitive,
            line_end: ready.line_end,
            stream: ready.stream.unwrap_or(StreamSelection::Both),
            abort_on_text: ready.abort_on_text.clone().unwrap_or_default(),
            abort_on_error: ready.abort_on_error,
        };
        let out = wait_for_text(job, &spec, ready_pattern, opts, cancel).await;
        return to_json_map(&out);
    }

    if let Some(port) = ready.port {
        let spec = ReadyPortSpec {
            port,
            abort_on_text: ready.abort_on_text.clone().unwrap_or_default(),
            abort_on_error: ready.abort_on_error,
            abort_stream: ready.stream.unwrap_or(StreamSelection::Both),
            case_insensitive: ready.case_insensitive,
        };
        let out = wait_for_port(job, &spec, opts, cancel).await;
        return to_json_map(&out);
    }

    if ready.abort_on_text.is_some() || ready.abort_on_error {
        let out = wait_for_abort(
            job,
            ready.abort_on_text.as_deref().unwrap_or(&[]),
            ready.abort_on_error,
            ready.stream.unwrap_or(StreamSelection::Both),
            ready.case_insensitive,
            opts,
            cancel,
        )
        .await;
        return to_json_map(&out);
    }

    Map::new()
}

pub(crate) async fn wait_for_new_output(
    job: &JobRecord,
    offset_bytes: Option<u64>,
    stderr_offset_bytes: Option<u64>,
    wait_ms: u64,
    cancel: &CancellationToken,
) -> &'static str {
    let deadline = Instant::now() + Duration::from_millis(wait_ms);
    let cursors = [
        (job.handle.stdout(), offset_bytes),
        (job.handle.stderr(), stderr_offset_bytes),
    ];

    loop {
        if cancel.is_cancelled() {
            return "cancelled";
        }
        let before_check = OutputSnapshot::from_job(job);
        for (channel, cursor_opt) in &cursors {
            let Some(cursor) = *cursor_opt else {
                continue;
            };
            if channel.readable_bytes() <= cursor {
                continue;
            }
            if read_window(channel, Some(cursor), 8, false, false).next_offset > cursor {
                return "output";
            }
        }
        if !job.is_running() {
            return "exited";
        }
        let now = Instant::now();
        if now >= deadline {
            return "timeout";
        }
        let remaining = deadline
            .saturating_duration_since(now)
            .as_millis()
            .min(u128::from(u64::MAX)) as u64;
        wait_for_job_event_since(job, remaining.max(1), cancel, Some(before_check)).await;
    }
}

pub(crate) async fn with_heartbeat<T, F>(
    fut: F,
    handle: &ProcessHandle,
    phase: &str,
    heartbeat: Option<&dyn Heartbeat>,
) -> T
where
    F: Future<Output = T>,
{
    let Some(hb) = heartbeat else {
        return fut.await;
    };
    tokio::pin!(fut);
    let mut interval = tokio::time::interval(Duration::from_millis(HEARTBEAT_MS));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    interval.tick().await;
    loop {
        tokio::select! {
            biased;
            res = &mut fut => return res,
            _ = interval.tick() => {
                let detail = crate::exec::format_heartbeat_detail(handle);
                hb.beat(phase, Some(&detail));
            }
        }
    }
}
