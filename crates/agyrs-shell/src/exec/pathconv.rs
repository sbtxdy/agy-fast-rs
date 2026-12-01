//! Non-mutating MSYS2 path-conversion switch advice for direct `cmd` / `cmd.exe` invocations.

use regex::Regex;
use std::sync::LazyLock;

static DIRECT_CMD_SWITCH_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)^[ \t]*("(?:[^"\\]|\\.)*"|'[^']*'|[^\s"']+)[ \t]+(?:/{1,2}[duaqs][ \t]+)*(/{1,2})([ck])(?:$|[ \t\r\n"'$])"#,
    )
    .expect("valid cmd switch regex")
});

/// Check whether a direct `cmd` / `cmd.exe` invocation (including path-qualified aliases)
/// uses a leading `/c`, `/k`, `//c` or `//k` switch that conflicts with the session's
/// `path_conversion` setting.
///
/// This function is strictly advisory and never modifies the command text.
pub fn check_windows_switch_warning(command: &str, path_conversion: bool) -> Option<String> {
    let caps = DIRECT_CMD_SWITCH_RE.captures(command)?;
    let raw_cmd = &caps[1];
    let unquoted = raw_cmd
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| {
            raw_cmd
                .strip_prefix('\'')
                .and_then(|s| s.strip_suffix('\''))
        })
        .unwrap_or(raw_cmd);
    let base = unquoted.rsplit(['\\', '/']).next().unwrap_or(unquoted);
    if !base.eq_ignore_ascii_case("cmd") && !base.eq_ignore_ascii_case("cmd.exe") {
        return None;
    }

    let double_slash = caps[2].len() == 2;
    if double_slash == path_conversion {
        return None;
    }

    let switch_name = format!(
        "{}{}",
        if path_conversion { "//" } else { "/" },
        caps[3].to_ascii_lowercase()
    );
    let session_desc = if path_conversion {
        "enabled"
    } else {
        "disabled by default"
    };
    Some(format!(
        "MSYS path conversion is {session_desc} for this session. Use cmd {switch_name} for this switch."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warns_when_direct_cmd_switch_conflicts_with_session_pathconv() {
        let off_hint = check_windows_switch_warning("cmd //c echo ok", false).unwrap();
        assert!(off_hint.contains("disabled by default for this session. Use cmd /c"));

        let newline_hint = check_windows_switch_warning("cmd //c\necho ok", false).unwrap();
        assert!(newline_hint.contains("Use cmd /c"));

        let on_hint = check_windows_switch_warning("cmd.exe /k", true).unwrap();
        assert!(on_hint.contains("enabled for this session. Use cmd //k"));
        assert!(!on_hint.contains("by default"));

        // Path-qualified cmd aliases
        let abs_win =
            check_windows_switch_warning(r"C:\Windows\System32\cmd.exe //c echo ok", false)
                .unwrap();
        assert!(abs_win.contains("Use cmd /c"));

        let abs_msys =
            check_windows_switch_warning("\"/c/Windows/System32/cmd.exe\" /c dir", true).unwrap();
        assert!(abs_msys.contains("Use cmd //c"));

        // Leading benign switch before /c
        let with_d = check_windows_switch_warning("cmd /d //c echo ok", false).unwrap();
        assert!(with_d.contains("Use cmd /c"));
    }

    #[test]
    fn skips_matching_switches_and_compound_commands() {
        for script in [
            "cmd /c echo ok",
            "cmd /c echo //k",
            "echo cmd //c",
            "ls //server/share",
            "env -u MSYS_NO_PATHCONV cmd //c echo ok",
        ] {
            assert_eq!(
                check_windows_switch_warning(script, false),
                None,
                "unexpected warning for {script:?}"
            );
        }
        assert_eq!(
            check_windows_switch_warning("cmd.exe //c echo ok", true),
            None
        );
    }
}
