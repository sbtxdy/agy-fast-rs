//! Lightweight shared lexical helpers for signature/header scanning across crates.

use crate::lang::FileLang;

/// Returns true for languages where single quotes `'` denote char literals / Rust lifetimes
/// rather than general multi-character string literals.
pub fn lang_uses_char_single_quote(lang: Option<FileLang>) -> bool {
    matches!(
        lang,
        Some(
            FileLang::Rust
                | FileLang::C
                | FileLang::Cpp
                | FileLang::Go
                | FileLang::Java
                | FileLang::CSharp
                | FileLang::Kotlin
                | FileLang::Swift
        )
    )
}

/// Returns true for languages that use `<...>` angle brackets for generic type parameters.
pub fn lang_has_angle_generics(lang: Option<FileLang>) -> bool {
    matches!(
        lang,
        Some(
            FileLang::TypeScript
                | FileLang::Tsx
                | FileLang::JavaScript
                | FileLang::Vue
                | FileLang::Svelte
                | FileLang::Rust
                | FileLang::Cpp
                | FileLang::Java
                | FileLang::CSharp
                | FileLang::Kotlin
                | FileLang::Swift
        )
    )
}

/// Skips a single- or multi-character quoted literal starting at `bytes[start] == quote`,
/// honoring `\` escapes. Returns the byte index immediately after the closing quote (or `bytes.len()`).
pub fn skip_quoted_bytes(bytes: &[u8], start: usize, quote: u8) -> usize {
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == quote {
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

/// Matches a char literal (`'a'`, `''`, `'\n'`, `'\''`, `'\x7f'`, `'\u{1234}'`, `'\u0041'`,
/// `'\U00000041'`, `'\0'`) at UTF-8 byte index `i` in `s`, returning the byte index immediately
/// after the closing `'`. Never mistakes a Rust lifetime `'a` for a char literal.
pub fn match_char_literal_byte(s: &str, i: usize) -> Option<usize> {
    let rest = s.get(i..)?.strip_prefix('\'')?;
    let mut chars = rest.char_indices();
    let (_, first) = chars.next()?;
    if first == '\'' {
        return Some(i + 2);
    }
    if first == '\\' {
        let (_, esc) = chars.next()?;
        let (after_esc_off, next) = chars.next()?;
        if next == '\'' {
            return Some(i + 1 + after_esc_off + 1);
        }
        match esc {
            'x' => {
                let (_, h2) = chars.next()?;
                let (end_off, close) = chars.next()?;
                if next.is_ascii_hexdigit() && h2.is_ascii_hexdigit() && close == '\'' {
                    return Some(i + 1 + end_off + 1);
                }
            }
            'u' if next == '{' => {
                for (count, (off, ch)) in chars.enumerate() {
                    if ch == '}' {
                        if count > 0 && rest.as_bytes().get(off + 1) == Some(&b'\'') {
                            return Some(i + 1 + off + 2);
                        }
                        return None;
                    }
                    if !(ch.is_ascii_hexdigit() || ch == '_') || count >= 10 {
                        return None;
                    }
                }
            }
            'u' | 'U' => {
                let need = if esc == 'u' { 4 } else { 8 };
                if !next.is_ascii_hexdigit() {
                    return None;
                }
                for _ in 1..need {
                    if !chars.next()?.1.is_ascii_hexdigit() {
                        return None;
                    }
                }
                let (end_off, close) = chars.next()?;
                if close == '\'' {
                    return Some(i + 1 + end_off + 1);
                }
            }
            '0'..='7' => {
                let mut cur = (after_esc_off, next);
                for _ in 0..2 {
                    if cur.1 == '\'' {
                        return Some(i + 1 + cur.0 + 1);
                    }
                    if !matches!(cur.1, '0'..='7') {
                        return None;
                    }
                    cur = chars.next()?;
                }
                if cur.1 == '\'' {
                    return Some(i + 1 + cur.0 + 1);
                }
            }
            _ => {}
        }
        return None;
    }
    let (close_off, close) = chars.next()?;
    (close == '\'').then_some(i + 1 + close_off + 1)
}

/// Collapses runs of whitespace into single spaces while tightening spaces around punctuation
/// (`(`, `[`, `<`, `)`, `]`, `,`, `;`, `:`) and removing trailing commas before `)` / `]`.
pub fn collapse_compact_ws(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for word in raw.split_whitespace() {
        if !out.is_empty() {
            let first = word.as_bytes()[0];
            if matches!(first, b')' | b']') && out.ends_with(',') {
                out.pop();
            }
            if let Some(&prev) = out.as_bytes().last() {
                let tight = matches!(prev, b'(' | b'[' | b'<')
                    || matches!(first, b')' | b']' | b',' | b';' | b':');
                if !tight {
                    out.push(' ');
                }
            }
        }
        out.push_str(word);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_char_literals_without_confusing_rust_lifetimes() {
        assert_eq!(match_char_literal_byte("'a' + 1", 0), Some(3));
        assert_eq!(match_char_literal_byte("'\\''", 0), Some(4));
        assert_eq!(match_char_literal_byte("'\\u{1F680}'", 0), Some(11));
        assert_eq!(match_char_literal_byte("'\\x7f'", 0), Some(6));
        assert_eq!(match_char_literal_byte("'\\0'", 0), Some(4));
        assert_eq!(match_char_literal_byte("'a, b: &'a str", 0), None);
        assert_eq!(match_char_literal_byte("&'static str", 1), None);
    }

    #[test]
    fn collapses_compact_whitespace_cleanly() {
        assert_eq!(
            collapse_compact_ws("fn foo( a : i32 , b : Vec< String > , ) -> bool"),
            "fn foo(a: i32, b: Vec<String >) -> bool"
        );
        // Leading comma popped before `)` or `]` must never underflow `out.len() - 1`.
        assert_eq!(collapse_compact_ws(", )"), ")");
        assert_eq!(collapse_compact_ws(", ]"), "]");
        assert_eq!(collapse_compact_ws(" , ) "), ")");
        assert_eq!(collapse_compact_ws(" , ] "), "]");
    }

    #[test]
    fn lang_has_angle_generics_includes_vue_and_svelte() {
        assert!(lang_has_angle_generics(Some(FileLang::Vue)));
        assert!(lang_has_angle_generics(Some(FileLang::Svelte)));
        assert!(lang_has_angle_generics(Some(FileLang::TypeScript)));
        assert!(!lang_has_angle_generics(Some(FileLang::Python)));
        assert!(!lang_has_angle_generics(None));
    }
}
