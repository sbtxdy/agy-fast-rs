//! Thread-safe live output channel retaining a 512 KiB in-memory head, a circular
//! tail ring, and an optional capped disk spill file with async change notification.

use crate::output::ansi::has_ansi_start_bytes;
use crate::output::encoding::StreamEncoding;
use crate::output::spill::{SpillReader, SpillSink, spill_root_dir};
use crate::output::tail_ring::{DEFAULT_TAIL_RING_CAPACITY, TailRing};
use crate::shared::limits::{CHANNEL_MEMORY_CAP_BYTES, SPILL_CAP_BYTES};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;
use tokio::sync::Notify;

static OUTPUT_SEQUENCE: AtomicU64 = AtomicU64::new(0);

type RawByteTapFn = dyn Fn(&[u8]) + Send + Sync;

/// Optional streaming raw-byte tap invoked for every non-empty chunk accepted by an
/// [`OutputChannel`], before memory/spill caps apply.
#[derive(Clone)]
pub struct RawByteTap(Arc<RawByteTapFn>);

impl RawByteTap {
    pub fn new<F>(f: F) -> Self
    where
        F: Fn(&[u8]) + Send + Sync + 'static,
    {
        Self(Arc::new(f))
    }

    pub(crate) fn on_chunk(&self, chunk: &[u8]) {
        (self.0)(chunk);
    }
}

impl std::fmt::Debug for RawByteTap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RawByteTap(..)")
    }
}

/// Configuration options for creating an `OutputChannel`.
#[derive(Debug, Clone)]
pub struct ChannelConfig {
    pub encoding: StreamEncoding,
    pub strip_ansi: bool,
    pub memory_cap: usize,
    pub tail_capacity: usize,
    pub spill_cap: u64,
    pub spill_dir: Option<PathBuf>,
    pub raw_tap: Option<RawByteTap>,
}

impl Default for ChannelConfig {
    fn default() -> Self {
        Self {
            encoding: StreamEncoding::Auto,
            strip_ansi: true,
            memory_cap: CHANNEL_MEMORY_CAP_BYTES,
            tail_capacity: DEFAULT_TAIL_RING_CAPACITY,
            spill_cap: SPILL_CAP_BYTES,
            spill_dir: None,
            raw_tap: None,
        }
    }
}

#[derive(Debug)]
struct ChannelInner {
    encoding: StreamEncoding,
    strip_ansi: bool,
    memory_cap: usize,
    spill_cap: u64,
    spill_dir: Option<PathBuf>,
    memory: Vec<u8>,
    tail_ring: TailRing,
    spill: Option<SpillSink>,
    spill_read_error: Option<String>,
    total_bytes: u64,
    head_truncated: bool,
    finished: bool,
    last_output_at: Option<Instant>,
    last_sequence: u64,
    first_ansi_offset: Option<u64>,
}

#[derive(Debug)]
struct ChannelShared {
    inner: Mutex<ChannelInner>,
    notify: Arc<Notify>,
    raw_tap: Option<RawByteTap>,
}

/// Thread-safe, cheaply cloneable live output channel for stdout or stderr.
#[derive(Debug, Clone)]
pub struct OutputChannel {
    shared: Arc<ChannelShared>,
}

impl OutputChannel {
    pub fn new(encoding: StreamEncoding, strip_ansi: bool) -> Self {
        Self::with_config(ChannelConfig {
            encoding,
            strip_ansi,
            ..ChannelConfig::default()
        })
    }

