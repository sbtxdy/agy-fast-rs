//! Fingerprint-verified, memory-bounded per-file AST and outline cache.
//!
//! Caches parsed symbols, noise spans, and imports across `quick_outline`,
//! `batch_search`, `dep_graph`, and `diff_impact` without violating L0
//! Tree-sitter isolation: callers pass `&dyn AstAnalyzer` on cache misses.

use crate::{AstAnalyzer, AstBundleRequest, ImportedModule, NoiseSpan, OutlineSymbol};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

/// Compact file state fingerprint (`len`, `mtime_ns`) used for O(1) cache verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileFingerprint {
    pub len: u64,
    pub mtime_ns: i128,
}

impl FileFingerprint {
    pub fn from_metadata(meta: &Metadata) -> Self {
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos() as i128)
            .unwrap_or(0);
        Self {
            len: meta.len(),
            mtime_ns,
        }
    }

    pub fn from_path(path: &Path) -> Option<Self> {
        std::fs::metadata(path).ok().map(|m| Self::from_metadata(&m))
    }
}

/// Shared Arc-wrapped bundle returned from `FileAstCache`.
#[derive(Debug, Clone, Default)]
pub struct CachedAstBundle {
    pub symbols: Option<Arc<Vec<OutlineSymbol>>>,
    pub noise_spans: Option<Arc<Vec<NoiseSpan>>>,
    pub imports: Option<Arc<Vec<ImportedModule>>>,
}

/// Cached `quick_outline` file payload (auto-decoded UTF-8 text + extracted symbols).
#[derive(Debug, Clone)]
pub struct CachedOutlineEntry {
    pub source_text: Arc<str>,
    pub symbols: Arc<Vec<OutlineSymbol>>,
}

struct AstCacheEntry {
    fingerprint: FileFingerprint,
    source_text: Option<Arc<str>>,
    symbols: Option<Arc<Vec<OutlineSymbol>>>,
    noise_spans: Option<Arc<Vec<NoiseSpan>>>,
    imports: Option<Arc<Vec<ImportedModule>>>,
    approx_bytes: usize,
    last_used: u64,
}

struct AstCacheInner {
    entries: HashMap<PathBuf, AstCacheEntry>,
    total_bytes: usize,
    clock: u64,
}

/// Thread-safe, LRU-evicting per-file AST cache shared across all MCP tools.
pub struct FileAstCache {
    max_bytes: usize,
    inner: Mutex<AstCacheInner>,
}

