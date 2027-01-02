//! Port of `apps/server/src/mcp/toolkits/orchestrator/handlers.ts`: the thread tools, over the
//! threads that run here. The other tools of the toolkit stay with Node.

use crate::mcp::thread_access::ThreadAccessReads;
use std::error::Error;
use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_orchestration::sql_client::SqlClient;
use rusqlite::OptionalExtension as _;
use serde_json::Value;

use crate::mcp::mcp_invocation_context::{McpInvocationScope, OrchestratorMcpFailure};
use crate::mcp::mcp_tool_access::{Access, check_here, take_environment_id};
use crate::mcp::orchestrator_mcp_service::{
    CapabilitiesInput, CreateThreadsInput, OrchestratorMcpError, OrchestratorMcpService, Result,
    ThreadInterruptInput, ThreadListInput, ThreadReadInput, ThreadSendInput, ThreadWaitInput,
};
use crate::mcp::teammate_send::{TeamWorkspaceState, teammate_send_refusal};
use crate::mcp::tool_handler::{ToolCall, ToolHandler, ToolOutcome};

pub fn handler(tool: &str) -> Option<ToolHandler> {
    Some(match tool {
        "orchestrator_capabilities" => |call| capabilities(call).boxed(),
        "t3_thread_list" => |call| list(call).boxed(),
        "t3_thread_read" => |call| read(call).boxed(),
        "t3_thread_wait" => |call| wait(call).boxed(),
        "t3_thread_send" => |call| send(call).boxed(),
        "t3_thread_interrupt" => |call| interrupt(call).boxed(),
        "create_threads" => |call| create(call).boxed(),
        _ => return None,
    })
}

/// A call whose arguments this server reads.
pub(super) struct Decoded<T> {
    pub(super) input: T,
    pub(super) scope: Arc<McpInvocationScope>,
    pub(super) service: OrchestratorMcpService,
    team: Teams,
}

/// The arguments without the environment id. `None` leaves the call to Node: another environment, or
/// an argument the tool does not declare.
pub(super) fn arguments_of(
    arguments: &serde_json::Map<String, Value>,
    scope: &McpInvocationScope,
    tool: &str,
    declared: &[&str],
) -> Option<serde_json::Map<String, Value>> {
    let mut arguments = Value::Object(arguments.clone());
    let environment = take_environment_id(tool, &mut arguments);
    if environment.is_some_and(|environment| environment != scope.environment_id) {
        return None;
    }
    let Value::Object(arguments) = arguments else {
        return None;
    };
    arguments
        .keys()
        .all(|name| declared.contains(&name.as_str()))
        .then_some(arguments)
}

/// `None` leaves the call to Node: as [`arguments_of`], an argument the tool's schema refuses, or no
/// threads here.
pub(super) fn decoded<T>(
    call: &ToolCall,
    tool: &str,
    declared: &[&str],
    decode: impl FnOnce(&serde_json::Map<String, Value>) -> Option<T>,
) -> Option<Decoded<T>> {
    let arguments = arguments_of(&call.arguments, &call.scope, tool, declared)?;
    let input = decode(&arguments)?;
    let running = call.host.threads()?;
    Some(Decoded {
        input,
        scope: Arc::clone(&call.scope),
        service: OrchestratorMcpService::of(&running, Arc::clone(&call.host.node)),
        team: Teams(running.runtime.stores.sql.clone()),
    })
}

pub(super) fn outcome(result: Result<Value>) -> ToolOutcome {
    match result {
        Ok(value) => ToolOutcome::Success(value),
        Err(OrchestratorMcpError::Failure(failure)) => failure.into(),
        Err(OrchestratorMcpError::Defect(defect)) => {
            tracing::error!(%defect, "orchestrator-mcp.tool-failed");
            ToolOutcome::Defect
        }
        Err(OrchestratorMcpError::DeferredTool) => ToolOutcome::DeferredTool,
    }
}

/// Checks the tool's access rule, then runs it under the caller's dispatch limit.
pub(super) async fn checked_for<R: ThreadAccessReads + ?Sized>(
    scope: &McpInvocationScope,
    threads: &R,
    access: Access<'_>,
    handler: impl Future<Output = Result<Value>>,
) -> ToolOutcome {
    let checked = match check_here(&access, scope, threads).await {
        Ok(checked) => checked,
        Err(refused) => return refused.into(),
    };
    let result = checked.limited(handler).await;
    match (result, checked.escalation_denied()) {
        (Err(_), Some(denied)) => denied.into(),
        (result, _) => outcome(result),
    }
}

/// [`checked_for`] over the threads that run here.
pub(super) async fn checked<T>(
    call: &Decoded<T>,
    access: Access<'_>,
    handler: impl Future<Output = Result<Value>>,
) -> ToolOutcome {
    checked_for(&call.scope, call.service.threads.as_ref(), access, handler).await
}

