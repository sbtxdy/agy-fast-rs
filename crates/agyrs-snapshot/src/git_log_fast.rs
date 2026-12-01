//! Pure-Rust recent-commits reader (`gix-odb`) for SessionStart snapshots.
//! Avoids spawning a second `git log` subprocess on standard repos; falls back cleanly to `git log`
//! on shallow/graft/reftable/custom-abbrev/large repositories.

use crate::manifest::read_bounded_regular_file;
use agyrs_core::paths::normalize_lexical;
use gix_object::Find as _;
use std::collections::{BinaryHeap, HashSet};
use std::path::{Path, PathBuf};

const MAX_FAST_PACK_OBJECTS: u64 = 8_000;
const FAST_ABBREV_LEN: usize = 7;

struct ResolvedGitDirs {
    git_dir: PathBuf,
    common_dir: PathBuf,
    objects_dir: PathBuf,
}

fn resolve_git_dirs_from_entry(git_entry: &Path) -> Option<ResolvedGitDirs> {
    let meta = std::fs::metadata(git_entry).ok()?;
    let git_dir = if meta.is_dir() {
        git_entry.to_path_buf()
    } else if meta.is_file() {
        let ptr = read_bounded_regular_file(git_entry, 8_192)?;
        let line = ptr.lines().find(|l| {
            let trimmed = l.trim();
            trimmed.len() >= 7 && trimmed.as_bytes()[..7].eq_ignore_ascii_case(b"gitdir:")
        })?;
        let raw_target = line.trim()[7..].trim();
        if raw_target.is_empty() {
            return None;
        }
        let target_path = Path::new(raw_target);
        if target_path.is_absolute() {
            normalize_lexical(target_path)
        } else {
            normalize_lexical(&git_entry.parent()?.join(target_path))
        }
    } else {
        return None;
    };

    let common_dir = match read_bounded_regular_file(&git_dir.join("commondir"), 8_192) {
        Some(raw) if !raw.trim().is_empty() => {
            let p = Path::new(raw.trim());
            if p.is_absolute() {
                normalize_lexical(p)
            } else {
                normalize_lexical(&git_dir.join(p))
            }
        }
        _ => git_dir.clone(),
    };

    let objects_dir = common_dir.join("objects");
    if !objects_dir.is_dir() {
        return None;
    }
    Some(ResolvedGitDirs {
        git_dir,
        common_dir,
        objects_dir,
    })
}

fn resolve_ref_oid(dirs: &ResolvedGitDirs, ref_name: &str) -> Option<gix_hash::ObjectId> {
    for base in [&dirs.git_dir, &dirs.common_dir] {
        let p = base.join(ref_name);
        if let Some(raw) = read_bounded_regular_file(&p, 256) {
            let trimmed = raw.trim();
            if let Ok(oid) = gix_hash::ObjectId::from_hex(trimmed.as_bytes()) {
                return Some(oid);
            }
            if let Some(sym) = trimmed.strip_prefix("ref:") {
                let target = sym.trim();
                if target != ref_name && !target.is_empty() {
                    return resolve_ref_oid(dirs, target);
                }
            }
        }
    }
    let packed = read_bounded_regular_file(&dirs.common_dir.join("packed-refs"), 4 * 1024 * 1024)?;
    let needle = format!(" {ref_name}");
    for line in packed.lines() {
        let l = line.trim_end_matches('\r');
        if l.starts_with('#') || l.starts_with('^') {
            continue;
        }
        if let Some(hex) = l.strip_suffix(&needle)
            && let Ok(oid) = gix_hash::ObjectId::from_hex(hex.trim().as_bytes())
        {
            return Some(oid);
        }
    }
    None
}

fn resolve_head_oid(dirs: &ResolvedGitDirs) -> Option<gix_hash::ObjectId> {
    let raw = read_bounded_regular_file(&dirs.git_dir.join("HEAD"), 8_192)?;
    let trimmed = raw.trim();
    if let Ok(oid) = gix_hash::ObjectId::from_hex(trimmed.as_bytes()) {
        return Some(oid);
    }
    let ref_name = trimmed.strip_prefix("ref:")?.trim();
    if ref_name.is_empty() {
        return None;
    }
    resolve_ref_oid(dirs, ref_name)
}

fn estimate_pack_object_count(objects_dir: &Path) -> Option<u64> {
    let pack_dir = objects_dir.join("pack");
    let Ok(entries) = std::fs::read_dir(&pack_dir) else {
        return Some(0);
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("idx") {
            continue;
        }
        let Ok(mut f) = std::fs::File::open(&path) else {
            return None;
        };
        let mut header = [0u8; 1032];
        if std::io::Read::read_exact(&mut f, &mut header).is_err() {
            return None;
        }
        if &header[..4] != b"\xfftOc"
            || u32::from_be_bytes([header[4], header[5], header[6], header[7]]) != 2
        {
            return None;
        }
        let count = u32::from_be_bytes([header[1028], header[1029], header[1030], header[1031]]);
        total = total.saturating_add(u64::from(count));
    }
    Some(total)
}

