//! 3-byte ASCII-lowercased trigram inverted index for sub-millisecond candidate pruning.
//!
//! Candidate sets are strictly conservative supersets of exact matches: every file
//! that can match a literal or regex query is guaranteed to appear in the returned
//! candidate list (or `TrigramQueryResult::All` is returned when sound pruning is
//! not possible), and downstream exact verification preserves 100% accuracy.

use rayon::prelude::*;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

/// Maximum number of unique trigrams indexed per single file. Files exceeding this
/// (e.g. giant minified bundles with high entropy) are recorded in `overflow_files`
/// and always included in candidate sets so pruning remains 100% sound.
const MAX_TRIGRAMS_PER_FILE: usize = 40_000;
const POSTING_SHARDS: usize = 16;

/// Fast non-cryptographic hasher for internal `u32` trigram/file-id maps (zero SipHash overhead).
#[derive(Default)]
struct FastU32Hasher(u64);

impl Hasher for FastU32Hasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut h = self.0;
        for &b in bytes {
            h = (h ^ u64::from(b)).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
        self.0 = h;
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.0 = u64::from(i).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

type FastU32Map<V> = HashMap<u32, V, BuildHasherDefault<FastU32Hasher>>;

/// Result of querying the trigram index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrigramQueryResult {
    /// Query cannot be safely pruned by trigrams; caller must scan all files.
    All,
    /// Sorted list of candidate file IDs guaranteed to be a superset of matches.
    Candidates(Vec<u32>),
}

/// Incremental 3-byte trigram inverted index sharded across 16 buckets for parallel bulk builds.
#[derive(Debug)]
pub struct TrigramIndex {
    shards: Vec<FastU32Map<Vec<u32>>>,
    file_trigrams: FastU32Map<Vec<u32>>,
    /// Files skipped from posting lists due to high trigram cardinality or partial indexing.
    overflow_files: Vec<u32>,
}

impl Default for TrigramIndex {
    fn default() -> Self {
        Self {
            shards: (0..POSTING_SHARDS).map(|_| FastU32Map::default()).collect(),
            file_trigrams: FastU32Map::default(),
            overflow_files: Vec::new(),
        }
    }
}

#[inline]
fn pack_trigram(a: u8, b: u8, c: u8) -> u32 {
    ((a.to_ascii_lowercase() as u32) << 16)
        | ((b.to_ascii_lowercase() as u32) << 8)
        | (c.to_ascii_lowercase() as u32)
}

/// Extracts sorted, deduplicated 3-byte ASCII-lowercased trigrams from `bytes`.
/// Returns `None` if the file exceeds `MAX_TRIGRAMS_PER_FILE` unique trigrams or contains
/// rare Unicode codepoints that fold to ASCII under Rust `regex` case-insensitive matching
/// (`U+017F` 'ſ' -> 's', `U+212A` 'K' -> 'k'), ensuring those files stay in `overflow_files`.
pub fn extract_unique_trigrams(bytes: &[u8]) -> Option<Vec<u32>> {
    if bytes.len() < 3 {
        return Some(Vec::new());
    }
    let mut tris = Vec::with_capacity((bytes.len() / 4).clamp(16, MAX_TRIGRAMS_PER_FILE));
    for w in bytes.windows(3) {
        if w[0] >= 0x80
            && ((w[0] == 0xC5 && w[1] == 0xBF) // U+017F 'ſ'
                || (w[0] == 0xE2 && w[1] == 0x84 && w[2] == 0xAA))
        // U+212A 'K'
        {
            return None;
        }
        tris.push(pack_trigram(w[0], w[1], w[2]));
    }
    // Check final 2 bytes for trailing 2-byte UTF-8 U+017F 'ſ'.
    if bytes[bytes.len() - 2] == 0xC5 && bytes[bytes.len() - 1] == 0xBF {
        return None;
    }
    tris.sort_unstable();
    tris.dedup();
    if tris.len() > MAX_TRIGRAMS_PER_FILE {
        return None;
    }
    tris.shrink_to_fit();
    Some(tris)
}

