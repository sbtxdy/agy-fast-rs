//! Paginated `job_list` query service supporting status/audit/cwd filtering,
//! sequence-cursor paging, 256 UTF-16 field previews, and 4 KiB screen-budget fitting.

use crate::exec::Runtime;
use crate::jobs::registry::{JobRecord, JobRegistry, JobStatus, RetainedLogRecord};
use crate::jobs::service::{
    PayloadRenderOptions, attach_silence_report, directory_key, job_payload,
};
use crate::shared::limits::{MAX_ACTIVE_PROCESSES, MAX_BACKGROUND_JOBS, MAX_RETAINED_JOBS};
use crate::shared::present::exceeds_screen_budget;
use crate::shared::preview::clip_utf16;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::sync::Arc;

const LIST_FIELD_PREVIEW_UTF16: usize = 256;

/// Status filter for [`list_job_summaries`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JobListStatus {
    #[default]
    All,
    Running,
    Completed,
    Failed,
}

/// Query parameters for `job_list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobListRequest {
    #[serde(default)]
    pub status: JobListStatus,
    #[serde(default)]
    pub audit_id: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub include_logs: bool,
    #[serde(default)]
    pub cursor: u64,
    #[serde(default)]
    pub page_size: Option<usize>,
}

enum ListEntry {
    Job(Arc<JobRecord>),
    Log(Arc<RetainedLogRecord>),
}

impl ListEntry {
    fn seq(&self) -> u64 {
        match self {
            Self::Job(j) => j.seq,
            Self::Log(l) => l.seq,
        }
    }

    fn audit_id(&self) -> Option<&str> {
        match self {
            Self::Job(j) => j.audit_id.as_deref(),
            Self::Log(l) => l.audit_id.as_deref(),
        }
    }

    fn cwd(&self) -> &str {
        match self {
            Self::Job(j) => &j.cwd,
            Self::Log(l) => &l.cwd,
        }
    }

    fn runtime(&self) -> Runtime {
        match self {
            Self::Job(j) => j.runtime,
            Self::Log(l) => l.runtime,
        }
    }

    fn matches_status(&self, status: JobListStatus) -> bool {
        match self {
            Self::Job(job) => {
                let snap = job.state_snapshot();
                match status {
                    JobListStatus::All => true,
                    JobListStatus::Running => snap.status == JobStatus::Running,
                    JobListStatus::Completed => snap.status != JobStatus::Running,
                    JobListStatus::Failed => {
                        snap.status != JobStatus::Running
                            && (snap.kill_failed
                                || snap.timed_out
                                || (snap.status == JobStatus::Exited && snap.exit_code != Some(0)))
                    }
                }
            }
            Self::Log(log) => match status {
                JobListStatus::All | JobListStatus::Completed => true,
                JobListStatus::Running => false,
                JobListStatus::Failed => log.failed || log.timed_out || log.exit_code != 0,
            },
        }
    }
}

fn preview_list_fields(mut summary: Map<String, Value>) -> Map<String, Value> {
    for field in ["command", "cwd"] {
        if let Some(val) = summary.get(field).and_then(Value::as_str) {
            let (clipped, was_clipped) = clip_utf16(val, LIST_FIELD_PREVIEW_UTF16);
            if was_clipped {
                summary.insert("summary_truncated".to_string(), json!(true));
                summary.insert(field.to_string(), json!(clipped));
            }
        }
    }
    summary
}

fn log_summary_value(log: &RetainedLogRecord) -> Value {
    json!({
        "log_id": log.log_id,
        "audit_id": log.audit_id,
        "exit_code": log.exit_code,
        "stdout_bytes": log.stdout.total_bytes(),
        "stderr_bytes": log.stderr.total_bytes(),
    })
}

