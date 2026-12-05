//! Controlled read-only session log enumeration and bounded UTF-8 slicing for MCP `resources`.

use super::JobRegistry;
use crate::jobs::service::StreamSelection;
use crate::output::{OutputChannel, read_window};
use crate::shared::limits::{MAX_RESOURCE_LOG_BYTES, OUTPUT_CAP_BYTES};
use crate::shared::preview::clip_utf16;

const COMMAND_PREVIEW_UTF16: usize = 80;
const CWD_PREVIEW_UTF16: usize = 64;
const NOTICE_RESERVE_BYTES: usize = 160;
const STDOUT_HEADER: &str = "=== stdout ===\n";
const STDERR_HEADER: &str = "=== stderr ===\n";

/// Read-only descriptor for a session job or retained log exposed via `resources/list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceLogHandle {
    pub id: String,
    pub kind: &'static str,
    pub command_preview: String,
    pub status: String,
    pub stdout_bytes: u64,
    pub stderr_bytes: u64,
    pub merged: bool,
}

/// Bounded UTF-8 log slice returned for `agyrs-shell://logs/{id}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceLogReadResult {
    pub text: String,
    pub truncated: bool,
    pub next_offset: Option<u64>,
    pub total_bytes: u64,
}

fn single_line_preview(raw: &str, max_utf16: usize) -> String {
    let collapsed: String = raw
        .chars()
        .map(|c| match c {
            '\r' | '\n' | '\t' => ' ',
            other => other,
        })
        .collect();
    clip_utf16(collapsed.trim(), max_utf16).0
}

fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    let mut idx = max_bytes.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

struct ChannelSlice {
    text: String,
    next_offset: u64,
    total_bytes: u64,
    truncated: bool,
}

fn read_channel_bounded(
    channel: &OutputChannel,
    start_offset: u64,
    max_utf8_bytes: usize,
) -> ChannelSlice {
    let strip_ansi = channel.strip_ansi();
    let total_bytes = channel.total_bytes();
    let mut readable_bytes = channel.readable_bytes();
    let mut pos = start_offset;
    let mut out = String::new();
    let mut hit_limit = false;
    let mut any_log_truncated = channel.log_truncated();

    if max_utf8_bytes == 0 {
        return ChannelSlice {
            text: out,
            next_offset: pos.min(readable_bytes),
            total_bytes,
            truncated: pos < total_bytes || any_log_truncated,
        };
    }

    while out.len() < max_utf8_bytes {
        let remaining = max_utf8_bytes - out.len();
        let chunk_cap = remaining.min(OUTPUT_CAP_BYTES);
        let page = read_window(channel, Some(pos), chunk_cap, false, strip_ansi);
        readable_bytes = page.readable_bytes;
        any_log_truncated |= page.log_truncated;

        if page.next_offset <= pos {
            break;
        }

        if page.text.len() <= remaining {
            out.push_str(&page.text);
            pos = page.next_offset;
            if pos >= readable_bytes {
                break;
            }
        } else {
            let cut = floor_char_boundary(&page.text, remaining);
            if cut > 0 {
                out.push_str(&page.text[..cut]);
                let page_span = page.next_offset.saturating_sub(pos);
                let advance = if page.text.len() == page_span as usize {
                    cut as u64
                } else {
                    ((cut as u128).saturating_mul(u128::from(page_span))
                        / (page.text.len().max(1) as u128))
                        .max(1) as u64
                };
                pos = pos.saturating_add(advance.min(page_span));
            }
            hit_limit = true;
            break;
        }
    }

    let more_bytes_remain = pos < readable_bytes || readable_bytes < total_bytes;
    ChannelSlice {
        text: out,
        next_offset: pos,
        total_bytes,
        truncated: hit_limit || more_bytes_remain || any_log_truncated,
    }
}

fn append_truncation_notice(text: &mut String, budget: usize, notice: &str) {
    if budget == 0 {
        text.clear();
        return;
    }
    if notice.len() >= budget {
        let cut = floor_char_boundary(text, budget);
        text.truncate(cut);
        return;
    }
    let max_body = budget - notice.len();
    if text.len() > max_body {
        let cut = floor_char_boundary(text, max_body);
        text.truncate(cut);
    }
    text.push_str(notice);
}

