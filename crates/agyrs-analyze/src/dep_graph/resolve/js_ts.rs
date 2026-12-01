//! JS/TS/Vue/Svelte import path resolution and JSONC `tsconfig.json` / `jsconfig.json` loading.

use super::{ImportResolver, MAX_CONFIG_BYTES, ResolvedImport, WildcardPattern, clean_specifier};
use crate::common::read_bounded_text;
use agyrs_core::paths::{
    canonicalize_best_effort, join_posix, normalize_rel_posix, parent_posix, rel_posix_under,
};
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

const MAX_TSCONFIG_DEPTH: usize = 12;

const MAX_TSCONFIG_VISITS: usize = 128;

const JS_TS_EXTS: &[&str] = &[
    ".ts", ".tsx", ".mts", ".cts", ".d.ts", ".d.mts", ".d.cts", ".js", ".jsx", ".mjs", ".cjs",
    ".vue", ".svelte",
];

#[derive(Debug, Clone, PartialEq, Eq)]
struct TsPathTarget {
    base_dir: String,
    template: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TsPathRule {
    pattern: WildcardPattern,
    config_dir: String,
    targets: Vec<TsPathTarget>,
}

#[derive(Debug, Clone)]
pub(super) struct TsConfigPaths {
    explicit_base_urls: Vec<(String, String)>,
    rules: Vec<TsPathRule>,
}

fn is_dir_in_scope(config_dir: &str, source_rel: &str) -> bool {
    config_dir.is_empty()
        || source_rel == config_dir
        || source_rel
            .strip_prefix(config_dir)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn push_unique_base_url(vec: &mut Vec<(String, String)>, config_dir: String, base_url: String) {
    if !base_url.is_empty()
        && !vec
            .iter()
            .any(|(c, b)| c == &config_dir && b == &base_url)
    {
        vec.push((config_dir, base_url));
    }
}

fn push_unique_rule(rules: &mut Vec<TsPathRule>, rule: TsPathRule) {
    if !rules.contains(&rule) {
        rules.push(rule);
    }
}

fn strip_url_query_fragment(spec: &str) -> &str {
    let without_query = spec.split('?').next().unwrap_or(spec);
    without_query.split('#').next().unwrap_or(without_query)
}

impl ImportResolver {
    pub(super) fn probe_js_ts_target(&self, raw_rel: &str) -> Option<String> {
        let normalized = normalize_rel_posix(raw_rel)?;
        if normalized.is_empty() {
            return None;
        }
        if let Some(hit) = self.lookup_known(&normalized) {
            return Some(hit);
        }

        // ESM TypeScript imports often write `./foo.js` for on-disk `./foo.ts`, `./foo.tsx`, or `.d.ts`.
        const REMAPS: &[(&str, &[&str])] = &[
            (".js", &[".ts", ".tsx", ".mts", ".cts", ".d.ts", ".jsx"]),
            (".mjs", &[".mts", ".d.mts", ".ts", ".d.ts"]),
            (".cjs", &[".cts", ".d.cts", ".ts", ".d.ts"]),
            (".jsx", &[".tsx", ".ts", ".d.ts"]),
        ];
        for (src_ext, replacements) in REMAPS {
            if let Some(stem) = normalized.strip_suffix(src_ext) {
                for rep in *replacements {
                    if let Some(hit) = self.lookup_known(&format!("{stem}{rep}")) {
                        return Some(hit);
                    }
                }
            }
        }

        for ext in JS_TS_EXTS {
            if let Some(hit) = self.lookup_known(&format!("{normalized}{ext}")) {
                return Some(hit);
            }
        }
        for ext in JS_TS_EXTS {
            if let Some(hit) = self.lookup_known(&format!("{normalized}/index{ext}")) {
                return Some(hit);
            }
        }
        None
    }

    pub(super) fn resolve_js_ts(&self, source_rel: &str, raw_spec: &str) -> ResolvedImport {
        let cleaned_owned = clean_specifier(raw_spec);
        let cleaned = strip_url_query_fragment(&cleaned_owned);
        if cleaned.is_empty() {
            return ResolvedImport::External(String::new());
        }

        if cleaned.starts_with("./")
            || cleaned.starts_with("../")
            || cleaned == "."
            || cleaned == ".."
        {
            let joined = join_posix(parent_posix(source_rel), cleaned);
            return match self.probe_js_ts_target(&joined) {
                Some(target) => ResolvedImport::Local(vec![target]),
                None => ResolvedImport::External(cleaned.to_string()),
            };
        }

        if let Some(ref ts) = self.ts_config {
            let try_rule = |rule: &TsPathRule| -> Option<String> {
                let captured = rule.pattern.capture(cleaned)?;
                rule.targets.iter().find_map(|target| {
                    let replaced = rule.pattern.expand(&target.template, captured);
                    self.probe_js_ts_target(&join_posix(&target.base_dir, &replaced))
                })
            };
            let mut scoped_rules: Vec<&TsPathRule> = ts
                .rules
                .iter()
                .filter(|r| is_dir_in_scope(&r.config_dir, source_rel))
                .collect();
            scoped_rules.sort_by_key(|r| std::cmp::Reverse(r.config_dir.len()));
            if let Some(hit) = scoped_rules.into_iter().find_map(try_rule) {
                return ResolvedImport::Local(vec![hit]);
            }
        }

        if let Some(hit) = self.resolve_js_workspace_import(source_rel, cleaned) {
            return ResolvedImport::Local(vec![hit]);
        }

        if let Some(ref ts) = self.ts_config {
            let mut scoped_bases: Vec<&(String, String)> = ts
                .explicit_base_urls
                .iter()
                .filter(|(cfg_dir, _)| is_dir_in_scope(cfg_dir, source_rel))
                .collect();
            scoped_bases.sort_by_key(|(cfg_dir, _)| std::cmp::Reverse(cfg_dir.len()));
            for (_, base_url) in scoped_bases {
                if let Some(hit) = self.probe_js_ts_target(&join_posix(base_url, cleaned)) {
                    return ResolvedImport::Local(vec![hit]);
                }
            }
        }

        if let Some(root_rel) = cleaned.strip_prefix('/')
            && let Some(hit) = self.probe_js_ts_target(root_rel)
        {
            return ResolvedImport::Local(vec![hit]);
        }

        ResolvedImport::External(cleaned.to_string())
    }
}

fn skip_jsonc_ws_and_comments(bytes: &[u8], mut i: usize) -> usize {
    let len = bytes.len();
    while i < len {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
        } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
        } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
        } else {
            break;
        }
    }
    i
}

