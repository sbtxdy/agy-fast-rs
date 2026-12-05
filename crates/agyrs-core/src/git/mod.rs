//! Read-only git argument validation and hardened argument construction.

mod config_guard;

pub use crate::process::{ExecOutput, exec_binary_async, find_windows_git_bash};
pub use config_guard::{
    HARDENED_GIT_BASE_ARGS, HARDENED_GIT_CONFIG_ENTRIES, NON_INTERACTIVE_GIT_ENV, ResolvedGitDirs,
    collect_dangerous_repo_git_config_keys, exec_hardened_git_async, hardened_git_env_for_dir,
    read_bounded_utf8_file, resolve_git_dirs_from_entry,
};

const READONLY_GIT_SUBCOMMANDS: &[&str] = &[
    "status",
    "diff",
    "log",
    "show",
    "branch",
    "rev-parse",
    "ls-files",
    "blame",
    "shortlog",
    "describe",
    "tag",
    "remote",
    "stash",
    "worktree",
    "rev-list",
    "ls-tree",
    "diff-tree",
    "merge-base",
    "show-ref",
    "check-ignore",
    "grep",
    "cat-file",
];

const FORBIDDEN_GIT_GLOBAL_FLAGS: &[&str] = &[
    "--config",
    "--config-env",
    "--output",
    "--ext-diff",
    "--textconv",
];

pub fn tokenize_args(input: &str) -> Result<Vec<String>, String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        let ch = chars[i];
        match quote {
            Some('\'') => {
                if ch == '\'' {
                    quote = None;
                } else {
                    current.push(ch);
                }
            }
            Some('"') => {
                if ch == '\\'
                    && let Some(&next) = chars.get(i + 1)
                    && (next == '"' || next == '\\')
                {
                    current.push(next);
                    i += 2;
                    continue;
                }
                if ch == '"' {
                    quote = None;
                } else {
                    current.push(ch);
                }
            }
            _ => {
                if ch == '\'' || ch == '"' {
                    quote = Some(ch);
                } else if ch.is_whitespace() {
                    if !current.is_empty() {
                        tokens.push(std::mem::take(&mut current));
                    }
                } else {
                    current.push(ch);
                }
            }
        }
        i += 1;
    }

    if quote.is_some() {
        return Err("Unterminated quote in git query".to_string());
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    Ok(tokens)
}

fn validate_global_rest(rest: &[String]) -> Result<(), String> {
    for arg in rest {
        if arg == "--" {
            break;
        }
        if matches!(arg.as_str(), "&&" | "||" | ";" | "|") {
            return Err(format!(
                "Shell operator '{arg}' is not supported in git queries; split chained commands into separate batch_search queries"
            ));
        }
        let flag_name = arg.split('=').next().unwrap_or(arg);
        if FORBIDDEN_GIT_GLOBAL_FLAGS.contains(&flag_name) {
            return Err(format!(
                "Flag '{arg}' is not allowed in read-only git query"
            ));
        }
    }
    Ok(())
}

