//! `apps/server/src/mcp/toolkits/orchestrator/handlers.ts`.

mod delegated_tasks;
mod threads;

use crate::mcp::tool_handler::ToolHandler;

pub fn handler(tool: &str) -> Option<ToolHandler> {
    threads::handler(tool).or_else(|| delegated_tasks::handler(tool))
}