/// Single-pass JSONC stripper removing `//` comments, `/* ... */` comments, and trailing commas
/// outside double-quoted strings.
pub(crate) fn strip_jsonc(input: &str) -> String {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;

    while i < len {
        match bytes[i] {
            b'"' => {
                let start = i;
                i += 1;
                while i < len {
                    if bytes[i] == b'\\' && i + 1 < len {
                        i += 2;
                    } else if bytes[i] == b'"' {
                        i += 1;
                        break;
                    } else {
                        i += 1;
                    }
                }
                out.push_str(&input[start..i]);
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                i += 2;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(len);
            }
            b',' => {
                let next = skip_jsonc_ws_and_comments(bytes, i + 1);
                if !matches!(bytes.get(next), Some(b'}' | b']')) {
                    out.push(',');
                }
                i += 1;
            }
            _ => {
                let ch_len = input[i..].chars().next().map_or(1, char::len_utf8);
                out.push_str(&input[i..i + ch_len]);
                i += ch_len;
            }
        }
    }
    out
}

struct LoadedTsConfig {
    effective_base_url: Option<String>,
    explicit_base_urls: Vec<(String, String)>,
    rules: Vec<TsPathRule>,
}

fn resolve_local_tsconfig_path(base_dir: &Path, raw_ref: &str) -> Option<PathBuf> {
    let trimmed = raw_ref.trim();
    if trimmed.is_empty() {
        return None;
    }
    let cand = base_dir.join(trimmed);
    if cand.is_file() {
        return Some(cand);
    }
    if cand.is_dir() {
        let nested = cand.join("tsconfig.json");
        if nested.is_file() {
            return Some(nested);
        }
    }
    if !trimmed.ends_with(".json") {
        let with_ext = base_dir.join(format!("{trimmed}.json"));
        if with_ext.is_file() {
            return Some(with_ext);
        }
    }
    None
}

