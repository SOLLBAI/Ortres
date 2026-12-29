//! The tools that run here. Node runs every other one.

use super::tool_handler::ToolHandler;
use super::toolkits::{orchestrator, team, theme, tool_search, worktree};

pub fn handler(tool: &str) -> Option<ToolHandler> {
    [
        orchestrator::handlers::handler,
        team::handlers::handler,
        theme::handlers::handler,
        tool_search::handlers::handler,
        worktree::handlers::handler,
    ]
    .into_iter()
    .find_map(|of_toolkit| of_toolkit(tool))
}
