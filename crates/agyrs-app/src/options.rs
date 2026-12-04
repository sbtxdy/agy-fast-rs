//! Global host switches shared by serve, schema, and apply.
use crate::registry::Profile;
use agyrs_core::paths::{canonicalize_best_effort, resolve_path};
use agyrs_mcp::cli::split_flag;
use agyrs_mcp::ipc::{ENV_SESSION_IPC, env_flag_enabled};
use std::path::{Path, PathBuf};

#[derive(Default)]
pub struct Options {
    pub profile: Profile,
    pub tools: Option<String>,
    pub eager: Option<String>,
    pub read_only: bool,
    pub ipc: bool,
    pub hot_reload: bool,
    pub hot_reload_worker: bool,
    pub workspace: Option<PathBuf>,
    pub explicit_workspace: bool,
    pub read_only_dirs: Vec<PathBuf>,
    pub writable_dirs: Vec<PathBuf>,
    pub command: Option<String>,
    pub args: Vec<String>,
}

impl Options {
    pub fn parse(args: Vec<String>) -> Result<Self, String> {
        let mut options = Self {
            ipc: env_flag_enabled(ENV_SESSION_IPC),
            hot_reload: env_flag_enabled("AGYRS_HOT_RELOAD"),
            workspace: std::env::var_os("AGYRS_WORKSPACE")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from),
            ..Self::default()
        };
        let mut iter = args.into_iter();
        while let Some(arg) = iter.next() {
            if arg == "--" {
                if options.command.is_none() || options.command.as_deref() == Some("mcp") {
                    return Err("Unexpected -- delimiter for MCP server.".into());
                }
                options.args.push(arg);
                options.args.extend(iter);
                break;
            }
            let (flag, inline) = split_flag(&arg);
            if options.command.as_deref() == Some("apply")
                && inline.is_none()
                && matches!(
                    flag,
                    "--syntax-check"
                        | "--verify"
                        | "--verify-cwd"
                        | "--verify-timeout"
                        | "--max-verify-chars"
                        | "--read-only-dir"
                        | "--writable-dir"
                        | "--cwd"
                        | "--max-bytes"
                        | "--json-file"
                )
            {
                // Values belong to the edit command even when they resemble host flags.
                options.args.push(arg);
                if let Some(value) = iter.next() {
                    options.args.push(value);
                }
                continue;
            }
            let mut take = || {
                inline
                    .map(str::to_owned)
                    .or_else(|| iter.next())
                    .filter(|v| !v.trim().is_empty())
                    .ok_or_else(|| format!("{flag} requires a non-empty value."))
            };
            let server = options.command.as_deref().is_none_or(|s| s == "mcp");
            match flag {
                "--profile" => options.profile = Profile::parse(&take()?)?,
                "--tools" => options.tools = Some(take()?),
                "--eager-tools" => options.eager = Some(take()?),
                "--read-only" if inline.is_none() => options.read_only = true,
                "--ipc" if server && inline.is_none() => options.ipc = true,
                "--hot-reload" if server && inline.is_none() => options.hot_reload = true,
                "--hot-reload-worker" if server && inline.is_none() => {
                    options.hot_reload_worker = true;
                }
                "--workspace" if server => {
                    options.workspace = Some(PathBuf::from(take()?));
                    options.explicit_workspace = true;
                }
                "--writable-dir" if server => options.writable_dirs.push(PathBuf::from(take()?)),
                "--read-only-dir" if server => options.read_only_dirs.push(PathBuf::from(take()?)),
                _ if options.command.is_none()
                    && (!arg.starts_with('-')
                        || matches!(
                            arg.as_str(),
                            "--help" | "-h" | "--version" | "-v" | "-V" | "--build-info"
                        )) =>
                {
                    let parse_host_options = matches!(arg.as_str(), "mcp" | "apply" | "schema");
                    options.command = Some(arg);
                    if !parse_host_options {
                        // All remaining tokens belong to this command (including its child argv).
                        options.args.extend(iter);
                        break;
                    }
                }
                _ if options.command.is_none() => {
                    return Err(format!("Unknown MCP option '{arg}'. Run agyrs mcp --help."));
                }
                _ => options.args.push(arg),
            }
        }
        if options.hot_reload_worker {
            options.hot_reload = false;
        }
        Ok(options)
    }

    pub fn configure_workspace(&mut self) -> Result<(), String> {
        if self.workspace.is_none()
            && self.read_only_dirs.is_empty()
            && self.writable_dirs.is_empty()
        {
            return Ok(());
        }
        let cwd = std::env::current_dir()
            .map_err(|e| format!("Cannot determine working directory: {e}"))?;
        let resolve = |dir: &Path, base: &Path, flag: &str| -> Result<PathBuf, String> {
            let path = canonicalize_best_effort(&resolve_path(&dir.to_string_lossy(), base));
            if path.is_dir() {
                Ok(path)
            } else {
                Err(format!(
                    "{flag} path is not an existing directory: {}",
                    dir.display()
                ))
            }
        };
        self.workspace = self
            .workspace
            .as_ref()
            .map(|dir| resolve(dir, &cwd, "--workspace"))
            .transpose()?;
        let root = self.workspace.as_deref().unwrap_or(&cwd);
        agyrs_edits::set_process_writable_dirs(root, &self.writable_dirs)?;
        let dirs = self
            .read_only_dirs
            .iter()
            .map(|d| resolve(d, root, "--read-only-dir"))
            .collect::<Result<Vec<_>, _>>()?;
        if !dirs.is_empty() {
            agyrs_edits::set_process_read_only_dirs(dirs);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_subcommand_arguments_that_resemble_host_switches() {
        let parse = |args: &[&str]| {
            Options::parse(args.iter().map(|s| (*s).to_owned()).collect()).expect("valid")
        };
        let verify = parse(&[
            "--profile",
            "code",
            "verify",
            "program",
            "--help",
            "--tools",
            "all",
        ]);
        assert_eq!(verify.profile, Profile::Code);
        assert_eq!(verify.args, ["program", "--help", "--tools", "all"]);
        let apply = parse(&[
            "apply",
            "--verify",
            "--profile",
            "--tools",
            "apply_edits",
            "--json-file",
            "--help",
        ]);
        assert_eq!(apply.tools.as_deref(), Some("apply_edits"));
        assert_eq!(
            apply.args,
            ["--verify", "--profile", "--json-file", "--help"]
        );

        let sup = parse(&["mcp", "--ipc", "--hot-reload"]);
        assert!(sup.ipc);
        assert!(sup.hot_reload);
        assert!(!sup.hot_reload_worker);

        let worker = parse(&["mcp", "--hot-reload", "--hot-reload-worker"]);
        assert!(worker.hot_reload_worker);
        assert!(!worker.hot_reload);

        let reload = parse(&[
            "reload",
            "--plugin-dir",
            r"C:\plugins\agyrs",
            "--force",
            "--json",
        ]);
        assert_eq!(reload.command.as_deref(), Some("reload"));
        assert_eq!(
            reload.args,
            ["--plugin-dir", r"C:\plugins\agyrs", "--force", "--json"]
        );
    }
}
