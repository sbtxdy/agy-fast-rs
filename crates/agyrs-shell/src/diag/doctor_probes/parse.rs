//! Bash probe command construction and structured stdout parsing for host diagnostics.

use crate::diag::doctor::{DOCTOR_TOOLS, HomeEncodingCheck, WhichLookup};
use crate::env::bash_single_quote;
use regex::Regex;
use std::collections::BTreeMap;
use std::sync::LazyLock;

static BASH_VERSION_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(\d+\.\d+.*)$").expect("valid bash version regex"));

static SYSTEM32_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)[\\/]system32[\\/]").expect("valid system32 regex"));

pub(super) fn is_system32_path(path: &str) -> bool {
    SYSTEM32_RE.is_match(path)
}

pub(super) fn strip_exe_suffix(name: &str) -> &str {
    if name.len() >= 4 && name[name.len() - 4..].eq_ignore_ascii_case(".exe") {
        &name[..name.len() - 4]
    } else {
        name
    }
}

fn normalize_home_compare(path: &str) -> String {
    path.replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase()
}

pub(super) fn build_which_probe(name: &str) -> String {
    let quoted = bash_single_quote(name);
    format!(
        "name={quoted}; kind=$(builtin type -t -- \"$name\"); builtin printf \"which.kind=%s\\n\" \"$kind\"; \
         if [[ $kind == file ]]; then path=$(builtin type -P -- \"$name\"); builtin printf \"which.path=%s\\n\" \"$(cygpath -am -- \"$path\" || builtin printf %s \"$path\")\"; fi; \
         while IFS= read -r path; do builtin printf \"which.path=%s\\n\" \"$(cygpath -am -- \"$path\" || builtin printf %s \"$path\")\"; \
         done < <(builtin type -aP -- \"$name\" 2>/dev/null); \
         case \"$name\" in *.[cC][mM][dD]|*.[bB][aA][tT]) \
         IFS=: builtin read -r -a dirs <<< \"$PATH\"; for dir in \"${{dirs[@]}}\"; do path=\"${{dir:-.}}/$name\"; \
         [[ -f \"$path\" ]] && builtin printf \"which.path=%s\\n\" \"$(cygpath -am -- \"$path\")\"; done;; esac"
    )
}

pub(super) fn build_bash_probe_command(which_cmd: Option<&str>, include_git: bool) -> String {
    let tools = DOCTOR_TOOLS.join(" ");
    let which_part = which_cmd.map(|cmd| format!("; {cmd}")).unwrap_or_default();
    let git_part = if include_git {
        "; builtin printf \"git.checks=begin\\n\"; git --version; \
         if gcfg=$(git config --get-regexp \"^core\\.(longpaths|autocrlf)$\" 2>/dev/null); then \
         while IFS=\" \" read -r key value; do [[ -n $key ]] && builtin printf \"git.%s=%s\\n\" \"$key\" \"$value\"; done <<< \"$gcfg\"; fi"
    } else {
        ""
    };
    format!(
        "builtin printf \"BASH_VERSION=%s\\n\" \"$BASH_VERSION\"; \
         home_ok=0; [[ -d $HOME ]] && home_ok=1; \
         builtin printf \"MSYSTEM=%s\\nHOME=%s\\nHOME_OK=%s\\nPWD=%s\\nlookup.PATH=%s\\n\" \"$MSYSTEM\" \"$HOME\" \"$home_ok\" \"$PWD\" \"$PATH\"; \
         keys=(); paths=(); \
         if [[ -n $HOME ]]; then keys+=(HOME_WIN); paths+=(\"$HOME\"); else builtin printf \"HOME_WIN=\\n\"; fi; \
         for tool in {tools}; do \
         path=$(builtin type -P \"$tool\") || continue; keys+=(\"tool.$tool\"); paths+=(\"$path\"); done; \
         converted=(); if [[ ${{#paths[@]}} -gt 0 ]] && out=$(cygpath -am -- \"${{paths[@]}}\" 2>/dev/null); then mapfile -t converted <<< \"$out\"; fi; \
         for i in \"${{!keys[@]}}\"; do \
         if [[ ${{#converted[@]}} -eq ${{#paths[@]}} && -n ${{converted[$i]}} ]]; then val=\"${{converted[$i]}}\"; else val=\"${{paths[$i]}}\"; fi; \
         builtin printf \"%s=%s\\n\" \"${{keys[$i]}}\" \"$val\"; done{which_part}{git_part}; builtin :"
    )
}

pub(super) struct ParsedBashProbe {
    pub(super) bash_version: Option<String>,
    pub(super) bash_search_path: Option<String>,
    pub(super) shell_cwd: Option<String>,
    pub(super) home_encoding: HomeEncodingCheck,
    pub(super) remaining_stdout: String,
}

pub(super) struct BashProbeParseInput<'a> {
    pub(super) stdout: &'a str,
    pub(super) exit_code: i32,
    pub(super) timed_out: bool,
    pub(super) userprofile: Option<&'a str>,
    pub(super) host_home_env_set: bool,
}

