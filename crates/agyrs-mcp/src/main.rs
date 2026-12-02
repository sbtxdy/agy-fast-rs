//! Cross-platform code engine CLI and MCP entry point.

fn main() {
    agyrs_mcp::run_code_entry(std::env::args().skip(1).collect())
}
