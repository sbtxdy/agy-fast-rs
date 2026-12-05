//! High-level static code analysis tools (`diff_impact`, `dep_graph`, and `affected_tests`).

mod affected_tests;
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

/// Query explicit paths without Git, or reuse diff analysis to select the changed paths.
pub async fn run_affected_tests(
    paths: Vec<String>,
    base: Option<String>,
    cwd: &std::path::Path,
    config: agyrs_core::ToolRuntimeConfig,
    analyzer: std::sync::Arc<dyn agyrs_core::AstAnalyzer>,
) -> agyrs_core::ToolOutput {
    if paths.is_empty() || base.is_some() {
        return diff_impact::run_diff_analysis(
            DiffImpactRequest {
                paths,
                base,
                with_tests: true,
                with_callers: false,
                ..DiffImpactRequest::default()
            },
            cwd,
            config,
            analyzer,
            true,
        )
        .await;
    }
    affected_tests::for_paths(paths, MAX_DIFF_IMPACT_PATHS, cwd, config, analyzer).await
}