/// Blocks mutating flags and bare positional args (which create branches/tags) while allowing
/// normal read-only listing/filtering queries (e.g. `branch -a`, `tag -n 5`, `tag -l 'v*'`).
fn validate_branch_or_tag_args(subcmd: &str, rest: &[String]) -> Result<(), String> {
    let mut allows_positionals = false;
    let mut skip_next = false;
    let mut skip_next_if_non_flag = false;
    let mut skip_next_if_digits = false;

    for arg in rest {
        if skip_next {
            skip_next = false;
            continue;
        }
        if skip_next_if_digits {
            skip_next_if_digits = false;
            if arg.chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
        }
        if skip_next_if_non_flag {
            skip_next_if_non_flag = false;
            if !arg.starts_with('-') {
                continue;
            }
        }
        if arg == "--" {
            if !allows_positionals {
                return Err(format!(
                    "Positional {subcmd} arguments are only allowed with --list in read-only mode"
                ));
            }
            break;
        }
        if arg.starts_with("--") {
            let eq_idx = arg.find('=');
            let flag_name = eq_idx.map(|i| &arg[..i]).unwrap_or(arg.as_str());
            let is_mutating = match subcmd {
                "branch" => {
                    flag_name.starts_with("--delete")
                        || matches!(
                            flag_name,
                            "--move"
                                | "--copy"
                                | "--force"
                                | "--edit-description"
                                | "--set-upstream-to"
                                | "--unset-upstream"
                                | "--create-reflog"
                                | "--track"
                                | "--no-track"
                        )
                }
                "tag" => matches!(
                    flag_name,
                    "--delete"
                        | "--annotate"
                        | "--sign"
                        | "--local-user"
                        | "--force"
                        | "--message"
                        | "--file"
                        | "--edit"
                        | "--create-reflog"
                        | "--cleanup"
                ),
                _ => false,
            };
            if is_mutating {
                return Err(format!(
                    "Mutating flag '{arg}' is not allowed in read-only git {subcmd} query"
                ));
            }
            if matches!(
                flag_name,
                "--list"
                    | "--verify"
                    | "--merged"
                    | "--no-merged"
                    | "--contains"
                    | "--no-contains"
                    | "--points-at"
            ) {
                allows_positionals = true;
            }
            if eq_idx.is_none() {
                if matches!(
                    flag_name,
                    "--contains" | "--no-contains" | "--points-at" | "--sort" | "--format"
                ) {
                    skip_next = true;
                } else if matches!(flag_name, "--merged" | "--no-merged") {
                    skip_next_if_non_flag = true;
                }
            }
        } else if let Some(short) = arg.strip_prefix('-')
            && !short.is_empty()
        {
            if subcmd == "tag"
                && let Some(digits) = short.strip_prefix('n')
                && digits.chars().all(|c| c.is_ascii_digit())
            {
                allows_positionals = true;
                if digits.is_empty() {
                    skip_next_if_digits = true;
                }
                continue;
            }
            for ch in short.chars() {
                let is_mutating = match subcmd {
                    "branch" => matches!(ch, 'd' | 'D' | 'm' | 'M' | 'c' | 'C' | 'f' | 'u' | 't'),
                    "tag" => matches!(ch, 'd' | 'a' | 's' | 'u' | 'f' | 'm' | 'F' | 'e'),
                    _ => false,
                };
                if is_mutating {
                    return Err(format!(
                        "Mutating flag '{arg}' is not allowed in read-only git {subcmd} query"
                    ));
                }
                if ch == 'l' || (subcmd == "tag" && ch == 'v') {
                    allows_positionals = true;
                }
            }
        } else if !allows_positionals {
            return Err(format!(
                "Positional {subcmd} argument '{arg}' is only allowed with --list in read-only mode"
            ));
        }
    }
    Ok(())
}

fn validate_remote_args(rest: &[String]) -> Result<(), String> {
    for arg in rest {
        if arg.starts_with('-') {
            continue;
        }
        return match arg.as_str() {
            "show" | "get-url" => Ok(()),
            other => Err(format!(
                "Mutating git remote subcommand '{other}' is not allowed"
            )),
        };
    }
    Ok(())
}

fn validate_stash_args(rest: &[String]) -> Result<(), String> {
    match rest.first().map(String::as_str) {
        Some("list" | "show") => Ok(()),
        other => Err(format!(
            "Git stash only allows read-only subcommands (list, show); got '{}'",
            other.unwrap_or("(none)")
        )),
    }
}

fn validate_worktree_args(rest: &[String]) -> Result<(), String> {
    if rest.first().map(String::as_str) != Some("list") {
        return Err(format!(
            "Git worktree only allows read-only 'list' subcommand; got '{}'",
            rest.first().map(String::as_str).unwrap_or("(none)")
        ));
    }
    Ok(())
}

pub fn validate_readonly_git_args(pattern: &str) -> Result<Vec<String>, String> {
    let raw_tokens = tokenize_args(pattern.trim())?;
    let mut tokens: &[String] = if raw_tokens.first().map(String::as_str) == Some("git") {
        &raw_tokens[1..]
    } else {
        &raw_tokens
    };
    while tokens
        .first()
        .is_some_and(|t| matches!(t.as_str(), "--no-pager" | "-P"))
    {
        tokens = &tokens[1..];
    }
    let Some(subcmd) = tokens.first() else {
        return Err(
            "Empty git query. Example: 'status --short' or 'log -n 5 --oneline'".to_string(),
        );
    };
    if subcmd.starts_with('-') {
        return Err(format!(
            "Git query must start with a read-only subcommand (got '{subcmd}')"
        ));
    }
    if !READONLY_GIT_SUBCOMMANDS.contains(&subcmd.as_str()) {
        return Err(format!(
            "Git subcommand '{subcmd}' is not allowed in batch_search (read-only only: {})",
            READONLY_GIT_SUBCOMMANDS.join(", ")
        ));
    }

    let rest = &tokens[1..];
    validate_global_rest(rest)?;
    match subcmd.as_str() {
        "branch" | "tag" => validate_branch_or_tag_args(subcmd, rest)?,
        "remote" => validate_remote_args(rest)?,
        "stash" => validate_stash_args(rest)?,
        "worktree" => validate_worktree_args(rest)?,
        _ => {}
    }

    Ok(tokens.to_vec())
}

