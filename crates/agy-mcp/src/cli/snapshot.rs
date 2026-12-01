//! `agy-fast snapshot` CLI subcommand adapter.

use super::CliOutcome;
use super::common::{parse_int_flag, resolve_cli_cwd, split_flag, take_value};
use super::help::subcommand_help_text;
use agy_core::limits::{DEFAULT_SNAPSHOT_GIT_TIMEOUT_MS, MAX_SNAPSHOT_BYTES};
use agy_snapshot::build_workspace_snapshot;

pub(crate) async fn run_snapshot_cli(args: &[String]) -> Result<CliOutcome, CliOutcome> {
    let mut dir_arg: Option<String> = None;
    let mut max_bytes = MAX_SNAPSHOT_BYTES;
    let mut git_timeout_ms = DEFAULT_SNAPSHOT_GIT_TIMEOUT_MS;
    let mut i = 0;

    while i < args.len() {
        let (flag, inline_val) = split_flag(&args[i]);
        match flag {
            "-h" | "--help" => {
                return Ok(CliOutcome::ok(
                    subcommand_help_text("snapshot").unwrap_or(""),
                ));
            }
            "--cwd" => {
                dir_arg = Some(take_value(args, &mut i, inline_val, "--cwd")?);
            }
            "--max-bytes" => {
                let raw = take_value(args, &mut i, inline_val, "--max-bytes")?;
                max_bytes = parse_int_flag(&raw, "--max-bytes", 128, 65_536)?;
            }
            "--git-timeout-ms" => {
                let raw = take_value(args, &mut i, inline_val, "--git-timeout-ms")?;
                git_timeout_ms = parse_int_flag(&raw, "--git-timeout-ms", 50, 30_000)?;
            }
            other if other.starts_with('-') => {
                return Err(CliOutcome::usage_err(format!(
                    "Error: unknown option '{other}' for `snapshot`. Run `agy-fast snapshot --help`."
                )));
            }
            pos => {
                if dir_arg.is_some() {
                    return Err(CliOutcome::usage_err(format!(
                        "Error: unexpected extra argument '{pos}' for `snapshot` (accepts at most 1 directory)."
                    )));
                }
                dir_arg = Some(pos.to_string());
            }
        }
        i += 1;
    }

    let resolved = resolve_cli_cwd(dir_arg.as_deref(), None)?;
    Ok(
        match build_workspace_snapshot(&resolved, max_bytes, git_timeout_ms).await {
            Some(text) => CliOutcome::ok(text),
            None => CliOutcome::tool_err(format!(
                "Error: could not build workspace snapshot for {} (directory empty or inaccessible).",
                resolved.display()
            )),
        },
    )
}
