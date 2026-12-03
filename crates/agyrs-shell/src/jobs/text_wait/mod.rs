//! Event-driven text readiness waiter supporting streaming literal & complete-line RE2 regex
//! matching, inline `abort_on_text` dual-stream arbitration, ANSI stripping with exact raw-byte
//! cursor mapping, and lossless `search_resume`.

mod error_abort;
mod scanner;

use crate::jobs::registry::{JobRecord, OutputSnapshot, wait_for_job_event_since};
use crate::jobs::service::StreamSelection;
use crate::output::{OutputChannel, compile_log_pattern, legacy_fallback_encoding};
use encoding_rs::Encoding;
use error_abort::{AbortEngine, AbortHit, AbortQuery, error_abort_regex};
use regex::{Regex, RegexBuilder};
use scanner::{LiteralStreamState, PageCfg, RegexLineState, utf16_len};
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

fn is_false(v: &bool) -> bool {
    !*v
}

fn is_zero_usize(v: &usize) -> bool {
    *v == 0
}

/// Shared execution parameters for text and port readiness waiters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WaitOptions {
    pub offset_bytes: Option<u64>,
    pub stderr_offset_bytes: Option<u64>,
    pub strip_ansi: bool,
    pub wait_ms: u64,
}

impl Default for WaitOptions {
    fn default() -> Self {
        Self {
            offset_bytes: None,
            stderr_offset_bytes: None,
            strip_ansi: true,
            wait_ms: 0,
        }
    }
}

/// Specification for waiting on a literal or RE2 regex text marker in job output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadyTextSpec {
    pub pattern: String,
    #[serde(default)]
    pub is_regex: bool,
    #[serde(default)]
    pub case_insensitive: bool,
    #[serde(default)]
    pub line_end: Option<bool>,
    #[serde(default)]
    pub stream: StreamSelection,
    #[serde(default)]
    pub abort_on_text: Vec<String>,
    #[serde(default)]
    pub abort_on_error: bool,
}

/// Matched text observation with exact raw-byte continuation cursor and bounded line context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TextMatch {
    pub stream: &'static str,
    pub next_offset: u64,
    pub text: String,
    pub line: String,
    #[serde(skip_serializing_if = "is_false")]
    pub line_truncated: bool,
}

/// Exact raw-byte resume cursors for searched streams returned on timeout or cancellation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchResume {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr_offset_bytes: Option<u64>,
}

impl SearchResume {
    pub fn is_empty(&self) -> bool {
        self.offset_bytes.is_none() && self.stderr_offset_bytes.is_none()
    }

    pub(crate) fn is_absent(sr: &Option<Self>) -> bool {
        sr.as_ref().is_none_or(Self::is_empty)
    }
}

/// Outcome of a text readiness or abort-marker search.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TextWaitOutcome {
    pub wait_reason: &'static str,
    #[serde(rename = "match")]
    pub matched: Option<TextMatch>,
    #[serde(skip_serializing_if = "is_zero_usize")]
    pub long_lines_skipped: usize,
    #[serde(skip_serializing_if = "SearchResume::is_absent")]
    pub search_resume: Option<SearchResume>,
}

/// Wait for `spec` (and optional `spec.abort_on_text`) on `job` using event-driven notifications.
pub async fn wait_for_text(
    job: &JobRecord,
    spec: &ReadyTextSpec,
    precompiled_regex: Option<&Regex>,
    opts: &WaitOptions,
    cancel: CancellationToken,
) -> TextWaitOutcome {
    let compiled_regex = if spec.is_regex && precompiled_regex.is_none() {
        Some(
            compile_log_pattern(&spec.pattern, spec.case_insensitive)
                .expect("ready.text regex must be validated before wait_for_text"),
        )
    } else {
        None
    };
    let ready_matcher = if spec.is_regex {
        let re = precompiled_regex
            .or(compiled_regex.as_ref())
            .expect("regex must be present");
        TextMatcher::Regex(re)
    } else {
        TextMatcher::Literal(LiteralFinder::new(
            std::slice::from_ref(&spec.pattern),
            spec.case_insensitive,
        ))
    };
    let abort_finder = (!spec.abort_on_text.is_empty())
        .then(|| LiteralFinder::new(&spec.abort_on_text, spec.case_insensitive));
    let abort = AbortQuery {
        literals: abort_finder.as_ref(),
        error_regex: spec.abort_on_error.then(error_abort_regex),
    };

    let plan = WaitPlan {
        ready_stream: Some(spec.stream),
        abort_stream: abort.is_active().then_some(StreamSelection::Both),
        query: ScanQuery {
            ready: Some(&ready_matcher),
            ready_line_end: spec.line_end,
            abort,
            strip_ansi: opts.strip_ansi,
            fallback: legacy_fallback_encoding(),
        },
    };
    run_wait_loop(job, &plan, opts, cancel).await
}