fn harden_shortlog_args(rest: &[String]) -> Vec<String> {
    let mut has_rev = false;
    let mut expect_val = false;
    let mut dash_dash_idx = None;
    for (i, a) in rest.iter().enumerate() {
        if expect_val {
            expect_val = false;
            continue;
        }
        if a == "--" {
            dash_dash_idx = Some(i);
            break;
        }
        if a.starts_with('-') {
            let flag_name = a.split('=').next().unwrap_or(a);
            if matches!(
                flag_name,
                "--all" | "--branches" | "--tags" | "--remotes" | "--glob" | "--stdin"
            ) {
                has_rev = true;
            } else if !a.contains('=')
                && matches!(
                    flag_name,
                    "--group"
                        | "--format"
                        | "--since"
                        | "--after"
                        | "--until"
                        | "--before"
                        | "--author"
                        | "--committer"
                        | "--grep"
                        | "--max-count"
                        | "--skip"
                )
            {
                expect_val = true;
            }
            continue;
        }
        has_rev = true;
    }

    let mut out = Vec::with_capacity(rest.len() + 1);
    if has_rev {
        out.extend(rest.iter().cloned());
    } else if let Some(idx) = dash_dash_idx {
        out.extend(rest[..idx].iter().cloned());
        out.push("HEAD".to_string());
        out.extend(rest[idx..].iter().cloned());
    } else {
        out.extend(rest.iter().cloned());
        out.push("HEAD".to_string());
    }
    out
}

