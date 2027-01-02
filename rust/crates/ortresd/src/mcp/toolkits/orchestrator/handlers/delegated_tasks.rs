//! `delegate_task`, `task_status` and `task_cancel` of
//! `apps/server/src/mcp/toolkits/orchestrator/handlers.ts`. Arguments that do not decode go to
//! Node, which words the refusal.

use std::sync::Arc;

use futures::FutureExt as _;
use ortres_shared::js_text::js_trim;
use serde_json::Value;

use crate::mcp::orchestrator_mcp_service::{
    DelegateTaskInput, OrchestratorMcpError, OrchestratorMcpService, TaskCancelInput,
};
use crate::mcp::tool_handler::{ToolCall, ToolHandler, ToolOutcome};
use crate::orchestrator_runtime::run::RunningThreads;

pub fn handler(tool: &str) -> Option<ToolHandler> {
    match tool {
        "delegate_task" => Some(|call| delegate_task(call).boxed()),
        "task_status" => Some(|call| task_status(call).boxed()),
        "task_cancel" => Some(|call| task_cancel(call).boxed()),
        _ => None,
    }
}

fn outcome(tool: &str, answer: Result<Value, OrchestratorMcpError>) -> ToolOutcome {
    match answer {
        Ok(result) => ToolOutcome::Success(result),
        Err(OrchestratorMcpError::Failure(failure)) => failure.into(),
        Err(OrchestratorMcpError::DeferredTool) => ToolOutcome::DeferredTool,
        Err(OrchestratorMcpError::Defect(error)) => {
            tracing::error!(tool, %error, "an MCP tool call failed");
            ToolOutcome::Defect
        }
    }
}

/// The service, once the caller may act. `None` when no threads run here.
fn service(call: &ToolCall) -> Option<(OrchestratorMcpService, Arc<RunningThreads>)> {
    let running = call.host.threads()?;
    let service = OrchestratorMcpService::of(&running, Arc::clone(&call.host.node));
    Some((service, running))
}

async fn delegate_task(call: ToolCall) -> ToolOutcome {
    let declared = [
        "task",
        "target",
        "title",
        "role",
        "isolation",
        "mode",
        "timeoutMs",
        "clientRequestId",
        "runtimeMode",
        "interactionMode",
    ];
    let input = DelegateTaskInput::decode(&call.arguments).filter(|_| call.takes_only(&declared));
    let (Some(input), Some((service, running))) = (input, service(&call)) else {
        return ToolOutcome::DeferredTool;
    };
    let answer = async {
        service.acts_as_caller(&call.scope).await?;
        service.delegate_task(running, &call.scope, input).await
    };
    outcome("delegate_task", answer.await)
}

async fn task_status(call: ToolCall) -> ToolOutcome {
    let task_id = call.arguments.get("taskId").and_then(Value::as_str);
    let task_id = task_id.map(js_trim).filter(|id| !id.is_empty());
    let task_id = task_id.filter(|_| call.takes_only(&["taskId"]));
    let (Some(task_id), Some((service, _))) = (task_id, service(&call)) else {
        return ToolOutcome::DeferredTool;
    };
    let answer = async {
        service.acts_as_caller(&call.scope).await?;
        service.task_status(&call.scope, task_id).await
    };
    outcome("task_status", answer.await)
}

async fn task_cancel(call: ToolCall) -> ToolOutcome {
    let declared = ["taskId", "reason", "clientRequestId"];
    let input = TaskCancelInput::decode(&call.arguments).filter(|_| call.takes_only(&declared));
    let (Some(input), Some((service, _))) = (input, service(&call)) else {
        return ToolOutcome::DeferredTool;
    };
    let answer = async {
        service.acts_as_caller(&call.scope).await?;
        service.cancel_task(&call.scope, input).await
    };
    outcome("task_cancel", answer.await)
}
