//! `mcpTool`: the production handler of a T3 tool, with its reads answered by the eval.

use std::collections::HashSet;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_orchestration::orchestrator::OrchestratorError;
use ortres_orchestration::thread_management_service::{
    AwaitBackgroundTasksInput, AwaitedBackgroundTasks, BackgroundWaitReason, ProjectThread,
    ThreadManagementBackgroundWaitError, ThreadManagementError, awaited_background_tasks,
    awaiting_provider_thread,
};
use ortres_protocol::Failure;
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Map, Value, json};

use super::{OpResult, World, field, optional};
use crate::mcp::http_server::{argument_refusal, call_result};
use crate::mcp::mcp_invocation_context::{McpCapability, McpInvocationScope, McpThreadCaller};
use crate::mcp::thread_access::ThreadAccessReads;
use crate::mcp::tool_handler::ToolOutcome;
use crate::mcp::toolkits::device::handlers as device;
use crate::mcp::toolkits::orchestrator::handlers as orchestrator;
use crate::mcp::{tool_listing, without_node};

const BACKGROUND_WAIT: &str = "t3_background_wait";
const EVAL_THREAD: &str = "mcp-tool-use-eval";
const EVAL_ENVIRONMENT: &str = "00000000-0000-4000-8000-0000000000e0";

impl device::DeviceCalls for World {
    fn call(&self, method: &str, payload: Value) -> BoxFuture<'_, Result<Value, Failure>> {
        let method = format!("devices.{method}");
        async move { self.ask(&method, payload).await.map_err(Failure::Fail) }.boxed()
    }

    fn workspace_root(&self, thread_id: &str) -> BoxFuture<'_, Option<String>> {
        let payload = json!({ "threadId": thread_id });
        async move {
            let root = self.ask("devices.workspaceRoot", payload).await.ok()?;
            root.as_str().map(str::to_owned)
        }
        .boxed()
    }
}

impl ThreadAccessReads for World {
    fn get_thread_shell<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, OrchestratorError>> {
        async move {
            let payload = json!({ "threadId": thread_id });
            let shell = self.ask("threadShell", payload).await;
            let shell = shell.map_err(|_| OrchestratorError::Projection {
                thread_id: thread_id.to_owned(),
                cause: None,
            })?;
            Ok(Some(shell).filter(|shell| !shell.is_null()))
        }
        .boxed()
    }

    /// No tool that runs here reads another thread's records.
    fn get_project_thread_records<'a>(
        &'a self,
        input: ProjectThread<'a>,
        _: &'a [ProjectionRecordField],
        _: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, ThreadManagementError>> {
        let missing = ThreadManagementError::ThreadNotFound {
            project_id: input.project_id.to_owned(),
            thread_id: input.thread_id.to_owned(),
        };
        async move { Err(missing) }.boxed()
    }
}

impl orchestrator::AwaitsBackground for World {
    fn await_background_tasks<'a>(
        &'a self,
        input: &'a AwaitBackgroundTasksInput,
    ) -> BoxFuture<'a, Result<AwaitedBackgroundTasks, ThreadManagementBackgroundWaitError>> {
        async move {
            let error = |reason| ThreadManagementBackgroundWaitError {
                thread_id: input.thread_id.clone(),
                reason,
                cause: None,
            };
            let unavailable = || error(BackgroundWaitReason::Unavailable);
            let payload = json!({ "threadId": input.thread_id });
            let mut records = self
                .ask("threadRecords", payload)
                .await
                .map_err(|_| unavailable())?;
            let records = ThreadRecords {
                thread: records["thread"].take(),
                provider_threads: field(&records, "providerThreads").map_err(|_| unavailable())?,
                ..ThreadRecords::default()
            };
            let (_, session) =
                awaiting_provider_thread(&records, &input.thread_id).ok_or_else(unavailable)?;
            let payload = json!({
                "providerSessionId": session,
                "taskIds": input.task_ids,
                "awaited": input.awaited,
            });
            let failed = || error(BackgroundWaitReason::Failed);
            let marked = self
                .ask("awaitBackgroundTasks", payload)
                .await
                .map_err(|_| failed())?;
            awaited_background_tasks(input, field(&marked, "matched").map_err(|_| failed())?)
        }
        .boxed()
    }
}