struct TsConfigLoadState<'a> {
    canon_root: &'a Path,
    visited_concrete: HashSet<PathBuf>,
    active_stack: HashSet<PathBuf>,
    remaining_visits: usize,
}

fn expand_ts_base_url(
    raw_base: &str,
    own_config_dir: &str,
    target_config_dir: &str,
) -> Option<String> {
    let normalized = raw_base.trim().replace('\\', "/");
    if normalized.is_empty() {
        return None;
    }
    let joined = if let Some(rest) = normalized.strip_prefix("${configDir}")
        && (rest.is_empty() || rest.starts_with('/'))
    {
        join_posix(target_config_dir, rest)
    } else {
        join_posix(own_config_dir, &normalized)
    };
    normalize_rel_posix(&joined)
}

fn expand_ts_path_target(
    raw_target: &str,
    effective_base: &str,
    target_config_dir: &str,
) -> Option<TsPathTarget> {
    let normalized = raw_target.trim().replace('\\', "/");
    if normalized.is_empty() {
        return None;
    }
    if let Some(rest) = normalized.strip_prefix("${configDir}")
        && (rest.is_empty() || rest.starts_with('/'))
    {
        let combined = join_posix(target_config_dir, rest);
        let template = if let Some((pre, suf)) = combined.split_once('*') {
            let norm_pre = normalize_rel_posix(pre)?;
            if pre.ends_with('/') && !norm_pre.is_empty() {
                format!("{norm_pre}/*{suf}")
            } else {
                format!("{norm_pre}*{suf}")
            }
        } else {
            normalize_rel_posix(&combined)?
        };
        if template.is_empty() {
            return None;
        }
        return Some(TsPathTarget {
            base_dir: String::new(),
            template,
        });
    }
    Some(TsPathTarget {
        base_dir: effective_base.to_string(),
        template: normalized,
    })
}

fn tsconfig_kind_rank(rel: &str) -> Option<u8> {
    let file_name = rel.rsplit('/').next().unwrap_or(rel);
    if file_name.eq_ignore_ascii_case("tsconfig.json") {
        Some(0)
    } else if file_name.eq_ignore_ascii_case("jsconfig.json") {
        Some(1)
    } else {
        None
    }
}

fn load_concrete_tsconfig(
    state: &mut TsConfigLoadState<'_>,
    config_path: &Path,
    depth: usize,
) -> Option<LoadedTsConfig> {
    if depth > MAX_TSCONFIG_DEPTH || state.remaining_visits == 0 {
        return None;
    }
    let canon_cfg = canonicalize_best_effort(config_path);
    if !state.visited_concrete.insert(canon_cfg.clone()) {
        return None;
    }
    load_tsconfig_recursive(state, &canon_cfg, None, depth)
}

fn load_tsconfig_recursive(
    state: &mut TsConfigLoadState<'_>,
    config_path: &Path,
    concrete_config_dir: Option<&str>,
    depth: usize,
) -> Option<LoadedTsConfig> {
    if depth > MAX_TSCONFIG_DEPTH || state.remaining_visits == 0 {
        return None;
    }
    let canon_cfg = canonicalize_best_effort(config_path);
    if !state.active_stack.insert(canon_cfg.clone()) {
        return None;
    }
    state.remaining_visits -= 1;
    let res = load_tsconfig_body(state, &canon_cfg, concrete_config_dir, depth);
    state.active_stack.remove(&canon_cfg);
    res
}

