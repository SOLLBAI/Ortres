//! Port of `apps/server/src/mcp/toolkits/toolSearch/handlers.ts`.

use futures::FutureExt as _;
use serde_json::{Value, json};

use crate::mcp::mcp_invocation_context::require_thread_scope;
use crate::mcp::tool_handler::{ToolCall, ToolHandler, ToolOutcome};
use crate::mcp::tool_listing;
use crate::mcp_tools::TOOL_SEARCH;

const MAX_QUERY_LENGTH: usize = 500;

pub fn handler(tool: &str) -> Option<ToolHandler> {
    (tool == TOOL_SEARCH).then_some(|call| search(call).boxed())
}

async fn search(call: ToolCall) -> ToolOutcome {
    let query = call.arguments.get("query").and_then(Value::as_str);
    let Some(query) = query
        .filter(|query| query.encode_utf16().count() <= MAX_QUERY_LENGTH)
        .filter(|_| call.takes_only(&["query"]))
    else {
        return ToolOutcome::DeferredTool;
    };
    let Some(tools) = tool_listing::advertised().await else {
        return ToolOutcome::DeferredTool;
    };
    let session = match require_thread_scope(&call.scope, "This tool") {
        Ok(caller) => &caller.thread.provider_session_id,
        Err(failure) => return failure.into(),
    };
    let found = call.host.search_tools(tools, &call.scope, session, query);
    let found: Vec<Value> = found
        .into_iter()
        .map(|tool| json!({ "name": tool.name, "description": tool.description }))
        .collect();
    ToolOutcome::Success(json!({ "tools": found }))
}
