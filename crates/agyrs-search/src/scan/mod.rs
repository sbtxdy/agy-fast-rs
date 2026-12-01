//! Workspace scanning, pattern matching, glob/git execution, locators, and file stats.

pub mod decode;
pub mod discover;
pub mod engine;
pub mod fused;
pub mod git;
pub mod glob;
pub mod glob_filter;
pub mod indexed;
pub mod locator;
pub mod matcher;
pub mod stats;
pub mod walk;
