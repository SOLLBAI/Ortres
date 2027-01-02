//! `t3_thread_update` of `apps/server/src/mcp/toolkits/orchestrator/handlers.ts`.

use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_orchestration::dispatch_mode_limit::DispatchModeLimitValue;
use ortres_orchestration::orchestrator::{
    OrchestratorError, OrchestratorV2DispatchResult, dispatch_mode_limit, with_dispatch_mode_limit,
};
use ortres_orchestration::thread_management_service::{ThreadManagement, ThreadManagementFailure};
use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value};

use super::threads::{checked, decoded};
use crate::mcp::mcp_invocation_context::McpInvocationScope;
use crate::mcp::mcp_tool_access::Access;
use crate::mcp::orchestrator_mcp_service::{OrchestratorMcpError, Result};
use crate::mcp::thread_access::thread_not_found;
use crate::mcp::thread_metadata_mcp_service::{
    ThreadMetadataMcpAction, ThreadMetadataMcpError, ThreadMetadataMcpUpdateInput,
    ThreadMetadataThreads, update,
};
use crate::mcp::tool_handler::{ToolCall, ToolHandler, ToolOutcome};

pub fn handler(tool: &str) -> Option<ToolHandler> {
    (tool == "t3_thread_update").then_some(|call| thread_update(call).boxed())
}

/// `ThreadMetadataMcpUpdateInput`.
fn decode(arguments: &Map<String, Value>) -> Option<ThreadMetadataMcpUpdateInput> {
    let text = |key: &str, max: usize| match arguments.get(key) {
        None => Some(None),
        Some(value) => {
            let text = js_trim(value.as_str()?);
            let fits = !text.is_empty() && text.encode_utf16().count() <= max;
            fits.then(|| Some(text.to_owned()))
        }
    };
    let title = text("title", 512)?;
    let action = match (arguments.get("action")?.as_str()?, title) {
        ("rename", Some(title)) => ThreadMetadataMcpAction::Rename { title },
        ("regenerate_title", None) => ThreadMetadataMcpAction::RegenerateTitle,
        _ => return None,
    };
    Some(ThreadMetadataMcpUpdateInput {
        thread_id: text("threadId", usize::MAX)?,
        action,
        client_request_id: text("clientRequestId", 256)?,
    })
}

/// The service writes on a task of its own, which does not inherit the caller's dispatch limit.
struct Limited {
    threads: Arc<ThreadManagement>,
    limit: Option<DispatchModeLimitValue>,
}

impl ThreadMetadataThreads for Limited {
    fn get_thread_shell<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, std::result::Result<Option<Value>, OrchestratorError>> {
        self.threads.get_thread_shell(thread_id).boxed()
    }

    fn dispatch<'a>(
        &'a self,
        command: &'a Value,
    ) -> BoxFuture<'a, std::result::Result<OrchestratorV2DispatchResult, ThreadManagementFailure>>
    {
        let dispatch = self.threads.dispatch(command);
        match self.limit.clone() {
            None => dispatch.boxed(),
            Some(limit) => with_dispatch_mode_limit(limit, dispatch).boxed(),
        }
    }
}

async fn renamed(
    threads: Arc<ThreadManagement>,
    scope: Arc<McpInvocationScope>,
    input: ThreadMetadataMcpUpdateInput,
) -> Result<Value> {
    let limited = Arc::new(Limited {
        threads: Arc::clone(&threads),
        limit: dispatch_mode_limit(),
    });
    let caller = Arc::clone(&scope);
    let missing = move |thread_id: String, message: String| {
        let (threads, caller) = (Arc::clone(&threads), Arc::clone(&caller));
        async move { thread_not_found(threads.as_ref(), &caller, &thread_id, &message).await }
            .boxed()
    };
    match update(limited, &scope, input, &missing).await {
        Ok(updated) => serde_json::to_value(updated)
            .map_err(|error| OrchestratorMcpError::Defect(error.to_string())),
        Err(ThreadMetadataMcpError::Failure(failure)) => Err(failure.into()),
        Err(ThreadMetadataMcpError::Defect) => Err(OrchestratorMcpError::Defect(
            "the thread metadata update died".to_owned(),
        )),
    }
}

async fn thread_update(call: ToolCall) -> ToolOutcome {
    let declared = ["threadId", "action", "title", "clientRequestId"];
    let Some(call) = decoded(&call, "t3_thread_update", &declared, decode) else {
        return ToolOutcome::DeferredTool;
    };
    let named = [call.input.thread_id.as_deref()];
    let run = renamed(
        Arc::clone(&call.service.threads),
        Arc::clone(&call.scope),
        call.input.clone(),
    );
    checked(&call, Access::WritesThreads { threads: &named }, run).await
}

#[cfg(test)]
#[path = "thread_update_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