fn format_single_truncation_notice(
    stream_label: &str,
    start_offset: u64,
    slice: &ChannelSlice,
) -> String {
    if slice.next_offset == start_offset && slice.text.is_empty() {
        format!(
            "\n[truncated at byte {} of {}; increase limit or use log_read]",
            slice.next_offset, slice.total_bytes
        )
    } else {
        format!(
            "\n[truncated at byte {} of {}; continue with ?stream={stream_label}&offset={} or log_read]",
            slice.next_offset, slice.total_bytes, slice.next_offset
        )
    }
}

fn read_single_stream_result(
    channel: &OutputChannel,
    stream_label: &str,
    start_offset: u64,
    effective_limit: usize,
    append_notice_on_cap: bool,
) -> ResourceLogReadResult {
    let readable = channel.readable_bytes();
    let reserve_for_notice = append_notice_on_cap
        && (readable.saturating_sub(start_offset) > effective_limit as u64
            || channel.log_truncated());
    let body_budget = if reserve_for_notice {
        effective_limit.saturating_sub(NOTICE_RESERVE_BYTES)
    } else {
        effective_limit
    };

    let mut slice = read_channel_bounded(channel, start_offset, body_budget);
    if slice.truncated && append_notice_on_cap {
        let mut notice = format_single_truncation_notice(stream_label, start_offset, &slice);
        if !reserve_for_notice
            && effective_limit > NOTICE_RESERVE_BYTES
            && slice.text.len().saturating_add(notice.len()) > effective_limit
        {
            // UTF-8 expansion (e.g. GB18030 -> UTF-8) overflowed effective_limit despite small raw
            // byte count; re-read with notice headroom so next_offset matches the returned text end.
            let shrunk_budget = effective_limit.saturating_sub(NOTICE_RESERVE_BYTES);
            slice = read_channel_bounded(channel, start_offset, shrunk_budget);
            notice = format_single_truncation_notice(stream_label, start_offset, &slice);
        }
        append_truncation_notice(&mut slice.text, effective_limit, &notice);
    } else if slice.text.len() > effective_limit {
        let cut = floor_char_boundary(&slice.text, effective_limit);
        slice.text.truncate(cut);
        slice.truncated = true;
    }

    ResourceLogReadResult {
        text: slice.text,
        truncated: slice.truncated,
        next_offset: Some(slice.next_offset),
        total_bytes: slice.total_bytes,
    }
}

fn collect_both_streams(
    stdout: &OutputChannel,
    stderr: &OutputChannel,
    start_offset: u64,
    body_budget: usize,
) -> (String, bool, &'static str, u64) {
    let mut out = String::new();
    let mut truncated = false;
    let (next_stream, next_stream_offset) = if body_budget > STDOUT_HEADER.len() {
        out.push_str(STDOUT_HEADER);
        let stdout_budget = body_budget - out.len();
        let out_slice = read_channel_bounded(stdout, start_offset, stdout_budget);
        out.push_str(&out_slice.text);

        if out_slice.truncated {
            truncated = true;
            ("stdout", out_slice.next_offset)
        } else {
            let sep = if out.ends_with('\n') { "" } else { "\n" };
            let header_need = sep.len() + STDERR_HEADER.len();
            if out.len().saturating_add(header_need) < body_budget {
                out.push_str(sep);
                out.push_str(STDERR_HEADER);
                let stderr_budget = body_budget - out.len();
                let err_slice = read_channel_bounded(stderr, 0, stderr_budget);
                out.push_str(&err_slice.text);
                if err_slice.truncated {
                    truncated = true;
                }
                ("stderr", err_slice.next_offset)
            } else {
                truncated = true;
                ("stderr", 0)
            }
        }
    } else {
        let out_slice = read_channel_bounded(stdout, start_offset, body_budget);
        out.push_str(&out_slice.text);
        truncated = true;
        ("stdout", out_slice.next_offset)
    };
    (out, truncated, next_stream, next_stream_offset)
}