impl TrigramIndex {
    /// Bulk-builds a trigram index in parallel across 16 shards from pre-extracted per-file lists.
    pub fn build_from_files(mut entries: Vec<(u32, Option<Vec<u32>>)>) -> Self {
        entries.sort_unstable_by_key(|(id, _)| *id);
        let mut overflow_files = Vec::new();
        let mut indexed: Vec<(u32, Vec<u32>)> = Vec::with_capacity(entries.len());
        for (file_id, maybe_tris) in entries {
            match maybe_tris {
                Some(tris) => indexed.push((file_id, tris)),
                None => overflow_files.push(file_id),
            }
        }
        overflow_files.dedup();

        // Build all 16 posting shards in parallel with zero lock contention and zero SipHash cost.
        let shards: Vec<FastU32Map<Vec<u32>>> = (0..POSTING_SHARDS)
            .into_par_iter()
            .map(|shard_idx| {
                let mut map: FastU32Map<Vec<u32>> =
                    FastU32Map::with_capacity_and_hasher(4_096, BuildHasherDefault::default());
                for (file_id, tris) in &indexed {
                    for &tri in tris {
                        if ((tri as usize) & (POSTING_SHARDS - 1)) != shard_idx {
                            continue;
                        }
                        let list = map.entry(tri).or_default();
                        if list.last().copied() != Some(*file_id) {
                            list.push(*file_id);
                        }
                    }
                }
                map
            })
            .collect();

        let mut file_trigrams: FastU32Map<Vec<u32>> =
            FastU32Map::with_capacity_and_hasher(indexed.len(), BuildHasherDefault::default());
        for (file_id, tris) in indexed {
            file_trigrams.insert(file_id, tris);
        }

        Self {
            shards,
            file_trigrams,
            overflow_files,
        }
    }

    #[inline]
    fn shard_idx(tri: u32) -> usize {
        (tri as usize) & (POSTING_SHARDS - 1)
    }

    /// Incrementally removes `file_id` from all posting lists.
    pub fn remove_file(&mut self, file_id: u32) {
        if let Some(old_tris) = self.file_trigrams.remove(&file_id) {
            for tri in old_tris {
                let shard = &mut self.shards[Self::shard_idx(tri)];
                if let Some(list) = shard.get_mut(&tri) {
                    if let Ok(pos) = list.binary_search(&file_id) {
                        list.remove(pos);
                    }
                    if list.is_empty() {
                        shard.remove(&tri);
                    }
                }
            }
        }
        if let Ok(pos) = self.overflow_files.binary_search(&file_id) {
            self.overflow_files.remove(pos);
        }
    }

    /// Incrementally replaces or inserts `file_id`'s trigrams.
    pub fn upsert_file(&mut self, file_id: u32, maybe_tris: Option<Vec<u32>>) {
        self.remove_file(file_id);
        match maybe_tris {
            Some(tris) => {
                for &tri in &tris {
                    let list = self.shards[Self::shard_idx(tri)].entry(tri).or_default();
                    match list.binary_search(&file_id) {
                        Ok(_) => {}
                        Err(pos) => list.insert(pos, file_id),
                    }
                }
                self.file_trigrams.insert(file_id, tris);
            }
            None => match self.overflow_files.binary_search(&file_id) {
                Ok(_) => {}
                Err(pos) => self.overflow_files.insert(pos, file_id),
            },
        }
    }

    /// Returns the number of indexed unique trigrams currently stored for `file_id`.
    pub(super) fn file_trigram_count(&self, file_id: u32) -> usize {
        self.file_trigrams.get(&file_id).map_or(0, Vec::len)
    }

    /// Approximate memory footprint of the trigram index in bytes.
    pub fn approx_bytes(&self) -> usize {
        let posting_entries: usize = self
            .shards
            .iter()
            .flat_map(|s| s.values())
            .map(|v| v.capacity() * 4 + 32)
            .sum();
        let file_entries: usize = self
            .file_trigrams
            .values()
            .map(|v| v.capacity() * 4 + 32)
            .sum();
        posting_entries + file_entries + self.overflow_files.capacity() * 4
    }

    /// Queries candidate file IDs for a plain literal string.
    pub fn query_literal(&self, pattern: &str, case_sensitive: bool) -> TrigramQueryResult {
        if pattern.len() < 3 || (!case_sensitive && !pattern.is_ascii()) {
            return TrigramQueryResult::All;
        }
        let tris = literal_trigrams(pattern.as_bytes());
        if tris.is_empty() {
            return TrigramQueryResult::All;
        }
        let mut out = self.intersect_trigrams(&tris);
        merge_sorted_in_place(&mut out, &self.overflow_files);
        TrigramQueryResult::Candidates(out)
    }