/// Paginated `job_list` query supporting `status`, `audit_id`, `cwd`, `include_logs`,
/// sequence-based `cursor` + `page_size` (1–32), 256 UTF-16 field previews, and optional
/// 4 KiB screen budget auto-truncation.
pub fn list_job_summaries(
    registry: &JobRegistry,
    req: &JobListRequest,
    compact_screen_budget: Option<usize>,
) -> Value {
    let snap = registry.list_snapshot(req.include_logs);
    let build_page = |next_cursor: Option<u64>, jobs: &[Value], logs: Option<&[Value]>| -> Value {
        let mut page = Map::new();
        if let Some(cursor) = next_cursor {
            page.insert("next_cursor".to_string(), json!(cursor));
        }
        page.insert("running_total".to_string(), json!(snap.running_total));
        page.insert("active_total".to_string(), json!(snap.active_total));
        page.insert(
            "running_background".to_string(),
            json!(snap.running_background),
        );
        page.insert("limit".to_string(), json!(MAX_BACKGROUND_JOBS));
        page.insert(
            "active_process_limit".to_string(),
            json!(MAX_ACTIVE_PROCESSES),
        );
        page.insert("jobs".to_string(), Value::Array(jobs.to_vec()));
        if let Some(logs) = logs {
            page.insert("logs".to_string(), Value::Array(logs.to_vec()));
        }
        Value::Object(page)
    };

    let mut entries: Vec<ListEntry> = snap.jobs.into_iter().map(ListEntry::Job).collect();
    if req.include_logs {
        entries.extend(snap.logs.into_iter().map(ListEntry::Log));
        entries.sort_by_key(ListEntry::seq);
    }

    let page_size = req
        .page_size
        .unwrap_or(MAX_RETAINED_JOBS)
        .clamp(1, MAX_RETAINED_JOBS);

    let mut job_rows: Vec<Value> = Vec::new();
    let mut log_rows: Option<Vec<Value>> = if req.include_logs {
        Some(Vec::new())
    } else {
        None
    };
    let mut last_seq = req.cursor;

    for entry in entries {
        if entry.seq() <= req.cursor {
            continue;
        }
        if let Some(ref target_audit) = req.audit_id
            && entry.audit_id() != Some(target_audit.as_str())
        {
            continue;
        }
        if !entry.matches_status(req.status) {
            continue;
        }
        if let Some(ref target_cwd) = req.cwd
            && entry.cwd() != target_cwd.as_str()
            && directory_key(entry.cwd(), entry.runtime())
                != directory_key(target_cwd, entry.runtime())
        {
            continue;
        }

        let current_count = job_rows.len() + log_rows.as_ref().map_or(0, Vec::len);
        if current_count == page_size {
            return build_page(Some(last_seq), &job_rows, log_rows.as_deref());
        }

        let pushed_job = match &entry {
            ListEntry::Job(job) => {
                let summary_opts = PayloadRenderOptions {
                    summary: true,
                    skip_spill_stat: true,
                    include_command: true,
                    ..PayloadRenderOptions::default()
                };
                let mut summary = job_payload(job, &summary_opts);
                if job.is_running() {
                    attach_silence_report(&mut summary, &job.handle);
                }
                let clipped = preview_list_fields(summary);
                job_rows.push(Value::Object(clipped));
                true
            }
            ListEntry::Log(log) => {
                if let Some(ref mut logs) = log_rows {
                    logs.push(log_summary_value(log));
                }
                false
            }
        };

        if let Some(budget) = compact_screen_budget {
            let candidate = build_page(Some(entry.seq()), &job_rows, log_rows.as_deref());
            if exceeds_screen_budget(&candidate, budget, false) {
                if pushed_job {
                    job_rows.pop();
                } else if let Some(ref mut logs) = log_rows {
                    logs.pop();
                }
                if last_seq != req.cursor {
                    return build_page(Some(last_seq), &job_rows, log_rows.as_deref());
                }
                // Even a single oversized summary on an empty page must remain reachable.
                match &entry {
                    ListEntry::Job(job) => {
                        let job_snap = job.state_snapshot();
                        job_rows.push(json!({
                            "job_id": job.job_id,
                            "audit_id": job.audit_id,
                            "status": job_snap.status.as_str(),
                            "exit_code": job_snap.exit_code,
                            "summary_truncated": true,
                        }));
                    }
                    ListEntry::Log(log) => {
                        if let Some(ref mut logs) = log_rows {
                            logs.push(log_summary_value(log));
                        }
                    }
                }
            }
        }

        last_seq = entry.seq();
    }

    build_page(None, &job_rows, log_rows.as_deref())
}

#[cfg(test)]
#[cfg(windows)]
mod tests {
    use super::*;
    use crate::exec::{ProcessHandle, ProcessHandleArgs};
    use crate::jobs::registry::{JobMode, JobRegistration, RetainedLogRegistration};
    use crate::jobs::service::test_support::{system_exe, test_registry};
    use crate::output::{OutputChannel, StreamEncoding};
    use crate::win32::{SpawnSpec, spawn_process};

    fn spawn_job_with_cmd(
        reg: &JobRegistry,
        cmd_line: &str,
        cwd: &str,
        command_label: &str,
        merge_stderr: bool,
        audit_id: Option<&str>,
    ) -> Arc<JobRecord> {
        let spec = SpawnSpec {
            executable: system_exe("cmd.exe"),
            args: vec!["/d".to_string(), "/c".to_string(), cmd_line.to_string()],
            cwd: std::env::temp_dir(),
            env: Vec::new(),
            has_stdin: false,
            merge_stderr,
            use_job: true,
        };
        let spawned = spawn_process(&spec).unwrap();
        let handle = ProcessHandle::from_spawned(ProcessHandleArgs {
            spawned,
            runtime: Runtime::Bash,
            cwd: std::env::temp_dir(),
            merge_stderr,
            stdout_encoding: StreamEncoding::Auto,
            stderr_encoding: StreamEncoding::Auto,
            strip_ansi: true,
            spill_dir: None,
            stdout_tap: None,
            stderr_tap: None,
            stdin_bytes: None,
            temp_script: None,
            wsl: None,
        })
        .unwrap();
        reg.register_job(JobRegistration {
            mode: JobMode::Background,
            audit_id: audit_id.map(str::to_string),
            runtime: Runtime::Bash,
            distro: None,
            command: command_label.to_string(),
            cwd: cwd.to_string(),
            handle,
            requested_timeout_ms: 0,
            queued_ms: 0,
            warnings: Vec::new(),
            spawn_error: None,
        })
        .unwrap()
    }