pub fn harden_git_exec_args(validated_args: &[String]) -> Vec<String> {
    let subcmd = validated_args.first().map(String::as_str).unwrap_or("");
    let rest = if validated_args.len() > 1 {
        &validated_args[1..]
    } else {
        &[]
    };
    let mut sub_args: Vec<String> = match subcmd {
        "remote" => {
            let mut v = rest.to_vec();
            if let Some(idx) = v.iter().position(|a| !a.starts_with('-'))
                && v[idx] == "show"
                && !v.iter().any(|a| a == "-n")
            {
                v.insert(idx + 1, "-n".to_string());
            }
            v
        }
        "shortlog" => harden_shortlog_args(rest),
        "diff" | "show" | "log" | "diff-tree" => {
            let mut v = rest.to_vec();
            if !v.iter().any(|a| a == "--no-textconv") {
                v.insert(0, "--no-textconv".to_string());
            }
            if !v.iter().any(|a| a == "--no-ext-diff") {
                v.insert(0, "--no-ext-diff".to_string());
            }
            v
        }
        "stash" => {
            let mut v = rest.to_vec();
            if v.first().map(String::as_str) == Some("show") {
                if !v.iter().any(|a| a == "--no-textconv") {
                    v.insert(1, "--no-textconv".to_string());
                }
                if !v.iter().any(|a| a == "--no-ext-diff") {
                    v.insert(1, "--no-ext-diff".to_string());
                }
            }
            v
        }
        _ => rest.to_vec(),
    };

    let mut out: Vec<String> = HARDENED_GIT_BASE_ARGS
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    if !subcmd.is_empty() {
        out.push(subcmd.to_string());
    }
    out.append(&mut sub_args);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_mutating_git_payloads_and_allows_readonly() {
        let mutating = [
            "commit -m evil",
            "push origin main",
            "branch new-branch",
            "branch -D main",
            "branch --delete-merged=main",
            "branch -m old new",
            "tag v1.0",
            "tag -d v1.0",
            "tag -a v1.0 -m release",
            "stash pop",
            "stash drop",
            "worktree add ../x",
            "remote add evil https://x",
            "diff --output=/tmp/x",
            "log --config=core.pager=evil",
            "status && rm -rf /",
            "-c core.pager=evil status",
        ];
        for payload in mutating {
            assert!(
                validate_readonly_git_args(payload).is_err(),
                "expected mutating git payload to be rejected: {payload}"
            );
        }
        for allowed in [
            "status --short",
            "status -v",
            "status --verbose",
            "diff",
            "diff HEAD -- Cargo.toml",
            "log -n 5 --oneline",
            "branch --list 'feat/*'",
            "branch -a",
            "tag -n 5",
            "tag -l 'v*'",
            "grep foo",
            "grep -n -- '--output' src/",
            "grep -- '||' src/",
            "rev-parse --git-dir",
        ] {
            assert!(
                validate_readonly_git_args(allowed).is_ok(),
                "expected read-only git query to be allowed: {allowed}"
            );
        }
        assert!(
            validate_readonly_git_args("diff --ext-diff").is_err(),
            "expected --ext-diff to be rejected"
        );
        assert!(
            validate_readonly_git_args("diff --textconv").is_err(),
            "expected --textconv to be rejected"
        );
    }

    #[test]
    fn harden_git_exec_args_avoids_empty_diff_external_and_adds_no_ext_diff() {
        assert!(
            !HARDENED_GIT_BASE_ARGS.contains(&"diff.external="),
            "empty diff.external= breaks git diff when there are changes"
        );

        let diff_args = harden_git_exec_args(&["diff".to_string(), "HEAD".to_string()]);
        let diff_idx = diff_args.iter().position(|a| a == "diff").expect("diff");
        assert_eq!(
            diff_args.get(diff_idx + 1).map(String::as_str),
            Some("--no-ext-diff")
        );
        assert_eq!(
            diff_args.get(diff_idx + 2).map(String::as_str),
            Some("--no-textconv")
        );
        assert_eq!(
            diff_args.get(diff_idx + 3).map(String::as_str),
            Some("HEAD")
        );

        let show_args = harden_git_exec_args(&["show".to_string(), "HEAD".to_string()]);
        let show_idx = show_args.iter().position(|a| a == "show").expect("show");
        assert_eq!(
            show_args.get(show_idx + 1).map(String::as_str),
            Some("--no-ext-diff")
        );
        assert_eq!(
            show_args.get(show_idx + 2).map(String::as_str),
            Some("--no-textconv")
        );

        let stash_args =
            harden_git_exec_args(&["stash".to_string(), "show".to_string(), "-p".to_string()]);
        let stash_idx = stash_args.iter().position(|a| a == "stash").expect("stash");
        assert_eq!(
            stash_args.get(stash_idx + 1).map(String::as_str),
            Some("show")
        );
        assert_eq!(
            stash_args.get(stash_idx + 2).map(String::as_str),
            Some("--no-ext-diff")
        );
        assert_eq!(
            stash_args.get(stash_idx + 3).map(String::as_str),
            Some("--no-textconv")
        );

        // Cover log, diff-tree, remote show -n, shortlog HEAD placement, and flag idempotence.
        for sub in ["log", "diff-tree"] {
            let args = harden_git_exec_args(&[sub.to_string(), "HEAD".to_string()]);
            let idx = args.iter().position(|a| a == sub).expect(sub);
            assert_eq!(args.get(idx + 1).map(String::as_str), Some("--no-ext-diff"));
            assert_eq!(args.get(idx + 2).map(String::as_str), Some("--no-textconv"));
        }
        let dedup = harden_git_exec_args(&[
            "diff".to_string(),
            "--no-ext-diff".to_string(),
            "--no-textconv".to_string(),
            "HEAD".to_string(),
        ]);
        assert_eq!(dedup.iter().filter(|a| *a == "--no-ext-diff").count(), 1);
        assert_eq!(dedup.iter().filter(|a| *a == "--no-textconv").count(), 1);

        let remote_show = harden_git_exec_args(&[
            "remote".to_string(),
            "show".to_string(),
            "origin".to_string(),
        ]);
        let rs_idx = remote_show
            .iter()
            .position(|a| a == "show")
            .expect("remote show");
        assert_eq!(remote_show.get(rs_idx + 1).map(String::as_str), Some("-n"));

        let shortlog = harden_git_exec_args(&[
            "shortlog".to_string(),
            "-sn".to_string(),
            "--".to_string(),
            "src/".to_string(),
        ]);
        let dd_idx = shortlog.iter().position(|a| a == "--").expect("--");
        assert_eq!(shortlog.get(dd_idx - 1).map(String::as_str), Some("HEAD"));
    }

    #[test]
    fn strips_leading_readonly_no_pager_flags_before_subcommand() {
        assert_eq!(
            validate_readonly_git_args("git --no-pager log -n 5").expect("git --no-pager log"),
            vec!["log", "-n", "5"]
        );
        assert_eq!(
            validate_readonly_git_args("--no-pager status --short").expect("--no-pager status"),
            vec!["status", "--short"]
        );
        assert_eq!(
            validate_readonly_git_args("git -P diff HEAD").expect("git -P diff"),
            vec!["diff", "HEAD"]
        );
        assert_eq!(
            validate_readonly_git_args("-P --no-pager log -n 3 --oneline")
                .expect("repeated leading no-pager flags"),
            vec!["log", "-n", "3", "--oneline"]
        );
        assert_eq!(
            validate_readonly_git_args("git --no-pager -P status").expect("git --no-pager -P"),
            vec!["status"]
        );

        for rejected in [
            "git --no-pager",
            "-P",
            "--no-pager -P",
            "git --no-pager -c core.pager=evil status",
            "git --no-pager commit -m evil",
            "--no-pager -C /tmp status",
            "git -p log -n 3",
            "git --no-pager=1 status",
        ] {
            assert!(
                validate_readonly_git_args(rejected).is_err(),
                "expected query to be rejected: {rejected}"
            );
        }
    }
}