    /// Queries candidate file IDs for a regex pattern via sound mandatory-literal extraction.
    pub fn query_regex(&self, pattern: &str, case_sensitive: bool) -> TrigramQueryResult {
        if pattern.len() < 3 || (!case_sensitive && !pattern.is_ascii()) {
            return TrigramQueryResult::All;
        }
        let Some(branches) = extract_sound_regex_literal_branches(pattern, case_sensitive) else {
            return TrigramQueryResult::All;
        };
        if branches.is_empty() {
            return TrigramQueryResult::All;
        }

        let mut combined: Vec<u32> = Vec::new();
        for branch_literals in branches {
            let mut branch_tris = Vec::new();
            for lit in branch_literals {
                branch_tris.extend(literal_trigrams(&lit));
            }
            branch_tris.sort_unstable();
            branch_tris.dedup();
            if branch_tris.is_empty() {
                return TrigramQueryResult::All;
            }
            let branch_hits = self.intersect_trigrams(&branch_tris);
            merge_sorted_in_place(&mut combined, &branch_hits);
        }
        merge_sorted_in_place(&mut combined, &self.overflow_files);
        TrigramQueryResult::Candidates(combined)
    }

    /// Queries the union of multiple literal strings (e.g. caller targets in `diff_impact`).
    pub fn query_any_literals(
        &self,
        patterns: &[&str],
        case_sensitive: bool,
    ) -> TrigramQueryResult {
        if patterns.is_empty() {
            return TrigramQueryResult::Candidates(Vec::new());
        }
        let mut combined: Vec<u32> = Vec::new();
        for pat in patterns {
            match self.query_literal(pat, case_sensitive) {
                TrigramQueryResult::All => return TrigramQueryResult::All,
                TrigramQueryResult::Candidates(ids) => merge_sorted_in_place(&mut combined, &ids),
            }
        }
        TrigramQueryResult::Candidates(combined)
    }

    fn intersect_trigrams(&self, tris: &[u32]) -> Vec<u32> {
        let mut lists: Vec<&[u32]> = Vec::with_capacity(tris.len());
        for &tri in tris {
            match self.shards[Self::shard_idx(tri)].get(&tri) {
                Some(list) if !list.is_empty() => lists.push(list.as_slice()),
                _ => return Vec::new(),
            }
        }
        lists.sort_unstable_by_key(|l| l.len());
        let mut acc = lists[0].to_vec();
        for next in &lists[1..] {
            if acc.is_empty() {
                break;
            }
            acc = intersect_sorted(&acc, next);
        }
        acc
    }
}

fn literal_trigrams(bytes: &[u8]) -> Vec<u32> {
    if bytes.len() < 3 {
        return Vec::new();
    }
    let mut tris: Vec<u32> = bytes
        .windows(3)
        .map(|w| pack_trigram(w[0], w[1], w[2]))
        .collect();
    tris.sort_unstable();
    tris.dedup();
    tris
}

fn intersect_sorted(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(a.len().min(b.len()));
    if b.len() > a.len().saturating_mul(8) {
        // Galloping binary search when one posting list is much larger.
        let mut start = 0usize;
        for &x in a {
            match b[start..].binary_search(&x) {
                Ok(off) => {
                    out.push(x);
                    start += off + 1;
                }
                Err(off) => {
                    start += off;
                }
            }
            if start >= b.len() {
                break;
            }
        }
        return out;
    }

    let (mut i, mut j) = (0usize, 0usize);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                out.push(a[i]);
                i += 1;
                j += 1;
            }
        }
    }
    out
}

fn merge_sorted_in_place(dst: &mut Vec<u32>, src: &[u32]) {
    if src.is_empty() {
        return;
    }
    if dst.is_empty() {
        dst.extend_from_slice(src);
        return;
    }
    let mut merged = Vec::with_capacity(dst.len() + src.len());
    let (mut i, mut j) = (0usize, 0usize);
    while i < dst.len() && j < src.len() {
        match dst[i].cmp(&src[j]) {
            std::cmp::Ordering::Less => {
                merged.push(dst[i]);
                i += 1;
            }
            std::cmp::Ordering::Greater => {
                merged.push(src[j]);
                j += 1;
            }
            std::cmp::Ordering::Equal => {
                merged.push(dst[i]);
                i += 1;
                j += 1;
            }
        }
    }
    merged.extend_from_slice(&dst[i..]);
    merged.extend_from_slice(&src[j..]);
    *dst = merged;
}

