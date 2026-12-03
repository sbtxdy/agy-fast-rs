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

/// Deserialize `null` or missing JSON fields as `T::default()` while keeping strict type checking.
pub(crate) fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    T: Default + serde::Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Ok(<Option<T> as serde::Deserialize>::deserialize(deserializer)?.unwrap_or_default())
}