fn config_sets_custom_abbrev(common_dir: &Path) -> bool {
    let Some(cfg) = read_bounded_regular_file(&common_dir.join("config"), 256 * 1024) else {
        return false;
    };
    cfg.lines().any(|line| {
        let t = line.trim();
        !t.starts_with('#') && !t.starts_with(';') && t.to_ascii_lowercase().starts_with("abbrev")
    })
}

fn parse_committer_timestamp(committer: &[u8]) -> Option<i64> {
    let text = std::str::from_utf8(committer).ok()?.trim();
    let mut parts = text.split_ascii_whitespace().rev();
    let _tz = parts.next()?;
    let ts_str = parts.next()?;
    ts_str.parse::<i64>().ok()
}

fn extract_oneline_subject(message: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(message).ok()?;
    let mut subject_lines: Vec<&str> = Vec::new();
    for raw_line in text.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.trim().is_empty() {
            if subject_lines.is_empty() {
                continue;
            }
            break;
        }
        subject_lines.push(line.trim());
    }
    Some(subject_lines.join(" "))
}

#[derive(Eq, PartialEq)]
struct CommitQueueEntry {
    commit_time: i64,
    tie_break: usize,
    oid: gix_hash::ObjectId,
}

impl Ord for CommitQueueEntry {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.commit_time
            .cmp(&other.commit_time)
            .then_with(|| other.tie_break.cmp(&self.tie_break))
    }
}

impl PartialOrd for CommitQueueEntry {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// Attempts to read up to `limit` recent `--oneline` commit lines directly from `.git/objects`.
/// Returns `None` on any non-standard repository layout so the caller falls back to `git log`.
pub(crate) fn try_read_recent_commits_fast(git_entry: &Path, limit: usize) -> Option<Vec<String>> {
    if limit == 0 {
        return Some(Vec::new());
    }
    let dirs = resolve_git_dirs_from_entry(git_entry)?;
    if dirs.git_dir.join("shallow").exists()
        || dirs.common_dir.join("shallow").exists()
        || dirs.common_dir.join("info").join("grafts").exists()
        || config_sets_custom_abbrev(&dirs.common_dir)
    {
        return None;
    }
    if estimate_pack_object_count(&dirs.objects_dir)? >= MAX_FAST_PACK_OBJECTS {
        return None;
    }
    let head_oid = resolve_head_oid(&dirs)?;
    let hash_kind = head_oid.kind();
    let store = gix_odb::Store::at_opts(
        dirs.objects_dir,
        hash_kind,
        &mut std::iter::empty(),
        gix_odb::store::init::Options::default(),
    )
    .ok()?;
    let store = std::sync::Arc::new(store);
    let handle = store.to_cache_arc();

    let mut buf = Vec::with_capacity(4096);
    let mut visited: HashSet<gix_hash::ObjectId> = HashSet::new();
    let mut heap: BinaryHeap<CommitQueueEntry> = BinaryHeap::new();
    let mut seq = 0usize;

    let read_commit_time =
        |h: &gix_odb::HandleArc, id: &gix_hash::ObjectId, b: &mut Vec<u8>| -> Option<i64> {
            b.clear();
            let obj = h.try_find(id, b).ok()??;
            if obj.kind != gix_object::Kind::Commit {
                return None;
            }
            let commit = gix_object::CommitRef::from_bytes(obj.data, hash_kind).ok()?;
            parse_committer_timestamp(commit.committer.as_ref())
        };

    let head_ts = read_commit_time(&handle, &head_oid, &mut buf)?;
    visited.insert(head_oid);
    heap.push(CommitQueueEntry {
        commit_time: head_ts,
        tie_break: seq,
        oid: head_oid,
    });
    seq += 1;

    let mut lines = Vec::with_capacity(limit);
    while lines.len() < limit {
        let Some(entry) = heap.pop() else {
            break;
        };
        let parent_oids = {
            buf.clear();
            let obj = handle.try_find(&entry.oid, &mut buf).ok()??;
            if obj.kind != gix_object::Kind::Commit {
                return None;
            }
            let commit = gix_object::CommitRef::from_bytes(obj.data, hash_kind).ok()?;
            if commit.encoding.is_some() {
                return None;
            }
            let subject = extract_oneline_subject(commit.message.as_ref())?;
            let full_hex = entry.oid.to_hex().to_string();
            let short_hex = &full_hex[..FAST_ABBREV_LEN.min(full_hex.len())];
            lines.push(if subject.is_empty() {
                short_hex.to_string()
            } else {
                format!("{short_hex} {subject}")
            });

            let mut parents: Vec<gix_hash::ObjectId> = Vec::with_capacity(commit.parents.len());
            for raw_parent in &commit.parents {
                let p_oid = gix_hash::ObjectId::from_hex(raw_parent.as_ref()).ok()?;
                parents.push(p_oid);
            }
            parents
        };
        for p_oid in parent_oids {
            if visited.insert(p_oid) {
                let p_ts = read_commit_time(&handle, &p_oid, &mut buf)?;
                heap.push(CommitQueueEntry {
                    commit_time: p_ts,
                    tie_break: seq,
                    oid: p_oid,
                });
                seq += 1;
            }
        }
    }

    drop(handle);
    drop(store);
    Some(lines)
}