    #[tokio::test]
    async fn list_job_summaries_filters_paginates_clips_and_enforces_screen_budget() {
        let reg = test_registry();

        let long_cmd = format!("echo {}", "c".repeat(400));
        let j1 = spawn_job_with_cmd(
            &reg,
            "echo ok",
            r"C:\Users\Demo\Proj\",
            &long_cmd,
            false,
            Some("aud-1"),
        );
        j1.wait_finished().await;

        let j2 = spawn_job_with_cmd(
            &reg,
            "exit /b 3",
            r"D:\Other",
            "failing cmd",
            false,
            Some("aud-2"),
        );
        j2.wait_finished().await;

        let l1 = reg.register_log(RetainedLogRegistration {
            audit_id: Some("aud-log-1".to_string()),
            runtime: Runtime::Bash,
            cwd: r"c:\users\demo\proj".to_string(),
            merge_stderr: false,
            stdout: OutputChannel::new(StreamEncoding::Auto, true),
            stderr: OutputChannel::new(StreamEncoding::Auto, true),
            exit_code: 0,
            failed: false,
            timed_out: false,
            killed_by: None,
        });

        // 1. CWD matching is Windows case-insensitive & trailing-separator tolerant.
        let by_cwd = list_job_summaries(
            &reg,
            &JobListRequest {
                cwd: Some(r"c:/users/demo/proj".to_string()),
                include_logs: true,
                ..JobListRequest::default()
            },
            None,
        );
        assert_eq!(by_cwd["jobs"].as_array().unwrap().len(), 1);
        assert_eq!(by_cwd["jobs"][0]["job_id"], j1.job_id);
        assert_eq!(by_cwd["jobs"][0]["summary_truncated"], true);
        assert!(
            by_cwd["jobs"][0]["command"]
                .as_str()
                .unwrap()
                .encode_utf16()
                .count()
                <= LIST_FIELD_PREVIEW_UTF16
        );
        assert_eq!(by_cwd["logs"].as_array().unwrap().len(), 1);
        assert_eq!(by_cwd["logs"][0]["log_id"], l1.log_id);

        // 2. Status=failed returns only non-zero exited / failed job j2.
        let failed = list_job_summaries(
            &reg,
            &JobListRequest {
                status: JobListStatus::Failed,
                ..JobListRequest::default()
            },
            None,
        );
        assert_eq!(failed["jobs"].as_array().unwrap().len(), 1);
        assert_eq!(failed["jobs"][0]["job_id"], j2.job_id);

        // 3. Cursor + page_size=1 paginates across jobs and logs seamlessly.
        let p1 = list_job_summaries(
            &reg,
            &JobListRequest {
                include_logs: true,
                page_size: Some(1),
                ..JobListRequest::default()
            },
            None,
        );
        assert_eq!(p1["jobs"].as_array().unwrap().len(), 1);
        let cur1 = p1["next_cursor"]
            .as_u64()
            .expect("page 1 must have next_cursor");

        let p2 = list_job_summaries(
            &reg,
            &JobListRequest {
                include_logs: true,
                cursor: cur1,
                page_size: Some(1),
                ..JobListRequest::default()
            },
            None,
        );
        assert_eq!(p2["jobs"].as_array().unwrap().len(), 1);
        assert_eq!(p2["jobs"][0]["job_id"], j2.job_id);
        let cur2 = p2["next_cursor"]
            .as_u64()
            .expect("page 2 must have next_cursor");

        let p3 = list_job_summaries(
            &reg,
            &JobListRequest {
                include_logs: true,
                cursor: cur2,
                page_size: Some(1),
                ..JobListRequest::default()
            },
            None,
        );
        assert!(p3["jobs"].as_array().unwrap().is_empty());
        assert_eq!(p3["logs"].as_array().unwrap().len(), 1);
        assert!(p3.get("next_cursor").is_none());

        // 4. Tiny screen budget stops before second item and emits next_cursor (measured after compact).
        let one_item_page = list_job_summaries(
            &reg,
            &JobListRequest {
                page_size: Some(1),
                ..JobListRequest::default()
            },
            None,
        );
        let one_item_len = crate::shared::present::compact_wire_len(&one_item_page, false);
        let bounded = list_job_summaries(&reg, &JobListRequest::default(), Some(one_item_len + 40));
        assert_eq!(bounded["jobs"].as_array().unwrap().len(), 1);
        assert!(bounded.get("next_cursor").is_some());

        // 5. WSL directory_key preserves case and trailing space while trimming only trailing '/'.
        assert_eq!(directory_key("/tmp/Demo /", Runtime::Wsl), "/tmp/Demo ");
        assert_eq!(directory_key("/tmp/demo/", Runtime::Wsl), "/tmp/demo");
        assert_ne!(
            directory_key("/tmp/Demo", Runtime::Wsl),
            directory_key("/tmp/demo", Runtime::Wsl)
        );
    }
}
