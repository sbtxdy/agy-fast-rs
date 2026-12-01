//! Complete-line scanner, RE2-equivalent regex filtering, context deduplication,
//! tail selection, and `clipped_line_start` tracking for `log_read` and `exec`.

use crate::output::ansi::{AnsiState, has_ansi_introducer, strip_ansi_into};
use crate::output::channel::OutputChannel;
use crate::output::encoding::{
    StreamEncoding, decode_bytes_with_fallback, legacy_fallback_encoding, starts_with_utf8_bom,
};
use crate::output::line_scan::{RawReader, newline_forward, rewind_to_line_start, strip_line_ending};
use crate::output::log_lines_fast::{
    BlockPrefilter, DecodeSpec, DecodedLine, PrecedingRing, SCAN_CHUNK_BYTES, find_tail_lines_start,
    next_char_index, no_overlong_lines, push_tail_context_lines,
};
pub use crate::output::log_lines_fast::{LineSelectParams, LineSelectResult, compile_log_pattern};
use crate::output::window_read::ansi_state_at_with_fallback;
use crate::shared::limits::{MAX_REGEX_LINE, OUTPUT_CAP_BYTES};
use crate::shared::settings::configured_preview_bytes;
use encoding_rs::{Encoding, GB18030};
use regex::Regex;
use std::borrow::Cow;
use std::collections::VecDeque;

struct RetainedLine {
    start: u64,
    size: usize,
    head_clipped: bool,
}

struct SelectionState<'a> {
    params: &'a LineSelectParams,
    encoding: StreamEncoding,
    fallback: &'static Encoding,
    wide: bool,
    limit: usize,
    from_end: bool,
    context: usize,
    max_matches: usize,
    start: u64,
    aligned_start: u64,
    output: VecDeque<String>,
    retained: VecDeque<RetainedLine>,
    preceding: PrecedingRing,
    match_starts: VecDeque<u64>,
    bytes: usize,
    match_count: usize,
    trailing: usize,
    last_end: Option<u64>,
    clipped: bool,
    resume_at: Option<u64>,
    limited_match_start: Option<u64>,
}

impl<'a> SelectionState<'a> {
    fn discard_first(&mut self) {
        if let Some(first) = self.retained.pop_front() {
            self.bytes = self.bytes.saturating_sub(first.size);
        }
        self.output.pop_front();
        self.clipped = true;
    }

    fn should_stop_early(&self) -> bool {
        !self.from_end
            && (self.resume_at.is_some() || (self.limited_match_start.is_some() && self.trailing == 0))
    }

    fn decode_spec(&self) -> DecodeSpec {
        DecodeSpec {
            encoding: self.encoding,
            fallback: self.fallback,
            wide: self.wide,
        }
    }

    fn materialize_pending(&self, idx: usize) -> DecodedLine {
        let p = self.preceding.get(idx);
        let mut line = DecodedLine::from_raw(
            &p.raw,
            p.start,
            p.end,
            self.decode_spec(),
            p.strip_ansi_line,
            p.ansi_before,
        );
        line.align_to_start(self.start);
        line
    }

    fn append_line(&mut self, line: &DecodedLine) -> bool {
        if self.last_end.is_some_and(|le| line.end <= le) {
            return false;
        }
        let mut from = line.from;
        let mut begin = line.begin;

        if self.from_end {
            self.last_end = Some(line.end);
            let mut head_clipped = false;
            if line.end.saturating_sub(begin) > self.limit as u64 {
                let wanted = line.end - self.limit as u64;
                from = line.index_at_byte(wanted);
                let next = next_char_index(&line.raw_line, from);
                if line.byte_at(from) < wanted && next < line.raw_line.len() {
                    from = next;
                }
                begin = if from > 0 { line.byte_at(from) } else { line.start };
                if begin > line.begin {
                    self.clipped = true;
                    head_clipped = true;
                }
            }
            let size = line.end.saturating_sub(begin) as usize;
            while !self.retained.is_empty() && self.bytes + size > self.limit {
                self.discard_first();
            }
            let vis_from = line.visible.visible_at_source(from);
            self.output.push_back(line.visible.text[vis_from..].to_string());
            self.retained.push_back(RetainedLine {
                start: line.start,
                size,
                head_clipped,
            });
            self.bytes += size;
            return true;
        }

        if self.resume_at.is_some()
            || (self.bytes > 0 && line.end.saturating_sub(begin) > (self.limit - self.bytes) as u64)
        {
            self.resume_at.get_or_insert(begin);
            self.clipped = true;
            return false;
        }

        self.last_end = Some(line.end);
        let mut to = line.raw_line.len();
        if line.end.saturating_sub(begin) > (self.limit - self.bytes) as u64 {
            let target = begin + (self.limit - self.bytes) as u64;
            to = next_char_index(&line.raw_line, from).max(line.index_at_byte(target));
            if to < line.raw_line.len() {
                self.resume_at.get_or_insert(line.byte_at(to));
                self.clipped = true;
            }
        }
        let vis_from = line.visible.visible_at_source(from);
        let vis_to = line.visible.visible_at_source(to);
        self.output
            .push_back(line.visible.text[vis_from..vis_to].to_string());
        self.bytes += line.byte_at(to).saturating_sub(begin) as usize;
        true
    }

