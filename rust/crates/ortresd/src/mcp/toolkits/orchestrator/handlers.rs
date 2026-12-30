//! `apps/server/src/mcp/toolkits/orchestrator/handlers.ts`.

mod background_wait;
mod delegated_tasks;
mod environment_links;
mod request_secret;
mod schedule_task;
mod scheduled_tasks;
mod thread_update;
mod threads;

#[cfg(debug_assertions)]
pub use background_wait::{AwaitsBackground, call_over};

use crate::mcp::tool_handler::ToolHandler;

pub fn handler(tool: &str) -> Option<ToolHandler> {
    [
        threads::handler,
        delegated_tasks::handler,
        background_wait::handler,
        environment_links::handler,
        request_secret::handler,
        schedule_task::handler,
        scheduled_tasks::handler,
        thread_update::handler,
    ]
    .into_iter()
    .find_map(|of_group| of_group(tool))
}
