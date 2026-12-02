//! Strict inline MCP tool JSON schemas (re-exported from Tier 0 `shared::schemas`) and
//! `#[serde(deny_unknown_fields)]` argument parsers + cross-field validators for all 11 tools.

mod parse;

pub use crate::shared::schemas::{
    tool_definition_by_name, tool_definitions, tool_definitions_for,
    tool_definitions_result_json_for,
};
pub use parse::{
    ParsedJobKill, parse_doctor_args, parse_exec_args, parse_exec_batch_args,
    parse_file_locks_args, parse_job_kill_args, parse_job_list_args, parse_job_start_args,
    parse_job_wait_args, parse_log_read_args, parse_port_listeners_args, parse_wsl_doctor_args,
};

#[cfg(test)]
#[path = "schemas_tests.rs"]
mod tests;
