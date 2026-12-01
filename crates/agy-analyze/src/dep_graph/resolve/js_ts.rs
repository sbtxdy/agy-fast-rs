//! JS/TS/Vue/Svelte import path resolution and JSONC `tsconfig.json` / `jsconfig.json` loading.

use super::{ImportResolver, MAX_CONFIG_BYTES, ResolvedImport, WildcardPattern, clean_specifier};
use crate::common::read_bounded_text;
use agy_core::paths::{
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
struct TsPathRule {
    pattern: WildcardPattern,
    base_dir: String,
    config_dir: String,
    targets: Vec<String>,
}

#[derive(Debug, Clone)]
pub(super) struct TsConfigPaths {
    explicit_base_urls: Vec<(String, String)>,
    rules: Vec<TsPathRule>,
}

fn is_dir_in_scope(config_dir: &str, source_rel: &str) -> bool {
    config_dir.is_empty()
        || source_rel == config_dir
        || source_rel.starts_with(&format!("{config_dir}/"))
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
                rule.targets.iter().find_map(|tpl| {
                    let replaced = rule.pattern.expand(tpl, captured);
                    self.probe_js_ts_target(&join_posix(&rule.base_dir, &replaced))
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

fn load_tsconfig_recursive(
    canon_root: &Path,
    config_path: &Path,
    active_stack: &mut HashSet<PathBuf>,
    remaining_visits: &mut usize,
    depth: usize,
) -> Option<LoadedTsConfig> {
    if depth > MAX_TSCONFIG_DEPTH || *remaining_visits == 0 {
        return None;
    }
    let canon_cfg = canonicalize_best_effort(config_path);
    if !active_stack.insert(canon_cfg.clone()) {
        return None;
    }
    *remaining_visits -= 1;
    let res = load_tsconfig_body(canon_root, &canon_cfg, active_stack, remaining_visits, depth);
    active_stack.remove(&canon_cfg);
    res
}

fn load_tsconfig_body(
    canon_root: &Path,
    canon_cfg: &Path,
    active_stack: &mut HashSet<PathBuf>,
    remaining_visits: &mut usize,
    depth: usize,
) -> Option<LoadedTsConfig> {
    let raw = read_bounded_text(canon_cfg, MAX_CONFIG_BYTES)?;
    let val: Value = serde_json::from_str(&strip_jsonc(&raw)).ok()?;

    let cfg_parent = canon_cfg.parent().unwrap_or(canon_root);
    let config_dir =
        rel_posix_under(canon_root, &canonicalize_best_effort(cfg_parent)).unwrap_or_default();

    let compiler_opts = val.get("compilerOptions").and_then(Value::as_object);
    let own_base_url = compiler_opts
        .and_then(|o| o.get("baseUrl"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|raw_base| normalize_rel_posix(&join_posix(&config_dir, raw_base)));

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
                && let Some(loaded) = load_tsconfig_recursive(
                    canon_root,
                    &ext_path,
                    active_stack,
                    remaining_visits,
                    depth + 1,
                )
            {
                if inherited_base_url.is_none() {
                    inherited_base_url = loaded.effective_base_url;
                }
                for (_, b) in loaded.explicit_base_urls {
                    push_unique_base_url(&mut parent_explicit_bases, config_dir.clone(), b);
                }
                for mut rule in loaded.rules {
                    rule.config_dir = config_dir.clone();
                    push_unique_rule(&mut parent_rules, rule);
                }
            }
        }
    }

    let effective_base_for_paths = own_base_url
        .as_deref()
        .or(inherited_base_url.as_deref())
        .unwrap_or(&config_dir)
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
            let targets: Vec<String> = arr
                .iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if !targets.is_empty() {
                push_unique_rule(
                    &mut rules,
                    TsPathRule {
                        pattern: WildcardPattern::from_pattern(pattern),
                        base_dir: effective_base_for_paths.clone(),
                        config_dir: config_dir.clone(),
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
        push_unique_base_url(&mut explicit_base_urls, config_dir.clone(), b.clone());
    }
    for (cfg_dir, b) in parent_explicit_bases {
        push_unique_base_url(&mut explicit_base_urls, cfg_dir, b);
    }

    if let Some(refs_arr) = val.get("references").and_then(Value::as_array) {
        for ref_item in refs_arr {
            if let Some(ref_path_str) = ref_item.get("path").and_then(Value::as_str)
                && let Some(ref_path) = resolve_local_tsconfig_path(cfg_parent, ref_path_str)
                && let Some(loaded) = load_tsconfig_recursive(
                    canon_root,
                    &ref_path,
                    active_stack,
                    remaining_visits,
                    depth + 1,
                )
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

pub(super) fn load_tsconfig_paths(root: &Path) -> Option<TsConfigPaths> {
    let config_path = ["tsconfig.json", "jsconfig.json"]
        .iter()
        .map(|name| root.join(name))
        .find(|p| p.is_file())?;
    let canon_root = canonicalize_best_effort(root);
    let mut active_stack = HashSet::new();
    let mut remaining_visits = MAX_TSCONFIG_VISITS;
    let mut loaded = load_tsconfig_recursive(
        &canon_root,
        &config_path,
        &mut active_stack,
        &mut remaining_visits,
        0,
    )?;

    loaded.rules.sort_by(|a, b| {
        a.pattern
            .has_wildcard
            .cmp(&b.pattern.has_wildcard)
            .then_with(|| b.pattern.prefix.len().cmp(&a.pattern.prefix.len()))
            .then_with(|| a.pattern.prefix.cmp(&b.pattern.prefix))
            .then_with(|| b.config_dir.len().cmp(&a.config_dir.len()))
            .then_with(|| a.config_dir.cmp(&b.config_dir))
    });

    if loaded.explicit_base_urls.is_empty() && loaded.rules.is_empty() {
        return None;
    }

    Some(TsConfigPaths {
        explicit_base_urls: loaded.explicit_base_urls,
        rules: loaded.rules,
    })
}
