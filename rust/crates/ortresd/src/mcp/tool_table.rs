//! The tools that run here. Node runs every other one.

use super::tool_handler::ToolHandler;
use super::toolkits::{
    attachment, device, environment, html, issues, message, orchestrator, preview,
    preview_controls, project, pull_requests, tasks, team, theme, thread, tool_search, workflow,
    worktree,
};

pub fn handler(tool: &str) -> Option<ToolHandler> {
    [
        attachment::handlers::handler,
        device::handlers::handler,
        environment::handlers::handler,
        html::handlers::handler,
        issues::handlers::handler,
        message::handlers::handler,
        orchestrator::handlers::handler,
        preview::handlers::handler,
        preview_controls::handlers::handler,
        project::handlers::handler,
        pull_requests::handlers::handler,
        tasks::handlers::handler,
        team::handlers::handler,
        theme::handlers::handler,
        thread::handlers::handler,
        tool_search::handlers::handler,
        workflow::handlers::handler,
        worktree::handlers::handler,
    ]
    .into_iter()
    .find_map(|of_toolkit| of_toolkit(tool))
}
