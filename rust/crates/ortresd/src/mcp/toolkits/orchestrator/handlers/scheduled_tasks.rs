//! `list_scheduled_tasks` and `delete_scheduled_task` of
//! `apps/server/src/mcp/toolkits/orchestrator/handlers.ts`.

use futures::FutureExt as _;
use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value};

use super::threads::{checked, decoded};
use crate::mcp::mcp_tool_access::Access;
use crate::mcp::tool_handler::{ToolCall, ToolHandler, ToolOutcome};
use crate::scheduled_tasks::host::SCHEDULED_TASKS;

pub fn handler(tool: &str) -> Option<ToolHandler> {
    match tool {
        "list_scheduled_tasks" => Some(|call| list(call).boxed()),
        "delete_scheduled_task" => Some(|call| delete(call).boxed()),
        _ => None,
    }
}

/// A `TrimmedNonEmptyString` id that may be left out; the outer `None` is Node's to refuse.
fn id(arguments: &Map<String, Value>, key: &str) -> Option<Option<String>> {
    match arguments.get(key) {
        None => Some(None),
        Some(value) => {
            let id = js_trim(value.as_str()?);
            (!id.is_empty()).then(|| Some(id.to_owned()))
        }
    }
}

async fn list(call: ToolCall) -> ToolOutcome {
    let declared = ["projectId", "scheduledTaskId"];
    let decode = |arguments: &Map<String, Value>| {
        Some((
            id(arguments, "projectId")?,
            id(arguments, "scheduledTaskId")?,
        ))
    };
    let (Some(call), Some(tasks)) = (
        decoded(&call, "list_scheduled_tasks", &declared, decode),
        SCHEDULED_TASKS.get(),
    ) else {
        return ToolOutcome::DeferredTool;
    };
    let (project_id, task_id) = &call.input;
    let run = call.service.list_scheduled_tasks(
        &tasks,
        &call.scope,
        project_id.as_deref(),
        task_id.as_deref(),
    );
    checked(&call, Access::Reads, run).await
}

async fn delete(call: ToolCall) -> ToolOutcome {
    let decode =
        |arguments: &Map<String, Value>| id(arguments, "scheduledTaskId").and_then(|task| task);
    let (Some(call), Some(tasks)) = (
        decoded(&call, "delete_scheduled_task", &["scheduledTaskId"], decode),
        SCHEDULED_TASKS.get(),
    ) else {
        return ToolOutcome::DeferredTool;
    };
    let run = call
        .service
        .delete_scheduled_task(&tasks, &call.scope, &call.input);
    let access = Access::Writes {
        linked_callers_allowed: false,
    };
    checked(&call, access, run).await
}