    fn flush_preceding(&mut self) {
        for i in 0..self.preceding.len {
            if self.last_end.is_some_and(|le| self.preceding.get(i).end <= le) {
                continue;
            }
            let prev = self.materialize_pending(i);
            self.append_line(&prev);
        }
    }

    fn collect_raw(
        &mut self,
        raw_slice: &[u8],
        l_start: u64,
        l_end: u64,
        matched: bool,
        strip_ansi_line: bool,
        ansi_before: AnsiState,
    ) {
        let crosses_start = l_start < self.start && l_end > self.start;
        if !matched && self.trailing == 0 && !crosses_start {
            if self.context > 0 {
                self.preceding
                    .push(raw_slice, l_start, l_end, ansi_before, strip_ansi_line);
            }
            return;
        }

        let mut line = DecodedLine::from_raw(
            raw_slice,
            l_start,
            l_end,
            self.decode_spec(),
            strip_ansi_line,
            ansi_before,
        );
        line.align_to_start(self.start);
        if line.start <= self.start {
            self.aligned_start = line.begin;
        }

        if matched {
            if self.from_end {
                self.match_count += 1;
                if self.params.filter_regex.is_some() && self.max_matches < usize::MAX {
                    let block_start = self.preceding.front().map_or(line.start, |p| p.start);
                    self.match_starts.push_back(block_start);
                    if self.match_starts.len() > self.max_matches {
                        self.clipped = true;
                        self.match_starts.pop_front();
                        if let Some(&keep_from) = self.match_starts.front() {
                            while self.retained.front().is_some_and(|r| r.start < keep_from) {
                                self.discard_first();
                            }
                        }
                    }
                }
                self.flush_preceding();
                self.append_line(&line);
                self.trailing = self.context;
            } else if self.params.filter_regex.is_none() || self.match_count < self.max_matches {
                self.flush_preceding();
                if self.append_line(&line) {
                    self.match_count += 1;
                    self.trailing = self.context;
                }
            } else {
                if self.limited_match_start.is_none() {
                    let lim = if let Some(front) = self.preceding.front() {
                        if front.start < self.start {
                            self.materialize_pending(0).begin
                        } else {
                            front.start
                        }
                    } else {
                        line.begin
                    };
                    self.limited_match_start = Some(lim);
                }
                self.clipped = true;
                self.trailing = 0;
                return;
            }
        } else if self.trailing > 0 {
            self.append_line(&line);
            self.trailing -= 1;
        }

        if self.context > 0 {
            self.preceding
                .push(raw_slice, l_start, l_end, ansi_before, strip_ansi_line);
        }
    }
}

struct LineScanCtx<'a> {
    channel: &'a OutputChannel,
    selection: SelectionState<'a>,
    long_lines_skipped: usize,
    ansi_state: AnsiState,
    ansi_offset: Option<u64>,
    first_ansi_offset: Option<u64>,
    ansi_scratch: String,
    gb_scratch: String,
    gb_block_decoded: String,
}

