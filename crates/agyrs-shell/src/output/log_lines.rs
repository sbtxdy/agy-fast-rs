//! Complete-line scanner, RE2-equivalent regex filtering, context deduplication,
//! tail selection, and `clipped_line_start` tracking for `log_read` and `exec`.

use crate::output::ansi::{
    AnsiState, has_ansi_introducer, strip_ansi_block_line_aligned, strip_ansi_into,
};
use crate::output::channel::OutputChannel;
use crate::output::encoding::{
    StreamEncoding, decode_bytes_with_fallback, legacy_fallback_encoding, starts_with_utf8_bom,
};
use crate::output::line_scan::{
    RawReader, newline_forward, rewind_to_line_start, strip_line_ending,
};
use crate::output::log_lines_fast::{
    BlockPrefilter, DecodedLine, PrecedingRing, SCAN_CHUNK_BYTES, SelectionState,
    find_tail_lines_start, no_overlong_lines, push_tail_context_lines,
};
pub use crate::output::log_lines_fast::{LineSelectParams, LineSelectResult, compile_log_pattern};
use crate::output::sanitize::{
    BINARY_PROBE_BYTES, detect_binary_decoded_text, detect_binary_stream, format_binary_placeholder,
};
use crate::output::window_read::ansi_state_at_with_fallback;
use crate::shared::limits::{MAX_REGEX_LINE, OUTPUT_CAP_BYTES};
use crate::shared::settings::configured_preview_bytes;
use encoding_rs::{Encoding, GB18030};
use regex::Regex;
use std::borrow::Cow;
use std::collections::VecDeque;

fn decode_gb18030_into(raw: &[u8], out: &mut String) {
    out.clear();
    let mut dec = GB18030.new_decoder_without_bom_handling();
    out.reserve(
        dec.max_utf8_buffer_length(raw.len())
            .unwrap_or(raw.len().saturating_mul(3)),
    );
    let _ = dec.decode_to_string(raw, out, true);
}

struct LineScanCtx<'a> {
    channel: &'a OutputChannel,
    selection: SelectionState<'a>,
    long_lines_skipped: usize,
    ansi_state: AnsiState,
    ansi_offset: Option<u64>,
    first_ansi_offset: Option<u64>,
    ansi_scratch: String,
    ansi_block_buf: String,
    gb_scratch: String,
    gb_block_decoded: String,
}

impl<'a> LineScanCtx<'a> {
    fn emit_line(
        &mut self,
        raw_slice: &[u8],
        l_start: u64,
        l_end: u64,
        was_skipping: bool,
    ) -> bool {
        if was_skipping {
            self.long_lines_skipped += 1;
            return self.selection.should_stop_early();
        }
        let encoding = self.selection.encoding;
        let fallback = self.selection.fallback;
        let decoded: Cow<'_, str> = match encoding {
            StreamEncoding::Auto => {
                let slice = if l_start == 0 && starts_with_utf8_bom(raw_slice) {
                    &raw_slice[3..]
                } else {
                    raw_slice
                };
                match std::str::from_utf8(slice) {
                    Ok(s) => Cow::Borrowed(s),
                    Err(_) => Cow::Owned(decode_bytes_with_fallback(
                        raw_slice,
                        encoding,
                        l_start == 0,
                        fallback,
                    )),
                }
            }
            StreamEncoding::Gb18030 => {
                decode_gb18030_into(raw_slice, &mut self.gb_scratch);
                Cow::Borrowed(self.gb_scratch.as_str())
            }
            StreamEncoding::Utf16Le => Cow::Owned(decode_bytes_with_fallback(
                raw_slice,
                encoding,
                l_start == 0,
                fallback,
            )),
        };
        let body = strip_line_ending(decoded.as_ref());
        if body.len() > MAX_REGEX_LINE && body.encode_utf16().count() > MAX_REGEX_LINE {
            self.long_lines_skipped += 1;
            return self.selection.should_stop_early();
        }

