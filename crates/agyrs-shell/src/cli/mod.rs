//! Tier 6 CLI adapter (`exec`/`run`, `doctor`, `wsl-doctor`, `port-listeners`, `file-locks`, `audit`)
//! plus top-level MCP server startup flags (`--tools`, `--eager-tools`).

mod audit_cmd;
mod doctor_cmd;
mod exec_cmd;

use crate::shared::tools::ToolFilter;
use crate::shared::{PACKAGE_NAME, PACKAGE_VERSION};
use audit_cmd::{AuditQueryArgs, run_audit_clean, run_audit_query};
use clap::{ArgAction, Args, Parser, Subcommand, error::ErrorKind};
use doctor_cmd::{
    DoctorArgs, FileLocksArgs, PortListenersArgs, WslDoctorArgs, run_doctor, run_file_locks,
    run_port_listeners, run_wsl_doctor,
};
use exec_cmd::run_exec;
use serde_json::json;
use std::path::{Path, PathBuf};

const VERSION_STR: &str = PACKAGE_VERSION;

/// Outcome of CLI argument parsing/execution returned to `main.rs` so Tier 6 `cli` and `mcp`
/// stay strictly decoupled.
#[derive(Debug)]
pub enum CliAction {
    /// Start the MCP stdio server with the parsed tool exposure / eager filter.
    ServeMcp(ToolFilter),
    /// Exit the process with the given exit code.
    Exit(i32),
}

#[derive(Debug, Parser)]
#[command(
    name = PACKAGE_NAME,
    version = VERSION_STR,
    about = "Native Rust Git Bash (MSYS2), PowerShell, Python & WSL 2 MCP server and CLI for Windows",
    disable_version_flag = true,
    propagate_version = false,
)]
struct Cli {
    /// Print version information (`agyrs-shell <version>`)
    #[arg(short = 'v', short_alias = 'V', long = "version", action = ArgAction::Version)]
    version: Option<bool>,

    /// Comma-separated subset of MCP tools to expose when running as an MCP stdio server
    #[arg(long = "tools", value_name = "LIST")]
    tools: Option<String>,

    /// Comma-separated subset of MCP tools to mark `anthropic/alwaysLoad: true`, or `none`
    #[arg(long = "eager-tools", value_name = "LIST|none")]
    eager_tools: Option<String>,

    #[command(subcommand)]
    command: Option<CliCommand>,
}

#[derive(Debug, Subcommand)]
enum CliCommand {
    /// Execute one foreground request from UTF-8 JSON on stdin (alias: run)
    #[command(alias = "run")]
    Exec {
        /// Read one UTF-8 JSON request object from stdin until EOF
        #[arg(long)]
        stdin_json: bool,
        /// Save complete raw stdout and stderr bytes in a new per-run directory
        #[arg(long, value_name = "DIR")]
        log_dir: Option<String>,
    },

    /// Diagnose local host Bash/PowerShell/WSL/ports/file locks
    Doctor(DoctorArgs),

    /// Diagnose WSL 2 distribution, Linux tools, mounts and systemd job control (alias: wsl_doctor)
    #[command(name = "wsl-doctor", alias = "wsl_doctor")]
    WslDoctor(WslDoctorArgs),

    /// Inspect local Windows TCP listeners on a port (alias: port_listeners)
    #[command(name = "port-listeners", alias = "port_listeners")]
    PortListeners(PortListenersArgs),

    /// List Windows processes holding open handles on an absolute file path (alias: file_locks)
    #[command(name = "file-locks", alias = "file_locks")]
    FileLocks(FileLocksArgs),

    /// Query audit logs or clean expired spill files
    Audit(AuditCliArgs),
}

#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
struct AuditCliArgs {
    #[command(subcommand)]
    subcommand: Option<AuditSubcommand>,

    #[command(flatten)]
    query: AuditQueryArgs,
}

#[derive(Debug, Subcommand)]
enum AuditSubcommand {
    /// Remove expired temporary spill and script files
    Clean {
        /// Also remove spill files owned by dead processes regardless of age
        #[arg(long)]
        force: bool,
        /// Output JSON cleanup report
        #[arg(long)]
        json: bool,
    },
}

pub(super) fn resolve_path_against(base: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    }
}

