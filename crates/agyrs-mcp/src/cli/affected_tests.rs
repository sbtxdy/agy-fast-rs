use super::options::{
    CliOutcome, CommonCliFlags, resolve_cli_cwd, split_flag, take_value, unknown_option_error,
};
use agyrs_analyze::run_affected_tests;
use agyrs_outline::TreeSitterAstAnalyzer;
use std::sync::Arc;

pub(super) async fn run_affected_tests_cli(
    args: &[String],
    _stdin_override: Option<&str>,
) -> Result<CliOutcome, CliOutcome> {
    let mut common = CommonCliFlags::new();
    let mut base = None;
    let mut paths = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--" {
            paths.extend_from_slice(&args[i + 1..]);
            break;
        }
        let (flag, val) = split_flag(&args[i]);
        match flag {
            "-h" | "--help" => {
                return Ok(CliOutcome::ok(
                    super::subcommand_help_text("affected-tests").unwrap_or_default(),
                ));
            }
            "--base" => base = Some(take_value(args, &mut i, val, flag)?),
            "--cwd" | "--max-bytes" | "--timeout" => {
                common.try_parse_flag(flag, val, args, &mut i, false, true)?;
            }
            opt if opt.starts_with('-') => return Err(unknown_option_error("affected-tests", opt)),
            _ => paths.push(args[i].clone()),
        }
        i += 1;
    }
    let cwd = resolve_cli_cwd(common.cwd.as_deref(), None)?;
    Ok(CliOutcome::from_tool_output(
        run_affected_tests(
            paths,
            base,
            &cwd,
            common.runtime_config(),
            Arc::new(TreeSitterAstAnalyzer),
        )
        .await,
    ))
}
