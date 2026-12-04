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

    fn truncate(mut self, mut loc: Location<'a>) -> String {
        loop {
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
                    return self.output;
                }
            }
            let Some((bytes, chars, next)) = self.boundaries.pop() else {
                return slice_utf8_bytes(slice_safe_chars(&notes[1], self.char_cap), self.byte_cap)
                    .to_owned();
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
    let mut writer = Writer {
        output: String::new(),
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
        if previous != Some(file.display.as_str()) {
            let separator = if previous.is_some() { "\n\n" } else { "" };
            let header = format!(
                "{separator}== {} [rev:{}, {}L] ==",
                file.display, file.rev, file.lines
            );
            if !writer.append(&header, location) {
                return writer.truncate(location);
            }
            previous = Some(file.display.as_str());
        }
        if file.lines == 0 {
            continue;
        }
        let header = format!(
            "\n--- L{}-L{} ({}) ---",
            w.start,
            w.end,
            w.labels.join(", ")
        );
        if !writer.append(&header, location) {
            return writer.truncate(location);
        }
        for (index, row) in w.rows.iter().enumerate() {
            let number = w.start + index;
            let marker = if w.hits.contains(&number) { '>' } else { ' ' };
            let line = format!("\n{marker}{number} | {row}");
            let loc = Location {
                line: number,
                ..location
            };
            if !writer.append(&line, loc) {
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
    writer.output
}