pub(super) fn error_json(message: &str) -> String {
    serde_json::to_string(&json!({ "ok": false, "error": message }))
        .unwrap_or_else(|_| r#"{"ok":false,"error":"cli error"}"#.to_string())
}

fn raw_wants_json(args: &[String]) -> bool {
    let cmd = args.first().map(String::as_str);
    if matches!(cmd, Some("exec" | "run")) {
        return true;
    }
    args.iter()
        .take_while(|a| a.as_str() != "--")
        .any(|a| a == "--json")
}

fn is_audit_query_json(args: &[String]) -> bool {
    args.first().map(String::as_str) == Some("audit")
        && args.get(1).map(String::as_str) != Some("clean")
        && raw_wants_json(args)
}

fn emit_cli_error(args: &[String], message: &str) -> i32 {
    if raw_wants_json(args) {
        let payload = error_json(message);
        if is_audit_query_json(args) {
            eprintln!("{payload}");
        } else {
            println!("{payload}");
        }
    } else {
        eprintln!("{message}");
    }
    1
}

/// Primary CLI entrypoint invoked by `main.rs` whenever command-line arguments are non-empty.
pub async fn run_cli(args: Vec<String>) -> CliAction {
    let argv = std::iter::once(PACKAGE_NAME.to_string()).chain(args.iter().cloned());
    let parsed = match Cli::try_parse_from(argv) {
        Ok(cli) => cli,
        Err(err) => {
            if matches!(
                err.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            ) {
                print!("{err}");
                return CliAction::Exit(0);
            }
            let message = err.to_string();
            return CliAction::Exit(emit_cli_error(&args, message.trim_end()));
        }
    };

    let Some(command) = parsed.command else {
        if parsed.tools.is_some() || parsed.eager_tools.is_some() {
            return match ToolFilter::parse(parsed.tools.as_deref(), parsed.eager_tools.as_deref()) {
                Ok(filter) => CliAction::ServeMcp(filter),
                Err(msg) => CliAction::Exit(emit_cli_error(&args, &msg)),
            };
        }
        let mut help_cmd = <Cli as clap::CommandFactory>::command();
        let _ = help_cmd.print_help();
        println!();
        return CliAction::Exit(0);
    };

    if parsed.tools.is_some() || parsed.eager_tools.is_some() {
        return CliAction::Exit(emit_cli_error(
            &args,
            "--tools and --eager-tools apply only when starting the MCP stdio server (without a subcommand).",
        ));
    }

    let outcome: Result<i32, String> = match command {
        CliCommand::Exec {
            stdin_json,
            log_dir,
        } => run_exec(stdin_json, log_dir).await,
        CliCommand::Doctor(doctor_args) => run_doctor(doctor_args).await,
        CliCommand::WslDoctor(wsl_args) => run_wsl_doctor(wsl_args).await,
        CliCommand::PortListeners(port_args) => run_port_listeners(port_args).await,
        CliCommand::FileLocks(lock_args) => run_file_locks(lock_args).await,
        CliCommand::Audit(audit) => match audit.subcommand {
            Some(AuditSubcommand::Clean { force, json }) => Ok(run_audit_clean(force, json)),
            None => run_audit_query(audit.query),
        },
    };

    match outcome {
        Ok(code) => CliAction::Exit(code),
        Err(msg) => CliAction::Exit(emit_cli_error(&args, &msg)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        let full = std::iter::once(PACKAGE_NAME).chain(args.iter().copied());
        Cli::try_parse_from(full)
    }

    #[test]
    fn parses_all_subcommands_aliases_version_and_mcp_filter_flags() {
        // Version flags (-v, -V, --version)
        for flag in ["-v", "-V", "--version"] {
            let err = parse(&[flag]).unwrap_err();
            assert_eq!(err.kind(), ErrorKind::DisplayVersion);
            assert_eq!(
                err.to_string().trim(),
                format!("{PACKAGE_NAME} {PACKAGE_VERSION}")
            );
        }

        // Top-level MCP --tools / --eager-tools flags
        let mcp_flags = parse(&["--tools", "exec,log_read", "--eager-tools", "none"]).unwrap();
        assert!(mcp_flags.command.is_none());
        assert_eq!(mcp_flags.tools.as_deref(), Some("exec,log_read"));
        assert_eq!(mcp_flags.eager_tools.as_deref(), Some("none"));

        // Removed subcommands init / uninstall / remove / update are rejected.
        for removed in ["init", "uninstall", "remove", "update"] {
            assert!(parse(&[removed]).is_err(), "{removed} should be rejected");
        }

        // exec & alias run
        let c1 = parse(&["run", "--stdin-json", "--log-dir", "out"]).unwrap();
        assert!(matches!(
            c1.command,
            Some(CliCommand::Exec {
                stdin_json: true,
                log_dir: Some(_)
            })
        ));

        // doctor local flags (removed --target / --probe rejected)
        let c5 = parse(&["doctor", "--which", "git", "--json"]).unwrap();
        assert!(matches!(
            c5.command,
            Some(CliCommand::Doctor(DoctorArgs { json: true, .. }))
        ));
        assert!(parse(&["doctor", "--target", "all"]).is_err());
        assert!(parse(&["doctor", "--probe"]).is_err());

        // wsl-doctor & alias wsl_doctor
        for cmd in ["wsl-doctor", "wsl_doctor"] {
            let parsed = parse(&[cmd, "--cwd", "/tmp", "--json"]).unwrap();
            match parsed.command {
                Some(CliCommand::WslDoctor(WslDoctorArgs { cwd, json })) => {
                    assert_eq!(cwd.as_deref(), Some("/tmp"));
                    assert!(json);
                }
                other => panic!("unexpected for {cmd}: {other:?}"),
            }
        }

        // port-listeners & alias port_listeners
        for cmd in ["port-listeners", "port_listeners"] {
            let parsed = parse(&[cmd, "8080", "--check-excluded", "--json"]).unwrap();
            match parsed.command {
                Some(CliCommand::PortListeners(PortListenersArgs {
                    port,
                    check_excluded,
                    json,
                })) => {
                    assert_eq!(port, "8080");
                    assert!(check_excluded);
                    assert!(json);
                }
                other => panic!("unexpected for {cmd}: {other:?}"),
            }
        }

        // file-locks & alias file_locks
        for cmd in ["file-locks", "file_locks"] {
            let parsed = parse(&[cmd, r"D:\temp\demo.lock", "--json"]).unwrap();
            match parsed.command {
                Some(CliCommand::FileLocks(FileLocksArgs { path, json })) => {
                    assert_eq!(path, r"D:\temp\demo.lock");
                    assert!(json);
                }
                other => panic!("unexpected for {cmd}: {other:?}"),
            }
        }

        // audit clean & audit query
        let c6 = parse(&["audit", "clean", "--force", "--json"]).unwrap();
        assert!(matches!(
            c6.command,
            Some(CliCommand::Audit(AuditCliArgs {
                subcommand: Some(AuditSubcommand::Clean {
                    force: true,
                    json: true
                }),
                ..
            }))
        ));

        let c7 = parse(&["audit", "-n", "10", "--errors", "--json"]).unwrap();
        match c7.command {
            Some(CliCommand::Audit(a)) => {
                assert!(a.subcommand.is_none());
                assert_eq!(a.query.limit.as_deref(), Some("10"));
                assert!(a.query.errors);
                assert!(a.query.json);
            }
            other => panic!("unexpected: {other:?}"),
        }
        assert!(parse(&["audit", "--errors", "clean"]).is_err());
    }

    #[tokio::test]
    async fn run_cli_routes_mcp_tool_filter_and_rejects_invalid_combinations() {
        let action = run_cli(vec![
            "--tools".to_string(),
            "exec,log_read".to_string(),
            "--eager-tools".to_string(),
            "none".to_string(),
        ])
        .await;
        match action {
            CliAction::ServeMcp(filter) => {
                assert!(filter.is_enabled("exec"));
                assert!(filter.is_enabled("log_read"));
                assert!(!filter.is_enabled("doctor"));
                assert!(!filter.is_eager("exec"));
            }
            CliAction::Exit(code) => panic!("expected ServeMcp, got Exit({code})"),
        }

        // Invalid tool name exits 1.
        let bad_tool = run_cli(vec!["--tools".to_string(), "request_status".to_string()]).await;
        assert!(matches!(bad_tool, CliAction::Exit(1)));

        // Combining --tools with a CLI subcommand exits 1.
        let combined = run_cli(vec![
            "--tools".to_string(),
            "exec".to_string(),
            "doctor".to_string(),
        ])
        .await;
        assert!(matches!(combined, CliAction::Exit(1)));
    }
}