fn build_abort_plan<'a>(
    abort_finder: Option<&'a LiteralFinder>,
    abort_on_error: bool,
    stream: StreamSelection,
    opts: &WaitOptions,
) -> WaitPlan<'a> {
    let abort = AbortQuery {
        literals: abort_finder,
        error_regex: abort_on_error.then(error_abort_regex),
    };
    WaitPlan {
        ready_stream: None,
        abort_stream: abort.is_active().then_some(stream),
        query: ScanQuery {
            ready: None,
            ready_line_end: Some(false),
            abort,
            strip_ansi: opts.strip_ansi,
            fallback: legacy_fallback_encoding(),
        },
    }
}

/// Run an abort-only scan (`abort_on_text` and/or `abort_on_error`) over `job`.
pub(crate) async fn wait_for_abort(
    job: &JobRecord,
    needles: &[String],
    abort_on_error: bool,
    stream: StreamSelection,
    case_insensitive: bool,
    opts: &WaitOptions,
    cancel: CancellationToken,
) -> TextWaitOutcome {
    let abort_finder = (!needles.is_empty()).then(|| LiteralFinder::new(needles, case_insensitive));
    let plan = build_abort_plan(abort_finder.as_ref(), abort_on_error, stream, opts);
    run_wait_loop(job, &plan, opts, cancel).await
}

/// Non-blocking drain of already-buffered bytes on `job` looking for abort signals.
pub(crate) fn drain_buffered_abort(
    job: &JobRecord,
    needles: &[String],
    abort_on_error: bool,
    stream: StreamSelection,
    case_insensitive: bool,
    opts: &WaitOptions,
) -> Option<(TextMatch, &'static str)> {
    let abort_finder = (!needles.is_empty()).then(|| LiteralFinder::new(needles, case_insensitive));
    let plan = build_abort_plan(abort_finder.as_ref(), abort_on_error, stream, opts);
    plan.abort_stream?;
    let page_cfg = PageCfg {
        strip_ansi: plan.query.strip_ansi,
        fallback: plan.query.fallback,
        limit: None,
    };
    let mut scanners = build_scanners(job, &plan, opts);
    for scanner in &mut scanners {
        if let Some(hit) = scanner.drain_buffered_abort(&plan.query, page_cfg) {
            return Some((hit.matched, hit.reason));
        }
    }
    None
}

trait WaitTarget {
    fn stdout(&self) -> &OutputChannel;
    fn stderr(&self) -> &OutputChannel;
    fn merge_stderr(&self) -> bool;
    fn is_running(&self) -> bool;
    fn wait_event(
        &self,
        wait_ms: u64,
        cancel: &CancellationToken,
        observed: OutputSnapshot,
    ) -> impl Future<Output = ()> + Send;
}

impl WaitTarget for JobRecord {
    fn stdout(&self) -> &OutputChannel {
        self.handle.stdout()
    }

    fn stderr(&self) -> &OutputChannel {
        self.handle.stderr()
    }

    fn merge_stderr(&self) -> bool {
        self.handle.merge_stderr()
    }

    fn is_running(&self) -> bool {
        JobRecord::is_running(self)
    }

    fn wait_event(
        &self,
        wait_ms: u64,
        cancel: &CancellationToken,
        observed: OutputSnapshot,
    ) -> impl Future<Output = ()> + Send {
        wait_for_job_event_since(self, wait_ms, cancel, Some(observed))
    }
}

enum LiteralFinderKind {
    CaseSensitive(Vec<String>),
    CaseInsensitive(Regex),
}

struct LiteralFinder {
    kind: LiteralFinderKind,
    max_utf16: usize,
}

