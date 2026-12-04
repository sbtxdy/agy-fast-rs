//! Identify compiler/test diagnostics without swallowing surrounding, unrelated command output.

use regex::Regex;
use std::collections::HashMap;
use std::sync::LazyLock;

static CODED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:^|:\s+|\s+-\s+)(?:fatal )?error(?:\[(E[0-9]{4})\]| (TS[0-9]+|C[0-9]{4})):\s*(.*)$",
    )
    .expect("compiler diagnostic pattern")
});
static GO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^.+\.go:\d+(?::\d+)?:\s+(.+)$").expect("Go diagnostic pattern"));
static GCC: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^.+:\d+(?::\d+)?:\s+(?:fatal )?error:\s*(.*)$").expect("GCC diagnostic pattern")
});
static MISSING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:cannot find|can't find|could not find|not found|unresolved (?:import|name)|undefined|undeclared|no (?:such|field|method|module)|not (?:defined|declared)|has no (?:member|attribute)|does not exist)\b")
        .expect("missing symbol pattern")
});
static ABORT_COUNT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:error:\s+)?aborting due to (?:(\d+) previous errors?|previous error)\s*;?$")
        .expect("rustc abort summary pattern")
});

#[derive(Debug)]
pub(crate) struct Diagnostic {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) traceback: bool,
    pub(crate) key: Option<(String, String)>,
}

pub(crate) fn is_hint(line: &str) -> bool {
    let line = line.trim().trim_start_matches("= ").trim();
    line.starts_with("help:")
        || line.starts_with("suggestion:")
        || line
            .get(..12)
            .is_some_and(|head| head.eq_ignore_ascii_case("did you mean"))
}

fn compiler_detail(line: &str) -> bool {
    let line = line.trim_start();
    ["-->", ":::", "|", "= ", "^", "note:"]
        .iter()
        .any(|prefix| line.starts_with(prefix))
        || line
            .trim_start_matches(|c: char| c.is_ascii_digit())
            .trim_start()
            .starts_with('|')
        || is_hint(line)
}

fn missing_key(code: &str, message: &str) -> Option<(String, String)> {
    // Include qualifiers (e.g. the receiver of a missing method) so unrelated types stay distinct.
    // Inline Did-you-mean text is ancillary and often differs between occurrences.
    let subject = message
        .split(". Did you mean")
        .next()
        .unwrap_or(message)
        .trim_end_matches('.');
    MISSING
        .is_match(subject)
        .then(|| (code.to_string(), subject.to_string()))
}

pub(crate) fn diagnostics<S: AsRef<str>>(lines: &[S]) -> Vec<Diagnostic> {
    let mut found = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let start = i;
        i += 1;
        let line = lines[start].as_ref().trim();
        let traceback = line.starts_with("Traceback (most recent call last):");
        let key = if traceback {
            while i < lines.len() && lines[i].as_ref().starts_with(char::is_whitespace) {
                i += 1;
            }
            lines.get(i).and_then(|tail| {
                let (kind, message) = tail.as_ref().split_once(':')?;
                if !kind
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '_' | '.'))
                {
                    return None;
                }
                i += 1;
                missing_key(kind, message.trim())
            })
        } else if line.contains("error")
            && let Some(cap) = CODED.captures(line)
        {
            let code = cap
                .get(1)
                .or_else(|| cap.get(2))
                .expect("diagnostic code capture");
            missing_key(code.as_str(), &cap[3])
        } else if line.contains(".go:")
            && let Some(cap) = GO.captures(line)
        {
            missing_key("Go", &cap[1])
        } else if line.contains("error:")
            && let Some(cap) = GCC.captures(line)
        {
            missing_key("GCC", &cap[1])
        } else if line.starts_with("error:")
            && lines[i..]
                .iter()
                .map(|s| s.as_ref().trim_start())
                .find(|s| !s.is_empty())
                .is_some_and(|s| s.starts_with("-->"))
            || line.starts_with("test ") && line.ends_with(" ... FAILED")
            || line.starts_with("thread '") && line.contains(" panicked at ")
        {
            None
        } else {
            continue;
        };
        if !traceback {
            let mut next = i;
            while next < lines.len() {
                let detail = lines[next].as_ref();
                next += 1;
                if detail.trim().is_empty() {
                    continue;
                }
                if !compiler_detail(detail) {
                    break;
                }
                i = next;
            }
        }
        found.push(Diagnostic {
            start,
            end: i,
            traceback,
            key,
        });
    }
    found
}

