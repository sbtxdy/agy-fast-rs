//! Compact single-line field and variant preview formatter for `quick_outline` (`signatures` mode).

use agyrs_core::budget::slice_safe_chars;

const MAX_PREVIEW_FIELDS: usize = 6;
const MAX_PREVIEW_CHARS: usize = 160;
const MAX_SINGLE_FIELD_CHARS: usize = 48;

pub(crate) fn format_compact_fields_preview(entries: &[String]) -> Option<String> {
    if entries.is_empty() {
        return None;
    }
    let mut shown: Vec<String> = Vec::new();
    let mut used_chars = 4usize;
    for (idx, raw) in entries.iter().enumerate() {
        if shown.len() >= MAX_PREVIEW_FIELDS {
            break;
        }
        let item = if raw.chars().count() <= MAX_SINGLE_FIELD_CHARS {
            raw.clone()
        } else {
            format!("{}...", slice_safe_chars(raw, MAX_SINGLE_FIELD_CHARS - 3))
        };
        let item_chars = item.chars().count();
        let sep_chars = if shown.is_empty() { 0 } else { 2 };
        let remaining_after = entries.len() - (idx + 1);
        let suffix_reserve = if remaining_after > 0 { 12 } else { 0 };
        if !shown.is_empty()
            && used_chars + sep_chars + item_chars + suffix_reserve > MAX_PREVIEW_CHARS
        {
            break;
        }
        used_chars += sep_chars + item_chars;
        shown.push(item);
    }
    if shown.is_empty() {
        return None;
    }
    let omitted = entries.len().saturating_sub(shown.len());
    if omitted > 0 {
        Some(format!("{{ {}, ... +{omitted} }}", shown.join(", ")))
    } else {
        Some(format!("{{ {} }}", shown.join(", ")))
    }
}