/// Conservatively extracts guaranteed mandatory literal byte runs (>= 3 bytes) for each
/// top-level alternation branch of `pattern`. Returns `None` if any branch cannot be
/// soundly constrained (e.g. empty/short branch, optional quantifier on the only run,
/// or non-ASCII under case-insensitive flags).
fn extract_sound_regex_literal_branches(
    pattern: &str,
    case_sensitive: bool,
) -> Option<Vec<Vec<Vec<u8>>>> {
    let bytes = pattern.as_bytes();
    // Bail out on inline flags that could enable Unicode case folding or free-spacing (`(?x)`).
    if bytes.windows(2).any(|w| w == b"(?") {
        // Allow simple non-capturing `(?:...)`; bail on other inline flags like `(?i)`, `(?x)`.
        let mut idx = 0usize;
        while idx + 2 < bytes.len() {
            if bytes[idx] == b'(' && bytes[idx + 1] == b'?' && bytes[idx + 2] != b':' {
                return None;
            }
            idx += 1;
        }
    }

    let top_branches = split_top_level_alternations(bytes)?;
    let mut all_branches = Vec::with_capacity(top_branches.len());
    for branch in top_branches {
        let runs = extract_mandatory_runs(branch, case_sensitive)?;
        if runs.is_empty() {
            return None;
        }
        all_branches.push(runs);
    }
    Some(all_branches)
}

/// Advances past a regex escape starting at `bytes[start] == b'\\'`.
/// Handles multi-byte hex/unicode/property escapes (`\xNN`, `\x{...}`, `\uNNNN`, `\u{...}`,
/// `\UNNNNNNNN`, `\U{...}`, `\pL`, `\p{...}`, `\PL`, `\P{...}`). Returns `None` on
/// malformed escapes or `\Q...\E` literal-quote blocks so callers fall back to `All`.
fn skip_regex_escape(bytes: &[u8], start: usize) -> Option<usize> {
    let esc = *bytes.get(start + 1)?;
    match esc {
        b'x' => {
            if bytes.get(start + 2) == Some(&b'{') {
                skip_braced_escape(bytes, start + 2)
            } else if start + 4 <= bytes.len()
                && bytes[start + 2].is_ascii_hexdigit()
                && bytes[start + 3].is_ascii_hexdigit()
            {
                Some(start + 4)
            } else {
                None
            }
        }
        b'u' => {
            if bytes.get(start + 2) == Some(&b'{') {
                skip_braced_escape(bytes, start + 2)
            } else if start + 6 <= bytes.len()
                && bytes[start + 2..start + 6]
                    .iter()
                    .all(u8::is_ascii_hexdigit)
            {
                Some(start + 6)
            } else {
                None
            }
        }
        b'U' => {
            if bytes.get(start + 2) == Some(&b'{') {
                skip_braced_escape(bytes, start + 2)
            } else if start + 10 <= bytes.len()
                && bytes[start + 2..start + 10]
                    .iter()
                    .all(u8::is_ascii_hexdigit)
            {
                Some(start + 10)
            } else {
                None
            }
        }
        b'p' | b'P' => {
            if bytes.get(start + 2) == Some(&b'{') {
                skip_braced_escape(bytes, start + 2)
            } else {
                let prop = *bytes.get(start + 2)?;
                if prop.is_ascii_alphabetic() {
                    Some(start + 3)
                } else {
                    None
                }
            }
        }
        b'Q' | b'0'..=b'7' => None,
        _ => {
            let next = start + 1 + utf8_char_len(esc);
            (next <= bytes.len()).then_some(next)
        }
    }
}

fn skip_braced_escape(bytes: &[u8], open_brace: usize) -> Option<usize> {
    let mut j = open_brace + 1;
    while j < bytes.len() {
        if bytes[j] == b'}' {
            return Some(j + 1);
        }
        j += 1;
    }
    None
}

