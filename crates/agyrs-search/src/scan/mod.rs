//! Workspace scanning, pattern matching, glob/git execution, and file stats.

pub mod discover;
pub mod engine;
pub mod fused;
pub mod git;
pub mod glob;
pub mod glob_filter;
pub mod indexed;
pub mod indexed_fused;
pub mod matcher;
pub mod stats;
pub mod walk;