fn read_both_streams_result(
    stdout: &OutputChannel,
    stderr: &OutputChannel,
    merged: bool,
    start_offset: u64,
    effective_limit: usize,
    append_notice_on_cap: bool,
) -> ResourceLogReadResult {
    let stdout_total = stdout.total_bytes();
    let stderr_total = stderr.total_bytes();

    if merged || stderr_total == 0 {
        return read_single_stream_result(
            stdout,
            "stdout",
            start_offset,
            effective_limit,
            append_notice_on_cap,
        );
    }

    if stdout_total == 0 {
        let has_header_room = effective_limit > STDERR_HEADER.len();
        let inner_limit = if has_header_room {
            effective_limit - STDERR_HEADER.len()
        } else {
            effective_limit
        };
        let mut res = read_single_stream_result(
            stderr,
            "stderr",
            start_offset,
            inner_limit,
            append_notice_on_cap,
        );
        if !res.text.is_empty() && has_header_room {
            res.text.insert_str(0, STDERR_HEADER);
        }
        return res;
    }

    let combined_total = stdout_total.saturating_add(stderr_total);
    let stdout_readable = stdout.readable_bytes();
    let stderr_readable = stderr.readable_bytes();

    // If caller seeks past stdout into stderr, slice stderr directly.
    if start_offset >= stdout_readable {
        let stderr_off = start_offset.saturating_sub(stdout_readable);
        let mut res = read_single_stream_result(
            stderr,
            "stderr",
            stderr_off,
            effective_limit,
            append_notice_on_cap,
        );
        res.total_bytes = combined_total;
        res.next_offset = res.next_offset.map(|n| stdout_readable.saturating_add(n));
        return res;
    }

    let estimated_remaining = stdout_readable
        .saturating_sub(start_offset)
        .saturating_add(stderr_readable)
        .saturating_add((STDOUT_HEADER.len() + STDERR_HEADER.len() + 1) as u64);
    let reserve = if append_notice_on_cap
        && (estimated_remaining > effective_limit as u64
            || stdout.log_truncated()
            || stderr.log_truncated())
    {
        NOTICE_RESERVE_BYTES
    } else {
        0
    };
    let body_budget = effective_limit.saturating_sub(reserve);

    let (mut out, mut truncated, mut next_stream, mut next_stream_offset) =
        collect_both_streams(stdout, stderr, start_offset, body_budget);

    if truncated && append_notice_on_cap {
        let mut notice = format!(
            "\n[truncated; continue with ?stream={next_stream}&offset={next_stream_offset} or log_read]"
        );
        if reserve == 0
            && effective_limit > NOTICE_RESERVE_BYTES
            && out.len().saturating_add(notice.len()) > effective_limit
        {
            let shrunk_budget = effective_limit.saturating_sub(NOTICE_RESERVE_BYTES);
            (out, truncated, next_stream, next_stream_offset) =
                collect_both_streams(stdout, stderr, start_offset, shrunk_budget);
            notice = format!(
                "\n[truncated; continue with ?stream={next_stream}&offset={next_stream_offset} or log_read]"
            );
        }
        append_truncation_notice(&mut out, effective_limit, &notice);
    } else if out.len() > effective_limit {
        let cut = floor_char_boundary(&out, effective_limit);
        out.truncate(cut);
        truncated = true;
    }

    let next_combined = if next_stream == "stderr" {
        stdout_readable.saturating_add(next_stream_offset)
    } else {
        next_stream_offset
    };

    ResourceLogReadResult {
        text: out,
        truncated,
        next_offset: Some(next_combined),
        total_bytes: combined_total,
    }
}

pub(super) fn list_resource_handles(registry: &JobRegistry) -> Vec<ResourceLogHandle> {
    let snap = registry.list_snapshot(true);
    let mut rows: Vec<(u64, ResourceLogHandle)> =
        Vec::with_capacity(snap.jobs.len() + snap.logs.len());

    for job in snap.jobs {
        rows.push((
            job.seq,
            ResourceLogHandle {
                id: job.job_id.clone(),
                kind: "job",
                command_preview: single_line_preview(&job.command, COMMAND_PREVIEW_UTF16),
                status: job.status().as_str().to_string(),
                stdout_bytes: job.handle.stdout().total_bytes(),
                stderr_bytes: job.handle.stderr().total_bytes(),
                merged: job.handle.merge_stderr(),
            },
        ));
    }

    for log in snap.logs {
        let status = if log.timed_out {
            "timeout".to_string()
        } else if log.killed_by.is_some() {
            "killed".to_string()
        } else {
            format!("exited({})", log.exit_code)
        };
        let preview = format!(
            "{} ({})",
            log.runtime.as_str(),
            single_line_preview(&log.cwd, CWD_PREVIEW_UTF16)
        );
        rows.push((
            log.seq,
            ResourceLogHandle {
                id: log.log_id.clone(),
                kind: "log",
                command_preview: preview,
                status,
                stdout_bytes: log.stdout.total_bytes(),
                stderr_bytes: log.stderr.total_bytes(),
                merged: log.merge_stderr,
            },
        ));
    }

    rows.sort_by_key(|(seq, _)| *seq);
    rows.into_iter().map(|(_, handle)| handle).collect()
}

