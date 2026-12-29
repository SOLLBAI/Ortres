//! The tools that run here. Node runs every other one.

use super::tool_handler::ToolHandler;
use super::toolkits::{attachment, theme, thread, tool_search};

pub fn handler(tool: &str) -> Option<ToolHandler> {
    [
        attachment::handlers::handler,
        theme::handlers::handler,
        thread::handlers::handler,
        tool_search::handlers::handler,
    ]
    .into_iter()
    .find_map(|of_toolkit| of_toolkit(tool))
}
