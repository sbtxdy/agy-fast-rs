//! Mixed exact-line, hit-context, and qualified-symbol reads.
mod decode;
mod render;
mod request;
mod window;

use crate::TreeSitterAstAnalyzer;
use crate::dir_scan::dedup_key_from_canonical;
use crate::tool::MAX_OUTLINE_FILE_BYTES;
use agyrs_core::encoding::{RequestedEncoding, normalize_crlf_cow};
use agyrs_core::paths::{
    canonicalize_best_effort, rel_posix_under, resolve_checked_path, to_posix_path,
    validate_existing_dir,
};
use agyrs_core::rayon_bridge::spawn_rayon;
use agyrs_core::workspace::{FileFingerprint, WorkspaceEngine};
use agyrs_core::{AstAnalyzer, OutlineSymbol, ToolOutput, ToolRuntimeConfig};
use render::FileResult;
use request::Selector;
use serde_json::Value;
use std::{
    borrow::Cow,
    collections::BTreeMap,
    fs::File,
    path::{Path, PathBuf},
    sync::Arc,
};
use window::{Scan, merge_selectors};

pub use request::{ReadSlice, ReadSlicesRequest, parse_read_slices_from_json};

struct Group {
    path: PathBuf,
    display: String,
    items: Vec<(usize, Selector)>,
}

fn cached_text(engine: &WorkspaceEngine, path: &Path, fp: FileFingerprint) -> Option<Arc<str>> {
    let repo = engine.sync_tracked_path(path)?;
    let state = repo.read_state();
    let file = state.files.get(state.lookup_abs_idx(path)?)?;
    (file.fingerprint == fp)
        .then(|| file.text.clone())
        .flatten()
}

fn normalized_arc(text: Arc<str>) -> Arc<str> {
    match normalize_crlf_cow(&text) {
        Cow::Borrowed(_) => text,
        Cow::Owned(s) => Arc::from(s),
    }
}

fn read_group(
    group: &Group,
    encoding: RequestedEncoding,
    cfg: ToolRuntimeConfig,
) -> Result<FileResult, String> {
    let path = &group.path;
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("expected a regular file".into());
    }
    let fp = FileFingerprint::from_metadata(&meta);
    let auto_engine = cfg
        .workspace_engine
        .filter(|_| encoding == RequestedEncoding::Auto);
    let ram = auto_engine.and_then(|e| cached_text(e, path, fp));
    let cached = auto_engine.and_then(|e| e.ast_cache().get_outline_canonical(path, fp));
    let wants_symbols = group
        .items
        .iter()
        .any(|(_, s)| matches!(s, Selector::Symbol { .. }));
    let mut symbols: Option<Arc<Vec<OutlineSymbol>>> = None;
    let mut text = if let Some(entry) = cached {
        symbols = Some(entry.symbols);
        Some(entry.source_text)
    } else {
        ram.map(normalized_arc)
    };

    // Index and outline readers can replace malformed byte sequences. In that case
    // re-decode strictly so a cached slice never advertises a lossy revision.
    if text.as_deref().is_some_and(|s| s.contains('\u{fffd}')) {
        text = None;
        symbols = None;
    }
    if wants_symbols && symbols.is_none() {
        if text.is_none() {
            // The shared AST analyzer takes contiguous UTF-8. Line reads have no such limit.
            if fp.len > MAX_OUTLINE_FILE_BYTES {
                return Err(
                    "symbol exceeds the 10 MiB outline limit; request a line range instead".into(),
                );
            }
            let file = File::open(path).map_err(|e| e.to_string())?;
            let source = decode::read_normalized(file, encoding, String::new, |buf, chunk| {
                if (buf.len() + chunk.len()) as u64 > MAX_OUTLINE_FILE_BYTES {
                    return Err("decoded symbol source exceeds the 10 MiB outline limit; request a line range instead".into());
                }
                buf.push_str(chunk);
                Ok(())
            })?;
            text = Some(Arc::from(source));
        }
        if let Some(source) = &text {
            if source.contains('\0') {
                return Err("binary file contains NUL".into());
            }
            let found = Arc::new(TreeSitterAstAnalyzer.extract_symbols_from_str(path, source));
            if let Some(engine) = auto_engine
                && FileFingerprint::from_path(path) == Some(fp)
            {
                engine
                    .ast_cache()
                    .put_outline_canonical(path, fp, source.clone(), found.clone());
            }
            symbols = Some(found);
        }
    }

    let windows = merge_selectors(
        &group.items,
        symbols.as_deref().map(Vec::as_slice).unwrap_or_default(),
        text.as_deref().filter(|_| {
            wants_symbols
                && agyrs_core::lang::detect_file_lang(path)
                    == Some(agyrs_core::lang::FileLang::Rust)
        }),
        cfg.inline_max_bytes,
    )?;
    let scan = if let Some(source) = text {
        if source.contains('\0') {
            return Err("binary file contains NUL".into());
        }
        let mut scan = Scan::new(windows);
        scan.push(&source);
        scan
    } else {
        let file = File::open(path).map_err(|e| e.to_string())?;
        decode::read_normalized(
            file,
            encoding,
            || Scan::new(windows.clone()),
            |scan, chunk| {
                scan.push(chunk);
                Ok(())
            },
        )?
    };
    let (rev, lines, windows) = scan.finish()?;
    Ok(FileResult {
        display: group.display.clone(),
        rev,
        lines,
        windows,
    })
}

