//! Git ref validation, subprocess execution, and blob/worktree file loading for `diff_impact`.

#[cfg(test)]
use agyrs_core::encoding::read_text_file;
use agyrs_core::encoding::{RequestedEncoding, TextEncodingError, decode_text_buffer};
use agyrs_core::git::{HARDENED_GIT_BASE_ARGS, NON_INTERACTIVE_GIT_ENV, exec_binary_async};
use agyrs_core::lang::LOCKFILE_NAMES;
use agyrs_core::paths::canonicalize_best_effort;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

pub(super) const MAX_DIFF_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
pub(super) const MAX_AST_FILE_BYTES: usize = 2 * 1024 * 1024;
pub(super) const GIT_SHOW_TIMEOUT_MS: u64 = 10_000;
pub(super) const GIT_DIFF_TIMEOUT_MS: u64 = 20_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BaseRefSpec {
    Single(String),
    TwoDot {
        raw: String,
        left: String,
        right: String,
    },
    ThreeDot {
        raw: String,
        left: String,
        right: String,
    },
    ThreeDotWorktree {
        raw: String,
        left: String,
    },
}

/// Builds git pathspec arguments (`-- ...`) that exclude common lockfiles upfront
/// unless a user path explicitly targets that lockfile.
pub(crate) fn build_diff_pathspec_args(repo_paths: &[String]) -> Vec<String> {
    let mut args = Vec::with_capacity(repo_paths.len() + LOCKFILE_NAMES.len() + 2);
    args.push("--".to_string());
    if repo_paths.is_empty() {
        args.push(".".to_string());
    } else {
        args.extend(repo_paths.iter().cloned());
    }
    for &lock in LOCKFILE_NAMES {
        let explicitly_requested = repo_paths.iter().any(|p| {
            Path::new(p)
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case(lock))
        });
        if !explicitly_requested {
            args.push(format!(":(glob,exclude)**/{lock}"));
        }
    }
    args
}

#[derive(Debug, Clone)]
pub(crate) enum ContentSource {
    Empty,
    GitRef(String),
    GitIndex,
    Worktree,
}

fn validate_range_endpoints(
    left: &str,
    right: &str,
    raw_full: &str,
) -> Result<(String, String), String> {
    if left.is_empty() && right.is_empty() {
        return Err(format!("Error: invalid empty git range '{raw_full}'."));
    }
    for part in [left, right] {
        if part.starts_with('-') {
            return Err(format!(
                "Error: invalid git ref '{raw_full}' (flag-like component '{part}' is not allowed)."
            ));
        }
    }
    let or_head = |s: &str| if s.is_empty() { "HEAD" } else { s }.to_string();
    Ok((or_head(left), or_head(right)))
}

/// Validates an optional `base` git ref or range (`a..b`, `a...b`, `a...WORKTREE`) against flag
/// injection and splits range syntax into `BaseRefSpec`.
pub(crate) fn validate_git_base_ref(raw: &str) -> Result<BaseRefSpec, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Error: 'base' must be a non-empty git ref or range.".to_string());
    }
    if trimmed.starts_with('-') {
        return Err(format!(
            "Error: invalid git ref '{trimmed}' (must not start with '-')."
        ));
    }

    if let Some((left, right)) = trimmed.split_once("...") {
        if right.eq_ignore_ascii_case("WORKTREE") {
            if left.is_empty() {
                return Err(format!(
                    "Error: invalid git range '{trimmed}' (missing base ref before '...WORKTREE')."
                ));
            }
            if left.starts_with('-') {
                return Err(format!(
                    "Error: invalid git ref '{trimmed}' (flag-like component '{left}' is not allowed)."
                ));
            }
            return Ok(BaseRefSpec::ThreeDotWorktree {
                raw: trimmed.to_string(),
                left: left.to_string(),
            });
        }
        let (left, right) = validate_range_endpoints(left, right, trimmed)?;
        return Ok(BaseRefSpec::ThreeDot {
            raw: trimmed.to_string(),
            left,
            right,
        });
    }

    if let Some((left, right)) = trimmed.split_once("..") {
        let (left, right) = validate_range_endpoints(left, right, trimmed)?;
        return Ok(BaseRefSpec::TwoDot {
            raw: trimmed.to_string(),
            left,
            right,
        });
    }

    Ok(BaseRefSpec::Single(trimmed.to_string()))
}

pub(super) fn remaining_timeout_ms(deadline: Instant, cap_ms: u64) -> u64 {
    let rem = deadline.saturating_duration_since(Instant::now());
    let ms = u64::try_from(rem.as_millis()).unwrap_or(cap_ms);
    ms.min(cap_ms).max(100)
}

pub(super) async fn run_git(
    cwd: &Path,
    sub_args: &[String],
    timeout_ms: u64,
    max_output_bytes: usize,
) -> agyrs_core::process::ExecOutput {
    let mut full = Vec::with_capacity(HARDENED_GIT_BASE_ARGS.len() + sub_args.len());
    full.extend(HARDENED_GIT_BASE_ARGS.iter().map(|s| (*s).to_string()));
    full.extend(sub_args.iter().cloned());
    exec_binary_async(
        "git",
        &full,
        cwd,
        timeout_ms,
        max_output_bytes,
        NON_INTERACTIVE_GIT_ENV,
    )
    .await
}

