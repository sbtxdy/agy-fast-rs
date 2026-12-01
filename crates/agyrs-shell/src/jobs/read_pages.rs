//! Selected page rendering for `log_read` and `job_wait`: regex and `tail_lines` line selection.

use crate::jobs::read::ReadJobRequest;
use crate::jobs::service::{ReadTarget, SelectedPages, SelectedStreamPage, StreamSelection};
use crate::output::{LineSelectParams, OutputChannel, select_log_lines};
use regex::Regex;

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
