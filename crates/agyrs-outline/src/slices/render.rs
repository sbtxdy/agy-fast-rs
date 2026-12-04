use super::window::Window;
use agyrs_core::budget::{slice_safe_chars, slice_utf8_bytes};

pub(super) struct FileResult {
    pub display: String,
    pub rev: String,
    pub lines: usize,
    pub windows: Vec<Window>,
}

#[derive(Clone, Copy)]
struct Location<'a> {
    path: &'a str,
    order: usize,
    line: usize,
}

struct Writer<'a> {
    output: String,
    first: Option<(usize, usize)>,
    chars: usize,
    byte_cap: usize,
    char_cap: usize,
    boundaries: Vec<(usize, usize, Location<'a>)>,
}

impl<'a> Writer<'a> {
    fn append(&mut self, text: &str, loc: Location<'a>) -> bool {
        let chars = text.chars().count();
        if self.chars + chars > self.char_cap || self.output.len() + text.len() > self.byte_cap {
            return false;
        }
        self.boundaries.push((self.output.len(), self.chars, loc));
        self.output.push_str(text);
        self.chars += chars;
        true
    }

    fn truncate(mut self, mut loc: Location<'a>) -> Option<String> {
        loop {
            // A retry from the first requested row would reproduce the same page.
            if self.first == Some((loc.order, loc.line)) {
                return None;
            }
            let prefix = if self.output.is_empty() { "" } else { "\n" };
            let notes = [
                format!(
                    "{prefix}[{} truncated at L{}; continue from startLine={}]",
                    loc.path,
                    loc.line.saturating_sub(1),
                    loc.line
                ),
                format!(
                    "{prefix}[slices[{}]: continue from startLine={}]",
                    loc.order, loc.line
                ),
            ];
            for note in &notes {
                if self.output.len() + note.len() <= self.byte_cap
                    && self.chars + note.chars().count() <= self.char_cap
                {
                    self.output.push_str(note);
                    return Some(self.output);
                }
            }
            let Some((bytes, chars, next)) = self.boundaries.pop() else {
                return Some(
                    slice_utf8_bytes(slice_safe_chars(&notes[1], self.char_cap), self.byte_cap)
                        .to_owned(),
                );
            };
            self.output.truncate(bytes);
            self.chars = chars;
            loc = next;
        }
    }
}

pub(super) fn render(files: &[FileResult], chars: usize, bytes: usize) -> String {
    let mut entries: Vec<_> = files
        .iter()
        .flat_map(|f| f.windows.iter().map(move |w| (f, w)))
        .collect();
    entries.sort_by_key(|(_, w)| w.order);
    render_whole_lines(&entries, chars, bytes)
        .unwrap_or_else(|| render_first_prefix(&entries, chars, bytes))
}

fn row_prefix(window: &Window, line: usize) -> String {
    if window.hits.is_empty() {
        format!("{line}:")
    } else {
        let marker = if window.hits.contains(&line) {
            '>'
        } else {
            ' '
        };
        format!("{marker}{line} | ")
    }
}

fn single_header(file: &FileResult, w: &Window) -> String {
    if file.lines == 0 {
        return format!("{} [rev:{}, 0L]", file.display, file.rev);
    }
    let range = format!("L{}-L{}", w.start, w.end);
    let mut header = format!(
        "{} {range} [rev:{}, {}L]",
        file.display, file.rev, file.lines
    );
    if !(w.labels.len() == 1
        && (w.labels[0] == range || w.labels[0] == format!("from L{}", w.start)))
    {
        header.push_str(&format!(" ({})", w.labels.join(", ")));
    }
    header
}

fn render_first_prefix(entries: &[(&FileResult, &Window)], chars: usize, bytes: usize) -> String {
    let (file, window) = entries[0];
    let line = window.start;
    let prefix = format!(
        "{} [rev:{}, {}L]\n{}",
        file.display,
        file.rev,
        file.lines,
        row_prefix(window, line)
    );
    let mut note = format!("\n[L{line} clipped to output budget ({bytes} bytes, {chars} chars)");
    if line < window.end {
        note.push_str(&format!("; continue from startLine={}", line + 1));
    } else if let Some((_, next)) = entries.get(1) {
        note.push_str(&format!(
            "; continue slices[{}] from startLine={}",
            next.order, next.start
        ));
    }
    note.push(']');
    let header_bytes = prefix.len() + note.len();
    let header_chars = prefix.chars().count() + note.chars().count();
    if let Some(row) = window.rows.first()
        && header_bytes <= bytes
        && header_chars <= chars
    {
        let row = slice_safe_chars(
            slice_utf8_bytes(row, bytes - header_bytes),
            chars - header_chars,
        );
        return format!("{prefix}{row}{note}");
    }
    let hint = format!(
        "Output budget too small ({bytes} bytes, {chars} chars); increase maxChars or the inline byte limit."
    );
    slice_safe_chars(slice_utf8_bytes(&hint, bytes), chars).to_owned()
}

fn render_whole_lines(
    entries: &[(&FileResult, &Window)],
    chars: usize,
    bytes: usize,
) -> Option<String> {
    let mut writer = Writer {
        output: String::new(),
        first: entries.first().map(|(_, w)| (w.order, w.start)),
        chars: 0,
        byte_cap: bytes,
        char_cap: chars,
        boundaries: Vec::new(),
    };
    let mut previous = None;
    for (file, w) in entries {
        let location = Location {
            path: &file.display,
            order: w.order,
            line: w.start,
        };
        let mut header = String::new();
        if entries.len() == 1 {
            header = single_header(file, w);
        } else {
            if previous != Some(file.display.as_str()) {
                let separator = if previous.is_some() { "\n\n" } else { "" };
                header = format!(
                    "{separator}== {} [rev:{}, {}L] ==",
                    file.display, file.rev, file.lines
                );
                previous = Some(file.display.as_str());
            }
            if file.lines > 0 {
                header.push_str(&format!(
                    "\n--- L{}-L{} ({}) ---",
                    w.start,
                    w.end,
                    w.labels.join(", ")
                ));
            }
        }
        if !writer.append(&header, location) {
            return writer.truncate(location);
        }
        for (index, row) in w.rows.iter().enumerate() {
            let number = w.start + index;
            let line = format!("\n{}{row}", row_prefix(w, number));
            let loc = Location {
                line: number,
                ..location
            };
            if (index == 0 && w.clipped_first) || !writer.append(&line, loc) {
                return writer.truncate(loc);
            }
        }
        let next = w.start + w.rows.len();
        if next <= w.end {
            return writer.truncate(Location {
                line: next,
                ..location
            });
        }
    }
    Some(writer.output)
}
