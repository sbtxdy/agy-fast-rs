//! Safe façade for the Windows primitives used by the agyrs runtime.
#![deny(unsafe_code)]

#[cfg(windows)]
pub mod win32;