impl LiteralFinder {
    fn new(needles: &[String], case_insensitive: bool) -> Self {
        let raw_max = needles
            .iter()
            .map(|n| utf16_len(n))
            .max()
            .unwrap_or(1)
            .max(1);
        if case_insensitive {
            let expr = needles
                .iter()
                .map(|n| regex::escape(n))
                .collect::<Vec<_>>()
                .join("|");
            let re = RegexBuilder::new(&expr)
                .case_insensitive(true)
                .build()
                .expect("escaped literal alternation must compile");
            Self {
                kind: LiteralFinderKind::CaseInsensitive(re),
                // Allow for Unicode case-folding length expansion across chunk boundaries.
                max_utf16: raw_max.saturating_mul(3),
            }
        } else {
            Self {
                kind: LiteralFinderKind::CaseSensitive(needles.to_vec()),
                max_utf16: raw_max,
            }
        }
    }

    fn max_utf16(&self) -> usize {
        self.max_utf16
    }

    fn find(&self, text: &str, from: usize) -> Option<(usize, usize)> {
        if from > text.len() || !text.is_char_boundary(from) {
            return None;
        }
        match &self.kind {
            LiteralFinderKind::CaseInsensitive(re) => {
                re.find_at(text, from).map(|m| (m.start(), m.end()))
            }
            LiteralFinderKind::CaseSensitive(needles) => {
                let mut best: Option<(usize, usize)> = None;
                for needle in needles {
                    if needle.is_empty() {
                        continue;
                    }
                    if let Some(rel) = text[from..].find(needle.as_str()) {
                        let start = from + rel;
                        let end = start + needle.len();
                        if best.is_none_or(|(b_start, b_end)| {
                            start < b_start || (start == b_start && end < b_end)
                        }) {
                            best = Some((start, end));
                        }
                    }
                }
                best
            }
        }
    }
}

enum TextMatcher<'a> {
    Regex(&'a Regex),
    Literal(LiteralFinder),
}

struct ScanQuery<'a> {
    ready: Option<&'a TextMatcher<'a>>,
    ready_line_end: Option<bool>,
    abort: AbortQuery<'a>,
    strip_ansi: bool,
    fallback: &'static Encoding,
}

enum ScanHit {
    Ready(TextMatch),
    Abort(AbortHit),
}

enum ReadyEngine<'a> {
    Regex(RegexLineState<'a>),
    Literal(LiteralStreamState<'a>),
}

impl<'a> ReadyEngine<'a> {
    fn cursor(&self) -> u64 {
        match self {
            Self::Regex(r) => r.cursor,
            Self::Literal(l) => l.offset,
        }
    }

    fn resume_offset(&self) -> u64 {
        match self {
            Self::Regex(r) => r.resume_offset(),
            Self::Literal(l) => l.resume_offset(),
        }
    }

    fn skipped(&self) -> usize {
        match self {
            Self::Regex(r) => r.skipped,
            Self::Literal(_) => 0,
        }
    }

    fn scan_page(&mut self, query: &ScanQuery<'_>, cfg: PageCfg) -> (Option<TextMatch>, bool) {
        match (self, query.ready) {
            (Self::Regex(r), Some(TextMatcher::Regex(re))) => r.scan_page(re, cfg),
            (Self::Literal(l), Some(TextMatcher::Literal(f))) => {
                l.scan_page(f, query.ready_line_end, cfg)
            }
            _ => (None, false),
        }
    }
}

struct StreamScanner<'a> {
    stream: &'static str,
    ready: Option<ReadyEngine<'a>>,
    abort: Option<AbortEngine<'a>>,
}

impl<'a> StreamScanner<'a> {
    fn new(
        stream: &'static str,
        channel: &'a OutputChannel,
        start: u64,
        watch_ready: bool,
        watch_abort: bool,
        query: &ScanQuery<'_>,
    ) -> Self {
        let ready = watch_ready
            .then_some(query.ready)
            .flatten()
            .map(|m| match m {
                TextMatcher::Regex(_) => {
                    ReadyEngine::Regex(RegexLineState::new(stream, channel, start))
                }
                TextMatcher::Literal(f) => ReadyEngine::Literal(LiteralStreamState::new(
                    stream,
                    channel,
                    start,
                    f.max_utf16(),
                )),
            });
        let abort = if watch_abort {
            AbortEngine::new(stream, channel, start, &query.abort)
        } else {
            None
        };
        Self {
            stream,
            ready,
            abort,
        }
    }

