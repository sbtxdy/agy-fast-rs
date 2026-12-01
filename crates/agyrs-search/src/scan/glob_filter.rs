//! Comma-separated glob filter parsing with `!` negation and hidden/ignored dir detection.

use crate::parse::types::{GlobKind, SearchQuery, SearchQueryType};
use agyrs_core::lang::is_lockfile_path;
use agyrs_core::paths::{DEFAULT_IGNORE_DIRS, to_posix_path};
use globset::{GlobBuilder, GlobMatcher};
use std::collections::HashSet;
use std::path::Path;

#[derive(Debug, Clone)]
pub struct GlobRule {
    pub pattern: String,
    matcher: GlobMatcher,
    match_basename: bool,
    dir_only: bool,
    dir_subtree_matcher: Option<GlobMatcher>,
    dir_prune_matcher: Option<GlobMatcher>,
}

impl GlobRule {
    fn matches(&self, rel_posix: &str, base: &str, is_dir: bool) -> bool {
        let self_match = (!self.dir_only || is_dir)
            && (self.matcher.is_match(rel_posix)
                || (self.match_basename && self.matcher.is_match(base)));
        self_match
            || self
                .dir_subtree_matcher
                .as_ref()
                .is_some_and(|m| m.is_match(rel_posix))
    }
}

#[derive(Debug, Clone)]
pub struct ParsedGlobFilter {
    pub positives: Vec<GlobRule>,
    pub negatives: Vec<GlobRule>,
    pub targets_hidden: bool,
    case_sensitive: bool,
}

impl ParsedGlobFilter {
    pub fn matches(&self, rel_posix: &str) -> bool {
        self.matches_paths(rel_posix, None, false)
    }

    pub fn matches_paths(
        &self,
        rel_to_root: &str,
        display_rel: Option<&str>,
        is_dir: bool,
    ) -> bool {
        let candidates = [Some(rel_to_root), display_rel];
        if !self.positives.is_empty()
            && !self.positives.iter().any(|r| {
                candidates.into_iter().flatten().any(|cand| {
                    let base = cand.rsplit('/').next().unwrap_or(cand);
                    r.matches(cand, base, is_dir)
                })
            })
        {
            return false;
        }
        if !self.negatives.is_empty()
            && self.negatives.iter().any(|r| {
                candidates.into_iter().flatten().any(|cand| {
                    let base = cand.rsplit('/').next().unwrap_or(cand);
                    r.matches(cand, base, is_dir)
                })
            })
        {
            return false;
        }
        true
    }

    pub fn has_negatives(&self) -> bool {
        !self.negatives.is_empty()
    }

    pub fn excludes_dir(
        &self,
        rel_to_root: &str,
        display_rel: Option<&str>,
        files_only: bool,
    ) -> bool {
        if self.negatives.is_empty() {
            return false;
        }
        let candidates = [Some(rel_to_root), display_rel];
        self.negatives.iter().any(|rule| {
            let matches_dir_subtree = rule.dir_subtree_matcher.is_some()
                || rule.pattern == "**"
                || rule.pattern.ends_with("/**");
            if matches_dir_subtree
                && candidates.into_iter().flatten().any(|cand| {
                    let base = cand.rsplit('/').next().unwrap_or(cand);
                    rule.matches(cand, base, true)
                })
            {
                return true;
            }
            files_only
                && rule.dir_prune_matcher.as_ref().is_some_and(|prune| {
                    candidates
                        .into_iter()
                        .flatten()
                        .any(|cand| prune.is_match(cand))
                })
        })
    }

    pub fn targets_dir(&self, dir: &str) -> bool {
        self.positives.iter().any(|rule| {
            if self.case_sensitive {
                glob_targets_dir(&rule.pattern, dir)
            } else {
                to_posix_path(&rule.pattern)
                    .split(['/', ',', '{', '}'])
                    .any(|seg| seg.eq_ignore_ascii_case(dir))
            }
        })
    }
}

pub fn compile_glob_matcher(
    pattern: &str,
    raw_input: &str,
    case_sensitive: bool,
) -> Result<GlobMatcher, String> {
    GlobBuilder::new(pattern)
        .literal_separator(true)
        .backslash_escape(false)
        .empty_alternates(true)
        .case_insensitive(!case_sensitive)
        .build()
        .map(|g| g.compile_matcher())
        .map_err(|e| format!("Invalid glob pattern '{raw_input}': {e}"))
}

