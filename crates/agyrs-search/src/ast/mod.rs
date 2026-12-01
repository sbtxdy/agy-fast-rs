//! AST-backed enclosing symbol annotation and comment/string noise filtering.

pub mod ast_filter;
pub mod enclosing;

use crate::parse::types::encoding_cache_key;
use crate::scan::decode::decode_bytes_for_search;
use agyrs_core::encoding::{RequestedEncoding, normalize_crlf_cow};
use agyrs_core::workspace::{FileFingerprint, WorkspaceEngine};
use agyrs_core::{AstAnalyzer, AstBundleRequest, NoiseSpan};
use enclosing::{
    IndexedOutlineSymbol, extract_indexed_symbols_from_source, flatten_outline_symbols,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

pub(crate) type NoiseByLine = HashMap<usize, Vec<NoiseSpan>>;

fn noise_spans_to_by_line(spans: &[NoiseSpan]) -> NoiseByLine {
    let mut by_line: NoiseByLine = HashMap::new();
    for span in spans {
        if span.start_byte < span.end_byte {
            by_line.entry(span.line).or_default().push(*span);
        }
    }
    for line_spans in by_line.values_mut() {
        line_spans.sort_by_key(|s| (s.start_byte, s.end_byte));
    }
    by_line
}

/// Per-file lazy AST cache sharing a single disk read & text decode across noise filtering and enclosing symbols.
pub(crate) struct AstFileEntry {
    init_lock: Mutex<()>,
    workspace_engine: Option<&'static WorkspaceEngine>,
    fingerprint: OnceLock<Option<FileFingerprint>>,
    source: OnceLock<Option<Arc<str>>>,
    noise: OnceLock<Arc<NoiseByLine>>,
    symbols: OnceLock<Option<Arc<Vec<IndexedOutlineSymbol>>>>,
}

impl AstFileEntry {
    fn new(workspace_engine: Option<&'static WorkspaceEngine>) -> Self {
        Self {
            init_lock: Mutex::new(()),
            workspace_engine,
            fingerprint: OnceLock::new(),
            source: OnceLock::new(),
            noise: OnceLock::new(),
            symbols: OnceLock::new(),
        }
    }

    pub(crate) fn seed_source(&self, source: Arc<String>) {
        let _ = self.source.set(Some(Arc::from(source.as_str())));
    }

    pub(crate) fn seed_source_arc(&self, source: Arc<str>) {
        let _ = self.source.set(Some(source));
    }

    pub(crate) fn seed_fingerprint(&self, fp: FileFingerprint) {
        let _ = self.fingerprint.set(Some(fp));
    }

    fn resolve_fingerprint(&self, abs_path: &Path) -> Option<FileFingerprint> {
        *self
            .fingerprint
            .get_or_init(|| FileFingerprint::from_path(abs_path))
    }

    fn use_persistent_ast_cache(&self, encoding: RequestedEncoding) -> bool {
        self.workspace_engine.is_some()
            && matches!(encoding, RequestedEncoding::Auto | RequestedEncoding::Utf8)
    }

    fn source(
        &self,
        abs_path: &Path,
        encoding: RequestedEncoding,
        analyzer: &dyn AstAnalyzer,
    ) -> Option<&str> {
        self.source
            .get_or_init(|| {
                if !analyzer.is_supported_path(abs_path) {
                    return None;
                }
                let raw_bytes = std::fs::read(abs_path).ok()?;
                decode_bytes_for_search(&raw_bytes, &abs_path.display().to_string(), encoding)
                    .ok()
                    .flatten()
                    .map(|cow| Arc::from(cow.as_ref()))
            })
            .as_deref()
    }

    pub(crate) fn prefetch_noise_and_symbols(
        &self,
        abs_path: &Path,
        encoding: RequestedEncoding,
        analyzer: &dyn AstAnalyzer,
    ) {
        if self.noise.get().is_some() && self.symbols.get().is_some() {
            return;
        }
        let _guard = self
            .init_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let need_noise = self.noise.get().is_none();
        let need_symbols = self.symbols.get().is_none();
        if !need_noise && !need_symbols {
            return;
        }
        let Some(src) = self.source(abs_path, encoding, analyzer) else {
            if need_noise {
                let _ = self.noise.set(Arc::new(HashMap::new()));
            }
            if need_symbols {
                let _ = self.symbols.set(None);
            }
            return;
        };
        if self.use_persistent_ast_cache(encoding)
            && let Some(engine) = self.workspace_engine
            && let Some(fp) = self.resolve_fingerprint(abs_path)
        {
            let norm = normalize_crlf_cow(src);
            let cached = engine.ast_cache().get_or_compute_bundle(
                abs_path,
                fp,
                &norm,
                analyzer,
                AstBundleRequest {
                    symbols: need_symbols,
                    noise_spans: need_noise,
                    imports: false,
                },
            );
            if need_noise {
                let by_line = cached
                    .noise_spans
                    .as_deref()
                    .map(|s| noise_spans_to_by_line(s))
                    .unwrap_or_default();
                let _ = self.noise.set(Arc::new(by_line));
            }
            if need_symbols {
                let indexed = cached
                    .symbols
                    .as_deref()
                    .map(|s| flatten_outline_symbols(s))
                    .unwrap_or_default();
                let _ = self.symbols.set(Some(Arc::new(indexed)));
            }
            return;
        }

        let bundle = analyzer.analyze_bundle(
            abs_path,
            src,
            AstBundleRequest {
                symbols: need_symbols,
                noise_spans: need_noise,
                imports: false,
            },
        );
        if need_noise {
            let _ = self
                .noise
                .set(Arc::new(noise_spans_to_by_line(&bundle.noise_spans)));
        }
        if need_symbols {
            let indexed = flatten_outline_symbols(&bundle.symbols);
            let _ = self.symbols.set(Some(Arc::new(indexed)));
        }
    }

    pub(crate) fn noise_spans(
        &self,
        abs_path: &Path,
        encoding: RequestedEncoding,
        analyzer: &dyn AstAnalyzer,
    ) -> Arc<NoiseByLine> {
        if let Some(existing) = self.noise.get() {
            return Arc::clone(existing);
        }
        let _guard = self
            .init_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(self.noise.get_or_init(|| {
            if let Some(src) = self.source(abs_path, encoding, analyzer) {
                if self.use_persistent_ast_cache(encoding)
                    && let Some(engine) = self.workspace_engine
                    && let Some(fp) = self.resolve_fingerprint(abs_path)
                {
                    let norm = normalize_crlf_cow(src);
                    let cached = engine.ast_cache().get_or_compute_bundle(
                        abs_path,
                        fp,
                        &norm,
                        analyzer,
                        AstBundleRequest {
                            symbols: false,
                            noise_spans: true,
                            imports: false,
                        },
                    );
                    if let Some(spans) = cached.noise_spans.as_deref() {
                        return Arc::new(noise_spans_to_by_line(spans));
                    }
                }
                let spans = analyzer.extract_noise_spans(abs_path, src);
                return Arc::new(noise_spans_to_by_line(&spans));
            }
            Arc::new(HashMap::new())
        }))
    }

    pub(crate) fn symbols(
        &self,
        abs_path: &Path,
        encoding: RequestedEncoding,
        analyzer: &dyn AstAnalyzer,
    ) -> Option<Arc<Vec<IndexedOutlineSymbol>>> {
        if let Some(existing) = self.symbols.get() {
            return existing.clone();
        }
        let _guard = self
            .init_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.symbols
            .get_or_init(|| {
                let src = self.source(abs_path, encoding, analyzer)?;
                if self.use_persistent_ast_cache(encoding)
                    && let Some(engine) = self.workspace_engine
                    && let Some(fp) = self.resolve_fingerprint(abs_path)
                {
                    let norm = normalize_crlf_cow(src);
                    let cached = engine.ast_cache().get_or_compute_bundle(
                        abs_path,
                        fp,
                        &norm,
                        analyzer,
                        AstBundleRequest {
                            symbols: true,
                            noise_spans: false,
                            imports: false,
                        },
                    );
                    if let Some(syms) = cached.symbols.as_deref() {
                        return Some(Arc::new(flatten_outline_symbols(syms)));
                    }
                }
                Some(Arc::new(extract_indexed_symbols_from_source(
                    abs_path, src, analyzer,
                )))
            })
            .clone()
    }
}

type AstFileMap = HashMap<(PathBuf, String), Arc<AstFileEntry>>;

#[derive(Clone, Default)]
pub struct AstCaches {
    files: Arc<Mutex<AstFileMap>>,
    workspace_engine: Option<&'static WorkspaceEngine>,
}

impl AstCaches {
    #[cfg(test)]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_workspace_engine(workspace_engine: Option<&'static WorkspaceEngine>) -> Self {
        Self {
            files: Arc::new(Mutex::new(HashMap::new())),
            workspace_engine,
        }
    }

    pub(crate) fn seed_source(
        &self,
        abs_path: &Path,
        encoding: RequestedEncoding,
        source: Arc<String>,
    ) {
        self.entry(abs_path, encoding).seed_source(source);
    }

    pub(crate) fn seed_source_arc(
        &self,
        abs_path: &Path,
        encoding: RequestedEncoding,
        source: Arc<str>,
    ) {
        self.entry(abs_path, encoding).seed_source_arc(source);
    }

    pub(crate) fn seed_fingerprint(
        &self,
        abs_path: &Path,
        encoding: RequestedEncoding,
        fp: FileFingerprint,
    ) {
        self.entry(abs_path, encoding).seed_fingerprint(fp);
    }

    pub(crate) fn entry(&self, abs_path: &Path, encoding: RequestedEncoding) -> Arc<AstFileEntry> {
        let key = (
            abs_path.to_path_buf(),
            encoding_cache_key(encoding).to_string(),
        );
        let mut guard = self
            .files
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let engine = self.workspace_engine;
        Arc::clone(
            guard
                .entry(key)
                .or_insert_with(|| Arc::new(AstFileEntry::new(engine))),
        )
    }
}
