//! The tools that run here. Node runs every other one.

use super::tool_handler::ToolHandler;
use super::toolkits::{issues, message, tasks, theme, tool_search};

pub fn handler(tool: &str) -> Option<ToolHandler> {
    [
        issues::handlers::handler,
        message::handlers::handler,
        tasks::handlers::handler,
        theme::handlers::handler,
        tool_search::handlers::handler,
    ]
    .into_iter()
    .find_map(|of_toolkit| of_toolkit(tool))
}