fn format_git_failure_body(context: &str, out: &agyrs_core::process::ExecOutput) -> String {
    if let Some(ref err) = out.error {
        return format!(
            "{context} failed: {}",
            err.lines().next().unwrap_or(err).trim()
        );
    }
    if out.timed_out {
        return format!("{context} timed out");
    }
    let detail = if !out.stderr.trim().is_empty() {
        out.stderr.trim()
    } else {
        out.stdout.trim()
    };
    if detail.is_empty() {
        format!(
            "{context} exited with code {}",
            out.exit_code
                .map_or_else(|| "unknown".to_string(), |c| c.to_string())
        )
    } else {
        format!("{context} failed: {detail}")
    }
}

pub(super) fn format_git_failure(context: &str, out: &agyrs_core::process::ExecOutput) -> String {
    let body = format_git_failure_body(context, out);
    if body.ends_with("timed out") || body.contains("exited with code ") {
        format!("Error: {body}.")
    } else {
        format!("Error: {body}")
    }
}

fn git_ok(out: &agyrs_core::process::ExecOutput) -> bool {
    out.error.is_none() && !out.timed_out && out.exit_code == Some(0)
}

pub(super) async fn resolve_repo_root(cwd: &Path, deadline: Instant) -> Result<PathBuf, String> {
    if let Some(fast_root) = super::odb::try_fast_repo_root(cwd) {
        return Ok(fast_root);
    }
    let args = ["rev-parse", "--show-toplevel"].map(str::to_string);
    let out = run_git(cwd, &args, remaining_timeout_ms(deadline, 5_000), 16 * 1024).await;
    if !git_ok(&out) {
        return Err(format_git_failure(
            "not a git repository (git rev-parse --show-toplevel)",
            &out,
        ));
    }
    let trimmed = out.stdout.trim();
    if trimmed.is_empty() {
        return Err("Error: git rev-parse --show-toplevel returned empty path.".to_string());
    }
    Ok(canonicalize_best_effort(Path::new(trimmed)))
}

pub(super) async fn git_has_head(repo_root: &Path, deadline: Instant) -> bool {
    if let Some(fast) = super::odb::try_fast_has_head(repo_root) {
        return fast;
    }
    let args = ["rev-parse", "--verify", "--quiet", "HEAD"].map(str::to_string);
    let out = run_git(
        repo_root,
        &args,
        remaining_timeout_ms(deadline, 3_000),
        4 * 1024,
    )
    .await;
    git_ok(&out)
}

pub(super) async fn git_merge_base(
    repo_root: &Path,
    left: &str,
    right: &str,
    deadline: Instant,
) -> Result<String, String> {
    let args = [
        "merge-base".to_string(),
        left.to_string(),
        right.to_string(),
    ];
    let out = run_git(
        repo_root,
        &args,
        remaining_timeout_ms(deadline, 5_000),
        4 * 1024,
    )
    .await;
    if !git_ok(&out) {
        if out.error.is_none()
            && !out.timed_out
            && out.exit_code == Some(1)
            && out.stderr.trim().is_empty()
            && out.stdout.trim().is_empty()
        {
            return Err(format!(
                "Error: git merge-base found no common ancestor between '{left}' and '{right}'."
            ));
        }
        return Err(format_git_failure("git merge-base", &out));
    }
    let sha = out.stdout.trim();
    if sha.is_empty() {
        return Err("Error: git merge-base returned empty commit SHA.".to_string());
    }
    Ok(sha.to_string())
}

pub(super) async fn list_untracked_files(
    repo_root: &Path,
    repo_paths: &[String],
    deadline: Instant,
) -> Vec<String> {
    let mut args = vec![
        "ls-files".to_string(),
        "--others".to_string(),
        "--exclude-standard".to_string(),
    ];
    if !repo_paths.is_empty() {
        args.push("--".to_string());
        args.extend(repo_paths.iter().cloned());
    }
    let out = run_git(
        repo_root,
        &args,
        remaining_timeout_ms(deadline, 3_000),
        64 * 1024,
    )
    .await;
    if !git_ok(&out) {
        return Vec::new();
    }
    out.stdout
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

#[cfg(test)]
pub(crate) async fn fetch_file_content(
    repo_root: &Path,
    source: &ContentSource,
    rel_path: &str,
    deadline: Instant,
) -> Result<Option<String>, String> {
    if rel_path.is_empty() {
        return Ok(None);
    }
    match source {
        ContentSource::Empty => Ok(None),
        ContentSource::Worktree => {
            let abs = repo_root.join(rel_path);
            let meta = match std::fs::metadata(&abs) {
                Ok(m) if m.is_file() => m,
                Ok(_) => return Ok(None),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(e.to_string()),
            };
            if meta.len() > MAX_AST_FILE_BYTES as u64 {
                return Err("exceeds 2 MiB limit".to_string());
            }
            match read_text_file(&abs, RequestedEncoding::Auto, false) {
                Ok(decoded) => Ok(Some(decoded.raw_content)),
                Err(agyrs_core::encoding::TextEncodingError::BinaryFile(_)) => {
                    Err("binary file".to_string())
                }
                Err(e) => Err(e.to_string()),
            }
        }
        ContentSource::GitIndex => {
            fetch_git_blob(repo_root, &format!(":{rel_path}"), deadline).await
        }
        ContentSource::GitRef(git_ref) => {
            fetch_git_blob(repo_root, &format!("{git_ref}:{rel_path}"), deadline).await
        }
    }
}

struct RawGitOutput {
    exit_code: Option<i32>,
    stdout: Vec<u8>,
    stderr: String,
    timed_out: bool,
    error: Option<String>,
}

async fn read_capped_bytes<R: AsyncReadExt + Unpin>(
    mut reader: R,
    max_bytes: usize,
    sink: Arc<Mutex<Vec<u8>>>,
) {
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let mut guard = sink
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if guard.len() < max_bytes {
                    let keep = (max_bytes - guard.len()).min(n);
                    guard.extend_from_slice(&buf[..keep]);
                }
            }
        }
    }
}