    pub fn with_config(config: ChannelConfig) -> Self {
        let memory_cap = config.memory_cap.max(1);
        let raw_tap = config.raw_tap;
        let inner = ChannelInner {
            encoding: config.encoding,
            strip_ansi: config.strip_ansi,
            memory_cap,
            spill_cap: config.spill_cap,
            spill_dir: config.spill_dir,
            memory: Vec::new(),
            tail_ring: TailRing::new(config.tail_capacity),
            spill: None,
            spill_read_error: None,
            total_bytes: 0,
            head_truncated: false,
            finished: false,
            last_output_at: None,
            last_sequence: 0,
            first_ansi_offset: None,
        };
        Self {
            shared: Arc::new(ChannelShared {
                inner: Mutex::new(inner),
                notify: Arc::new(Notify::new()),
                raw_tap,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, ChannelInner> {
        self.shared.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Push raw bytes from the child process pipe.
    /// Empty chunks do not advance `last_output_at` or the global arrival sequence.
    pub fn push(&self, chunk: &[u8]) {
        if chunk.is_empty() {
            return;
        }
        {
            let mut inner = self.lock();
            if inner.finished {
                return;
            }
            inner.last_output_at = Some(Instant::now());
            inner.last_sequence = OUTPUT_SEQUENCE.fetch_add(1, Ordering::SeqCst) + 1;

            if inner.first_ansi_offset.is_none()
                && has_ansi_start_bytes(chunk, inner.encoding, inner.total_bytes)
            {
                inner.first_ansi_offset = Some(inner.total_bytes.saturating_sub(1));
            }

            let inner = &mut *inner;
            if !inner.head_truncated
                && inner.memory.len().saturating_add(chunk.len()) <= inner.memory_cap
            {
                inner.memory.extend_from_slice(chunk);
                inner.total_bytes = inner.total_bytes.saturating_add(chunk.len() as u64);
            } else {
                if !inner.head_truncated {
                    inner.head_truncated = true;
                    if !inner.memory.is_empty() {
                        inner.tail_ring.push(&inner.memory);
                    }
                    if inner.spill_cap > 0 {
                        let dir = inner.spill_dir.clone().unwrap_or_else(spill_root_dir);
                        let mut sink = SpillSink::new_in_dir(dir, inner.spill_cap);
                        if sink.open() {
                            if !inner.memory.is_empty() {
                                sink.write(&inner.memory);
                            }
                            sink.write(chunk);
                        }
                        inner.spill = Some(sink);
                    }
                    let room = inner.memory_cap.saturating_sub(inner.memory.len());
                    if room > 0 {
                        let take = room.min(chunk.len());
                        inner.memory.extend_from_slice(&chunk[..take]);
                    }
                } else if let Some(sink) = inner.spill.as_mut() {
                    sink.write(chunk);
                }
                inner.tail_ring.push(chunk);
                inner.total_bytes = inner.total_bytes.saturating_add(chunk.len() as u64);
            }
        }
        if let Some(ref tap) = self.shared.raw_tap {
            tap.on_chunk(chunk);
        }
        self.shared.notify.notify_waiters();
    }

    /// Flush any buffered disk spill writes so readers immediately observe all written bytes.
    pub fn flush_spill(&self) {
        if let Some(sink) = self.lock().spill.as_mut() {
            sink.flush();
        }
    }

    /// Mark the stream as finished (EOF), flush and close the spill writer, and wake all waiters.
    pub fn finish(&self) {
        {
            let mut inner = self.lock();
            inner.finished = true;
            if let Some(sink) = inner.spill.as_mut() {
                sink.finish();
            }
        }
        self.shared.notify.notify_waiters();
    }

    pub fn total_bytes(&self) -> u64 {
        self.lock().total_bytes
    }

    pub fn head_bytes(&self) -> usize {
        self.lock().memory.len()
    }

    pub fn readable_bytes(&self) -> u64 {
        let inner = self.lock();
        let mem = inner.memory.len() as u64;
        if inner.spill_read_error.is_some() {
            return mem;
        }
        match inner.spill.as_ref() {
            Some(sink) if sink.error().is_none() => mem.max(sink.bytes_written()),
            _ => mem,
        }
    }

    pub fn is_finished(&self) -> bool {
        self.lock().finished
    }

    pub fn is_head_truncated(&self) -> bool {
        self.lock().head_truncated
    }

    pub fn log_truncated(&self) -> bool {
        let inner = self.lock();
        if inner.spill_read_error.is_some() {
            return true;
        }
        match inner.spill.as_ref() {
            Some(sink) => sink.is_truncated() || sink.error().is_some(),
            None => inner.head_truncated,
        }
    }

    pub fn spill_path(&self) -> Option<PathBuf> {
        self.lock()
            .spill
            .as_ref()
            .and_then(|s| s.path().map(PathBuf::from))
    }

    pub fn spill_bytes(&self) -> u64 {
        self.lock()
            .spill
            .as_ref()
            .map_or(0, SpillSink::bytes_written)
    }

    pub fn spill_error(&self) -> Option<String> {
        let inner = self.lock();
        let write_err = inner.spill.as_ref().and_then(SpillSink::error);
        let read_err = inner.spill_read_error.as_deref();
        match (write_err, read_err) {
            (Some(w), Some(r)) if w != r => Some(format!("{w}; {r}")),
            (Some(w), _) => Some(w.to_string()),
            (None, Some(r)) => Some(r.to_string()),
            (None, None) => None,
        }
    }

    pub fn last_output_at(&self) -> Option<Instant> {
        self.lock().last_output_at
    }

    pub fn last_sequence(&self) -> u64 {
        self.lock().last_sequence
    }

    pub fn encoding(&self) -> StreamEncoding {
        self.lock().encoding
    }

    pub fn strip_ansi(&self) -> bool {
        self.lock().strip_ansi
    }

    pub fn first_ansi_offset(&self) -> Option<u64> {
        self.lock().first_ansi_offset
    }

    /// Forward bytes to this channel only while the caller is collecting its bounded capture.
    /// Retained log records must not extend the lifetime of a verification preview.
    pub(crate) fn capture_tap(&self, existing: Option<RawByteTap>) -> RawByteTap {
        let capture = Arc::downgrade(&self.shared);
        RawByteTap::new(move |chunk| {
            if let Some(shared) = capture.upgrade() {
                OutputChannel { shared }.push(chunk);
            }
            if let Some(tap) = &existing {
                tap.on_chunk(chunk);
            }
        })
    }

    /// Async notification future that wakes whenever new bytes are pushed or `finish()` is called.
    pub fn notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.shared.notify.notified()
    }

    /// Delete any backing spill file owned by this channel (used on registry eviction or discard).
    pub fn remove_spill_file(&self) {
        if let Some(sink) = self.lock().spill.as_mut() {
            sink.remove_file();
        }
    }

    /// Return a copy of the retained in-memory head bytes (up to `memory_cap`, default 512 KiB).
    pub fn memory_head(&self) -> Vec<u8> {
        self.lock().memory.clone()
    }

    /// Return a slice of the retained in-memory head without touching disk.
    pub fn memory_head_range(&self, start: usize, max_len: usize) -> Vec<u8> {
        let mut out = Vec::new();
        self.read_memory_head_into(start, max_len, &mut out);
        out
    }

    /// Copy a slice of the retained in-memory head into a reusable buffer without touching disk.
    pub fn read_memory_head_into(&self, start: usize, max_len: usize, out: &mut Vec<u8>) {
        out.clear();
        let inner = self.lock();
        if start >= inner.memory.len() || max_len == 0 {
            return;
        }
        let end = start.saturating_add(max_len).min(inner.memory.len());
        out.extend_from_slice(&inner.memory[start..end]);
    }

    /// Open a verified single-handle [`SpillReader`] for multi-chunk scans when a spill file exists.
    /// Returns `Ok(None)` when all output is still strictly in memory, `Ok(Some((reader, readable)))`
    /// on healthy spill, or `Err(message)` while recording `spill_read_error` on spill failure.
    pub fn open_spill_reader(&self) -> Result<Option<(SpillReader, u64)>, String> {
        let mut inner = self.lock();
        let mem_len = inner.memory.len() as u64;
        let Some(sink) = inner.spill.as_mut() else {
            return Ok(None);
        };
        match sink.open_reader() {
            Ok(reader) => {
                inner.spill_read_error = None;
                let readable = mem_len.max(reader.len());
                Ok(Some((reader, readable)))
            }
            Err(err) => {
                inner.spill_read_error = Some(err.clone());
                Err(err)
            }
        }
    }

    pub(crate) fn record_spill_read_error(&self, err: String) {
        self.lock().spill_read_error = Some(err);
    }

    /// Verify spill file health and return the current readable byte watermark.
    /// If the spill file vanished or was replaced, records `spill_read_error` and returns `Err`.
    pub fn probe_readable_bytes(&self) -> Result<u64, String> {
        let mut inner = self.lock();
        let mem_len = inner.memory.len() as u64;
        let Some(sink) = inner.spill.as_mut() else {
            return Ok(mem_len);
        };
        if let Some(err) = sink.error() {
            return Err(err.to_string());
        }
        sink.flush();
        match sink.stat_len() {
            Ok(file_len) => {
                inner.spill_read_error = None;
                Ok(mem_len.max(file_len))
            }
            Err(err) => {
                inner.spill_read_error = Some(err.clone());
                Err(err)
            }
        }
    }

    /// Return `(start_offset, bytes)` for up to `max_bytes` from the true tail of the stream.
    pub fn tail_raw_with_offset(&self, max_bytes: usize) -> (u64, Vec<u8>) {
        let inner = self.lock();
        let bytes = if inner.head_truncated {
            inner.tail_ring.tail(max_bytes)
        } else {
            let count = max_bytes.min(inner.memory.len());
            inner.memory[inner.memory.len() - count..].to_vec()
        };
        let start = inner.total_bytes.saturating_sub(bytes.len() as u64);
        (start, bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use uuid::Uuid;

    #[test]
    fn empty_push_does_not_update_last_output_or_sequence() {
        let ch = OutputChannel::new(StreamEncoding::Auto, true);
        assert!(ch.last_output_at().is_none());
        assert_eq!(ch.last_sequence(), 0);

        ch.push(b"");
        assert!(ch.last_output_at().is_none());
        assert_eq!(ch.last_sequence(), 0);

        ch.push(b"hi");
        let first_at = ch.last_output_at().unwrap();
        let first_seq = ch.last_sequence();
        assert!(first_seq > 0);

        ch.push(b"");
        assert_eq!(ch.last_output_at(), Some(first_at));
        assert_eq!(ch.last_sequence(), first_seq);
    }

    #[test]
    fn spills_beyond_memory_cap_and_handles_vanished_spill_error() {
        let dir = std::env::temp_dir().join(format!("agyrs-ch-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();

        let ch = OutputChannel::with_config(ChannelConfig {
            encoding: StreamEncoding::Auto,
            strip_ansi: true,
            memory_cap: 16,
            tail_capacity: 12,
            spill_cap: 1024,
            spill_dir: Some(dir.clone()),
            raw_tap: None,
        });

        ch.push(b"0123456789abcdef");
        assert!(!ch.is_head_truncated());
        assert!(ch.spill_path().is_none());

        ch.push(b"GHIJKLMNOP");
        assert!(ch.is_head_truncated());
        assert_eq!(ch.total_bytes(), 26);
        assert_eq!(ch.head_bytes(), 16);
        assert_eq!(ch.tail_raw_with_offset(8), (18, b"IJKLMNOP".to_vec()));

        let spill_path = ch.spill_path().expect("spill should have opened");
        let mut reader = crate::output::line_scan::RawReader::new(&ch);
        assert!(reader.has_spill());
        let mut buf = Vec::new();
        reader.read_into(16, 10, &mut buf);
        assert_eq!(buf, b"GHIJKLMNOP");
        drop(reader);

        // Close writer, remove spill file externally, and verify RawReader reports an error.
        ch.finish();
        fs::remove_file(&spill_path).unwrap();
        let failed_reader = crate::output::line_scan::RawReader::new(&ch);
        assert!(
            failed_reader
                .error()
                .is_some_and(|err| err.contains("spill log disappeared"))
        );
        assert!(ch.log_truncated());
        assert!(ch.spill_error().is_some());
        // Memory head and true tail ring remain intact.
        assert_eq!(ch.memory_head(), b"0123456789abcdef");
        assert_eq!(ch.tail_raw_with_offset(10), (16, b"GHIJKLMNOP".to_vec()));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn raw_tap_streams_all_bytes_beyond_memory_and_spill_caps() {
        let captured = Arc::new(Mutex::new(Vec::<u8>::new()));
        let sink = Arc::clone(&captured);
        let ch = OutputChannel::with_config(ChannelConfig {
            encoding: StreamEncoding::Auto,
            strip_ansi: true,
            memory_cap: 8,
            tail_capacity: 8,
            spill_cap: 0,
            spill_dir: None,
            raw_tap: Some(RawByteTap::new(move |chunk| {
                sink.lock().unwrap().extend_from_slice(chunk);
            })),
        });

        ch.push(b"01234567");
        ch.push(b"89abcdef");
        ch.push(b"XYZ");
        ch.finish();
        ch.push(b"ignored-after-finish");

        assert_eq!(ch.total_bytes(), 19);
        assert_eq!(*captured.lock().unwrap(), b"0123456789abcdefXYZ");
    }
}