fn load_tsconfig_body(
    state: &mut TsConfigLoadState<'_>,
    canon_cfg: &Path,
    concrete_config_dir: Option<&str>,
    depth: usize,
) -> Option<LoadedTsConfig> {
    let raw = read_bounded_text(canon_cfg, MAX_CONFIG_BYTES)?;
    let val: Value = serde_json::from_str(&strip_jsonc(&raw)).ok()?;

    let cfg_parent = canon_cfg.parent().unwrap_or(state.canon_root);
    let own_config_dir =
        rel_posix_under(state.canon_root, &canonicalize_best_effort(cfg_parent)).unwrap_or_default();
    let target_config_dir = concrete_config_dir.unwrap_or(&own_config_dir);

    let compiler_opts = val.get("compilerOptions").and_then(Value::as_object);
    let own_base_url = compiler_opts
        .and_then(|o| o.get("baseUrl"))
        .and_then(Value::as_str)
        .and_then(|raw_base| expand_ts_base_url(raw_base, &own_config_dir, target_config_dir));

    let mut inherited_base_url: Option<String> = None;
    let mut parent_rules: Vec<TsPathRule> = Vec::new();
    let mut parent_explicit_bases: Vec<(String, String)> = Vec::new();

    if let Some(extends_val) = val.get("extends") {
        let extends_specs: Vec<&str> = match extends_val {
            Value::String(s) => vec![s.as_str()],
            Value::Array(arr) => arr.iter().filter_map(Value::as_str).collect(),
            _ => Vec::new(),
        };
        for spec in extends_specs {
            if let Some(ext_path) = resolve_local_tsconfig_path(cfg_parent, spec)
                && let Some(loaded) =
                    load_tsconfig_recursive(state, &ext_path, Some(target_config_dir), depth + 1)
            {
                if inherited_base_url.is_none() {
                    inherited_base_url = loaded.effective_base_url;
                }
                for (_, b) in loaded.explicit_base_urls {
                    push_unique_base_url(&mut parent_explicit_bases, own_config_dir.clone(), b);
                }
                for mut rule in loaded.rules {
                    rule.config_dir = own_config_dir.clone();
                    push_unique_rule(&mut parent_rules, rule);
                }
            }
        }
    }

    let effective_base_for_paths = own_base_url
        .as_deref()
        .or(inherited_base_url.as_deref())
        .unwrap_or(&own_config_dir)
        .to_string();

    let mut rules: Vec<TsPathRule> = Vec::new();
    if let Some(paths_obj) = compiler_opts
        .and_then(|o| o.get("paths"))
        .and_then(Value::as_object)
    {
        for (pattern, raw_targets) in paths_obj {
            let Some(arr) = raw_targets.as_array() else {
                continue;
            };
            let targets: Vec<TsPathTarget> = arr
                .iter()
                .filter_map(Value::as_str)
                .filter_map(|raw_target| {
                    expand_ts_path_target(raw_target, &effective_base_for_paths, target_config_dir)
                })
                .collect();
            if !targets.is_empty() {
                push_unique_rule(
                    &mut rules,
                    TsPathRule {
                        pattern: WildcardPattern::from_pattern(pattern),
                        config_dir: own_config_dir.clone(),
                        targets,
                    },
                );
            }
        }
    }
    for rule in parent_rules {
        push_unique_rule(&mut rules, rule);
    }

    let mut explicit_base_urls: Vec<(String, String)> = Vec::new();
    if let Some(ref b) = own_base_url {
        push_unique_base_url(&mut explicit_base_urls, own_config_dir.clone(), b.clone());
    }
    for (cfg_dir, b) in parent_explicit_bases {
        push_unique_base_url(&mut explicit_base_urls, cfg_dir, b);
    }

    if concrete_config_dir.is_none()
        && let Some(refs_arr) = val.get("references").and_then(Value::as_array)
    {
        for ref_item in refs_arr {
            if let Some(ref_path_str) = ref_item.get("path").and_then(Value::as_str)
                && let Some(ref_path) = resolve_local_tsconfig_path(cfg_parent, ref_path_str)
                && let Some(loaded) = load_concrete_tsconfig(state, &ref_path, depth + 1)
            {
                for (cfg_dir, b) in loaded.explicit_base_urls {
                    push_unique_base_url(&mut explicit_base_urls, cfg_dir, b);
                }
                for rule in loaded.rules {
                    push_unique_rule(&mut rules, rule);
                }
            }
        }
    }

    Some(LoadedTsConfig {
        effective_base_url: own_base_url.or(inherited_base_url),
        explicit_base_urls,
        rules,
    })
}