    fn skipped(&self) -> usize {
        self.ready.as_ref().map_or(0, ReadyEngine::skipped)
            + self.abort.as_ref().map_or(0, AbortEngine::skipped)
    }

    fn resume_offset(&self) -> u64 {
        match (&self.ready, &self.abort) {
            (Some(r), Some(a)) => r.resume_offset().min(a.resume_offset()),
            (Some(r), None) => r.resume_offset(),
            (None, Some(a)) => a.resume_offset(),
            (None, None) => 0,
        }
    }

    fn settle_ready_hit(
        &mut self,
        ready_match: TextMatch,
        query: &ScanQuery<'_>,
        cfg: PageCfg,
    ) -> ScanHit {
        if let Some(abort_engine) = &mut self.abort
            && let Some(a) =
                abort_engine.drain_buffered(&query.abort, cfg.with_limit(ready_match.next_offset))
            && a.matched.next_offset <= ready_match.next_offset
        {
            return ScanHit::Abort(a);
        }
        ScanHit::Ready(ready_match)
    }

    fn poll_pending(
        &mut self,
        now: Instant,
        wake_at: &mut Instant,
        exited: bool,
        query: &ScanQuery<'_>,
        cfg: PageCfg,
    ) -> Option<ScanHit> {
        let ReadyEngine::Literal(l) = self.ready.as_mut()? else {
            return None;
        };
        let m = l.poll_pending(now, wake_at, exited, query.ready_line_end.is_none())?;
        Some(self.settle_ready_hit(m, query, cfg))
    }

    fn drain_buffered_abort(&mut self, query: &ScanQuery<'_>, cfg: PageCfg) -> Option<AbortHit> {
        self.abort
            .as_mut()
            .and_then(|engine| engine.drain_buffered(&query.abort, cfg))
    }

    fn scan_page(&mut self, query: &ScanQuery<'_>, cfg: PageCfg) -> (Option<ScanHit>, bool) {
        if let Some(ready_engine) = self.ready.as_mut() {
            let (ready_hit, ready_more) = ready_engine.scan_page(query, cfg);
            if let Some(m) = ready_hit {
                return (Some(self.settle_ready_hit(m, query, cfg)), false);
            }
            if let Some(abort_engine) = &mut self.abort {
                // Under `line_end == None` grace, a pending ready match at `r_off` already beats
                // any later same-stream abort, so cap same-stream abort scanning at `r_off`.
                let mut abort_cap = ready_engine.cursor();
                if query.ready_line_end.is_none()
                    && let ReadyEngine::Literal(l) = ready_engine
                    && let Some(r_off) = l.pending_next_offset()
                {
                    abort_cap = abort_cap.min(r_off);
                }
                let (abort_hit, abort_more) =
                    abort_engine.scan_page(&query.abort, cfg.with_limit(abort_cap));
                if let Some(a) = abort_hit {
                    return (Some(ScanHit::Abort(a)), false);
                }
                return (None, ready_more || abort_more);
            }
            return (None, ready_more);
        }
        if let Some(abort_engine) = &mut self.abort {
            let (hit, more) = abort_engine.scan_page(&query.abort, cfg);
            return (hit.map(ScanHit::Abort), more);
        }
        (None, false)
    }
}

struct WaitPlan<'a> {
    ready_stream: Option<StreamSelection>,
    abort_stream: Option<StreamSelection>,
    query: ScanQuery<'a>,
}

fn build_scanners<'a, T: WaitTarget>(
    target: &'a T,
    plan: &WaitPlan<'_>,
    opts: &WaitOptions,
) -> Vec<StreamScanner<'a>> {
    let mut scanners = Vec::with_capacity(2);
    for (name, ch, start) in [
        ("stdout", target.stdout(), opts.offset_bytes.unwrap_or(0)),
        (
            "stderr",
            target.stderr(),
            opts.stderr_offset_bytes.unwrap_or(0),
        ),
    ] {
        if name == "stderr" && target.merge_stderr() {
            continue;
        }
        let watch_ready = plan.ready_stream.is_some_and(|s| s.includes_name(name));
        let watch_abort = plan.abort_stream.is_some_and(|s| s.includes_name(name));
        if watch_ready || watch_abort {
            scanners.push(StreamScanner::new(
                name,
                ch,
                start,
                watch_ready,
                watch_abort,
                &plan.query,
            ));
        }
    }
    scanners
}