fn scope(input: &Value, tool: &str) -> Result<McpInvocationScope, String> {
    let background = tool == BACKGROUND_WAIT;
    let capabilities: Option<HashSet<McpCapability>> = optional(input, "capabilities")?;
    let capabilities = capabilities.unwrap_or_else(|| {
        if background {
            HashSet::from([McpCapability::Orchestration, McpCapability::BackgroundWait])
        } else {
            HashSet::from([McpCapability::Device])
        }
    });
    let text = |name: &str, or: &str| {
        Ok::<_, String>(optional(input, name)?.unwrap_or_else(|| or.to_owned()))
    };
    let instance = if background { "claudeAgent" } else { "codex" };
    Ok(McpInvocationScope {
        environment_id: EVAL_ENVIRONMENT.to_owned(),
        capabilities,
        issued_at: 0.0,
        request_namespace: EVAL_THREAD.to_owned(),
        thread: Some(McpThreadCaller {
            thread_id: text("threadId", EVAL_THREAD)?,
            provider_session_id: EVAL_THREAD.to_owned(),
            provider_instance_id: text("providerInstanceId", instance)?,
            subagent: false,
        }),
        client: None,
        linked_environments: None,
        runtime_mode_ceiling: None,
        workflows: false,
        origin: None,
        forge: None,
    })
}

async fn handle(
    world: &World,
    scope: &McpInvocationScope,
    name: &str,
    arguments: &Map<String, Value>,
) -> Option<ToolOutcome> {
    if name == BACKGROUND_WAIT {
        return Some(orchestrator::call_over(world, world, scope, arguments).await);
    }
    device::call_over(name, world, world, scope, arguments).await
}

/// What an MCP client sees of a call: the result's text, and whether it is an error.
fn seen(result: &Value) -> Value {
    let content = result["content"].as_array().map_or(&[][..], Vec::as_slice);
    let text: Vec<&str> = content
        .iter()
        .filter(|part| part["type"] == "text")
        .filter_map(|part| part["text"].as_str())
        .collect();
    let mut seen = json!({ "text": text.join("\n"), "isError": result["isError"] == true });
    if let Some(structured) = result.get("structuredContent") {
        seen["structuredContent"] = structured.clone();
    }
    seen
}

/// As `McpEndpoint::call` and `run` take arguments that a handler leaves: decoded first, then
/// refused.
pub async fn call(input: Value, world: World) -> OpResult {
    let name: String = field(&input, "tool")?;
    let mut arguments: Map<String, Value> = field(&input, "input")?;
    let scope = scope(&input, &name)?;
    let tools = tool_listing::advertised()
        .await
        .ok_or("the tool catalog could not be read")?;
    let tool = tools
        .iter()
        .find(|tool| tool.listed.name == name)
        .ok_or_else(|| format!("unknown tool: {name}"))?;
    let unsupported = || format!("mcpTool does not run {name}");
    let outcome = handle(&world, &scope, &name, &arguments)
        .await
        .ok_or_else(unsupported)?;
    if let Some(result) = call_result(outcome) {
        return Ok(seen(&result));
    }
    let schema = without_node::input_schema(tool);
    if let Some(schema) = &schema
        && let Some(decoded) = without_node::as_decoded(schema, &arguments)
    {
        arguments = decoded;
        let outcome = handle(&world, &scope, &name, &arguments)
            .await
            .ok_or_else(unsupported)?;
        if let Some(result) = call_result(outcome) {
            return Ok(seen(&result));
        }
    }
    let names: Vec<String> = arguments.keys().cloned().collect();
    let refusal = argument_refusal(tool, &names, schema.as_ref(), &arguments, None);
    let outcome = match refusal {
        Some(message) => match without_node::image_refusal(&name, &message) {
            Some(outcome) => outcome,
            None => return Ok(json!({ "text": message, "isError": true })),
        },
        None => without_node::not_here(&scope, &name, &arguments),
    };
    let result = call_result(outcome).ok_or_else(unsupported)?;
    Ok(seen(&result))
}