async fn run_git_raw_bytes(
    cwd: &Path,
    sub_args: &[String],
    timeout_ms: u64,
    max_output_bytes: usize,
) -> RawGitOutput {
    let mut full = Vec::with_capacity(HARDENED_GIT_BASE_ARGS.len() + sub_args.len());
    full.extend(HARDENED_GIT_BASE_ARGS.iter().map(|s| (*s).to_string()));
    full.extend(sub_args.iter().cloned());

    let mut cmd = Command::new("git");
    cmd.args(&full)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for (k, v) in NON_INTERACTIVE_GIT_ENV {
        cmd.env(k, v);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return RawGitOutput {
                exit_code: None,
                stdout: Vec::new(),
                stderr: String::new(),
                timed_out: false,
                error: Some(e.to_string()),
            };
        }
    };

    let stdout_buf = Arc::new(Mutex::new(Vec::new()));
    let stderr_buf = Arc::new(Mutex::new(Vec::new()));
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let mut stdout_task = tokio::spawn({
        let sink = Arc::clone(&stdout_buf);
        async move {
            if let Some(p) = stdout_pipe {
                read_capped_bytes(p, max_output_bytes, sink).await;
            }
        }
    });
    let mut stderr_task = tokio::spawn({
        let sink = Arc::clone(&stderr_buf);
        async move {
            if let Some(p) = stderr_pipe {
                read_capped_bytes(p, 16 * 1024, sink).await;
            }
        }
    });

    let wait_res =
        tokio::time::timeout(Duration::from_millis(timeout_ms.max(50)), child.wait()).await;
    let (exit_code, timed_out) = match wait_res {
        Ok(Ok(status)) => (status.code(), false),
        Ok(Err(e)) => {
            stdout_task.abort();
            stderr_task.abort();
            return RawGitOutput {
                exit_code: None,
                stdout: Vec::new(),
                stderr: String::new(),
                timed_out: false,
                error: Some(e.to_string()),
            };
        }
        Err(_) => {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_millis(500), child.wait()).await;
            (None, true)
        }
    };

    let drain_window = Duration::from_millis(400);
    if tokio::time::timeout(drain_window, &mut stdout_task)
        .await
        .is_err()
    {
        stdout_task.abort();
    }
    if tokio::time::timeout(drain_window, &mut stderr_task)
        .await
        .is_err()
    {
        stderr_task.abort();
    }

    let stdout = std::mem::take(
        &mut *stdout_buf
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    let stderr_bytes = std::mem::take(
        &mut *stderr_buf
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    let stderr = String::from_utf8_lossy(&stderr_bytes).into_owned();
    RawGitOutput {
        exit_code,
        stdout,
        stderr,
        timed_out,
        error: None,
    }
}

pub(super) async fn fetch_git_blob(
    repo_root: &Path,
    spec: &str,
    deadline: Instant,
) -> Result<Option<String>, String> {
    let args = ["show", "--no-ext-diff", "--no-textconv", spec].map(str::to_string);
    let out = run_git_raw_bytes(
        repo_root,
        &args,
        remaining_timeout_ms(deadline, GIT_SHOW_TIMEOUT_MS),
        MAX_AST_FILE_BYTES + 1,
    )
    .await;
    if out.error.is_some() || out.timed_out || out.exit_code != Some(0) {
        let compat = agyrs_core::process::ExecOutput {
            exit_code: out.exit_code,
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: out.stderr,
            timed_out: out.timed_out,
            error: out.error,
        };
        return Err(format_git_failure_body("git show", &compat));
    }
    if out.stdout.len() > MAX_AST_FILE_BYTES {
        return Err("exceeds 2 MiB limit".to_string());
    }
    match decode_text_buffer(&out.stdout, spec, RequestedEncoding::Auto, false) {
        Ok(decoded) => Ok(Some(decoded.raw_content)),
        Err(TextEncodingError::BinaryFile(_)) => Err("binary file".to_string()),
        Err(e) => Err(e.to_string()),
    }
}