        let mut strip_ansi_line = false;
        let mut ansi_before = AnsiState::default();
        let mut used_ansi_scratch = false;
        if self.selection.params.strip_ansi {
            if self.first_ansi_offset.is_some_and(|off| l_end > off) {
                if self.ansi_offset != Some(l_start) {
                    self.ansi_state = ansi_state_at_with_fallback(self.channel, l_start, fallback);
                }
                ansi_before = self.ansi_state;
                strip_ansi_line = true;
                if !self.ansi_state.is_normal() || has_ansi_introducer(decoded.as_ref()) {
                    strip_ansi_into(
                        decoded.as_ref(),
                        &mut self.ansi_state,
                        &mut self.ansi_scratch,
                    );
                    used_ansi_scratch = true;
                }
                self.ansi_offset = Some(l_end);
            } else {
                self.ansi_offset = Some(l_end);
            }
        }

        let matched = self
            .selection
            .params
            .filter_regex
            .as_ref()
            .is_none_or(|re| {
                let target = if used_ansi_scratch {
                    strip_line_ending(&self.ansi_scratch)
                } else {
                    body
                };
                re.is_match(target)
            });

        if l_end <= self.selection.start {
            if matched {
                self.selection.trailing = self.selection.context;
            } else if self.selection.trailing > 0 {
                self.selection.trailing -= 1;
            }
            return false;
        }

