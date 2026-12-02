//! Fast pure-Rust Git ODB reader (`gix-odb`) with automatic `git cat-file --batch` fallback.

use super::git::{GIT_SHOW_TIMEOUT_MS, MAX_AST_FILE_BYTES, fetch_git_blob, remaining_timeout_ms};
use agyrs_core::encoding::{
    BoundedTextRead, RequestedEncoding, TextEncodingError, decode_text_buffer, decode_text_vec,
    read_text_file_bounded,
};
use agyrs_core::git::HARDENED_GIT_BASE_ARGS;
use agyrs_core::paths::{canonicalize_best_effort, find_git_root, normalize_lexical};
use gix_object::Find as _;
use rayon::prelude::*;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

pub(super) struct GitDirs {
    pub git_dir: PathBuf,
    pub common_dir: PathBuf,
    pub objects_dir: PathBuf,
}

pub(super) struct BlobFetchRequest {
    pub spec: String,
    pub oid_hex: Option<String>,
}

fn has_custom_git_env() -> bool {
    const VARS: &[&str] = &[
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
    ];
    VARS.iter()
        .any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()))
}

fn read_small_text_file(path: &Path, max_bytes: usize) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > max_bytes as u64 {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

pub(super) fn resolve_git_dirs(repo_root: &Path) -> Option<GitDirs> {
    if has_custom_git_env() {
        return None;
    }
    let dot_git = repo_root.join(".git");
    let meta = std::fs::metadata(&dot_git).ok()?;
    let git_dir = if meta.is_dir() {
        dot_git
    } else if meta.is_file() {
        let content = read_small_text_file(&dot_git, 8 * 1024)?;
        let line = content.lines().find(|l| {
            let t = l.trim();
            t.len() >= 7 && t.as_bytes()[..7].eq_ignore_ascii_case(b"gitdir:")
        })?;
        let raw_target = line.trim()[7..].trim();
        if raw_target.is_empty() {
            return None;
        }
        let target = Path::new(raw_target);
        if target.is_absolute() {
            normalize_lexical(target)
        } else {
            normalize_lexical(&repo_root.join(target))
        }
    } else {
        return None;
    };

    let common_dir = match read_small_text_file(&git_dir.join("commondir"), 8 * 1024) {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                git_dir.clone()
            } else {
                let p = Path::new(trimmed);
                if p.is_absolute() {
                    normalize_lexical(p)
                } else {
                    normalize_lexical(&git_dir.join(p))
                }
            }
        }
        None => git_dir.clone(),
    };

    let objects_dir = common_dir.join("objects");
    if !objects_dir.is_dir() {
        return None;
    }
    Some(GitDirs {
        git_dir,
        common_dir,
        objects_dir,
    })
}

/// Fast pure-Rust repository root lookup avoiding `git rev-parse --show-toplevel` on normal repos.
pub(super) fn try_fast_repo_root(cwd: &Path) -> Option<PathBuf> {
    if has_custom_git_env() {
        return None;
    }
    let canon = canonicalize_best_effort(cwd);
    if canon
        .components()
        .any(|c| matches!(c, Component::Normal(s) if s == ".git"))
    {
        return None;
    }
    let root = find_git_root(&canon)?;
    let dirs = resolve_git_dirs(&root)?;
    if !dirs.git_dir.join("HEAD").is_file() {
        return None;
    }
    Some(canonicalize_best_effort(&root))
}

/// Fast pure-Rust check confirming whether `HEAD` points to an existing commit.
/// Returns `None` if uncertain (e.g. unborn branch or reftable) so callers fall back to `git`.
pub(super) fn try_fast_has_head(repo_root: &Path) -> Option<bool> {
    let dirs = resolve_git_dirs(repo_root)?;
    let head_raw = read_small_text_file(&dirs.git_dir.join("HEAD"), 8 * 1024)?;
    let trimmed = head_raw.trim();
    if (trimmed.len() == 40 || trimmed.len() == 64)
        && trimmed.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Some(true);
    }
    let ref_name = trimmed.strip_prefix("ref:")?.trim();
    if ref_name.is_empty() {
        return None;
    }
    if dirs.git_dir.join(ref_name).is_file() || dirs.common_dir.join(ref_name).is_file() {
        return Some(true);
    }
    let packed = read_small_text_file(&dirs.common_dir.join("packed-refs"), 4 * 1024 * 1024)?;
    let needle = format!(" {ref_name}");
    for line in packed.lines() {
        let l = line.trim_end_matches('\r');
        if l.starts_with('#') || l.starts_with('^') {
            continue;
        }
        if l.ends_with(&needle) {
            return Some(true);
        }
    }
    None
}

