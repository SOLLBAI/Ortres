//! Port of `apps/server/src/mcp/toolkits/tasks/handlers.ts`, over `task_service`, `task_row` and
//! `task_detail`. A call whose input Node would trim or refuse, or that this process cannot read
//! or write the tables for, is Node's.

use std::sync::Arc;

use futures::FutureExt as _;
use ortres_protocol::Failure;
use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};

use crate::db::Store;
use crate::mcp::mcp_invocation_context::{McpInvocationScope, OrchestratorMcpFailure};
use crate::mcp::mcp_tool_access::{Access, check_here};
use crate::mcp::thread_access::ThreadAccessReads;
use crate::mcp::tool_handler::{ToolCall, ToolHandler, ToolOutcome};
use crate::methods::{Deferred, hand_back_because};
use crate::owned_tables::{Caller, OwnedTables};
use crate::task_input::{Source, TaskWrite, list_input};
use crate::task_service::GONE;

const LIST_KEYS: &[&str] = &[
    "projectId",
    "assignedAgent",
    "statuses",
    "parentTaskId",
    "teamId",
    "limit",
    "cursor",
    "updatesPerTask",
];
const CREATE_KEYS: &[&str] = &[
    "id",
    "projectId",
    "title",
    "description",
    "priority",
    "phase",
    "parentTaskId",
    "teamId",
    "requiresConfirmation",
    "needsUser",
    "assignedAgent",
    "threadId",
    "dependencies",
    "criteria",
    "expectedOutput",
    "dueAt",
    "scheduledStart",
    "scheduledEnd",
    "timezone",
    "schedulingType",
    "sortIndex",
    "status",
];
const CLAIM_KEYS: &[&str] = &["id", "teamId"];
const SET_STATUS_KEYS: &[&str] = &["id", "status", "blockedReason", "progress"];
const ADD_UPDATE_KEYS: &[&str] = &[
    "id",
    "kind",
    "message",
    "progress",
    "status",
    "needsUser",
    "artifact",
];

pub fn handler(tool: &str) -> Option<ToolHandler> {
    Some(match tool {
        "t3_task_list" => |call| list(call).boxed(),
        "t3_task_get" => |call| get(call).boxed(),
        "t3_task_create" => |call| change(call, "create", CREATE_KEYS).boxed(),
        "t3_task_claim" => |call| change(call, "claim", CLAIM_KEYS).boxed(),
        "t3_task_set_status" => |call| change(call, "setStatus", SET_STATUS_KEYS).boxed(),
        "t3_task_add_update" => |call| change(call, "addUpdate", ADD_UPDATE_KEYS).boxed(),
        _ => return None,
    })
}

/// Runs a read of the tables; `None` from it leaves the call to Node.
async fn read(
    store: Option<Arc<Store>>,
    read: impl FnOnce(&rusqlite::Connection) -> Option<Value> + Send + 'static,
) -> ToolOutcome {
    let Some(store) = store else {
        return ToolOutcome::DeferredTool;
    };
    let answer = tokio::task::spawn_blocking(move || store.read(read)).await;
    answer
        .ok()
        .flatten()
        .map_or(ToolOutcome::DeferredTool, ToolOutcome::Success)
}

async fn list(call: ToolCall) -> ToolOutcome {
    let takes = call.takes_only(LIST_KEYS);
    let input = list_input(&Value::Object(call.arguments)).filter(|_| takes);
    let Some(input) = input else {
        return ToolOutcome::DeferredTool;
    };
    read(call.host.services.store.clone(), move |connection| {
        crate::task_row::read_list(connection, &input).ok()
    })
    .await
}

async fn get(call: ToolCall) -> ToolOutcome {
    let id = call.arguments.get("id").and_then(Value::as_str);
    let Some(id) = id.filter(|id| call.takes_only(&["id"]) && !id.is_empty() && js_trim(id) == *id)
    else {
        return ToolOutcome::DeferredTool;
    };
    detail(call.host.services.store.clone(), id.to_owned()).await
}