        self.selection.collect_raw(
            raw_slice,
            l_start,
            l_end,
            matched,
            strip_ansi_line,
            ansi_before,
        );
        self.selection.should_stop_early()
    }

    /// Block-level SIMD regex fast path over complete LF-terminated bytes; returns `Some((consumed, stopped))`.
    /// Handles both ANSI-free blocks (zero-copy) and ANSI-bearing blocks (single-pass block strip into
    /// reusable `ansi_block_buf` whenever lines remain 1:1 aligned in `AnsiMode::Normal`).
    fn try_scan_block_fast(
        &mut self,
        complete: &[u8],
        block_base: u64,
        re: &Regex,
        pf: &BlockPrefilter,
    ) -> Option<(usize, bool)> {
        let complete_len = complete.len();
        let block_end = block_base + complete_len as u64;
        if !no_overlong_lines(complete) {
            return None;
        }
        let ansi_free = !self.selection.params.strip_ansi
            || self.first_ansi_offset.is_none_or(|off| block_end <= off);

        match self.selection.encoding {
            StreamEncoding::Auto => {
                let block_str = std::str::from_utf8(complete).ok()?;
                if ansi_free {
                    let prefilter = pf.pick_for_bytes(complete)?;
                    return self.scan_utf8_block(complete, None, block_base, re, prefilter);
                }
                if !self.ensure_normal_ansi_at(block_base)
                    || !strip_ansi_block_line_aligned(block_str, &mut self.ansi_block_buf)
                {
                    return None;
                }
                let stripped = std::mem::take(&mut self.ansi_block_buf);
                let res = pf.pick_for_bytes(stripped.as_bytes()).and_then(|pf_re| {
                    self.scan_utf8_block(complete, Some(stripped.as_str()), block_base, re, pf_re)
                });
                self.ansi_block_buf = stripped;
                res
            }
            StreamEncoding::Gb18030 => {
                if !ansi_free && !self.ensure_normal_ansi_at(block_base) {
                    return None;
                }
                decode_gb18030_into(complete, &mut self.gb_block_decoded);
                let search_text = if ansi_free {
                    self.gb_block_decoded.as_str()
                } else {
                    if !strip_ansi_block_line_aligned(
                        &self.gb_block_decoded,
                        &mut self.ansi_block_buf,
                    ) {
                        return None;
                    }
                    self.ansi_block_buf.as_str()
                };
                let prefilter = pf.pick_for_bytes(search_text.as_bytes())?;
                if prefilter.is_match(search_text) {
                    return None;
                }
                push_tail_context_lines(
                    &mut self.selection.preceding,
                    complete,
                    block_base,
                    0,
                    complete_len,
                    !ansi_free,
                );
                if self.selection.params.strip_ansi {
                    self.ansi_state = AnsiState::default();
                    self.ansi_offset = Some(block_end);
                }
                Some((complete_len, false))
            }
            StreamEncoding::Utf16Le => None,
        }
    }

    fn finish_block_ansi(&mut self, offset: u64) {
        if self.selection.params.strip_ansi {
            self.ansi_state = AnsiState::default();
            self.ansi_offset = Some(offset);
        }
    }

    fn ensure_normal_ansi_at(&mut self, block_base: u64) -> bool {
        if self.ansi_offset != Some(block_base) {
            self.ansi_state =
                ansi_state_at_with_fallback(self.channel, block_base, self.selection.fallback);
            self.ansi_offset = Some(block_base);
        }
        self.ansi_state.is_normal()
    }

    fn flush_block_gap(
        &mut self,
        complete: &[u8],
        block_base: u64,
        emitted: &mut usize,
        until: usize,
        strip_ansi: bool,
    ) -> bool {
        while self.selection.trailing > 0 && *emitted < until {
            let t_end = memchr::memchr(b'\n', &complete[*emitted..until])
                .map_or(until, |r| *emitted + r + 1);
            self.selection.collect_raw(
                &complete[*emitted..t_end],
                block_base + *emitted as u64,
                block_base + t_end as u64,
                false,
                strip_ansi,
                AnsiState::default(),
            );
            *emitted = t_end;
            if self.selection.should_stop_early() {
                self.finish_block_ansi(block_base + *emitted as u64);
                return true;
            }
        }
        push_tail_context_lines(
            &mut self.selection.preceding,
            complete,
            block_base,
            *emitted,
            until,
            strip_ansi,
        );
        false
    }

    fn scan_utf8_block(
        &mut self,
        complete: &[u8],
        stripped: Option<&str>,
        block_base: u64,
        re: &Regex,
        prefilter: &Regex,
    ) -> Option<(usize, bool)> {
        let complete_len = complete.len();
        let strip_ansi = stripped.is_some();
        let search_str = match stripped {
            Some(s) => s,
            None => std::str::from_utf8(complete).ok()?,
        };
        let search_bytes = search_str.as_bytes();
        let search_len = search_bytes.len();
        let (mut search_pos, mut mapped_s, mut mapped_r, mut emitted) = (0, 0, 0, 0);

        while search_pos < search_len
            && let Some(m) = prefilter.find_at(search_str, search_pos)
        {
            if m.start() >= search_len {
                break;
            }
            let s_start = memchr::memrchr(b'\n', &search_bytes[..m.start()]).map_or(0, |i| i + 1);
            let s_end = memchr::memchr(b'\n', &search_bytes[m.start()..])
                .map_or(search_len, |r| m.start() + r + 1);
            search_pos = s_end;
            if !re.is_match(strip_line_ending(&search_str[s_start..s_end])) {
                continue;
            }
            let (l_rel_start, l_rel_end) = if strip_ansi {
                let skip = memchr::memchr_iter(b'\n', &search_bytes[mapped_s..s_start]).count();
                if skip > 0 {
                    mapped_r +=
                        memchr::memchr_iter(b'\n', &complete[mapped_r..]).nth(skip - 1)? + 1;
                }
                let r_end = memchr::memchr(b'\n', &complete[mapped_r..])
                    .map_or(complete_len, |r| mapped_r + r + 1);
                let pair = (mapped_r, r_end);
                (mapped_s, mapped_r) = (s_end, r_end);
                pair
            } else {
                (s_start, s_end)
            };

            if self.flush_block_gap(complete, block_base, &mut emitted, l_rel_start, strip_ansi) {
                return Some((emitted, true));
            }
            self.selection.collect_raw(
                &complete[l_rel_start..l_rel_end],
                block_base + l_rel_start as u64,
                block_base + l_rel_end as u64,
                true,
                strip_ansi,
                AnsiState::default(),
            );
            emitted = l_rel_end;
            if self.selection.should_stop_early() {
                self.finish_block_ansi(block_base + emitted as u64);
                return Some((emitted, true));
            }
        }
        if self.flush_block_gap(complete, block_base, &mut emitted, complete_len, strip_ansi) {
            return Some((emitted, true));
        }
        self.finish_block_ansi(block_base + complete_len as u64);
        Some((complete_len, false))
    }
}