async fn run_wait_loop<T: WaitTarget>(
    target: &T,
    plan: &WaitPlan<'_>,
    opts: &WaitOptions,
    cancel: CancellationToken,
) -> TextWaitOutcome {
    let mut scanners = build_scanners(target, plan, opts);

    let page_cfg = PageCfg {
        strip_ansi: plan.query.strip_ansi,
        fallback: plan.query.fallback,
        limit: None,
    };
    let deadline = Instant::now() + Duration::from_millis(opts.wait_ms);
    let mut found: Option<TextMatch> = None;
    let reason: &'static str;

    loop {
        if cancel.is_cancelled() {
            reason = "cancelled";
            break;
        }
        let before_scan = OutputSnapshot::capture(target.stdout(), target.stderr());
        let mut backlog = false;
        let mut ready_hit: Option<(usize, TextMatch)> = None;
        let mut abort_hit: Option<AbortHit> = None;

        for (idx, scanner) in scanners.iter_mut().enumerate() {
            let (hit, has_more) = scanner.scan_page(&plan.query, page_cfg);
            match hit {
                Some(ScanHit::Abort(m)) => {
                    abort_hit = Some(m);
                    break;
                }
                Some(ScanHit::Ready(m)) => {
                    ready_hit = Some((idx, m));
                    break;
                }
                None => backlog |= has_more,
            }
        }

        let mut wake_at = deadline;
        let exited = !backlog && !target.is_running();
        if abort_hit.is_none()
            && ready_hit.is_none()
            && (exited || plan.query.ready_line_end.is_none())
        {
            let now = Instant::now();
            for (idx, scanner) in scanners.iter_mut().enumerate() {
                match scanner.poll_pending(now, &mut wake_at, exited, &plan.query, page_cfg) {
                    Some(ScanHit::Abort(m)) => {
                        abort_hit = Some(m);
                        break;
                    }
                    Some(ScanHit::Ready(m)) => {
                        ready_hit = Some((idx, m));
                        break;
                    }
                    None => {}
                }
            }
        }

        // Cross-stream abort always beats ready: drain any already-buffered bytes on other
        // abort-watching streams from their current cursor before finalizing a ready hit.
        if abort_hit.is_none()
            && let Some((winner_idx, _)) = ready_hit.as_ref()
        {
            for (idx, scanner) in scanners.iter_mut().enumerate() {
                if idx != *winner_idx
                    && let Some(m) = scanner.drain_buffered_abort(&plan.query, page_cfg)
                {
                    abort_hit = Some(m);
                    break;
                }
            }
        }

        if let Some(hit) = abort_hit {
            found = Some(hit.matched);
            reason = hit.reason;
            break;
        }
        if let Some((_, m)) = ready_hit {
            found = Some(m);
            reason = "matched";
            break;
        }
        if !backlog && !target.is_running() {
            reason = "exited";
            break;
        }
        let now = Instant::now();
        if now >= deadline {
            reason = "timeout";
            break;
        }
        if backlog {
            tokio::task::yield_now().await;
        } else {
            let wait_ms = wake_at
                .saturating_duration_since(now)
                .as_millis()
                .min(u128::from(u64::MAX)) as u64;
            target
                .wait_event(wait_ms.max(1), &cancel, before_scan)
                .await;
        }
    }

    let skipped: usize = scanners.iter().map(StreamScanner::skipped).sum();
    let search_resume = if matches!(reason, "timeout" | "cancelled") {
        let mut sr = SearchResume::default();
        for s in &scanners {
            if s.stream == "stdout" {
                sr.offset_bytes = Some(s.resume_offset());
            } else {
                sr.stderr_offset_bytes = Some(s.resume_offset());
            }
        }
        (!sr.is_empty()).then_some(sr)
    } else {
        None
    };

    TextWaitOutcome {
        wait_reason: reason,
        matched: found,
        long_lines_skipped: skipped,
        search_resume,
    }
}

#[cfg(test)]
#[path = "text_wait_tests.rs"]
mod tests;