fn is_full_hex_oid(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn lookup_packed_ref_oid(packed_refs: Option<&str>, ref_name: &str) -> Option<String> {
    let packed = packed_refs?;
    let needle = format!(" {ref_name}");
    packed
        .lines()
        .map(|l| l.trim_end_matches('\r'))
        .find(|l| !l.starts_with('#') && !l.starts_with('^') && l.ends_with(&needle))
        .and_then(|l| l.split_whitespace().next())
        .filter(|oid| is_full_hex_oid(oid))
        .map(str::to_string)
}

fn resolve_ref_file_oid(
    dirs: &GitDirs,
    packed_refs: Option<&str>,
    ref_path: &str,
    depth: u8,
) -> Option<String> {
    if depth > 4 || ref_path.is_empty() || ref_path.contains("..") {
        return None;
    }
    if let Some(raw) = read_small_text_file(&dirs.git_dir.join(ref_path), 256)
        .or_else(|| read_small_text_file(&dirs.common_dir.join(ref_path), 256))
    {
        let trimmed = raw.trim();
        if is_full_hex_oid(trimmed) {
            return Some(trimmed.to_string());
        }
        if let Some(target) = trimmed.strip_prefix("ref:").map(str::trim) {
            return resolve_ref_file_oid(dirs, packed_refs, target, depth + 1);
        }
        return None;
    }
    lookup_packed_ref_oid(packed_refs, ref_path)
}

fn resolve_named_ref_oid(dirs: &GitDirs, packed_refs: Option<&str>, name: &str) -> Option<String> {
    let candidates = [
        name.to_string(),
        format!("refs/{name}"),
        format!("refs/tags/{name}"),
        format!("refs/heads/{name}"),
        format!("refs/remotes/{name}"),
        format!("refs/remotes/{name}/HEAD"),
    ];
    for cand in &candidates {
        if let Some(oid) = resolve_ref_file_oid(dirs, packed_refs, cand, 0) {
            return Some(oid);
        }
    }
    None
}

fn resolve_single_ref_fingerprint(
    dirs: &GitDirs,
    head_oid: &str,
    packed_refs: Option<&str>,
    spec: &str,
) -> Option<String> {
    let trimmed = spec.trim();
    if trimmed.is_empty() || trimmed == "WORKTREE" {
        return Some(trimmed.to_string());
    }
    if is_full_hex_oid(trimmed) {
        return Some(trimmed.to_string());
    }
    // Conservatively skip caching on reflog/path/peel expressions (`@{...}`, `:`, `^{...}`).
    if trimmed.contains("@{") || trimmed.contains(':') || trimmed.contains('{') {
        return None;
    }
    let base_end = trimmed.find(['~', '^']).unwrap_or(trimmed.len());
    let base_ref = &trimmed[..base_end];
    let suffix = &trimmed[base_end..];
    if base_ref.is_empty() {
        return None;
    }
    let base_oid = if base_ref == "HEAD" {
        head_oid.to_string()
    } else {
        resolve_named_ref_oid(dirs, packed_refs, base_ref)?
    };
    Some(format!("{base_oid}{suffix}"))
}

/// Fast pure-Rust Git state fingerprint combining HEAD target OID, `.git/index` metadata,
/// `.git/packed-refs` metadata, `MERGE_HEAD` presence, and resolved OIDs for any explicit
/// `extra_refs` (branches/tags referenced by `request.base`, including linked worktrees).
/// Returns `None` if any explicit ref cannot be resolved deterministically in pure Rust.
pub(super) fn try_git_state_fingerprint(repo_root: &Path, extra_refs: &[&str]) -> Option<String> {
    let dirs = resolve_git_dirs(repo_root)?;
    let head_raw = read_small_text_file(&dirs.git_dir.join("HEAD"), 8 * 1024)?;
    let head_trim = head_raw.trim();
    let packed_refs_cell: std::cell::OnceCell<Option<String>> = std::cell::OnceCell::new();
    let get_packed = || -> Option<&str> {
        packed_refs_cell
            .get_or_init(|| {
                read_small_text_file(&dirs.common_dir.join("packed-refs"), 4 * 1024 * 1024)
            })
            .as_deref()
    };

    let head_oid = if is_full_hex_oid(head_trim) {
        head_trim.to_string()
    } else {
        let ref_name = head_trim.strip_prefix("ref:").map(str::trim)?;
        if let Some(val) = read_small_text_file(&dirs.git_dir.join(ref_name), 256)
            .or_else(|| read_small_text_file(&dirs.common_dir.join(ref_name), 256))
        {
            val.trim().to_string()
        } else if let Some(oid) = lookup_packed_ref_oid(get_packed(), ref_name) {
            oid
        } else {
            "unborn".to_string()
        }
    };

    let mut resolved_refs = String::new();
    for &spec in extra_refs {
        let packed = get_packed();
        let resolved = resolve_single_ref_fingerprint(&dirs, &head_oid, packed, spec)?;
        resolved_refs.push('|');
        resolved_refs.push_str(spec);
        resolved_refs.push('=');
        resolved_refs.push_str(&resolved);
    }

    let fp_str = |p: PathBuf| -> String {
        match agyrs_core::workspace::FileFingerprint::from_path(&p) {
            Some(fp) => format!("{}:{}", fp.len, fp.mtime_ns),
            None => "none".to_string(),
        }
    };
    let index_fp = fp_str(dirs.git_dir.join("index"));
    let packed_fp = fp_str(dirs.common_dir.join("packed-refs"));
    let merge_head = dirs.git_dir.join("MERGE_HEAD").exists();

    Some(format!(
        "{head_trim}|{head_oid}|{index_fp}|{packed_fp}|{merge_head}{resolved_refs}"
    ))
}

fn try_load_blobs_via_odb(
    repo_root: &Path,
    requests: &[BlobFetchRequest],
) -> Vec<Option<Result<Option<String>, String>>> {
    let mut out: Vec<Option<Result<Option<String>, String>>> = vec![None; requests.len()];
    let Some(first_oid) = requests.iter().find_map(|r| r.oid_hex.as_deref()) else {
        return out;
    };
    let hash_kind = match first_oid.len() {
        40 => gix_hash::Kind::Sha1,
        64 => gix_hash::Kind::Sha256,
        _ => return out,
    };
    let Some(dirs) = resolve_git_dirs(repo_root) else {
        return out;
    };
    let Ok(store) = gix_odb::Store::at_opts(
        dirs.objects_dir,
        hash_kind,
        &mut std::iter::empty(),
        gix_odb::store::init::Options::default(),
    ) else {
        return out;
    };
    let store = Arc::new(store);

    out = requests
        .par_iter()
        .map_init(
            || (store.to_cache_arc(), Vec::<u8>::with_capacity(64 * 1024)),
            |(handle, buf), req| {
                let oid_hex = req.oid_hex.as_deref()?;
                let oid = gix_hash::ObjectId::from_hex(oid_hex.as_bytes()).ok()?;
                buf.clear();
                let obj = handle.try_find(&oid, buf).ok()??;
                if obj.kind != gix_object::Kind::Blob {
                    return None;
                }
                if obj.data.len() > MAX_AST_FILE_BYTES {
                    return Some(Err("exceeds 2 MiB limit".to_string()));
                }
                match decode_text_buffer(obj.data, &req.spec, RequestedEncoding::Auto, false) {
                    Ok(decoded) => Some(Ok(Some(decoded.raw_content))),
                    Err(TextEncodingError::BinaryFile(_)) => Some(Err("binary file".to_string())),
                    Err(e) => Some(Err(e.to_string())),
                }
            },
        )
        .collect();

    // Explicitly drop Store before returning so Windows packfile memory maps are released immediately.
    drop(store);
    out
}

async fn drain_exact<R: tokio::io::AsyncRead + Unpin>(
    reader: &mut R,
    mut remaining: u64,
) -> std::io::Result<()> {
    let mut discard = [0u8; 8192];
    while remaining > 0 {
        let want = (remaining as usize).min(discard.len());
        let n = reader.read(&mut discard[..want]).await?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "unexpected EOF draining git cat-file --batch stream",
            ));
        }
        remaining -= n as u64;
    }
    Ok(())
}