/// Retained tail lines from a single `from_end` scan so default-snapshot screen fitting can
/// re-render smaller `tail_bytes` budgets purely in memory without rescanning the log.
pub struct TailSelectionSnapshot {
    kept_lines: Vec<DecodedLine>,
    base: LineSelectResult,
    binary_override: bool,
    strip_ansi: bool,
    total_bytes: u64,
}

impl TailSelectionSnapshot {
    /// Re-render the retained tail lines under a smaller `tail_bytes` budget with identical
    /// clipping, byte-offset alignment, and binary-placeholder semantics to `select_log_lines`.
    pub fn render_for_tail_bytes(&self, tail_bytes: usize) -> LineSelectResult {
        if self.binary_override {
            return self.base.clone();
        }
        let limit = tail_bytes.clamp(1, OUTPUT_CAP_BYTES);
        let mut kept: VecDeque<(&str, u64, usize, bool)> =
            VecDeque::with_capacity(self.kept_lines.len());
        let (mut bytes, mut clipped) = (0usize, self.base.selection_truncated);

        for line in &self.kept_lines {
            let (vis_from, size, head_clipped) = line.clip_tail_to_limit(limit);
            clipped |= head_clipped;
            while !kept.is_empty() && bytes + size > limit {
                if let Some((_, _, old_size, _)) = kept.pop_front() {
                    bytes = bytes.saturating_sub(old_size);
                }
                clipped = true;
            }
            kept.push_back((
                &line.visible.text[vis_from..],
                line.start,
                size,
                head_clipped,
            ));
            bytes += size;
        }

        let clipped_line_start = kept.front().and_then(|&(_, s, _, hc)| hc.then_some(s));
        let mut text: String = kept.into_iter().map(|(s, ..)| s).collect();
        let mut selection_truncated = clipped;
        if self.strip_ansi
            && let Some(report) = detect_binary_decoded_text(&text)
        {
            text = format_binary_placeholder(self.total_bytes, report);
            selection_truncated = true;
        }
        LineSelectResult {
            text,
            selection_truncated,
            clipped_line_start,
            ..self.base.clone()
        }
    }
}

/// Select and filter complete lines from `channel` according to `params`.
pub fn select_log_lines(channel: &OutputChannel, params: &LineSelectParams) -> LineSelectResult {
    select_log_lines_with_fallback(channel, params, legacy_fallback_encoding())
}

/// Select complete lines and also retain the final `from_end` tail lines for in-memory re-fitting.
pub fn select_log_lines_with_snapshot(
    channel: &OutputChannel,
    params: &LineSelectParams,
) -> (LineSelectResult, Option<TailSelectionSnapshot>) {
    select_log_lines_inner(channel, params, legacy_fallback_encoding(), true)
}

pub fn select_log_lines_with_fallback(
    channel: &OutputChannel,
    params: &LineSelectParams,
    fallback: &'static Encoding,
) -> LineSelectResult {
    select_log_lines_inner(channel, params, fallback, false).0
}

