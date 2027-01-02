//! `t3_background_wait` of `apps/server/src/mcp/toolkits/orchestrator/handlers.ts`.

use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_orchestration::thread_management_service::{
    AwaitBackgroundTasksInput, AwaitedBackgroundTasks, BackgroundWaitReason, ThreadManagement,
    ThreadManagementBackgroundWaitError,
};
use serde_json::{Map, Value, json};

#[cfg(debug_assertions)]
use super::threads::{arguments_of, checked_for};
use super::threads::{checked, decoded};
use crate::mcp::mcp_invocation_context::{
    McpInvocationScope, OrchestratorMcpFailure, require_thread_scope,
};
use crate::mcp::mcp_tool_access::Access;
use crate::mcp::thread_access::{ThreadAccessReads, read_caller};
use crate::mcp::tool_handler::{ToolCall, ToolHandler, ToolOutcome};

pub fn handler(tool: &str) -> Option<ToolHandler> {
    (tool == "t3_background_wait").then_some(|call| background_wait(call).boxed())
}

/// `ThreadManagementService.awaitBackgroundTasks`.
pub trait AwaitsBackground: Send + Sync {
    fn await_background_tasks<'a>(
        &'a self,
        input: &'a AwaitBackgroundTasksInput,
    ) -> BoxFuture<'a, Result<AwaitedBackgroundTasks, ThreadManagementBackgroundWaitError>>;
}

impl AwaitsBackground for ThreadManagement {
    fn await_background_tasks<'a>(
        &'a self,
        input: &'a AwaitBackgroundTasksInput,
    ) -> BoxFuture<'a, Result<AwaitedBackgroundTasks, ThreadManagementBackgroundWaitError>> {
        ThreadManagement::await_background_tasks(self, input).boxed()
    }
}

struct Wait {
    task_ids: Vec<String>,
    awaited: bool,
}

fn decode(arguments: &Map<String, Value>) -> Option<Wait> {
    let ids = arguments.get("taskIds")?.as_array()?;
    if !(1..=20).contains(&ids.len()) {
        return None;
    }
    let trimmed = |id: &Value| {
        let id = ortres_shared::js_text::js_trim(id.as_str()?);
        (!id.is_empty()).then(|| id.to_owned())
    };
    Some(Wait {
        task_ids: ids.iter().map(trimmed).collect::<Option<_>>()?,
        awaited: match arguments.get("waiting") {
            None => true,
            Some(waiting) => waiting.as_bool()?,
        },
    })
}

async fn mark<R: ThreadAccessReads + ?Sized>(
    threads: &R,
    waits: &dyn AwaitsBackground,
    scope: &McpInvocationScope,
    wait: Wait,
) -> Result<Value, OrchestratorMcpFailure> {
    read_caller(scope, threads).await?;
    let caller = require_thread_scope(scope, "t3_background_wait")?;
    let input = AwaitBackgroundTasksInput {
        thread_id: caller.thread.thread_id.clone(),
        task_ids: wait.task_ids,
        awaited: wait.awaited,
    };
    let marked = waits.await_background_tasks(&input).await;
    let marked = marked.map_err(|cause| OrchestratorMcpFailure {
        code: match cause.reason {
            BackgroundWaitReason::Unsupported | BackgroundWaitReason::Unmatched => {
                "invalid_request"
            }
            BackgroundWaitReason::Unavailable | BackgroundWaitReason::Failed => {
                "orchestration_error"
            }
        },
        message: cause.to_string(),
    })?;
    Ok(json!({ "matched": marked.matched, "unmatched": marked.unmatched }))
}

async fn background_wait(call: ToolCall) -> ToolOutcome {
    let declared = ["taskIds", "waiting"];
    let Some(mut call) = decoded(&call, "t3_background_wait", &declared, decode) else {
        return ToolOutcome::DeferredTool;
    };
    let threads = Arc::clone(&call.service.threads);
    let wait = std::mem::replace(
        &mut call.input,
        Wait {
            task_ids: Vec::new(),
            awaited: false,
        },
    );
    let run = async {
        mark(threads.as_ref(), threads.as_ref(), &call.scope, wait)
            .await
            .map_err(Into::into)
    };
    checked(&call, Access::ReadsAsCaller, run).await
}

/// [`background_wait`] over other thread reads and waits, for `ortresd model-text`.
#[cfg(debug_assertions)]
pub async fn call_over<R: ThreadAccessReads + ?Sized>(
    threads: &R,
    waits: &dyn AwaitsBackground,
    scope: &McpInvocationScope,
    arguments: &Map<String, Value>,
) -> ToolOutcome {
    let declared = ["taskIds", "waiting"];
    let tool = "t3_background_wait";
    let Some(wait) = arguments_of(arguments, scope, tool, &declared).and_then(|own| decode(&own))
    else {
        return ToolOutcome::DeferredTool;
    };
    let run = async { mark(threads, waits, scope, wait).await.map_err(Into::into) };
    checked_for(scope, threads, Access::ReadsAsCaller, run).await
}

#[cfg(test)]
#[path = "background_wait_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