pub(super) fn load_tsconfig_paths(
    root: &Path,
    known_files: &HashSet<String>,
) -> Option<TsConfigPaths> {
    let canon_root = canonicalize_best_effort(root);
    let mut state = TsConfigLoadState {
        canon_root: &canon_root,
        visited_concrete: HashSet::new(),
        active_stack: HashSet::new(),
        remaining_visits: MAX_TSCONFIG_VISITS,
    };

    let mut all_explicit_base_urls: Vec<(String, String)> = Vec::new();
    let mut all_rules: Vec<TsPathRule> = Vec::new();

    let mut merge_loaded = |loaded: LoadedTsConfig| {
        for (cfg_dir, b) in loaded.explicit_base_urls {
            push_unique_base_url(&mut all_explicit_base_urls, cfg_dir, b);
        }
        for rule in loaded.rules {
            push_unique_rule(&mut all_rules, rule);
        }
    };

    // Probe root `tsconfig.json` / `jsconfig.json` first so callers passing minimal
    // `known_files` (omitting config files) stay fully compatible.
    for name in ["tsconfig.json", "jsconfig.json"] {
        let candidate = root.join(name);
        if candidate.is_file() {
            if let Some(loaded) = load_concrete_tsconfig(&mut state, &candidate, 0) {
                merge_loaded(loaded);
            }
            break;
        }
    }

    // Discover subpackage `tsconfig.json` / `jsconfig.json` directly from `known_files`
    // (shallowest first, `tsconfig.json` before `jsconfig.json`) without extra directory walks.
    let mut discovered: Vec<(usize, u8, &str)> = known_files
        .iter()
        .filter_map(|rel| {
            let rank = tsconfig_kind_rank(rel)?;
            let depth = rel.bytes().filter(|&b| b == b'/').count();
            Some((depth, rank, rel.as_str()))
        })
        .collect();
    discovered.sort_unstable();

    for (_, _, rel) in discovered {
        if state.remaining_visits == 0 {
            break;
        }
        let candidate = root.join(rel);
        if candidate.is_file()
            && let Some(loaded) = load_concrete_tsconfig(&mut state, &candidate, 0)
        {
            merge_loaded(loaded);
        }
    }

    all_rules.sort_by(|a, b| {
        a.pattern
            .has_wildcard
            .cmp(&b.pattern.has_wildcard)
            .then_with(|| b.pattern.prefix.len().cmp(&a.pattern.prefix.len()))
            .then_with(|| a.pattern.prefix.cmp(&b.pattern.prefix))
            .then_with(|| b.config_dir.len().cmp(&a.config_dir.len()))
            .then_with(|| a.config_dir.cmp(&b.config_dir))
    });

    if all_explicit_base_urls.is_empty() && all_rules.is_empty() {
        return None;
    }

    Some(TsConfigPaths {
        explicit_base_urls: all_explicit_base_urls,
        rules: all_rules,
    })
}
