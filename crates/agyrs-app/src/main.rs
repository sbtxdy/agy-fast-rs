//! Windows single-binary MCP, CLI and Antigravity hook entry point.
#[cfg(windows)]
mod edit_backend;
#[cfg(windows)]
mod options;
#[cfg(windows)]
mod registry;
#[cfg(windows)]
mod session;
#[cfg(windows)]
mod supervisor;
#[cfg(windows)]
mod windows;

#[cfg(windows)]
fn main() {
    windows::run(std::env::args().skip(1).collect())
}

#[cfg(not(windows))]
fn main() {
    eprintln!(
        "The unified agyrs host requires Windows. Use the agyrs-code engine on this platform."
    );
    std::process::exit(2);
}
