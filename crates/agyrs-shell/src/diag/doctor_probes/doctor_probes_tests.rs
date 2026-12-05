use super::*;

#[test]
fn parses_bash_probe_output_and_emits_system32_and_home_warnings() {
    let stdout = "\
BASH_VERSION=5.2.37(1)-release\r\n\
MSYSTEM=MINGW64\r\n\
HOME=/c/Users/alice\r\n\
HOME_OK=1\r\n\
PWD=/d/project\r\n\
lookup.PATH=/usr/bin:/c/Windows/System32\r\n\
HOME_WIN=C:/Users/alice\r\n\
tool.git=C:/Program Files/Git/cmd/git.exe\r\n\
tool.find=C:/Windows/System32/find.exe\r\n\
tool.pwsh.exe=C:/Program Files/PowerShell/7/pwsh.exe\r\n\
which.kind=file\r\n\
which.path=C:/Program Files/Git/cmd/git.exe\r\n\
which.path=C:/Program Files/Git/cmd/git.exe\r\n\
git.checks=begin\r\n\
git version 2.47.0.windows.1\r\n\
git.core.longpaths=true\r\n\
git.core.autocrlf=false\r\n";

    let mut lookup = Some(WhichLookup {
        name: "git".to_string(),
        shell: WhichShell::Bash,
        kind: None,
        selected_path: None,
        paths: Vec::new(),
    });
    let mut native_tools = BTreeMap::new();
    let mut git_config = BTreeMap::from([
        ("core.autocrlf".to_string(), None),
        ("core.longpaths".to_string(), None),
    ]);
    let mut warnings = Vec::new();

    let parsed = parse_bash_probe_output(
        &BashProbeParseInput {
            stdout,
            exit_code: 0,
            timed_out: false,
            userprofile: Some(r"C:\Users\bob"),
            host_home_env_set: false,
        },
        &mut BashProbeParseTargets {
            lookup: &mut lookup,
            native_tools: &mut native_tools,
            git_config: &mut git_config,
            warnings: &mut warnings,
        },
    );

    assert_eq!(parsed.bash_version.as_deref(), Some("5.2.37(1)-release"));
    assert_eq!(parsed.shell_cwd.as_deref(), Some("/d/project"));
    assert_eq!(
        parsed.bash_search_path.as_deref(),
        Some("/usr/bin:/c/Windows/System32")
    );
    assert_eq!(parsed.home_encoding.directory_exists, Some(true));
    assert_eq!(parsed.home_encoding.matches_userprofile, Some(false));
    assert_eq!(
        git_config.get("core.longpaths"),
        Some(&Some("true".to_string()))
    );
    assert_eq!(
        git_config.get("core.autocrlf"),
        Some(&Some("false".to_string()))
    );
    assert_eq!(
        native_tools.get("git").map(String::as_str),
        Some("C:/Program Files/Git/cmd/git.exe")
    );
    let which = lookup.unwrap();
    assert_eq!(which.kind.as_deref(), Some("file"));
    assert_eq!(which.paths, vec!["C:/Program Files/Git/cmd/git.exe"]);
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("find resolves to System32"))
    );
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("does not match USERPROFILE"))
    );
}

#[tokio::test]
async fn available_tool_names_strips_exe_and_filters_system32_find_sort() {
    let mut native_tools = BTreeMap::new();
    native_tools.insert(
        "git".to_string(),
        "C:/Program Files/Git/cmd/git.exe".to_string(),
    );
    native_tools.insert(
        "pwsh.exe".to_string(),
        "C:/Program Files/PowerShell/7/pwsh.exe".to_string(),
    );
    native_tools.insert(
        "powershell.exe".to_string(),
        "C:/Windows/System32/WindowsPowerShell/v1.0/powershell.exe".to_string(),
    );
    native_tools.insert(
        "find".to_string(),
        "C:/Windows/System32/find.exe".to_string(),
    );
    native_tools.insert(
        "sort".to_string(),
        "C:/Program Files/Git/usr/bin/sort.exe".to_string(),
    );
    native_tools.insert("rg".to_string(), "C:/tools/rg.exe".to_string());

    let mut warnings = Vec::new();
    let available = available_tool_names(&native_tools, &mut warnings, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(available, vec!["git", "pwsh", "powershell", "sort", "rg"]);
}

#[test]
fn same_git_install_matches_all_git_for_windows_and_msys2_subdirs() {
    let cmd_git = Path::new(r"C:\Program Files\Git\cmd\git.exe");
    for sibling in [
        "C:/Program Files/Git/ucrt64/bin/git.exe",
        "C:/Program Files/Git/mingw64/bin/git.exe",
        "C:/Program Files/Git/clang64/bin/git.exe",
        "C:/Program Files/Git/clangarm64/bin/git.exe",
        "C:/Program Files/Git/mingw32/bin/git.exe",
        "C:/Program Files/Git/bin/git.exe",
        r"c:\program files\git\UCRT64\bin\git.exe",
    ] {
        assert!(
            same_git_install(cmd_git, sibling),
            "expected same install for {sibling}"
        );
    }

    assert!(same_git_install(
        Path::new(r"C:\Program Files\Git\ucrt64\bin\git.exe"),
        "C:/Program Files/Git/mingw64/bin/git.exe",
    ));
    assert!(!same_git_install(cmd_git, "D:/OtherGit/ucrt64/bin/git.exe"));
    assert!(!same_git_install(
        Path::new(r"C:\msys64\ucrt64\bin\git.exe"),
        "C:/Program Files/Git/cmd/git.exe",
    ));
}
