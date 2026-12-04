//! `agyrs snapshot` CLI subcommand adapter.

use super::CliOutcome;
use super::help::subcommand_help_text;
use super::options::{
    resolve_cli_cwd, split_flag, take_int_flag, take_value, unknown_option_error,
};
use agyrs_core::limits::{DEFAULT_SNAPSHOT_GIT_TIMEOUT_MS, MAX_SNAPSHOT_BYTES};
use agyrs_snapshot::{SnapshotOptions, build_workspace_snapshot_with_options};

pub(crate) async fn run_snapshot_cli(args: &[String]) -> Result<CliOutcome, CliOutcome> {
    let mut dir_arg: Option<String> = None;
    let mut max_bytes = MAX_SNAPSHOT_BYTES;
    let mut git_timeout_ms = DEFAULT_SNAPSHOT_GIT_TIMEOUT_MS;
    let mut stable_prefix_only = false;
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
                max_bytes = take_int_flag(args, &mut i, inline_val, "--max-bytes", 128, 65_536)?;
            }
            "--git-timeout-ms" => {
                git_timeout_ms =
                    take_int_flag(args, &mut i, inline_val, "--git-timeout-ms", 50, 30_000)?;
            }
            "--stable-prefix" => {
                stable_prefix_only = true;
            }
            other if other.starts_with('-') => {
                return Err(unknown_option_error("snapshot", other));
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
        match build_workspace_snapshot_with_options(
            &resolved,
            max_bytes,
            git_timeout_ms,
            SnapshotOptions { stable_prefix_only },
        )
        .await
        {
            Some(text) => CliOutcome::ok(text),
            None => CliOutcome::tool_err(format!(
                "Error: could not build workspace snapshot for {} (directory empty or inaccessible).",
                resolved.display()
            )),
        },
    )
}