pub(super) struct BashProbeParseTargets<'a> {
    pub(super) lookup: &'a mut Option<WhichLookup>,
    pub(super) native_tools: &'a mut BTreeMap<String, String>,
    pub(super) git_config: &'a mut BTreeMap<String, Option<String>>,
    pub(super) warnings: &'a mut Vec<String>,
}

pub(super) fn parse_bash_probe_output(
    input: &BashProbeParseInput<'_>,
    targets: &mut BashProbeParseTargets<'_>,
) -> ParsedBashProbe {
    let git_started = input
        .stdout
        .lines()
        .any(|line| line.trim_end_matches('\r') == "git.checks=begin");
    if input.timed_out && git_started {
        targets.warnings.push(
            "Git version or configuration lookup timed out after Bash was verified.".to_string(),
        );
    }

    let mut bash_version: Option<String> = None;
    let mut bash_search_path: Option<String> = None;
    let mut shell_cwd: Option<String> = None;
    let mut shell_home: Option<String> = None;
    let mut home_win: Option<String> = None;
    let mut home_ok: Option<bool> = None;
    let mut kept_lines: Vec<String> = Vec::new();

    for raw_line in input.stdout.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line == "git.checks=begin" {
            continue;
        }
        if let Some(val) = line.strip_prefix("lookup.PATH=") {
            bash_search_path = Some(val.to_string());
            continue;
        }
        if let Some(val) = line.strip_prefix("HOME_WIN=") {
            home_win = (!val.is_empty()).then(|| val.to_string());
            continue;
        }
        if let Some(val) = line.strip_prefix("HOME_OK=") {
            home_ok = Some(val == "1");
            continue;
        }
        if let Some(val) = line.strip_prefix("git.core.longpaths=") {
            targets
                .git_config
                .insert("core.longpaths".to_string(), Some(val.to_string()));
            continue;
        }
        if let Some(val) = line.strip_prefix("git.core.autocrlf=") {
            targets
                .git_config
                .insert("core.autocrlf".to_string(), Some(val.to_string()));
            continue;
        }
        if let Some(which) = targets.lookup {
            if let Some(val) = line.strip_prefix("which.kind=") {
                which.kind = (!val.is_empty()).then(|| val.to_string());
                continue;
            }
            if let Some(val) = line.strip_prefix("which.path=") {
                if !val.is_empty() && !which.paths.iter().any(|p| p == val) {
                    which.paths.push(val.to_string());
                }
                continue;
            }
        }
        if let Some(rest) = line.strip_prefix("tool.")
            && let Some((name, path)) = rest.split_once('=')
            && !path.is_empty()
            && DOCTOR_TOOLS.contains(&name)
        {
            targets
                .native_tools
                .insert(name.to_string(), path.to_string());
            if matches!(name, "find" | "sort") && is_system32_path(path) {
                targets.warnings.push(format!(
                    "{name} resolves to System32. Use /usr/bin/{name} explicitly or put /usr/bin before System32 in the command PATH."
                ));
            }
            continue;
        }

        if let Some(val) = line.strip_prefix("BASH_VERSION=")
            && (input.exit_code == 0 || (input.timed_out && git_started))
            && BASH_VERSION_RE.is_match(val)
        {
            bash_version = Some(val.to_string());
        } else if let Some(val) = line.strip_prefix("HOME=") {
            shell_home = Some(val.to_string());
        } else if let Some(val) = line.strip_prefix("PWD=") {
            shell_cwd = Some(val.to_string());
        }
        kept_lines.push(line.to_string());
    }

    let matches_userprofile = match (home_win.as_deref(), input.userprofile) {
        (Some(win), Some(prof)) if !win.is_empty() && !prof.is_empty() => {
            Some(normalize_home_compare(win) == normalize_home_compare(prof))
        }
        _ => None,
    };

    let home_encoding = HomeEncodingCheck {
        shell_home,
        windows_path: home_win,
        directory_exists: home_ok,
        matches_userprofile,
    };

    if home_encoding.directory_exists == Some(false) {
        let shown = home_encoding
            .windows_path
            .as_deref()
            .or(home_encoding.shell_home.as_deref())
            .unwrap_or("");
        targets.warnings.push(format!(
            "Bash $HOME ({shown}) does not exist as a directory. Check HOME / USERPROFILE encoding."
        ));
    } else if home_encoding.matches_userprofile == Some(false) && !input.host_home_env_set {
        let shown = home_encoding.windows_path.as_deref().unwrap_or("");
        let prof = input.userprofile.unwrap_or("");
        targets.warnings.push(format!(
            "Bash $HOME ({shown}) does not match USERPROFILE ({prof})."
        ));
    }

    ParsedBashProbe {
        bash_version,
        bash_search_path,
        shell_cwd,
        home_encoding,
        remaining_stdout: kept_lines.join("\n"),
    }
}