impl<'a> LineScanCtx<'a> {
    fn emit_line(&mut self, raw_slice: &[u8], l_start: u64, l_end: u64, was_skipping: bool) -> bool {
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
                self.gb_scratch.clear();
                let mut dec = GB18030.new_decoder_without_bom_handling();
                let cap = dec
                    .max_utf8_buffer_length(raw_slice.len())
                    .unwrap_or(raw_slice.len().saturating_mul(3));
                self.gb_scratch.reserve(cap);
                let _ = dec.decode_to_string(raw_slice, &mut self.gb_scratch, true);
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
                    strip_ansi_into(decoded.as_ref(), &mut self.ansi_state, &mut self.ansi_scratch);
                    used_ansi_scratch = true;
                }
                self.ansi_offset = Some(l_end);
            } else {
                self.ansi_offset = Some(l_end);
            }
        }

        let matched = match self.selection.params.filter_regex.as_ref() {
            Some(re) => {
                if used_ansi_scratch {
                    re.is_match(strip_line_ending(&self.ansi_scratch))
                } else {
                    re.is_match(body)
                }
            }
            None => true,
        };

        if l_end <= self.selection.start {
            if matched {
                self.selection.trailing = self.selection.context;
            } else if self.selection.trailing > 0 {
                self.selection.trailing -= 1;
            }
            return false;
        }

        self.selection
            .collect_raw(raw_slice, l_start, l_end, matched, strip_ansi_line, ansi_before);
        self.selection.should_stop_early()
    }

    /// Block-level SIMD regex fast path over complete LF-terminated bytes; returns `Some((consumed, stopped))`.
    fn try_scan_block_fast(
        &mut self,
        complete: &[u8],
        block_base: u64,
        re: &Regex,
        pf: &BlockPrefilter,
    ) -> Option<(usize, bool)> {
        let complete_len = complete.len();
        let block_end = block_base + complete_len as u64;
        let ansi_free =
            !self.selection.params.strip_ansi || self.first_ansi_offset.is_none_or(|off| block_end <= off);
        if !ansi_free || !no_overlong_lines(complete) {
            return None;
        }
        let prefilter = pf.pick_for_bytes(complete)?;

        match self.selection.encoding {
            StreamEncoding::Auto => {
                let block_str = std::str::from_utf8(complete).ok()?;
                let mut search_pos = 0usize;
                let mut emitted_up_to = 0usize;
                while let Some(m) = prefilter.find_at(block_str, search_pos) {
                    let l_rel_start = memchr::memrchr(b'\n', &complete[..m.start()]).map_or(0, |i| i + 1);
                    let l_rel_end = memchr::memchr(b'\n', &complete[m.start()..])
                        .map_or(complete_len, |r| m.start() + r + 1);
                    search_pos = l_rel_end;
                    if !re.is_match(strip_line_ending(&block_str[l_rel_start..l_rel_end])) {
                        continue;
                    }
                    while self.selection.trailing > 0 && emitted_up_to < l_rel_start {
                        let t_end = memchr::memchr(b'\n', &complete[emitted_up_to..l_rel_start])
                            .map_or(l_rel_start, |r| emitted_up_to + r + 1);
                        self.selection.collect_raw(
                            &complete[emitted_up_to..t_end],
                            block_base + emitted_up_to as u64,
                            block_base + t_end as u64,
                            false,
                            false,
                            AnsiState::default(),
                        );
                        emitted_up_to = t_end;
                        if self.selection.should_stop_early() {
                            return Some((emitted_up_to, true));
                        }
                    }
                    push_tail_context_lines(
                        &mut self.selection.preceding,
                        complete,
                        block_base,
                        emitted_up_to,
                        l_rel_start,
                    );
                    self.selection.collect_raw(
                        &complete[l_rel_start..l_rel_end],
                        block_base + l_rel_start as u64,
                        block_base + l_rel_end as u64,
                        true,
                        false,
                        AnsiState::default(),
                    );
                    emitted_up_to = l_rel_end;
                    if self.selection.should_stop_early() {
                        return Some((emitted_up_to, true));
                    }
                }
                while self.selection.trailing > 0 && emitted_up_to < complete_len {
                    let t_end = memchr::memchr(b'\n', &complete[emitted_up_to..complete_len])
                        .map_or(complete_len, |r| emitted_up_to + r + 1);
                    self.selection.collect_raw(
                        &complete[emitted_up_to..t_end],
                        block_base + emitted_up_to as u64,
                        block_base + t_end as u64,
                        false,
                        false,
                        AnsiState::default(),
                    );
                    emitted_up_to = t_end;
                    if self.selection.should_stop_early() {
                        return Some((emitted_up_to, true));
                    }
                }
                push_tail_context_lines(
                    &mut self.selection.preceding,
                    complete,
                    block_base,
                    emitted_up_to,
                    complete_len,
                );
                if self.selection.params.strip_ansi {
                    self.ansi_offset = Some(block_end);
                }
                Some((complete_len, false))
            }
            StreamEncoding::Gb18030 => {
                self.gb_block_decoded.clear();
                let mut dec = GB18030.new_decoder_without_bom_handling();
                let cap = dec
                    .max_utf8_buffer_length(complete_len)
                    .unwrap_or(complete_len.saturating_mul(3));
                self.gb_block_decoded.reserve(cap);
                let _ = dec.decode_to_string(complete, &mut self.gb_block_decoded, true);
                if prefilter.is_match(&self.gb_block_decoded) {
                    return None;
                }
                push_tail_context_lines(
                    &mut self.selection.preceding,
                    complete,
                    block_base,
                    0,
                    complete_len,
                );
                if self.selection.params.strip_ansi {
                    self.ansi_offset = Some(block_end);
                }
                Some((complete_len, false))
            }
            StreamEncoding::Utf16Le => None,
        }
    }
}

