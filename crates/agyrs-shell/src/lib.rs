#![forbid(unsafe_code)]

#[cfg(windows)]
pub mod audit;
#[cfg(windows)]
pub mod cli;
#[cfg(windows)]
pub mod diag;
#[cfg(windows)]
pub mod env;
#[cfg(windows)]
pub mod exec;
#[cfg(windows)]
pub mod jobs;
#[cfg(windows)]
pub mod mcp;
#[cfg(windows)]
pub mod output;
#[cfg(windows)]
pub mod session;
#[cfg(windows)]
pub mod shared;
#[cfg(windows)]
pub use agyrs_win32::win32;
