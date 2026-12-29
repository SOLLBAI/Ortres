//! The tools that run here. Node runs every other one.

use super::tool_handler::ToolHandler;
use super::toolkits::{
    attachment, html, issues, message, orchestrator, project, pull_requests, tasks, team, theme,
    thread, tool_search, worktree,
};

pub fn handler(tool: &str) -> Option<ToolHandler> {
    [
        attachment::handlers::handler,
        html::handlers::handler,
        issues::handlers::handler,
        message::handlers::handler,
        orchestrator::handlers::handler,
        project::handlers::handler,
        pull_requests::handlers::handler,
        tasks::handlers::handler,
        team::handlers::handler,
        theme::handlers::handler,
        thread::handlers::handler,
        tool_search::handlers::handler,
        worktree::handlers::handler,
    ]
    .into_iter()
    .find_map(|of_toolkit| of_toolkit(tool))
}