/// Advances past a regex character class starting at `bytes[start] == b'['`, honoring
/// Rust `regex-syntax` nesting (`[a-z&&[^c]]`), POSIX classes (`[[:alpha:]]`), leading
/// literal `]` (`[]a]`, `[^]a]`), and escapes inside classes.
fn skip_char_class(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start + 1;
    let mut depth = 1usize;
    if bytes.get(i) == Some(&b'^') {
        i += 1;
    }
    if bytes.get(i) == Some(&b']') {
        i += 1;
    }
    while i < bytes.len() && depth > 0 {
        match bytes[i] {
            b'\\' => {
                i = skip_regex_escape(bytes, i)?;
            }
            b'[' => {
                if bytes.get(i + 1) == Some(&b':') {
                    let mut j = i + 2;
                    while j + 1 < bytes.len() && !(bytes[j] == b':' && bytes[j + 1] == b']') {
                        j += 1;
                    }
                    if j + 1 >= bytes.len() {
                        return None;
                    }
                    i = j + 2;
                } else {
                    depth += 1;
                    i += 1;
                    if bytes.get(i) == Some(&b'^') {
                        i += 1;
                    }
                    if bytes.get(i) == Some(&b']') {
                        i += 1;
                    }
                }
            }
            b']' => {
                depth -= 1;
                i += 1;
            }
            _ => {
                i += 1;
            }
        }
    }
    (depth == 0).then_some(i)
}

