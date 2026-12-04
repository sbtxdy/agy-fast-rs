use super::request::Selector;
use crate::render::filter::{FlatSymbol, SymbolFilter, filter_and_flatten_symbols};
use agyrs_core::OutlineSymbol;
use std::fmt::Write;

#[derive(Clone)]
pub(super) struct Window {
    pub order: usize,
    pub start: usize,
    pub end: usize,
    pub anchor: usize,
    pub labels: Vec<String>,
    pub hits: Vec<usize>,
    pub rows: Vec<String>,
    pub clipped_first: bool,
    remaining: usize,
    stopped: bool,
}

impl Window {
    // Called with successive pieces of the current decoded line. Never retain a
    // unbounded line. Preserve the first prefix to guarantee paging progress.
    fn collect(&mut self, number: usize, fragment: &str) {
        if self.stopped {
            return;
        }
        let index = number - self.start;
        if index == self.rows.len() {
            if self.remaining == 0 {
                self.stopped = true;
                return;
            }
            self.remaining -= 1;
            self.rows.push(String::new());
        }
        if fragment.len() > self.remaining {
            if index == 0 {
                self.rows[index].push_str(agyrs_core::budget::slice_utf8_bytes(
                    fragment,
                    self.remaining,
                ));
                self.clipped_first = true;
            } else {
                self.rows.pop();
            }
            self.stopped = true;
        } else {
            self.rows[index].push_str(fragment);
            self.remaining -= fragment.len();
        }
    }
}

fn ambiguous_symbol(name: &str, flat: &[FlatSymbol], byte_cap: usize) -> String {
    let matches = flat.iter().filter(|s| s.is_match);
    let count = matches.clone().count();
    let mut message =
        format!("ambiguous symbol '{name}' ({count} matches); choose startLine/endLine:");
    for s in matches {
        if message.len() >= byte_cap {
            break;
        }
        let _ = write!(message, "\n  L{}-L{}  ", s.start_line, s.end_line);
        if let Some(parent) = &s.parent_name {
            let _ = write!(message, "{parent}::");
        }
        message.push_str(&s.name);
        if let Some(detail) = &s.detail {
            let _ = write!(message, "  {detail}");
        }
    }
    message
}
pub(super) fn merge_selectors(
    items: &[(usize, Selector)],
    symbols: &[OutlineSymbol],
    rust_source: Option<&str>,
    byte_cap: usize,
) -> Result<Vec<Window>, String> {
    let mut ranges = Vec::new();
    for (index, selector) in items {
        let (start, end, anchor, hit, label) = match selector {
            Selector::From(start) => (*start, usize::MAX, *start, None, format!("from L{start}")),
            Selector::Range(start, end) => (*start, *end, *start, None, format!("L{start}-L{end}")),
            Selector::Around { line, radius } => (
                line.saturating_sub(*radius).max(1),
                line.saturating_add(*radius),
                *line,
                Some(*line),
                format!("around L{line}"),
            ),
            Selector::Symbol { name, context } => {
                let (_, filter) =
                    SymbolFilter::compile_request(None, Some(std::slice::from_ref(name)))?;
                let flat = filter_and_flatten_symbols(symbols, false, filter.as_ref(), None);
                let mut hits = flat.iter().filter(|s| s.is_match);
                let sym = hits
                    .next()
                    .ok_or_else(|| format!("symbol '{name}' was not found"))?;
                if hits.next().is_some() {
                    let candidates = if let Some(source) = rust_source {
                        let rich = crate::ts::extract::rust_symbols_with_conditions(source);
                        filter_and_flatten_symbols(&rich, false, filter.as_ref(), None)
                    } else {
                        flat
                    };
                    return Err(ambiguous_symbol(name, &candidates, byte_cap));
                }
                (
                    sym.start_line.saturating_sub(*context).max(1),
                    sym.end_line.saturating_add(*context),
                    sym.start_line,
                    None,
                    name.clone(),
                )
            }
        };
        ranges.push(Window {
            order: *index,
            start,
            end,
            anchor,
            labels: vec![label],
            hits: hit.into_iter().collect(),
            rows: Vec::new(),
            clipped_first: false,
            remaining: byte_cap,
            stopped: false,
        });
    }
    ranges.sort_by_key(|r| r.start);
    let mut merged: Vec<Window> = Vec::new();
    for r in ranges {
        if let Some(last) = merged.last_mut()
            && r.start <= last.end.saturating_add(3)
        {
            last.order = last.order.min(r.order);
            last.end = last.end.max(r.end);
            last.anchor = last.anchor.max(r.anchor);
            last.labels.extend(r.labels);
            last.hits.extend(r.hits);
        } else {
            merged.push(r);
        }
    }
    Ok(merged)
}

/// Collect a bounded prefix per window while hashing all text, including unselected tails.
pub(super) struct Scan {
    pub windows: Vec<Window>,
    pub hash: agyrs_core::rev::ContentRevHasher,
    pub lines: usize,
    next_window: usize,
    open_line: bool,
}

impl Scan {
    pub fn new(windows: Vec<Window>) -> Self {
        Self {
            windows,
            hash: Default::default(),
            lines: 0,
            next_window: 0,
            open_line: false,
        }
    }
    pub fn push(&mut self, text: &str) {
        self.hash.update(text);
        for part in text.split_inclusive('\n') {
            let number = self.lines + 1;
            if let Some(w) = self.windows.get_mut(self.next_window)
                && number >= w.start
            {
                w.collect(number, part.strip_suffix('\n').unwrap_or(part));
                if number == w.end && part.ends_with('\n') {
                    self.next_window += 1;
                }
            }
            self.open_line = !part.ends_with('\n');
            if !self.open_line {
                self.lines += 1;
            }
        }
    }
    pub fn finish(mut self) -> Result<(String, usize, Vec<Window>), String> {
        self.lines += usize::from(self.open_line);
        for w in &mut self.windows {
            if w.anchor > self.lines.max(1) {
                return Err(format!(
                    "line {} is outside a {}-line file",
                    w.anchor, self.lines
                ));
            }
            w.end = w.end.min(self.lines);
        }
        Ok((self.hash.finish(), self.lines, self.windows))
    }
}
