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
pub const WSL_PROBE_PY: &str = include_str!("../../assets/wsl-probe.py");
pub const WSL_COMMAND_PY: &str = include_str!("../../assets/wsl-command.py");
