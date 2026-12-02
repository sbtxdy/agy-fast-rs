//! Canonical execution runtime enum and metadata helpers.

use crate::shared::tools::ReachableExits;
use serde::{Deserialize, Serialize};
use std::fmt;

/// Supported command execution runtimes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Runtime {
    #[default]
    Bash,
    Pwsh,
    Python,
    Wsl,
}

impl Runtime {
    /// Canonical lowercase runtime identifier.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bash => "bash",
            Self::Pwsh => "pwsh",
            Self::Python => "python",
            Self::Wsl => "wsl",
        }
    }

    /// Parse a runtime name (`bash`, `pwsh`, `python`, `wsl`), ignoring ASCII case and surrounding whitespace.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "bash" => Some(Self::Bash),
            "pwsh" => Some(Self::Pwsh),
            "python" => Some(Self::Python),
            "wsl" => Some(Self::Wsl),
            _ => None,
        }
    }

    /// Returns `true` when this runtime executes inside WSL 2.
    pub const fn is_wsl(self) -> bool {
        matches!(self, Self::Wsl)
    }

    /// Returns `true` when this runtime honors the `login` flag (`-lc`).
    pub const fn supports_login(self) -> bool {
        matches!(self, Self::Bash | Self::Wsl)
    }

    /// Human-readable runtime label used in startup diagnostics.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Bash => "Bash",
            Self::Pwsh => "pwsh",
            Self::Python => "python",
            Self::Wsl => "wsl",
        }
    }

    /// Configuration variable or search setting that locates this runtime.
    pub const fn setting_name(self) -> &'static str {
        match self {
            Self::Bash => "AGYRS_SHELL_BASH",
            Self::Pwsh | Self::Python | Self::Wsl => "PATH",
        }
    }

    /// Diagnostic command suggested in error hints for MCP vs one-shot CLI callers.
    pub const fn doctor_command(self, one_shot: bool) -> &'static str {
        match (self, one_shot) {
            (Self::Wsl, true) => "agyrs-shell doctor --check-wsl --json",
            (Self::Wsl, false) => "wsl_doctor",
            (_, true) => "agyrs-shell doctor --json",
            (_, false) => "doctor",
        }
    }

    /// Diagnostic command routed to the caller's actually reachable MCP tool or CLI subcommand.
    pub const fn doctor_command_for(self, exits: ReachableExits) -> &'static str {
        match self {
            Self::Wsl if exits.wsl_doctor => "wsl_doctor",
            Self::Wsl => "agyrs-shell wsl-doctor --json",
            _ if exits.doctor => "doctor",
            _ => "agyrs-shell doctor --json",
        }
    }
}

impl fmt::Display for Runtime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_formats_and_serializes_runtimes() {
        assert_eq!(Runtime::default(), Runtime::Bash);
        assert_eq!(Runtime::parse("bash"), Some(Runtime::Bash));
        assert_eq!(Runtime::parse(" PWSH "), Some(Runtime::Pwsh));
        assert_eq!(Runtime::parse("Python"), Some(Runtime::Python));
        assert_eq!(Runtime::parse("wsl"), Some(Runtime::Wsl));
        assert_eq!(Runtime::parse("cmd"), None);
        assert_eq!(Runtime::parse("toString"), None);
        assert_eq!(Runtime::parse("__proto__"), None);

        for rt in [Runtime::Bash, Runtime::Pwsh, Runtime::Python, Runtime::Wsl] {
            let json = serde_json::to_string(&rt).unwrap();
            let roundtrip: Runtime = serde_json::from_str(&json).unwrap();
            assert_eq!(roundtrip, rt);
            assert_eq!(format!("{rt}"), rt.as_str());
        }

        assert!(Runtime::Wsl.is_wsl());
        assert!(!Runtime::Bash.is_wsl());
        assert!(Runtime::Bash.supports_login());
        assert!(Runtime::Wsl.supports_login());
        assert!(!Runtime::Pwsh.supports_login());
        assert!(!Runtime::Python.supports_login());

        assert_eq!(Runtime::Bash.doctor_command(false), "doctor");
        assert_eq!(
            Runtime::Bash.doctor_command(true),
            "agyrs-shell doctor --json"
        );
        assert_eq!(Runtime::Wsl.doctor_command(false), "wsl_doctor");
        assert_eq!(
            Runtime::Wsl.doctor_command(true),
            "agyrs-shell doctor --check-wsl --json"
        );
        assert_eq!(
            Runtime::Bash.doctor_command_for(ReachableExits::all_mcp()),
            "doctor"
        );
        assert_eq!(
            Runtime::Bash.doctor_command_for(ReachableExits::cli_only()),
            "agyrs-shell doctor --json"
        );
        assert_eq!(
            Runtime::Wsl.doctor_command_for(ReachableExits::all_mcp()),
            "wsl_doctor"
        );
        assert_eq!(
            Runtime::Wsl.doctor_command_for(ReachableExits::cli_only()),
            "agyrs-shell wsl-doctor --json"
        );
    }
}
