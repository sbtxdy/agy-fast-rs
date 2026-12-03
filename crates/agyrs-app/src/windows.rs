//! Fast-path CLI and protocol startup for the unified Windows executable.
use crate::edit_backend::windows_edit_services;
use crate::options::Options;
use crate::registry::{Engine, Profile, Registry};
use crate::session;
use agyrs_mcp::cli::{
    CliOutcome, is_cli_subcommand, run_apply_with_services, run_cli_subcommand,
    run_verify_with_services,
};
use agyrs_mcp::{build_cli_runtime, build_mcp_runtime, emit_cli_outcome_sync, run_code_entry};
use agyrs_shell::cli::{CliAction, run_cli_as};
use agyrs_shell::session::ExecutionService;
use agyrs_win32::win32;
use std::io::Write;
use std::sync::Arc;

const HOST_USAGE: &str = "agyrs mcp [--profile all|code|shell] [--tools CSV] [--eager-tools CSV|none] [--read-only] [--read-only-dir DIR] [--workspace DIR] [--ipc]";

fn usage(message: impl Into<String>) -> ! {
    emit_cli_outcome_sync(CliOutcome::usage_err(message))
}

fn help(registry: &Registry) -> String {
    let names = registry
        .definitions()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "agyrs {} — Windows MCP, code tools and terminal\n\nUsage: {HOST_USAGE}\n\nDefault tool selection: {names}\n\nCommands: search, outline, apply, diff-impact, dep-graph, snapshot, verify, session-start, schema, exec, doctor, wsl-doctor, port-listeners, file-locks, audit.\nUse agyrs help COMMAND for command options.",
        env!("CARGO_PKG_VERSION")
    )
}

pub fn run(args: Vec<String>) -> ! {
    let first = args.first().map(String::as_str);
    if first == Some(win32::CONSOLE_BREAK_HELPER_ARG) {
        std::process::exit(win32::run_console_break_helper(&args));
    }
    if matches!(first, Some("--version" | "-V" | "-v" | "--build-info")) {
        if args.len() != 1 {
            usage("Version and build information require a standalone invocation.");
        }
        if first == Some("-v") {
            run_code_entry(vec!["--version".into()]);
        }
        run_code_entry(args);
    }
    if first == Some("session-start") {
        run_code_entry(args);
    }

    let mut options = Options::parse(args).unwrap_or_else(|err| usage(err));
    let registry = Registry::select(
        options.profile,
        options.tools.as_deref(),
        options.eager.as_deref(),
        options.read_only,
    )
    .unwrap_or_else(|err| usage(err));
    let mut sub = options.command.as_deref().unwrap_or("mcp").to_owned();
    if matches!(sub.as_str(), "-h" | "--help") || sub == "help" && options.args.is_empty() {
        emit_cli_outcome_sync(CliOutcome::ok(help(&registry)));
    }
    if sub == "help" {
        if options.args.len() != 1 {
            usage("Usage: agyrs help COMMAND");
        }
        sub = options.args.remove(0);
        options.args.push("--help".into());
    }
    if sub == "schema" {
        emit_cli_outcome_sync(registry.schema(&options.args));
    }
    if matches!(
        sub.as_str(),
        "--version" | "-v" | "-V" | "--build-info" | "session-start"
    ) {
        let mut args = vec![if sub == "-v" { "--version".into() } else { sub }];
        args.extend(options.args);
        run_code_entry(args);
    }

    win32::suppress_wer_dialogs();
    if sub == "mcp" {
        if options
            .args
            .first()
            .is_some_and(|s| matches!(s.as_str(), "--help" | "-h"))
        {
            emit_cli_outcome_sync(CliOutcome::ok(format!("Usage: {HOST_USAGE}")));
        }
        if !options.args.is_empty() {
            usage(format!(
                "Unexpected MCP arguments: {}",
                options.args.join(" ")
            ));
        }
        options
            .configure_workspace()
            .unwrap_or_else(|err| usage(err));
        let runtime = build_mcp_runtime();
        let result = runtime.block_on(session::serve(registry, options.workspace, options.ipc));
        if let Err(err) = result {
            emit_cli_outcome_sync(CliOutcome::tool_err(format!("MCP transport: {err}")));
        }
        emit_cli_outcome_sync(CliOutcome::ok(""));
    }
    if !options.read_only_dirs.is_empty() {
        if sub != "apply" {
            usage("--read-only-dir is supported by agyrs mcp and agyrs apply.");
        }
        let mut dirs = Vec::new();
        for dir in &options.read_only_dirs {
            dirs.extend([
                "--read-only-dir".to_owned(),
                dir.to_string_lossy().into_owned(),
            ]);
        }
        options.args.splice(0..0, dirs);
    }
    if options.explicit_workspace {
        usage("--workspace is an MCP server option. Use the subcommand's --cwd for a CLI call.");
    }
    let entry = Registry::cli_entry(&sub);
    // Only the standalone help form may bypass tool-surface selection.
    let is_help =
        matches!(options.args.as_slice(), [arg] if matches!(arg.as_str(), "-h" | "--help"));
    if let Some(e) = entry {
        // Diagnostic CLI exits stay available when their MCP tools are lazy or hidden.
        let diagnostic = matches!(e.engine, Engine::Shell) && e.name != "exec";
        if !diagnostic && !is_help && registry.find(e.name).is_none() {
            emit_cli_outcome_sync(CliOutcome::tool_err(format!(
                "{} is disabled on this tool surface. [effects: none]",
                e.name
            )));
        }
        if matches!(e.engine, Engine::Shell) {
            shell_cli(sub, options.args);
        }
        if let Some(canonical) = e.cli {
            sub = canonical.to_owned();
        }
    }
    if sub == "audit" {
        shell_cli(sub, options.args);
    }
    if sub == "verify" && !is_help && !registry.can_execute() {
        emit_cli_outcome_sync(CliOutcome::tool_err(
            "Command execution is disabled on this tool surface. [effects: none]",
        ));
    }
    if !is_cli_subcommand(&sub) {
        usage(format!("Unknown subcommand '{sub}'. Run agyrs --help."));
    }
    if options.profile == Profile::Shell && !is_help {
        usage(format!("'{sub}' belongs to the code engine."));
    }
    let runtime = build_cli_runtime();
    let result = if sub == "apply" || sub == "verify" {
        runtime.block_on(async {
            let execution =
                ExecutionService::with_config(agyrs_shell::session::ExecutionServiceConfig {
                    one_shot: true,
                    ..Default::default()
                });
            // A short-lived CLI cannot return a session log for later MCP requests. When IPC
            // forwards the call, the resident host supplies its own retention settings.
            let services =
                windows_edit_services(Arc::clone(&execution), registry.can_execute(), false);
            let result = if sub == "apply" {
                run_apply_with_services(&options.args, None, &services).await
            } else {
                run_verify_with_services(&options.args, &services).await
            };
            execution.close().await;
            result
        })
    } else {
        runtime.block_on(run_cli_subcommand(&sub, &options.args, None))
    };
    emit_cli_outcome_sync(result)
}

fn shell_cli(sub: String, mut args: Vec<String>) -> ! {
    args.insert(0, sub);
    let runtime = build_cli_runtime();
    let outcome = runtime.block_on(run_cli_as("agyrs", args));
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    match outcome {
        CliAction::Exit(code) => std::process::exit(code),
        CliAction::ServeMcp { .. } => usage("Use agyrs mcp to start the tool server."),
    }
}