async fn detail(store: Option<Arc<Store>>, id: String) -> ToolOutcome {
    let missing = (store.clone(), id.clone());
    let answer = read(store, move |connection| {
        crate::task_detail::answer(connection, &id)
    })
    .await;
    let (ToolOutcome::DeferredTool, (Some(store), id)) = (&answer, missing) else {
        return answer;
    };
    let is_missing = tokio::task::spawn_blocking(move || {
        store.read(|connection| Some(crate::task_detail::is_missing(connection, &id)))
    });
    if is_missing.await.ok().flatten() != Some(true) {
        return ToolOutcome::DeferredTool;
    }
    OrchestratorMcpFailure {
        code: "invalid_request",
        message: GONE.to_owned(),
    }
    .into()
}

async fn change(call: ToolCall, method: &'static str, keys: &'static [&str]) -> ToolOutcome {
    if !call.takes_only(keys) {
        return ToolOutcome::DeferredTool;
    }
    let (Some(threads), Some(tables)) = (call.host.threads(), call.host.services.tables.clone())
    else {
        return ToolOutcome::DeferredTool;
    };
    let threads = threads.runtime.threads.as_ref();
    write(&call.scope, call.arguments, method, threads, &tables).await
}

/// A model is never the user, whatever client it runs in.
fn caller_actor(scope: &McpInvocationScope) -> Value {
    if let Some(thread) = &scope.thread {
        return json!({ "type": "agent", "id": thread.thread_id });
    }
    let label = scope.client.as_ref().map(|client| js_trim(&client.label));
    match label {
        Some(label) if !label.is_empty() => json!({ "type": "agent", "label": label }),
        _ => json!({ "type": "agent" }),
    }
}