impl FileAstCache {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            inner: Mutex::new(AstCacheInner {
                entries: HashMap::new(),
                total_bytes: 0,
                clock: 0,
            }),
        }
    }

    /// Returns requested AST slices for `(abs_path, fingerprint)`, computing ONLY missing
    /// fields in a single lock-free `analyze_bundle` pass when needed.
    pub fn get_or_compute_bundle(
        &self,
        abs_path: &Path,
        fingerprint: FileFingerprint,
        normalized_source: &str,
        analyzer: &dyn AstAnalyzer,
        want: AstBundleRequest,
    ) -> CachedAstBundle {
        let mut missing = AstBundleRequest::default();
        let mut cached = CachedAstBundle::default();

        {
            let mut guard = self.inner.lock();
            guard.clock = guard.clock.wrapping_add(1);
            let now = guard.clock;
            if let Some(entry) = guard.entries.get_mut(abs_path)
                && entry.fingerprint == fingerprint
            {
                entry.last_used = now;
                if want.symbols {
                    if let Some(ref s) = entry.symbols {
                        cached.symbols = Some(Arc::clone(s));
                    } else {
                        missing.symbols = true;
                    }
                }
                if want.noise_spans {
                    if let Some(ref n) = entry.noise_spans {
                        cached.noise_spans = Some(Arc::clone(n));
                    } else {
                        missing.noise_spans = true;
                    }
                }
                if want.imports {
                    if let Some(ref i) = entry.imports {
                        cached.imports = Some(Arc::clone(i));
                    } else {
                        missing.imports = true;
                    }
                }
            } else {
                missing = want;
            }
        }

        if !missing.symbols && !missing.noise_spans && !missing.imports {
            return cached;
        }

        // Parse completely outside the lock so all Rayon threads run concurrently.
        let computed = analyzer.analyze_bundle(abs_path, normalized_source, missing);
        if missing.symbols {
            cached.symbols = Some(Arc::new(computed.symbols));
        }
        if missing.noise_spans {
            cached.noise_spans = Some(Arc::new(computed.noise_spans));
        }
        if missing.imports {
            cached.imports = Some(Arc::new(computed.imports));
        }

        let mut guard = self.inner.lock();
        guard.clock = guard.clock.wrapping_add(1);
        let now = guard.clock;
        let old_bytes = guard
            .entries
            .get(abs_path)
            .map(|e| e.approx_bytes)
            .unwrap_or(0);
        let entry = guard
            .entries
            .entry(abs_path.to_path_buf())
            .or_insert_with(|| AstCacheEntry {
                fingerprint,
                source_text: None,
                symbols: None,
                noise_spans: None,
                imports: None,
                approx_bytes: 0,
                last_used: now,
            });
        if entry.fingerprint != fingerprint {
            entry.fingerprint = fingerprint;
            entry.source_text = None;
            entry.symbols = None;
            entry.noise_spans = None;
            entry.imports = None;
        }
        entry.last_used = now;
        if let Some(ref s) = cached.symbols {
            entry.symbols = Some(Arc::clone(s));
        }
        if let Some(ref n) = cached.noise_spans {
            entry.noise_spans = Some(Arc::clone(n));
        }
        if let Some(ref i) = cached.imports {
            entry.imports = Some(Arc::clone(i));
        }
        let new_bytes = estimate_entry_bytes(entry);
        entry.approx_bytes = new_bytes;
        guard.total_bytes = guard
            .total_bytes
            .saturating_sub(old_bytes)
            .saturating_add(new_bytes);
        evict_if_over_cap(&mut guard, self.max_bytes);

        cached
    }

    /// Looks up a cached `(source_text, symbols)` pair for `quick_outline` (Auto encoding).
    pub fn get_outline(
        &self,
        abs_path: &Path,
        fingerprint: FileFingerprint,
    ) -> Option<CachedOutlineEntry> {
        let mut guard = self.inner.lock();
        guard.clock = guard.clock.wrapping_add(1);
        let now = guard.clock;
        let entry = guard.entries.get_mut(abs_path)?;
        if entry.fingerprint != fingerprint {
            return None;
        }
        let source_text = entry.source_text.as_ref()?;
        let symbols = entry.symbols.as_ref()?;
        entry.last_used = now;
        Some(CachedOutlineEntry {
            source_text: Arc::clone(source_text),
            symbols: Arc::clone(symbols),
        })
    }

    /// Inserts or updates a cached `(source_text, symbols)` pair for `quick_outline`.
    pub fn put_outline(
        &self,
        abs_path: &Path,
        fingerprint: FileFingerprint,
        source_text: Arc<str>,
        symbols: Arc<Vec<OutlineSymbol>>,
    ) {
        let mut guard = self.inner.lock();
        guard.clock = guard.clock.wrapping_add(1);
        let now = guard.clock;
        let old_bytes = guard
            .entries
            .get(abs_path)
            .map(|e| e.approx_bytes)
            .unwrap_or(0);
        let entry = guard
            .entries
            .entry(abs_path.to_path_buf())
            .or_insert_with(|| AstCacheEntry {
                fingerprint,
                source_text: None,
                symbols: None,
                noise_spans: None,
                imports: None,
                approx_bytes: 0,
                last_used: now,
            });
        if entry.fingerprint != fingerprint {
            entry.fingerprint = fingerprint;
            entry.noise_spans = None;
            entry.imports = None;
        }
        entry.source_text = Some(source_text);
        entry.symbols = Some(symbols);
        entry.last_used = now;
        let new_bytes = estimate_entry_bytes(entry);
        entry.approx_bytes = new_bytes;
        guard.total_bytes = guard
            .total_bytes
            .saturating_sub(old_bytes)
            .saturating_add(new_bytes);
        evict_if_over_cap(&mut guard, self.max_bytes);
    }

    /// Immediately removes any cached AST entries for `abs_path`.
    pub fn invalidate_path(&self, abs_path: &Path) {
        let mut guard = self.inner.lock();
        if let Some(removed) = guard.entries.remove(abs_path) {
            guard.total_bytes = guard.total_bytes.saturating_sub(removed.approx_bytes);
        }
    }

    /// Current approximate memory usage in bytes.
    pub fn approx_bytes(&self) -> usize {
        self.inner.lock().total_bytes
    }
}

fn estimate_entry_bytes(entry: &AstCacheEntry) -> usize {
    let text_bytes = entry.source_text.as_ref().map_or(0, |s| s.len());
    let sym_bytes = entry.symbols.as_ref().map_or(0, |v| count_symbols(v) * 160);
    let noise_bytes = entry.noise_spans.as_ref().map_or(0, |v| v.len() * 24);
    let imp_bytes = entry.imports.as_ref().map_or(0, |v| v.len() * 96);
    text_bytes + sym_bytes + noise_bytes + imp_bytes + 128
}

fn count_symbols(syms: &[OutlineSymbol]) -> usize {
    syms.iter().map(|s| 1 + count_symbols(&s.children)).sum()
}

fn evict_if_over_cap(guard: &mut AstCacheInner, max_bytes: usize) {
    if guard.total_bytes <= max_bytes {
        return;
    }
    let target_bytes = (max_bytes * 3) / 4;
    let mut keys_by_age: Vec<(u64, PathBuf)> = guard
        .entries
        .iter()
        .map(|(k, v)| (v.last_used, k.clone()))
        .collect();
    keys_by_age.sort_unstable_by_key(|(ts, _)| *ts);
    for (_, key) in keys_by_age {
        if guard.total_bytes <= target_bytes {
            break;
        }
        if let Some(removed) = guard.entries.remove(&key) {
            guard.total_bytes = guard.total_bytes.saturating_sub(removed.approx_bytes);
        }
    }
}