async fn capabilities(call: ToolCall) -> ToolOutcome {
    let Some(call) = decoded(
        &call,
        "orchestrator_capabilities",
        &["search"],
        CapabilitiesInput::decode,
    ) else {
        return ToolOutcome::DeferredTool;
    };
    let run = call.service.capabilities(&call.scope, call.input.clone());
    checked(&call, Access::Reads, run).await
}

async fn list(call: ToolCall) -> ToolOutcome {
    let declared = [
        "projectId",
        "allProjects",
        "statuses",
        "titleContains",
        "settled",
        "snoozed",
        "includeSubagents",
        "cursor",
        "limit",
    ];
    let Some(call) = decoded(&call, "t3_thread_list", &declared, ThreadListInput::decode) else {
        return ToolOutcome::DeferredTool;
    };
    let run = call.service.list_threads(&call.scope, call.input.clone());
    checked(&call, Access::Reads, run).await
}

async fn read(call: ToolCall) -> ToolOutcome {
    let declared = [
        "threadId",
        "itemId",
        "textOffset",
        "view",
        "afterPosition",
        "beforePosition",
        "limit",
        "runLimit",
        "maxCharsPerItem",
    ];
    let Some(call) = decoded(&call, "t3_thread_read", &declared, ThreadReadInput::decode) else {
        return ToolOutcome::DeferredTool;
    };
    let run = call
        .service
        .read_thread(&call.scope, call.input.clone(), &call.service);
    checked(&call, Access::Reads, run).await
}

async fn wait(call: ToolCall) -> ToolOutcome {
    let declared = [
        "threadId",
        "runId",
        "timeoutMs",
        "untilDelegatedWorkSettled",
        "untilOutput",
    ];
    let Some(call) = decoded(&call, "t3_thread_wait", &declared, ThreadWaitInput::decode) else {
        return ToolOutcome::DeferredTool;
    };
    let run = call
        .service
        .wait_for_thread(&call.scope, call.input.clone());
    checked(&call, Access::Reads, run).await
}

/// The team documents, read from the table Node and this server share.
struct Teams(SqlClient);

impl TeamWorkspaceState for Teams {
    fn get<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, std::result::Result<Option<String>, Box<dyn Error + Send + Sync>>> {
        Box::pin(async move {
            let read = |connection: &rusqlite::Connection| {
                connection
                    .query_row(
                        "SELECT state_json FROM agent_team_workspaces WHERE project_id = ?1",
                        [project_id],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()
            };
            Ok(self.0.read(read).await?)
        })
    }
}

async fn send(call: ToolCall) -> ToolOutcome {
    let declared = [
        "threadId",
        "message",
        "mode",
        "freshContext",
        "outputSchema",
        "clientRequestId",
    ];
    let Some(call) = decoded(&call, "t3_thread_send", &declared, ThreadSendInput::decode) else {
        return ToolOutcome::DeferredTool;
    };
    let thread_id = call.input.thread_id.clone();
    let named = [Some(thread_id.as_str())];
    let run = async {
        let refusal = teammate_send_refusal(
            &call.scope,
            call.service.threads.as_ref(),
            Some(&call.team),
            &thread_id,
        );
        let refusal = refusal
            .await
            .map_err(|_| OrchestratorMcpError::DeferredTool)?;
        if let Some(message) = refusal {
            return Err(OrchestratorMcpError::Failure(OrchestratorMcpFailure {
                code: "invalid_request",
                message,
            }));
        }
        call.service
            .send_to_thread(&call.scope, call.input.clone())
            .await
    };
    checked(&call, Access::WritesThreads { threads: &named }, run).await
}

async fn interrupt(call: ToolCall) -> ToolOutcome {
    let declared = ["threadId", "runId", "reason", "stop", "clientRequestId"];
    let Some(call) = decoded(
        &call,
        "t3_thread_interrupt",
        &declared,
        ThreadInterruptInput::decode,
    ) else {
        return ToolOutcome::DeferredTool;
    };
    let named = [Some(call.input.thread_id.as_str())];
    let run = call
        .service
        .interrupt_thread(&call.scope, call.input.clone());
    checked(&call, Access::WritesThreads { threads: &named }, run).await
}

async fn create(call: ToolCall) -> ToolOutcome {
    let declared = ["threads", "clientRequestId"];
    let Some(call) = decoded(
        &call,
        "create_threads",
        &declared,
        CreateThreadsInput::decode,
    ) else {
        return ToolOutcome::DeferredTool;
    };
    let run = call.service.create_threads(&call.scope, call.input.clone());
    checked(&call, Access::ActsAsCaller, run).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_holds_the_thread_tools_and_leaves_the_task_tools_to_node() {
        for tool in [
            "orchestrator_capabilities",
            "t3_thread_list",
            "t3_thread_read",
            "t3_thread_wait",
            "t3_thread_send",
            "t3_thread_interrupt",
            "create_threads",
        ] {
            assert!(crate::mcp::tool_table::handler(tool).is_some(), "{tool}");
        }
        for tool in ["delegate_task", "task_status", "schedule_task"] {
            assert!(handler(tool).is_none(), "{tool}");
        }
    }
}
