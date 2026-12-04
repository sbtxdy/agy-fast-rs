//! High-level static code analysis tools (`diff_impact` and `dep_graph`).

mod affected_tests;
pub use affected_tests::run_affected_tests;
mod dep_graph;
mod diff_impact;
mod workspace_io;

#[cfg(test)]
mod tests;

pub type AnalyzeRuntimeConfig = agyrs_core::ToolRuntimeConfig;

pub use dep_graph::{
    DEFAULT_DEP_GRAPH_DEPTH, DepDirection, DepGraphRequest, EXAMPLE_DEP_GRAPH, MAX_DEP_GRAPH_DEPTH,
    MAX_DEP_GRAPH_PATHS, MIN_DEP_GRAPH_DEPTH, parse_dep_graph_from_json, run_dep_graph,
    run_dep_graph_request,
};
pub use diff_impact::{
    DEFAULT_CALLERS_PER_SYMBOL, DiffImpactRequest, EXAMPLE_DIFF_IMPACT, MAX_CALLERS_PER_SYMBOL,
    MAX_DIFF_IMPACT_PATHS, MIN_CALLERS_PER_SYMBOL, parse_diff_impact_from_json, run_diff_impact,
    run_diff_impact_request,
};