pub(super) fn read_resource_log(
    registry: &JobRegistry,
    id: &str,
    stream: StreamSelection,
    offset: usize,
    limit: usize,
) -> Option<ResourceLogReadResult> {
    read_resource_log_with_notice(
        registry,
        id,
        stream,
        offset,
        limit,
        limit >= MAX_RESOURCE_LOG_BYTES,
    )
}

pub(super) fn read_resource_log_with_notice(
    registry: &JobRegistry,
    id: &str,
    stream: StreamSelection,
    offset: usize,
    limit: usize,
    append_notice_on_cap: bool,
) -> Option<ResourceLogReadResult> {
    let effective_limit = limit.clamp(1, MAX_RESOURCE_LOG_BYTES);
    let append_notice_on_cap = append_notice_on_cap || limit >= MAX_RESOURCE_LOG_BYTES;
    let start_offset = offset as u64;

    if let Some(job) = registry.get_job(id) {
        let stdout = job.handle.stdout();
        let stderr = job.handle.stderr();
        let merged = job.handle.merge_stderr();
        return Some(dispatch_stream_read(
            stdout,
            stderr,
            merged,
            stream,
            start_offset,
            effective_limit,
            append_notice_on_cap,
        ));
    }

    if let Some(log) = registry.get_log(id) {
        return Some(dispatch_stream_read(
            &log.stdout,
            &log.stderr,
            log.merge_stderr,
            stream,
            start_offset,
            effective_limit,
            append_notice_on_cap,
        ));
    }

    None
}