async fn batch_cat_file_fallback(
    repo_root: &Path,
    specs: &[&str],
    deadline: Instant,
) -> Vec<Option<Result<Option<String>, String>>> {
    let mut out: Vec<Option<Result<Option<String>, String>>> = vec![None; specs.len()];
    if specs.is_empty() {
        return out;
    }

    let mut full: Vec<String> = Vec::with_capacity(HARDENED_GIT_BASE_ARGS.len() + 2);
    full.extend(HARDENED_GIT_BASE_ARGS.iter().map(|s| (*s).to_string()));
    full.push("cat-file".to_string());
    full.push("--batch".to_string());

    let mut cmd = Command::new("git");
    cmd.args(&full)
        .current_dir(repo_root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    for (k, v) in agyrs_core::git::hardened_git_env_for_dir(repo_root) {
        cmd.env(k, v);
    }

    let Ok(mut child) = cmd.spawn() else {
        return out;
    };

    let Some(mut stdin) = child.stdin.take() else {
        let _ = child.start_kill();
        return out;
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = child.start_kill();
        return out;
    };

    let mut input_bytes = Vec::with_capacity(specs.iter().map(|s| s.len() + 1).sum());
    for spec in specs {
        input_bytes.extend_from_slice(spec.as_bytes());
        input_bytes.push(b'\n');
    }

    let writer_task = tokio::spawn(async move {
        let _ = stdin.write_all(&input_bytes).await;
        let _ = stdin.shutdown().await;
    });

    let timeout_ms = remaining_timeout_ms(deadline, GIT_SHOW_TIMEOUT_MS.saturating_mul(2));
    let read_res = tokio::time::timeout(Duration::from_millis(timeout_ms), async {
        let mut reader = BufReader::with_capacity(64 * 1024, stdout);
        let mut header_line = String::new();
        for (idx, &spec) in specs.iter().enumerate() {
            header_line.clear();
            let n = reader.read_line(&mut header_line).await?;
            if n == 0 {
                break;
            }
            let trimmed = header_line.trim_end_matches(['\r', '\n']);
            let parts: Vec<&str> = trimmed.split(' ').collect();
            if parts.len() != 3 {
                // `<spec> missing`, `<spec> ambiguous`, etc. -> leave None for exact fallback.
                continue;
            }
            let obj_type = parts[1];
            let Ok(size) = parts[2].parse::<u64>() else {
                continue;
            };
            if obj_type != "blob" {
                drain_exact(&mut reader, size.saturating_add(1)).await?;
                continue;
            }
            if size > MAX_AST_FILE_BYTES as u64 {
                drain_exact(&mut reader, size.saturating_add(1)).await?;
                out[idx] = Some(Err("exceeds 2 MiB limit".to_string()));
                continue;
            }
            let mut blob = vec![0u8; size as usize];
            reader.read_exact(&mut blob).await?;
            let mut nl = [0u8; 1];
            reader.read_exact(&mut nl).await?;
            let decoded = match decode_text_vec(blob, spec, RequestedEncoding::Auto, false) {
                Ok(d) => Ok(Some(d.raw_content)),
                Err(TextEncodingError::BinaryFile(_)) => Err("binary file".to_string()),
                Err(e) => Err(e.to_string()),
            };
            out[idx] = Some(decoded);
        }
        Ok::<(), std::io::Error>(())
    })
    .await;

    let _ = writer_task.await;
    if read_res.is_err() {
        let _ = child.start_kill();
    }
    let _ = tokio::time::timeout(Duration::from_millis(500), child.wait()).await;
    out
}

/// Loads all requested git blobs using parallel pure-Rust `gix-odb` first,
/// falling back automatically to a single `git cat-file --batch` subprocess for any unresolved
/// entries (and `git show` only for individual missing/error diagnostics).
pub(super) async fn batch_load_git_blobs(
    repo_root: &Path,
    requests: Vec<BlobFetchRequest>,
    deadline: Instant,
) -> Vec<Result<Option<String>, String>> {
    if requests.is_empty() {
        return Vec::new();
    }

    let root_owned = repo_root.to_path_buf();
    let reqs_arc = Arc::new(requests);
    let reqs_for_odb = Arc::clone(&reqs_arc);
    let mut resolved =
        tokio::task::spawn_blocking(move || try_load_blobs_via_odb(&root_owned, &reqs_for_odb))
            .await
            .unwrap_or_else(|_| vec![None; reqs_arc.len()]);

    let unresolved_indices: Vec<usize> = resolved
        .iter()
        .enumerate()
        .filter_map(|(idx, slot)| slot.is_none().then_some(idx))
        .collect();

    if !unresolved_indices.is_empty() {
        let specs: Vec<&str> = unresolved_indices
            .iter()
            .map(|&idx| reqs_arc[idx].spec.as_str())
            .collect();
        let batch_out = batch_cat_file_fallback(repo_root, &specs, deadline).await;
        for (slot_pos, &orig_idx) in unresolved_indices.iter().enumerate() {
            if let Some(res) = batch_out[slot_pos].clone() {
                resolved[orig_idx] = Some(res);
            }
        }
    }

    let mut final_out = Vec::with_capacity(reqs_arc.len());
    for (idx, slot) in resolved.into_iter().enumerate() {
        match slot {
            Some(res) => final_out.push(res),
            None => {
                // Preserve exact `git show` diagnostic for any missing/invalid object.
                final_out.push(fetch_git_blob(repo_root, &reqs_arc[idx].spec, deadline).await);
            }
        }
    }
    final_out
}

/// Reads multiple worktree files in parallel via Rayon with bounded size checks.
pub(super) fn batch_load_worktree_files(
    repo_root: &Path,
    rel_paths: &[String],
) -> Vec<Result<Option<String>, String>> {
    rel_paths
        .par_iter()
        .map(|rel| {
            if rel.is_empty() {
                return Ok(None);
            }
            let abs = repo_root.join(rel);
            match read_text_file_bounded(
                &abs,
                MAX_AST_FILE_BYTES as u64,
                RequestedEncoding::Auto,
                false,
            ) {
                Ok(BoundedTextRead::Ok(decoded)) => Ok(Some(decoded.raw_content)),
                Ok(BoundedTextRead::NotRegularFile) => Ok(None),
                Ok(BoundedTextRead::TooLarge(_)) => Err("exceeds 2 MiB limit".to_string()),
                Err(TextEncodingError::Io { source, .. })
                    if source.kind() == std::io::ErrorKind::NotFound =>
                {
                    Ok(None)
                }
                Err(TextEncodingError::BinaryFile(_)) => Err("binary file".to_string()),
                Err(e) => Err(e.to_string()),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn make_temp_git_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "agy-odb-fp-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(dir.join(".git/refs/heads")).unwrap();
        fs::create_dir_all(dir.join(".git/objects")).unwrap();
        dir
    }

    #[test]
    fn git_state_fingerprint_tracks_branch_updates_and_rejects_complex_refs() {
        let repo = make_temp_git_dir("branch-ref");
        let oid_a = "1111111111111111111111111111111111111111";
        let oid_b = "2222222222222222222222222222222222222222";
        fs::write(repo.join(".git/HEAD"), "ref: refs/heads/topic\n").unwrap();
        fs::write(repo.join(".git/refs/heads/topic"), format!("{oid_a}\n")).unwrap();
        fs::write(repo.join(".git/refs/heads/main"), format!("{oid_a}\n")).unwrap();

        let fp1 = try_git_state_fingerprint(&repo, &["main"]).expect("resolve main");
        // Updating non-HEAD `main` without touching HEAD/index must invalidate the fingerprint!
        fs::write(repo.join(".git/refs/heads/main"), format!("{oid_b}\n")).unwrap();
        let fp2 = try_git_state_fingerprint(&repo, &["main"]).expect("resolve updated main");
        assert_ne!(
            fp1, fp2,
            "updating loose branch ref must change fingerprint"
        );

        // Linked worktree pointing at `.git` common dir must also see `main` ref updates.
        let wt = make_temp_git_dir("worktree");
        fs::remove_dir_all(wt.join(".git")).unwrap();
        let wt_gitdir = repo.join(".git/worktrees/wt1");
        fs::create_dir_all(&wt_gitdir).unwrap();
        fs::write(wt_gitdir.join("commondir"), "../..\n").unwrap();
        fs::write(wt_gitdir.join("HEAD"), format!("{oid_a}\n")).unwrap();
        fs::write(
            wt.join(".git"),
            format!("gitdir: {}\n", wt_gitdir.display()),
        )
        .unwrap();

        let wt_fp1 = try_git_state_fingerprint(&wt, &["main"]).expect("worktree resolves main");
        fs::write(repo.join(".git/refs/heads/main"), format!("{oid_a}\n")).unwrap();
        let wt_fp2 = try_git_state_fingerprint(&wt, &["main"]).expect("worktree sees updated main");
        assert_ne!(wt_fp1, wt_fp2);

        // Complex / unresolvable ref specs must conservatively skip cache (`None`).
        assert!(try_git_state_fingerprint(&repo, &["@{u}"]).is_none());
        assert!(try_git_state_fingerprint(&repo, &["nonexistent_branch"]).is_none());
        // HEAD ancestry resolves cleanly via HEAD OID.
        assert!(try_git_state_fingerprint(&repo, &["HEAD~3", "HEAD"]).is_some());

        let _ = fs::remove_dir_all(&wt);
        let _ = fs::remove_dir_all(&repo);
    }
}