/// Select and filter complete lines from `channel` according to `params`.
pub fn select_log_lines(channel: &OutputChannel, params: &LineSelectParams) -> LineSelectResult {
    select_log_lines_with_fallback(channel, params, legacy_fallback_encoding())
}

pub fn select_log_lines_with_fallback(
    channel: &OutputChannel,
    params: &LineSelectParams,
    fallback: &'static Encoding,
) -> LineSelectResult {
    let limit = params
        .tail_bytes
        .unwrap_or_else(configured_preview_bytes)
        .clamp(1, OUTPUT_CAP_BYTES);
    let from_end = params.tail_lines.is_some() || (params.tail_bytes.is_some() && params.offset.is_none());
    let context = if params.filter_regex.is_some() {
        params.context_lines
    } else {
        0
    };
    let max_matches = if params.filter_regex.is_some() {
        if params.max_matches == 0 {
            usize::MAX
        } else {
            params.max_matches
        }
    } else {
        usize::MAX
    };

    let encoding = channel.encoding();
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

    let (mut line_start, mut cursor, mut skipping) = if scan_start == 0 {
        (0u64, 0u64, false)
    } else if scan_start <= end {
        rewind_to_line_start(&mut reader, scan_start, wide)
    } else {
        (scan_start, scan_start, false)
    };

    let block_prefilter = params.filter_regex.as_ref().and_then(BlockPrefilter::from_regex);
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
            && let Some((consumed, stopped)) = ctx.try_scan_block_fast(&bytes[..last_nl + 1], cursor, re, pf)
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
            let next = match lf {
                Some(idx) => idx + unit,
                None => len,
            };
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
        let l_start = line_start;
        let l_end = cursor;
        let was_skipping = skipping;
        line_start = l_end;
        let _ = ctx.emit_line(&line_buf, l_start, l_end, was_skipping);
        line_buf.clear();
    }

    let next = ctx
        .selection
        .resume_at
        .unwrap_or_else(|| match ctx.selection.limited_match_start {
            None => line_start,
            Some(lim) => ctx.selection.last_end.unwrap_or(0).max(lim),
        });
    let missing_bytes = channel.is_finished() && reader.readable() < channel.total_bytes();
    let clipped_line_start = ctx
        .selection
        .retained
        .front()
        .and_then(|r| if r.head_clipped { Some(r.start) } else { None });
    let match_count = if params.filter_regex.is_some() {
        ctx.selection.match_count
    } else {
        0
    };
    let text: String = ctx.selection.output.into_iter().collect();
    let selection_truncated = ctx.selection.clipped
        || missing_bytes
        || channel.log_truncated()
        || ctx.long_lines_skipped > 0
        || reader.error().is_some();

    LineSelectResult {
        text,
        offset: ctx.selection.aligned_start,
        next_offset: ctx.selection.aligned_start.max(next),
        match_count,
        selection_truncated,
        long_lines_skipped: ctx.long_lines_skipped,
        clipped_line_start,
        spill_error: reader.into_error(),
    }
}

#[cfg(test)]
#[path = "log_lines_tests.rs"]
mod tests;