fn find_closing_bracket(bytes: &[u8], open_idx: usize) -> Option<usize> {
    let mut i = open_idx + 1;
    if i < bytes.len() && (bytes[i] == b'!' || bytes[i] == b'^') {
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b']' {
        i += 1;
    }
    while i < bytes.len() {
        if bytes[i] == b']' {
            return Some(i);
        }
        i += 1;
    }
    None
}

pub fn split_top_level_glob_list(raw: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let bytes = raw.as_bytes();
    let mut brace_depth = 0usize;
    let mut start = 0usize;
    let mut i = 0usize;

    while i < bytes.len() {
        match bytes[i] {
            b'[' => {
                if let Some(close) = find_closing_bracket(bytes, i) {
                    i = close + 1;
                    continue;
                }
            }
            b'{' => brace_depth += 1,
            b'}' => brace_depth = brace_depth.saturating_sub(1),
            b',' if brace_depth == 0 => {
                parts.push(&raw[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    parts.push(&raw[start..]);
    parts
}

pub fn pattern_targets_hidden(pattern: &str) -> bool {
    let normalized = to_posix_path(pattern);
    let mut s = normalized.as_str();
    while let Some(rest) = s.strip_prefix("./") {
        s = rest;
    }
    let bytes = s.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b != b'.' {
            continue;
        }
        let prev_ok = idx == 0 || matches!(bytes[idx - 1], b'/' | b',' | b'{');
        let next_ok = bytes
            .get(idx + 1)
            .is_some_and(|&nb| nb != b'.' && nb != b'/');
        if prev_ok && next_ok {
            return true;
        }
    }
    false
}

pub fn glob_targets_dir(glob: &str, dir: &str) -> bool {
    to_posix_path(glob)
        .split(['/', ',', '{', '}'])
        .any(|seg| seg == dir)
}

const LOCKFILE_GLOB_MARKERS: &[&str] = &[
    ".lock",
    "*lock",
    "lockfile",
    "-lock.",
    "-lock*",
    "lock.json",
    "lock.yaml",
    "lock.yml",
    "lock.toml",
    "lock.hcl",
    "locks",
    "shrinkwrap",
    "go.sum",
    ".sum",
];

/// Returns `true` when any positive (non-`!`) segment in `raw_glob` explicitly targets lockfiles
/// (e.g. `*.lock`, `Cargo.lock`, `package-lock.json`, `pnpm-lock.yaml`, `go.sum`), rather than
/// generic wildcards like `*`, `**/*`, `*.json`, or `*.yaml`.
pub(crate) fn glob_explicitly_targets_lockfile(raw_glob: Option<&str>) -> bool {
    let Some(raw) = raw_glob else {
        return false;
    };
    split_top_level_glob_list(raw).into_iter().any(|part| {
        let trimmed = part.trim();
        if trimmed.is_empty() || trimmed.starts_with('!') {
            return false;
        }
        let lower = to_posix_path(trimmed).to_ascii_lowercase();
        LOCKFILE_GLOB_MARKERS
            .iter()
            .any(|marker| lower.contains(marker))
    })
}

fn file_type_explicitly_targets_lockfile(file_type: Option<&str>) -> bool {
    let Some(raw) = file_type else {
        return false;
    };
    let key = raw.trim().trim_start_matches('.');
    key.eq_ignore_ascii_case("lock")
        || key.eq_ignore_ascii_case("lockb")
        || key.eq_ignore_ascii_case("sum")
}

/// Returns `true` when `rel_posix` is a known package-manager lockfile that should be skipped by
/// default during `text`/`regex` directory searches (consistent across indexed and disk scanners).
pub(crate) fn should_skip_lockfile(query: &SearchQuery, rel_posix: &str) -> bool {
    if query.include_ignored
        || !matches!(
            query.query_type,
            SearchQueryType::Text | SearchQueryType::Regex
        )
    {
        return false;
    }
    if !is_lockfile_path(Path::new(rel_posix)) {
        return false;
    }
    !glob_explicitly_targets_lockfile(query.glob.as_deref())
        && !file_type_explicitly_targets_lockfile(query.file_type.as_deref())
}

pub fn parse_glob_filter(
    raw: Option<&str>,
    case_sensitive: bool,
) -> Result<Option<ParsedGlobFilter>, String> {
    parse_glob_filter_for_kind(raw, case_sensitive, GlobKind::File)
}

pub fn parse_glob_filter_for_kind(
    raw: Option<&str>,
    case_sensitive: bool,
    kind: GlobKind,
) -> Result<Option<ParsedGlobFilter>, String> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    if raw.is_empty() {
        return Ok(None);
    }
    let items: Vec<&str> = split_top_level_glob_list(raw)
        .into_iter()
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    if items.is_empty() {
        return Err(format!("Invalid glob pattern '{raw}': pattern is empty"));
    }

    let mut positives = Vec::new();
    let mut negatives = Vec::new();

    for item in items {
        let (negated, rest) = match item.strip_prefix('!') {
            Some(r) => (true, r),
            None => (false, item),
        };
        let body = to_posix_path(rest.trim());
        if body.is_empty() {
            return Err(format!("Invalid glob pattern '{raw}': empty rule '{item}'"));
        }
        let anchored = body.starts_with('/') || body.starts_with("./");
        let mut stripped = body.as_str();
        loop {
            if let Some(next) = stripped.strip_prefix('/') {
                stripped = next;
            } else if let Some(next) = stripped.strip_prefix("./") {
                stripped = next;
            } else {
                break;
            }
        }
        if stripped.is_empty() {
            return Err(format!(
                "Invalid glob pattern '{raw}': empty path in '{item}'"
            ));
        }

        let dir_only = stripped.ends_with('/');
        let rule = if dir_only && !negated {
            let dir_body = stripped.trim_end_matches('/');
            if dir_body.is_empty() {
                return Err(format!(
                    "Invalid glob pattern '{raw}': empty path in '{item}'"
                ));
            }
            let rooted = anchored || dir_body.contains('/');
            match kind {
                GlobKind::File => {
                    let pattern = if rooted {
                        format!("{dir_body}/**")
                    } else {
                        format!("**/{dir_body}/**")
                    };
                    let matcher = compile_glob_matcher(&pattern, raw, case_sensitive)?;
                    GlobRule {
                        pattern,
                        matcher,
                        match_basename: false,
                        dir_only: false,
                        dir_subtree_matcher: None,
                        dir_prune_matcher: None,
                    }
                }
                GlobKind::Directory => {
                    let pattern = dir_body.to_string();
                    let matcher = compile_glob_matcher(&pattern, raw, case_sensitive)?;
                    GlobRule {
                        pattern,
                        matcher,
                        match_basename: !rooted,
                        dir_only: true,
                        dir_subtree_matcher: None,
                        dir_prune_matcher: None,
                    }
                }
                GlobKind::All => {
                    let pattern = dir_body.to_string();
                    let sub_pat = if rooted {
                        format!("{dir_body}/**")
                    } else {
                        format!("**/{dir_body}/**")
                    };
                    let matcher = compile_glob_matcher(&pattern, raw, case_sensitive)?;
                    let dir_subtree_matcher =
                        Some(compile_glob_matcher(&sub_pat, raw, case_sensitive)?);
                    GlobRule {
                        pattern,
                        matcher,
                        match_basename: !rooted,
                        dir_only: true,
                        dir_subtree_matcher,
                        dir_prune_matcher: None,
                    }
                }
            }
        } else {
            let pattern = if dir_only {
                let dir_body = stripped.trim_end_matches('/');
                if dir_body.is_empty() {
                    return Err(format!(
                        "Invalid glob pattern '{raw}': empty path in '{item}'"
                    ));
                }
                dir_body.to_string()
            } else {
                stripped.to_string()
            };
            let match_basename = !anchored && !pattern.contains('/');
            let dir_subtree_matcher = if negated && !pattern.ends_with("/**") && pattern != "**" {
                let sub_pat = if anchored || pattern.contains('/') {
                    format!("{pattern}/**")
                } else {
                    format!("**/{pattern}/**")
                };
                Some(compile_glob_matcher(&sub_pat, raw, case_sensitive)?)
            } else {
                None
            };
            let dir_prune_matcher = if negated
                && let Some(dir_prefix) = pattern.strip_suffix("/**")
            {
                let dir_prefix = dir_prefix.trim_end_matches('/');
                if dir_prefix.is_empty() {
                    None
                } else {
                    Some(compile_glob_matcher(dir_prefix, raw, case_sensitive)?)
                }
            } else {
                None
            };
            let matcher = compile_glob_matcher(&pattern, raw, case_sensitive)?;
            GlobRule {
                pattern,
                matcher,
                match_basename,
                dir_only,
                dir_subtree_matcher,
                dir_prune_matcher,
            }
        };
        if negated {
            negatives.push(rule);
        } else {
            positives.push(rule);
        }
    }

    let targets_hidden = positives
        .iter()
        .any(|rule| pattern_targets_hidden(&rule.pattern));

    Ok(Some(ParsedGlobFilter {
        positives,
        negatives,
        targets_hidden,
        case_sensitive,
    }))
}

pub fn resolve_unignored_dirs(
    include_ignored: bool,
    filters: &[Option<&ParsedGlobFilter>],
) -> HashSet<String> {
    let mut unignored = HashSet::new();
    let targets = |dir: &str| {
        filters
            .iter()
            .any(|f| f.is_some_and(|filter| filter.targets_dir(dir)))
    };
    if include_ignored {
        if targets(".git") {
            unignored.insert(".git".to_string());
        }
        return unignored;
    }
    for &dir in DEFAULT_IGNORE_DIRS {
        if targets(dir) {
            unignored.insert(dir.to_string());
        }
    }
    unignored
}

fn literal_leading_dir_prefix(pattern: &str, include_last_seg: bool) -> Option<String> {
    let segs: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
    let dir_seg_count = if include_last_seg {
        segs.len()
    } else if segs.len() < 2 {
        return None;
    } else {
        segs.len() - 1
    };
    let mut literal_segs = Vec::new();
    for &seg in &segs[..dir_seg_count] {
        if seg
            .bytes()
            .any(|b| matches!(b, b'*' | b'?' | b'[' | b']' | b'{' | b'}'))
        {
            break;
        }
        literal_segs.push(seg);
    }
    if literal_segs.is_empty() {
        None
    } else {
        Some(literal_segs.join("/"))
    }
}

fn path_prefixes_overlap(a: &str, b: &str) -> bool {
    let eq = |x: &str, y: &str| {
        if cfg!(any(windows, target_os = "macos")) {
            x.eq_ignore_ascii_case(y)
        } else {
            x == y
        }
    };
    let a_segs: Vec<&str> = a.split('/').filter(|s| !s.is_empty()).collect();
    let b_segs: Vec<&str> = b.split('/').filter(|s| !s.is_empty()).collect();
    !a_segs.is_empty()
        && !b_segs.is_empty()
        && a_segs
            .iter()
            .zip(b_segs.iter())
            .all(|(sa, sb)| eq(sa, sb))
}

pub fn build_glob_path_mismatch_hint(
    base_cwd: &Path,
    search_root: &Path,
    root_rel_prefix: Option<&str>,
    raw_glob: Option<&str>,
    filter: Option<&ParsedGlobFilter>,
) -> Option<String> {
    let prefix = root_rel_prefix.filter(|p| !p.is_empty())?;
    let raw = raw_glob.map(str::trim).filter(|s| !s.is_empty())?;
    let gf = filter?;
    if gf.positives.is_empty() {
        return None;
    }
    let mut any_exists_at_cwd = false;
    for rule in &gf.positives {
        let lead =
            literal_leading_dir_prefix(&rule.pattern, rule.dir_only && !rule.match_basename)?;
        if path_prefixes_overlap(prefix, &lead) || search_root.join(&lead).exists() {
            return None;
        }
        if base_cwd.join(lead).exists() {
            any_exists_at_cwd = true;
        }
    }
    if any_exists_at_cwd {
        Some(format!(
            "[hint: glob \"{raw}\" targets paths outside path \"{prefix}\" — omit 'path' or adjust 'glob']"
        ))
    } else {
        None
    }
}
