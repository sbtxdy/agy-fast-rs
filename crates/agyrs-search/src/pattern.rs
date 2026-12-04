//! Match spans shared by the line scanner, multiline scanner and AST filters.
use crate::parse::types::{SearchQuery, SearchQueryType};
use regex::{Regex, RegexBuilder};

const NON_WORD: &str = r"(?-i:[^A-Za-z0-9_$])";
const LINE_NON_WORD: &str = r"(?-i:[^A-Za-z0-9_$\r\n])";

#[derive(Clone, Debug)]
pub(crate) enum SpanRegex {
    Plain(Regex),
    Word { initial: Regex, following: Regex },
}

pub(crate) fn word_pattern(query: &SearchQuery) -> Result<String, String> {
    if query.query_type == SearchQueryType::Text {
        return Ok(regex::escape(&query.pattern));
    }
    // Parse the fragment on its own before embedding it. Printing the AST
    // removes verbose-mode comments that could otherwise swallow our suffix.
    regex_syntax::ast::parse::Parser::new()
        .parse(&query.pattern)
        .map(|ast| ast.to_string())
        .map_err(|e| format!("Invalid regex '{}': {e}", query.pattern))
}

pub(crate) fn word_line_pattern(fragment: &str) -> String {
    format!("(?:^|{LINE_NON_WORD})(?:{fragment})(?:$|{LINE_NON_WORD})")
}

impl SpanRegex {
    pub(crate) fn compile(query: &SearchQuery) -> Result<Self, String> {
        let build = |pattern: &str| {
            RegexBuilder::new(pattern)
                .case_insensitive(!query.case_sensitive)
                .multi_line(true)
                .dot_matches_new_line(query.multiline)
                .crlf(true)
                .build()
                .map_err(|e| format!("Invalid regex '{}': {e}", query.pattern))
        };
        if query.word_boundary {
            let fragment = word_pattern(query)?;
            let body = format!(r"({fragment})(?:\z|{NON_WORD})");
            return Ok(Self::Word {
                initial: build(&format!(r"\A{body}"))?,
                following: build(&format!("{NON_WORD}{body}"))?,
            });
        }
        let pattern = if query.query_type == SearchQueryType::Text {
            regex::escape(&query.pattern)
        } else {
            query.pattern.clone()
        };
        Ok(Self::Plain(build(&pattern)?))
    }

    pub(crate) fn spans<'a>(
        &'a self,
        text: &'a str,
    ) -> Box<dyn Iterator<Item = (usize, usize)> + 'a> {
        let (initial, following) = match self {
            Self::Plain(re) => return Box::new(re.find_iter(text).map(|m| (m.start(), m.end()))),
            Self::Word { initial, following } => (initial, following),
        };
        let mut first = initial
            .captures(text)
            .and_then(|c| c.get(1))
            .map(|m| (m.start(), m.end()));
        let mut locations = following.capture_locations();
        let mut from = Some(0);
        Box::new(std::iter::from_fn(move || {
            let offset = from?;
            let (start, end) = if let Some(span) = first.take() {
                span
            } else {
                following.captures_read_at(&mut locations, text, offset)?;
                locations.get(1)?
            };
            // The preceding delimiter can also be the last character of a
            // punctuation match. Reuse it for the next non-overlapping span.
            from = if start == end {
                (end < text.len()).then_some(end)
            } else {
                text[..end].char_indices().next_back().map(|(i, _)| i)
            };
            Some((start, end))
        }))
    }
}