fn dispatch_stream_read(
    stdout: &OutputChannel,
    stderr: &OutputChannel,
    merged: bool,
    stream: StreamSelection,
    start_offset: u64,
    effective_limit: usize,
    append_notice_on_cap: bool,
) -> ResourceLogReadResult {
    match stream {
        StreamSelection::Stdout => read_single_stream_result(
            stdout,
            "stdout",
            start_offset,
            effective_limit,
            append_notice_on_cap,
        ),
        StreamSelection::Stderr => {
            if merged {
                let notice = "Stderr was merged into stdout for this handle; read ?stream=stdout or ?stream=both instead.";
                let text = if effective_limit < notice.len() {
                    let cut = floor_char_boundary(notice, effective_limit);
                    notice[..cut].to_string()
                } else {
                    notice.to_string()
                };
                ResourceLogReadResult {
                    text,
                    truncated: false,
                    next_offset: None,
                    total_bytes: stdout.total_bytes(),
                }
            } else {
                read_single_stream_result(
                    stderr,
                    "stderr",
                    start_offset,
                    effective_limit,
                    append_notice_on_cap,
                )
            }
        }
        StreamSelection::Both => read_both_streams_result(
            stdout,
            stderr,
            merged,
            start_offset,
            effective_limit,
            append_notice_on_cap,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::Runtime;
    use crate::jobs::registry::{AuditTarget, RegistryLimits, RetainedLogRegistration};
    use crate::output::{ChannelConfig, StreamEncoding};

    fn test_registry() -> JobRegistry {
        JobRegistry::with_limits(RegistryLimits {
            audit_target: AuditTarget::Disabled,
            ..RegistryLimits::default()
        })
    }

    #[test]
    fn lists_and_reads_retained_logs_with_stream_offset_limit_and_1mib_cap() {
        let reg = test_registry();

        let out_ch = OutputChannel::new(StreamEncoding::Auto, true);
        out_ch.push(b"0123456789abcdef");
        out_ch.finish();
        let err_ch = OutputChannel::new(StreamEncoding::Auto, true);
        err_ch.push(b"ERR-BODY");
        err_ch.finish();

        let log = reg.register_log(RetainedLogRegistration {
            audit_id: Some("aud-res-1".to_string()),
            runtime: Runtime::Bash,
            cwd: r"D:\agyrs".to_string(),
            merge_stderr: false,
            stdout: out_ch,
            stderr: err_ch,
            exit_code: 0,
            failed: false,
            timed_out: false,
            killed_by: None,
        });

        let handles = reg.list_resource_handles();
        assert_eq!(handles.len(), 1);
        assert_eq!(handles[0].id, log.log_id);
        assert_eq!(handles[0].kind, "log");
        assert_eq!(handles[0].stdout_bytes, 16);
        assert_eq!(handles[0].stderr_bytes, 8);

        // Stream slicing + paging.
        let p1 = reg
            .read_resource_log(&log.log_id, StreamSelection::Stdout, 0, 10)
            .unwrap();
        assert_eq!(p1.text, "0123456789");
        assert!(p1.truncated);
        assert_eq!(p1.next_offset, Some(10));

        let p2 = reg
            .read_resource_log(&log.log_id, StreamSelection::Stdout, 10, 10)
            .unwrap();
        assert_eq!(p2.text, "abcdef");
        assert!(!p2.truncated);

        let err_only = reg
            .read_resource_log(&log.log_id, StreamSelection::Stderr, 0, 100)
            .unwrap();
        assert_eq!(err_only.text, "ERR-BODY");
        assert!(!err_only.truncated);

        let both = reg
            .read_resource_log(&log.log_id, StreamSelection::Both, 0, 1024)
            .unwrap();
        assert!(both.text.contains("=== stdout ===\n0123456789abcdef"));
        assert!(both.text.contains("=== stderr ===\nERR-BODY"));
        assert!(!both.truncated);

        // Unknown handle returns None.
        assert!(
            reg.read_resource_log("no-such-id", StreamSelection::Both, 0, 1024)
                .is_none()
        );

        // > 1 MiB stream truncates cleanly at <= 1 MiB with continuation notice.
        let big_ch = OutputChannel::with_config(ChannelConfig {
            encoding: StreamEncoding::Auto,
            strip_ansi: true,
            memory_cap: MAX_RESOURCE_LOG_BYTES + 200_000,
            spill_cap: 0,
            ..ChannelConfig::default()
        });
        let chunk = vec![b'A'; 64 * 1024];
        for _ in 0..18 {
            big_ch.push(&chunk);
        }
        big_ch.finish();
        let big_log = reg.register_log(RetainedLogRegistration {
            audit_id: None,
            runtime: Runtime::Bash,
            cwd: r"D:\agyrs".to_string(),
            merge_stderr: true,
            stdout: big_ch,
            stderr: OutputChannel::new(StreamEncoding::Auto, true),
            exit_code: 0,
            failed: false,
            timed_out: false,
            killed_by: None,
        });

        let capped = reg
            .read_resource_log(
                &big_log.log_id,
                StreamSelection::Both,
                0,
                MAX_RESOURCE_LOG_BYTES,
            )
            .unwrap();
        assert!(capped.truncated);
        assert!(capped.text.len() <= MAX_RESOURCE_LOG_BYTES);
        assert!(capped.text.contains("truncated"));
        assert!(capped.text.contains("log_read"));
    }

    #[test]
    fn utf8_expansion_truncation_notice_keeps_next_offset_lossless() {
        let reg = test_registry();
        // 300 GB18030 CJK chars = 600 raw bytes, decoding to 900 UTF-8 bytes (> 800 B limit).
        let text = "中".repeat(300);
        let (encoded, _, _) = encoding_rs::GB18030.encode(&text);
        assert_eq!(encoded.len(), 600);
        let out_ch = OutputChannel::new(StreamEncoding::Gb18030, true);
        out_ch.push(&encoded);
        out_ch.finish();
        let log = reg.register_log(RetainedLogRegistration {
            audit_id: None,
            runtime: Runtime::Bash,
            cwd: r"D:\agyrs".to_string(),
            merge_stderr: true,
            stdout: out_ch,
            stderr: OutputChannel::new(StreamEncoding::Auto, true),
            exit_code: 0,
            failed: false,
            timed_out: false,
            killed_by: None,
        });

        let p1 = reg
            .read_resource_log_with_notice(&log.log_id, StreamSelection::Stdout, 0, 800, true)
            .unwrap();
        assert!(p1.truncated);
        assert!(p1.text.len() <= 800);
        assert!(p1.text.contains("truncated"));
        let body1 = p1.text.split("\n[truncated").next().unwrap();
        let next = p1.next_offset.unwrap() as usize;
        let p2 = reg
            .read_resource_log_with_notice(&log.log_id, StreamSelection::Stdout, next, 800, true)
            .unwrap();
        assert!(!p2.truncated, "second page should finish cleanly: {p2:?}");
        assert_eq!(format!("{body1}{}", p2.text), text);
    }
}
