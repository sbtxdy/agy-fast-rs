pub mod credentials;
pub mod error_code;
pub mod limits;
pub mod present;
pub mod preview;
pub mod schemas;
pub mod settings;
pub mod tools;
pub mod win_path;

pub const PACKAGE_NAME: &str = env!("CARGO_PKG_NAME");
pub const PACKAGE_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const BUILD_GIT_SHA: &str = env!("AGYRS_BUILD_GIT_SHA");
pub const BUILD_GIT_DIRTY: &str = env!("AGYRS_BUILD_GIT_DIRTY");
pub const BUILD_PROFILE: &str = env!("AGYRS_BUILD_PROFILE");
pub const BUILD_TARGET: &str = env!("AGYRS_BUILD_TARGET");
pub const WSL_PROBE_PY: &str = include_str!("../../assets/wsl-probe.py");
pub const WSL_COMMAND_PY: &str = include_str!("../../assets/wsl-command.py");

/// Parsed compile-time git dirty indicator (`None` when built outside a git repository).
pub fn build_git_dirty_bool() -> Option<bool> {
    match BUILD_GIT_DIRTY {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

/// Structured compile-time build provenance JSON exposed by `agyrs-shell --build-info`.
pub fn build_info_json() -> serde_json::Value {
    serde_json::json!({
        "name": PACKAGE_NAME,
        "version": PACKAGE_VERSION,
        "git_sha": BUILD_GIT_SHA,
        "git_dirty": build_git_dirty_bool(),
        "profile": BUILD_PROFILE,
        "target": BUILD_TARGET,
    })
}