fn split_top_level_alternations(bytes: &[u8]) -> Option<Vec<&[u8]>> {
    let mut branches = Vec::new();
    let mut start = 0usize;
    let mut paren_depth = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => {
                i = skip_regex_escape(bytes, i)?;
                continue;
            }
            b'[' => {
                i = skip_char_class(bytes, i)?;
                continue;
            }
            b'(' => {
                paren_depth += 1;
            }
            b')' => {
                paren_depth = paren_depth.checked_sub(1)?;
            }
            b'|' if paren_depth == 0 => {
                branches.push(&bytes[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if paren_depth != 0 {
        return None;
    }
    branches.push(&bytes[start..]);
    Some(branches)
}

fn is_zero_allowing_quantifier(bytes: &[u8], pos: usize) -> bool {
    match bytes.get(pos).copied() {
        Some(b'?' | b'*') => true,
        Some(b'{') => {
            // `{0}` or `{0,N}` or `{,N}` allows zero occurrences.
            matches!(bytes.get(pos + 1).copied(), Some(b'0' | b','))
        }
        _ => false,
    }
}

fn skip_quantifier(bytes: &[u8], pos: usize) -> usize {
    match bytes.get(pos).copied() {
        Some(b'?' | b'*' | b'+') => {
            if bytes.get(pos + 1) == Some(&b'?') {
                pos + 2
            } else {
                pos + 1
            }
        }
        Some(b'{') => {
            let mut j = pos + 1;
            while j < bytes.len() && bytes[j] != b'}' {
                j += 1;
            }
            if j < bytes.len() {
                let end = j + 1;
                if bytes.get(end) == Some(&b'?') {
                    end + 1
                } else {
                    end
                }
            } else {
                pos + 1
            }
        }
        _ => pos,
    }
}

fn extract_mandatory_runs(branch: &[u8], case_sensitive: bool) -> Option<Vec<Vec<u8>>> {
    let mut runs: Vec<Vec<u8>> = Vec::new();
    let mut cur: Vec<u8> = Vec::new();
    let mut i = 0usize;

    let flush = |cur: &mut Vec<u8>, runs: &mut Vec<Vec<u8>>| {
        if cur.len() >= 3 {
            runs.push(std::mem::take(cur));
        } else {
            cur.clear();
        }
    };

    while i < branch.len() {
        let b = branch[i];
        match b {
            b'\\' => {
                let esc = *branch.get(i + 1)?;
                let next_pos = skip_regex_escape(branch, i)?;
                // Escaped punctuation/metacharacters are literal bytes; character-class
                // and multi-byte escapes (\d, \w, \s, \b, \p, \x, \u, \U) break the run.
                let literal_byte = match esc {
                    b'.' | b'+' | b'*' | b'?' | b'^' | b'$' | b'(' | b')' | b'[' | b']' | b'{'
                    | b'}' | b'|' | b'\\' | b'/' | b'-' | b':' | b'_' => Some(esc),
                    _ => None,
                };
                if let Some(lit) = literal_byte {
                    if is_zero_allowing_quantifier(branch, next_pos) {
                        flush(&mut cur, &mut runs);
                        i = skip_quantifier(branch, next_pos);
                    } else if matches!(branch.get(next_pos), Some(b'+' | b'{')) {
                        cur.push(lit);
                        flush(&mut cur, &mut runs);
                        i = skip_quantifier(branch, next_pos);
                    } else {
                        cur.push(lit);
                        i = next_pos;
                    }
                } else {
                    flush(&mut cur, &mut runs);
                    i = skip_quantifier(branch, next_pos);
                }
            }
            b'[' => {
                flush(&mut cur, &mut runs);
                let after_class = skip_char_class(branch, i)?;
                i = skip_quantifier(branch, after_class);
            }
            b'(' => {
                flush(&mut cur, &mut runs);
                let mut depth = 1usize;
                let group_start = i;
                i += 1;
                while i < branch.len() && depth > 0 {
                    match branch[i] {
                        b'\\' => {
                            i = skip_regex_escape(branch, i)?;
                            continue;
                        }
                        b'[' => {
                            i = skip_char_class(branch, i)?;
                            continue;
                        }
                        b'(' => depth += 1,
                        b')' => depth -= 1,
                        _ => {}
                    }
                    i += 1;
                }
                if depth != 0 {
                    return None;
                }
                let group_end = i;
                let optional_group = is_zero_allowing_quantifier(branch, group_end);
                // If this is a mandatory non-alternating group like `(?:foo)` or `(foo)`,
                // we can safely harvest guaranteed runs from inside it.
                if !optional_group && group_end > group_start + 2 {
                    let mut inner_start = group_start + 1;
                    if branch.get(inner_start..inner_start + 2) == Some(b"?:") {
                        inner_start += 2;
                    }
                    let inner = &branch[inner_start..group_end - 1];
                    if let Some(sub_branches) = split_top_level_alternations(inner)
                        && sub_branches.len() == 1
                        && let Some(sub_runs) =
                            extract_mandatory_runs(sub_branches[0], case_sensitive)
                    {
                        runs.extend(sub_runs);
                    }
                }
                i = skip_quantifier(branch, group_end);
            }
            b'.' | b'^' | b'$' | b'|' | b')' => {
                flush(&mut cur, &mut runs);
                i = skip_quantifier(branch, i + 1);
            }
            b'?' | b'*' | b'+' | b'{' => {
                // Standalone quantifier should already have been consumed by its atom.
                flush(&mut cur, &mut runs);
                i = skip_quantifier(branch, i);
            }
            _ => {
                // Multi-byte UTF-8 sequence: handle as a whole char so quantifiers attach to the full char.
                let char_len = utf8_char_len(b);
                let next_pos = (i + char_len).min(branch.len());
                if !case_sensitive && b >= 0x80 {
                    return None;
                }
                if is_zero_allowing_quantifier(branch, next_pos) {
                    flush(&mut cur, &mut runs);
                    i = skip_quantifier(branch, next_pos);
                } else if matches!(branch.get(next_pos), Some(b'+' | b'{')) {
                    cur.extend_from_slice(&branch[i..next_pos]);
                    flush(&mut cur, &mut runs);
                    i = skip_quantifier(branch, next_pos);
                } else {
                    cur.extend_from_slice(&branch[i..next_pos]);
                    i = next_pos;
                }
            }
        }
    }
    flush(&mut cur, &mut runs);
    Some(runs)
}

#[inline]
fn utf8_char_len(first: u8) -> usize {
    if first < 0x80 {
        1
    } else if first < 0xE0 {
        2
    } else if first < 0xF0 {
        3
    } else {
        4
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_sample_index() -> TrigramIndex {
        let docs = [
            (
                0u32,
                b"fn extract_symbols(path: &Path) -> Vec<OutlineSymbol>".as_slice(),
            ),
            (
                1u32,
                b"pub fn dispatch_bus_event(ev: &Event) { coreComputeOrder(); }".as_slice(),
            ),
            (2u32, b"let fobar = 1; // missing second o".as_slice()),
            (3u32, b"let foobar = 2; // has both o".as_slice()),
            (4u32, "中文测试函数 handle_utf8_payload()".as_bytes()),
        ];
        let entries = docs
            .iter()
            .map(|(id, bytes)| (*id, extract_unique_trigrams(bytes)))
            .collect();
        TrigramIndex::build_from_files(entries)
    }

    #[test]
    fn literal_and_case_insensitive_queries_prune_accurately() {
        let idx = build_sample_index();
        assert_eq!(
            idx.query_literal("extract_symbols", true),
            TrigramQueryResult::Candidates(vec![0])
        );
        assert_eq!(
            idx.query_literal("EXTRACT_SYMBOLS", false),
            TrigramQueryResult::Candidates(vec![0])
        );
        assert_eq!(idx.query_literal("fn", true), TrigramQueryResult::All);
        assert_eq!(
            idx.query_literal("中文测试", true),
            TrigramQueryResult::Candidates(vec![4])
        );
    }

    #[test]
    fn regex_soundness_handles_quantifiers_and_alternation() {
        let idx = build_sample_index();
        // `foo?bar` MUST include both `fobar` (id 2) and `foobar` (id 3).
        assert_eq!(
            idx.query_regex(r"foo?bar", true),
            TrigramQueryResult::Candidates(vec![2, 3])
        );
        assert_eq!(
            idx.query_regex(r"extract_symbols|dispatch_bus_event", true),
            TrigramQueryResult::Candidates(vec![0, 1])
        );
        assert_eq!(
            idx.query_regex(r"\b(?:coreComputeOrder)\b", true),
            TrigramQueryResult::Candidates(vec![1])
        );
        // Unbounded alternation branch falls back to All soundly.
        assert_eq!(
            idx.query_regex(r"extract_symbols|ab", true),
            TrigramQueryResult::All
        );
    }

    #[test]
    fn incremental_upsert_and_remove_keep_postings_consistent() {
        let mut idx = build_sample_index();
        idx.upsert_file(1, extract_unique_trigrams(b"fn totally_new_handler() {}"));
        assert_eq!(
            idx.query_literal("dispatch_bus_event", true),
            TrigramQueryResult::Candidates(vec![])
        );
        assert_eq!(
            idx.query_literal("totally_new_handler", true),
            TrigramQueryResult::Candidates(vec![1])
        );
        idx.remove_file(1);
        assert_eq!(
            idx.query_literal("totally_new_handler", true),
            TrigramQueryResult::Candidates(vec![])
        );
    }

    #[test]
    fn regex_multi_char_escapes_and_nested_posix_classes_never_false_negative() {
        let docs = [
            (0u32, b"fooAbar".as_slice()),
            (1u32, b"barfoo".as_slice()),
            (2u32, b"Xfoo".as_slice()),
            (3u32, b"afoo".as_slice()),
            (4u32, b"]foo".as_slice()),
            (
                5u32,
                "kelvin_\u{212A}elvin and long_\u{017F}tring".as_bytes(),
            ),
        ];
        let entries = docs
            .iter()
            .map(|(id, bytes)| (*id, extract_unique_trigrams(bytes)))
            .collect();
        let idx = TrigramIndex::build_from_files(entries);

        let contains = |res: TrigramQueryResult, id: u32| match res {
            TrigramQueryResult::All => true,
            TrigramQueryResult::Candidates(ids) => ids.contains(&id),
        };

        // Multi-char escapes must NOT leak hex digits or property letters into literal runs.
        assert!(contains(idx.query_regex(r"foo\x41bar", true), 0));
        assert!(contains(idx.query_regex(r"foo\x{41}bar", true), 0));
        assert!(contains(idx.query_regex(r"bar\u0041?foo", true), 1));
        assert!(contains(idx.query_regex(r"bar\u{0041}?foo", true), 1));
        assert!(contains(idx.query_regex(r"\pLfoo", true), 2));
        assert!(contains(idx.query_regex(r"\p{Latin}foo", true), 2));

        // Nested and POSIX character classes must NOT leak outer `]` into `"]foo"`.
        assert!(contains(idx.query_regex(r"[[:alpha:]]foo", true), 3));
        assert!(contains(idx.query_regex(r"[a-z&&[^c]]foo", true), 3));
        assert!(contains(idx.query_regex(r"[]a]foo", true), 3));
        assert!(contains(idx.query_regex(r"[]a]foo", true), 4));
        assert!(contains(idx.query_regex(r"[^]b]foo", true), 3));
        assert!(contains(
            idx.query_regex(r"[[:alpha:]]foo|bar\u0041?foo", true),
            1
        ));
        assert!(contains(
            idx.query_regex(r"[[:alpha:]]foo|bar\u0041?foo", true),
            3
        ));

        // Rare Unicode characters folding to ASCII ('K' -> 'k', 'ſ' -> 's') stay in overflow_files.
        assert!(contains(idx.query_literal("kelvin", false), 5));
        assert!(contains(idx.query_literal("string", false), 5));
    }
}
