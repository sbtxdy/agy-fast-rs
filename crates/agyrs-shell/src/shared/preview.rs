//! Unicode-safe text clipping and UTF-8 / UTF-16 bounded preview helpers.

fn clip_by_weight(text: &str, max_weight: usize, weight: impl Fn(char) -> usize) -> (String, bool) {
    if text.chars().map(&weight).sum::<usize>() <= max_weight {
        return (text.to_string(), false);
    }
    const ELLIPSIS: &str = "...";
    let budget = max_weight.saturating_sub(ELLIPSIS.len());
    let mut out = String::new();
    let mut used = 0usize;
    for ch in text.chars() {
        let w = weight(ch);
        if used + w > budget {
            break;
        }
        out.push(ch);
        used += w;
    }
    if max_weight >= ELLIPSIS.len() {
        out.push_str(ELLIPSIS);
    }
    (out, true)
}

/// Clip `text` so its UTF-16 code unit count does not exceed `max_units`, appending `...` when clipped.
pub fn clip_utf16(text: &str, max_units: usize) -> (String, bool) {
    clip_by_weight(text, max_units, char::len_utf16)
}

/// Clip `text` so its JSON-escaped string content (without surrounding quotes) stays within `max_utf8_bytes`.
pub fn clip_json_utf8_bytes(text: &str, max_utf8_bytes: usize) -> (String, bool) {
    clip_by_weight(text, max_utf8_bytes, json_char_escaped_len)
}

pub fn json_content_len(text: &str) -> usize {
    text.chars().map(json_char_escaped_len).sum()
}

fn json_char_escaped_len(ch: char) -> usize {
    match ch {
        '"' | '\\' | '\x08' | '\x0C' | '\n' | '\r' | '\t' => 2,
        c if (c as u32) < 0x20 => 6,
        c => c.len_utf8(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clips_unicode_without_splitting_chars() {
        let (s, clipped) = clip_utf16("你好世界abcdef", 6);
        assert!(clipped);
        assert_eq!(s, "你好世...");
    }

    #[test]
    fn accounts_for_json_escaping_in_utf8_budget() {
        let (s, clipped) = clip_json_utf8_bytes("a\nb\nc\nd\n", 8);
        assert!(clipped);
        assert!(json_content_len(&s) <= 8);
        assert!(s.ends_with("..."));
    }
}