async fn write(
    scope: &McpInvocationScope,
    mut arguments: Map<String, Value>,
    method: &str,
    threads: &dyn ThreadAccessReads,
    tables: &OwnedTables,
) -> ToolOutcome {
    arguments.insert("actor".to_owned(), caller_actor(scope));
    let payload = Value::Object(arguments);
    let Some(write) = TaskWrite::read(method, &payload, Source::Client) else {
        return ToolOutcome::DeferredTool;
    };
    let access = Access::Writes {
        linked_callers_allowed: false,
    };
    if let Err(failure) = check_here(&access, scope, threads).await {
        return failure.into();
    }
    match crate::task_service::write(tables, Caller::Client, write).await {
        Ok(task) => ToolOutcome::Success(task),
        // Nothing was written.
        Err(failure) if failure == hand_back_because(Deferred::Db) => ToolOutcome::DeferredTool,
        Err(Failure::Fail(error)) => match error.get("message").and_then(Value::as_str) {
            Some(message) => OrchestratorMcpFailure {
                code: "invalid_request",
                message: message.to_owned(),
            }
            .into(),
            None => ToolOutcome::Defect,
        },
        Err(failure) => {
            tracing::error!(?failure, "a task write failed");
            ToolOutcome::Defect
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(crate) mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::mcp::mcp_invocation_context::{McpCapability, McpThreadCaller};
    use crate::mcp::thread_access::tests::{Threads, live_thread_shell};
    use crate::owned_tables::testing::{TestTables, tables};

    const THREAD: &str = "thread:tasks";

    pub(crate) fn scope() -> McpInvocationScope {
        McpInvocationScope {
            environment_id: "environment:tasks".to_owned(),
            capabilities: [McpCapability::Orchestration].into(),
            issued_at: 0.0,
            request_namespace: "provider:tasks".to_owned(),
            thread: Some(McpThreadCaller {
                thread_id: THREAD.to_owned(),
                provider_session_id: "provider:tasks".to_owned(),
                provider_instance_id: "codex".to_owned(),
                subagent: false,
            }),
            client: None,
            linked_environments: None,
            runtime_mode_ceiling: None,
            workflows: false,
            origin: None,
            forge: None,
        }
    }

    pub(crate) fn success(outcome: ToolOutcome) -> Value {
        match outcome {
            ToolOutcome::Success(value) => value,
            _ => panic!("expected a success"),
        }
    }

    pub(crate) fn failure_code(outcome: ToolOutcome) -> Option<(String, String)> {
        let ToolOutcome::Failure(failure) = outcome else {
            return None;
        };
        let text = |key: &str| failure[key].as_str().map(str::to_owned);
        Some((text("code")?, text("message")?))
    }

    async fn call(tables: &TestTables, method: &str, arguments: Value) -> ToolOutcome {
        let threads = Threads::of([live_thread_shell(THREAD)]);
        let arguments = arguments.as_object().unwrap().clone();
        write(&scope(), arguments, method, &threads, &tables.owned).await
    }

    async fn set_status(tables: &TestTables, id: &str, status: &str) -> ToolOutcome {
        call(tables, "setStatus", json!({ "id": id, "status": status })).await
    }

    fn refusal(message: &str) -> Option<(String, String)> {
        Some(("invalid_request".to_owned(), message.to_owned()))
    }

    #[tokio::test]
    async fn creates_a_task_with_a_padded_title_trimmed() {
        let tables = tables();
        let tools = crate::mcp::tool_listing::advertised().await.unwrap();
        let tool = tools
            .iter()
            .find(|tool| tool.listed.name == "t3_task_create")
            .unwrap();
        let schema = crate::mcp::without_node::input_schema(tool).unwrap();
        let arguments = json!({ "id": "padded", "projectId": "p", "title": " Spaced " });
        let decoded =
            crate::mcp::without_node::as_decoded(&schema, arguments.as_object().unwrap()).unwrap();
        let created = success(call(&tables, "create", Value::Object(decoded)).await);
        assert_eq!(created["task"]["title"], "Spaced");
    }

    #[tokio::test]
    async fn acts_as_the_calling_agent_and_returns_the_services_refusal() {
        let tables = tables();
        let backlog = json!({
            "id": "backlog", "projectId": "p", "title": "Ship it", "requiresConfirmation": true,
        });
        success(call(&tables, "create", backlog).await);
        let part = json!({
            "id": "part", "projectId": "p", "title": "Do the part", "parentTaskId": "backlog",
        });
        success(call(&tables, "create", part).await);
        assert!(handler("t3_task_confirm").is_none());

        // Claiming to be the user changes nothing: the call is the calling thread's.
        let claimed = json!({
            "id": "part", "status": "in_progress", "actor": { "type": "user" },
        });
        let started = success(call(&tables, "setStatus", claimed).await);
        assert_eq!(started["task"]["status"], "in_progress");
        let agent = json!({ "type": "agent", "id": THREAD });
        assert_eq!(started["task"]["updatedBy"], agent);

        let blocked = set_status(&tables, "part", "blocked").await;
        assert_eq!(
            failure_code(blocked),
            refusal("A blocked task needs a reason.")
        );
        success(set_status(&tables, "part", "done").await);
        let waiting = "This task is waiting for the user to confirm it.";
        let done = set_status(&tables, "backlog", "done").await;
        assert_eq!(failure_code(done), refusal(waiting));
        // Creating it already done is the same confirmation by another route.
        let closed = json!({
            "projectId": "p", "title": "Already closed", "requiresConfirmation": true,
            "status": "done",
        });
        assert_eq!(
            failure_code(call(&tables, "create", closed).await),
            refusal(waiting)
        );
        // An agent may still create its own finished part, which needs no confirmation.
        let finished = json!({ "projectId": "p", "title": "Finished part", "status": "done" });
        let finished = success(call(&tables, "create", finished).await);
        assert_eq!(finished["task"]["status"], "done");
        assert_eq!(finished["task"]["updatedBy"], agent);
    }

    #[tokio::test]
    async fn leaves_to_node_what_it_would_trim_or_cannot_write() {
        let tables = tables();
        let untrimmed = json!({ "projectId": "p", "title": " padded " });
        let outcome = call(&tables, "create", untrimmed).await;
        assert!(matches!(outcome, ToolOutcome::DeferredTool));
        let nowhere = OwnedTables::default();
        let threads = Threads::of([live_thread_shell(THREAD)]);
        let arguments = json!({ "id": "a", "teamId": "t" });
        let arguments = arguments.as_object().unwrap().clone();
        let outcome = write(&scope(), arguments, "claim", &threads, &nowhere).await;
        assert!(matches!(outcome, ToolOutcome::DeferredTool));
    }

    #[test]
    fn names_a_client_by_its_trimmed_label_only() {
        let mut outside = scope();
        outside.thread = None;
        assert_eq!(caller_actor(&outside), json!({ "type": "agent" }));
    }
}