fn execute(
    request: ReadSlicesRequest,
    cwd: &Path,
    cfg: ToolRuntimeConfig,
    max_chars: usize,
) -> Result<String, String> {
    validate_existing_dir(cwd, "cwd")?;
    let cwd = canonicalize_best_effort(cwd);
    let mut groups = BTreeMap::new();
    for (index, slice) in request.slices.into_iter().enumerate() {
        let path = canonicalize_best_effort(&resolve_checked_path(&slice.path, &cwd)?);
        let group = groups
            .entry(dedup_key_from_canonical(&path))
            .or_insert_with(|| Group {
                display: rel_posix_under(&cwd, &path)
                    .unwrap_or_else(|| to_posix_path(&path.to_string_lossy())),
                path,
                items: Vec::new(),
            });
        group.items.push((index, slice.selector));
    }
    let mut files = Vec::with_capacity(groups.len());
    for group in groups.values() {
        files.push(
            read_group(group, request.encoding, cfg)
                .map_err(|e| format!("{}: {e}", group.display))?,
        );
    }
    Ok(render::render(&files, max_chars, cfg.inline_max_bytes))
}

pub async fn run_read_slices_request(
    request: ReadSlicesRequest,
    cwd: &Path,
    cfg: ToolRuntimeConfig,
) -> ToolOutput {
    let cwd = cwd.to_owned();
    let (_, default_chars) = agyrs_core::limits::compute_default_max_chars(cfg.inline_max_bytes, 1);
    let max_chars = request.max_chars.unwrap_or(default_chars);
    match spawn_rayon(move || execute(request, &cwd, cfg, max_chars)).await {
        Some(Ok(text)) => ToolOutput::ok(text),
        Some(Err(error)) => ToolOutput::err(agyrs_core::budget::enforce_char_and_byte_budget(
            &format!("Error: {error}"),
            max_chars,
            cfg.inline_max_bytes,
        )),
        None => ToolOutput::err("Internal error: read_slices worker panicked"),
    }
}

pub async fn run_read_slices(args: Value, cwd: &Path, cfg: ToolRuntimeConfig) -> ToolOutput {
    match parse_read_slices_from_json(&args) {
        Ok(request) => run_read_slices_request(request, cwd, cfg).await,
        Err(error) => error,
    }
}
