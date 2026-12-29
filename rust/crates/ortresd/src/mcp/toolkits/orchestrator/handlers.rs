//! `apps/server/src/mcp/toolkits/orchestrator/handlers.ts`.

mod delegated_tasks;

use crate::mcp::tool_handler::ToolHandler;

pub fn handler(tool: &str) -> Option<ToolHandler> {
    delegated_tasks::handler(tool)
}