fn select_log_lines_inner(
    channel: &OutputChannel,
    params: &LineSelectParams,
    fallback: &'static Encoding,
    capture_snapshot: bool,
) -> (LineSelectResult, Option<TailSelectionSnapshot>) {
    let limit = params
        .tail_bytes
        .unwrap_or_else(configured_preview_bytes)
        .clamp(1, OUTPUT_CAP_BYTES);
    let from_end =
        params.tail_lines.is_some() || (params.tail_bytes.is_some() && params.offset.is_none());
    let context = if params.filter_regex.is_some() {
        params.context_lines
    } else {
        0
    };
    let max_matches = if params.filter_regex.is_some() && params.max_matches > 0 {
        params.max_matches
    } else {
        usize::MAX
    };

    let encoding = channel.encoding();
    let total_bytes = channel.total_bytes();
    if params.strip_ansi
        && total_bytes > 0
        && let Some(report) =
            detect_binary_stream(&channel.memory_head_range(0, BINARY_PROBE_BYTES), encoding)
    {
        let res = LineSelectResult {
            text: format_binary_placeholder(total_bytes, report),
            offset: params.offset.unwrap_or(0).min(total_bytes),
            next_offset: total_bytes,
            match_count: 0,
            selection_truncated: true,
            long_lines_skipped: 0,
            clipped_line_start: None,
            spill_error: channel.spill_error(),
        };
        let snap = (capture_snapshot && from_end).then(|| TailSelectionSnapshot {
            kept_lines: Vec::new(),
            base: res.clone(),
            binary_override: true,
            strip_ansi: params.strip_ansi,
            total_bytes,
        });
        return (res, snap);
    }
    let wide = encoding == StreamEncoding::Utf16Le;
    let unit = if wide { 2usize } else { 1usize };

    let mut reader = RawReader::new(channel);
    let end = reader.readable();
    let is_eof = channel.is_finished() && end == channel.total_bytes();

    let start = match params.tail_lines {
        Some(n) => find_tail_lines_start(&mut reader, end, n, wide),
        None => params.offset.unwrap_or(0),
    };
    let scan_start = if context > 0 && start > 0 && start < end && params.tail_lines.is_none() {
        find_tail_lines_start(&mut reader, start, context + 1, wide)
    } else {
        start
    };

    let (mut line_start, mut cursor, mut skipping) = if scan_start > 0 && scan_start <= end {
        rewind_to_line_start(&mut reader, scan_start, wide)
    } else {
        (scan_start, scan_start, false)
    };

    let block_prefilter = params
        .filter_regex
        .as_ref()
        .and_then(BlockPrefilter::from_regex);
    let mut ctx = LineScanCtx {
        channel,
        selection: SelectionState {
            params,
            encoding,
            fallback,
            wide,
            limit,
            from_end,
            context,
            max_matches,
            start,
            aligned_start: start,
            output: VecDeque::new(),
            retained: VecDeque::new(),
            kept_lines: (capture_snapshot && from_end).then(VecDeque::new),
            preceding: PrecedingRing::new(context),
            match_starts: VecDeque::new(),
            bytes: 0,
            match_count: 0,
            trailing: 0,
            last_end: None,
            clipped: false,
            resume_at: None,
            limited_match_start: None,
        },
        long_lines_skipped: 0,
        ansi_state: AnsiState::default(),
        ansi_offset: None,
        first_ansi_offset: channel.first_ansi_offset(),
        ansi_scratch: String::new(),
        ansi_block_buf: String::new(),
        gb_scratch: String::new(),
        gb_block_decoded: String::new(),
    };

    let max_raw_line = 4 * MAX_REGEX_LINE + 8;
    let mut line_buf: Vec<u8> = Vec::new();
    let mut line_raw_len = 0usize;
    let mut stop_early = false;
    let chunk_cap = (end.saturating_sub(cursor) as usize).clamp(1, SCAN_CHUNK_BYTES);
    let mut raw_chunk = vec![0u8; chunk_cap];

    'scan: while cursor < end {
        let want = (end - cursor).min(raw_chunk.len() as u64) as usize;
        let got = reader.read_slice(cursor, &mut raw_chunk[..want]);
        let effective_end = end.min(reader.readable());
        if got == 0 {
            break;
        }
        let mut len = got.min(effective_end.saturating_sub(cursor) as usize);
        if wide && !(is_eof && cursor + len as u64 == effective_end) {
            len -= len % 2;
        }
        if len == 0 {
            break;
        }
        let bytes = &raw_chunk[..len];
        let mut pos = 0usize;

        if let (Some(re), Some(pf)) = (params.filter_regex.as_ref(), block_prefilter.as_ref())
            && !wide
            && !skipping
            && line_buf.is_empty()
            && line_start >= ctx.selection.start
            && ctx.selection.trailing == 0
            && !(line_start == 0 && encoding == StreamEncoding::Auto && starts_with_utf8_bom(bytes))
            && let Some(last_nl) = memchr::memrchr(b'\n', bytes)
            && let Some((consumed, stopped)) =
                ctx.try_scan_block_fast(&bytes[..last_nl + 1], cursor, re, pf)
        {
            pos = consumed;
            cursor += consumed as u64;
            line_start = cursor;
            if stopped {
                stop_early = true;
                break 'scan;
            }
        }

        while pos < len {
            let lf = newline_forward(bytes, pos, wide);
            let next = lf.map_or(len, |idx| idx + unit);
            let seg = &bytes[pos..next];
            line_raw_len += seg.len();
            cursor += seg.len() as u64;
            pos = next;
            if line_raw_len > max_raw_line {
                skipping = true;
                line_buf.clear();
            } else if !skipping && !(lf.is_some() && line_buf.is_empty()) {
                line_buf.extend_from_slice(seg);
            }
            if lf.is_some() {
                let (l_start, l_end, was_skipping) = (line_start, cursor, skipping);
                (line_start, line_raw_len, skipping) = (l_end, 0, false);
                let slice = if !was_skipping && line_buf.is_empty() {
                    seg
                } else {
                    &line_buf
                };
                stop_early = ctx.emit_line(slice, l_start, l_end, was_skipping);
                line_buf.clear();
                if stop_early {
                    break 'scan;
                }
            }
        }
        if cursor >= effective_end {
            break;
        }
    }

    if !stop_early && is_eof && cursor == reader.readable() && line_raw_len > 0 {
        let (l_start, l_end, was_skipping) = (line_start, cursor, skipping);
        line_start = l_end;
        let _ = ctx.emit_line(&line_buf, l_start, l_end, was_skipping);
        line_buf.clear();
    }

    let sel = ctx.selection;
    let next = sel
        .resume_at
        .unwrap_or_else(|| match sel.limited_match_start {
            None => line_start,
            Some(lim) => sel.last_end.unwrap_or(0).max(lim),
        });
    let missing_bytes = channel.is_finished() && reader.readable() < channel.total_bytes();
    let clipped_line_start = sel
        .retained
        .front()
        .and_then(|r| r.head_clipped.then_some(r.start));
    let match_count = if params.filter_regex.is_some() {
        sel.match_count
    } else {
        0
    };
    let mut text: String = sel.output.into_iter().collect();
    let mut selection_truncated = sel.clipped
        || missing_bytes
        || channel.log_truncated()
        || ctx.long_lines_skipped > 0
        || reader.error().is_some();
    if params.strip_ansi
        && let Some(report) = detect_binary_decoded_text(&text)
    {
        text = format_binary_placeholder(channel.total_bytes(), report);
        selection_truncated = true;
    }

    let offset = sel.aligned_start;
    let res = LineSelectResult {
        text,
        offset,
        next_offset: offset.max(next),
        match_count,
        selection_truncated,
        long_lines_skipped: ctx.long_lines_skipped,
        clipped_line_start,
        spill_error: reader.into_error(),
    };
    let snapshot = sel.kept_lines.map(|kept| TailSelectionSnapshot {
        kept_lines: kept.into_iter().collect(),
        base: LineSelectResult {
            text: String::new(),
            ..res.clone()
        },
        binary_override: false,
        strip_ansi: params.strip_ansi,
        total_bytes: channel.total_bytes(),
    });
    (res, snapshot)
}

#[cfg(test)]
#[path = "log_lines_tests.rs"]
mod tests;