pub(crate) fn group_failure_lines(mut lines: Vec<String>) -> Vec<String> {
    let blocks = diagnostics(&lines);
    let mut first = HashMap::new();
    let mut counts = vec![0usize; blocks.len()];
    let mut omit = vec![false; lines.len()];
    let mut repeated_hints = HashMap::<usize, Vec<String>>::new();
    for (idx, block) in blocks.iter().enumerate() {
        let Some(key) = block.key.as_ref() else {
            continue;
        };
        let initial = *first.entry(key).or_insert(idx);
        if idx != initial {
            counts[initial] += 1;
            omit[block.start..block.end].fill(true);
            let first_block = &blocks[initial];
            let existing = &lines[first_block.start..first_block.end];
            let hints = repeated_hints.entry(initial).or_default();
            let inline_hint = lines[block.start]
                .split_once(". Did you mean")
                .map(|(_, ending)| format!("Did you mean{ending}"));
            for hint in lines[block.start..block.end]
                .iter()
                .filter(|s| is_hint(s))
                .chain(inline_hint.iter())
            {
                if existing.iter().filter(|s| is_hint(s)).take(2).count() + hints.len() >= 2 {
                    break;
                }
                if !existing.contains(hint) && !hints.contains(hint) {
                    hints.push(hint.clone());
                }
            }
        }
    }
    let mut insertions = HashMap::new();
    for (idx, block) in blocks.iter().enumerate() {
        if counts[idx] > 0 {
            let mut extra = repeated_hints.remove(&idx).unwrap_or_default();
            extra.push(format!(
                "(+{} cascaded/similar errors omitted)",
                counts[idx]
            ));
            insertions.insert(block.end, extra);
        }
    }
    for line in &mut lines {
        if line.contains("aborting due to")
            && let Some(cap) = ABORT_COUNT.captures(line.trim())
        {
            let count = cap.get(1).map_or("1", |v| v.as_str());
            *line = format!("Compiler errors reported: {count}");
        }
    }
    if insertions.is_empty() {
        return lines;
    }
    let mut out = Vec::with_capacity(lines.len());
    for (i, line) in lines.into_iter().enumerate() {
        if !omit[i] {
            out.push(line);
        }
        if let Some(extra) = insertions.remove(&(i + 1)) {
            out.extend(extra);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn keys_require_same_missing_entity_and_same_language_code() {
        let log = [
            "one.ts(2,3): error TS2304: Cannot find name 'Box'.",
            "two.ts(5,8): error TS2304: Cannot find name 'Box'. Did you mean 'Boxes'?",
            "three.ts(8,2): error TS2304: Cannot find name 'Square'.",
            "foo.cpp(1): error C2065: 'foo': undeclared identifier",
            "foo.cpp(2): error C2065: 'foo': undeclared identifier",
            "foo.cpp:8:3: error: 'foo' was not declared in this scope",
            "foo.cpp:9:3: error: 'foo' was not declared in this scope",
            "fail.go:1:2: undefined: Foo",
            "fail.go:2:3: undefined: Foo",
            "error[E0308]: mismatched types",
            "error[E0308]: mismatched types",
            "test suite::alpha ... FAILED",
            "test suite::beta ... FAILED",
            "test result: FAILED. 0 passed; 2 failed",
        ];
        let out = group_failure_lines(log.iter().map(ToString::to_string).collect()).join("\n");
        assert_eq!(
            out.matches("(+1 cascaded/similar errors omitted)").count(),
            4
        );
        for needle in [
            "Square",
            "Did you mean 'Boxes'?",
            "C2065",
            "foo.cpp:8:3",
            "fail.go:1:2",
            "suite::alpha",
            "suite::beta",
            "2 failed",
        ] {
            assert!(out.contains(needle), "{out}");
        }
        assert_eq!(out.matches("mismatched types").count(), 2);
    }

    #[test]
    fn duplicate_tracebacks_keep_unrelated_log_and_skip_only_their_frames() {
        let log = concat!(
            "prefix\nTraceback (most recent call last):\n  File \"a.py\", line 2\nNameError: name 'bad' is not defined\n",
            "progress\nTraceback (most recent call last):\n  File \"b.py\", line 2\nNameError: name 'bad' is not defined\n",
            "unexpected service failure\n"
        );
        let out = group_failure_lines(log.lines().map(ToString::to_string).collect()).join("\n");
        assert!(out.contains("a.py") && !out.contains("b.py"));
        assert!(out.contains("progress\nunexpected service failure"));
    }
}
