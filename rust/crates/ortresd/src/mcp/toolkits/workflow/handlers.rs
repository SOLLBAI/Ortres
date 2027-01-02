//! `t3_workflow` of `apps/server/src/mcp/toolkits/workflow/handlers.ts`, over the workflows this
//! process runs, and `t3_workflow_stop` of the `orchestrator` toolkit, which stops the workflow a
//! provider runs inside a thread.

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_orchestration::thread_management_service::{
    StopWorkflowError, StopWorkflowInput, StopWorkflowReason, ThreadManagement,
};
use ortres_shared::js_text::js_trim;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::mcp::mcp_invocation_context::{McpInvocationScope, OrchestratorMcpFailure};
use crate::mcp::mcp_tool_access::{Access, check_here, take_environment_id};
use crate::mcp::thread_access::{ThreadAccessReads, read_caller};
use crate::mcp::tool_handler::{ToolCall, ToolHandler, ToolOutcome};
use crate::workflows::host::WORKFLOWS;
use crate::workflows::host::wire::outcome_text;
use crate::workflows::workflows::{
    ListFilter, SignalAddress, SignalOptions, StartOptions, StoredValue, WorkflowError,
    WorkflowsService, WrittenText,
};

const OWNER_WORK: Access<'static> = Access::WritesOwnerWork {
    what: "start or change workflow runs, or read hook paths",
};
const RUN_STATUSES: [&str; 7] = [
    "running",
    "waiting",
    "paused",
    "completed",
    "stopped",
    "skipped",
    "cancelled",
];
/// `WorkflowRun`, in its order: the text of an answer keeps it.
const RUN_FIELDS: [&str; 16] = [
    "runId",
    "workflow",
    "version",
    "title",
    "status",
    "detail",
    "result",
    "pauses",
    "retired",
    "resumesAt",
    "parentRunId",
    "parentStep",
    "tags",
    "startedAt",
    "updatedAt",
    "endedAt",
];
const QUESTION_FIELDS: [&str; 6] = ["runId", "name", "request", "kind", "askedAt", "thread"];

pub fn handler(tool: &str) -> Option<ToolHandler> {
    Some(match tool {
        "t3_workflow" => |call| workflow(call).boxed(),
        "t3_workflow_stop" => |call| stop(call).boxed(),
        _ => return None,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    List,
    Read,
    Questions,
    Store,
    Hooks,
    Start,
    Signal,
    Resume,
    Cancel,
    StoreSet,
    StoreDelete,
}

impl Action {
    fn access(self) -> Access<'static> {
        match self {
            Self::List | Self::Read | Self::Questions | Self::Store => Access::Reads,
            _ => OWNER_WORK,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Input {
    action: Action,
    workflow: Option<String>,
    /// Any JSON, so a given `null` is a value. `decode` sets it.
    #[serde(skip)]
    input: Option<Value>,
    idempotency_key: Option<String>,
    run_id: Option<String>,
    status: Option<String>,
    tag: Option<String>,
    kind: Option<String>,
    wait: Option<String>,
    key: Option<String>,
    channel: Option<String>,
    /// As `input`.
    #[serde(skip)]
    value: Option<Value>,
    signal_id: Option<String>,
    reason: Option<String>,
}

fn is_trimmed(text: &str) -> bool {
    !text.is_empty() && js_trim(text) == text
}

/// `None` where Node would refuse the arguments, or trim one.
fn decode(mut arguments: Map<String, Value>) -> Option<Input> {
    let json_input = arguments.remove("input");
    let json_value = arguments.remove("value");
    if arguments.values().any(Value::is_null) {
        return None;
    }
    let mut input: Input = serde_json::from_value(Value::Object(arguments)).ok()?;
    input.input = json_input;
    input.value = json_value;
    let trimmed = [
        &input.workflow,
        &input.idempotency_key,
        &input.run_id,
        &input.signal_id,
    ];
    let exact = [
        &input.tag,
        &input.kind,
        &input.wait,
        &input.key,
        &input.channel,
    ];
    let is_status = |status: &str| RUN_STATUSES.contains(&status);
    let is_valid = trimmed.into_iter().flatten().all(|text| is_trimmed(text))
        && exact
            .into_iter()
            .flatten()
            .all(|text| !js_trim(text).is_empty())
        && input.status.as_deref().is_none_or(is_status);
    is_valid.then_some(input)
}

enum Refusal {
    Refused(String),
    Broke(String),
}

impl From<WorkflowError> for Refusal {
    fn from(error: WorkflowError) -> Self {
        match error {
            WorkflowError::Broke(message) => Self::Broke(message),
            error => Self::Refused(error.message()),
        }
    }
}

impl From<Refusal> for ToolOutcome {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::Refused(message) => OrchestratorMcpFailure {
                code: "invalid_request",
                message,
            }
            .into(),
            Refusal::Broke(defect) => {
                tracing::error!(%defect, "workflow tool failed");
                Self::Defect
            }
        }
    }
}

fn refused(message: &str) -> Refusal {
    Refusal::Refused(message.to_owned())
}

fn required<T>(value: Option<T>, name: &str) -> Result<T, Refusal> {
    value.ok_or_else(|| Refusal::Refused(format!("This action needs `{name}`.")))
}

/// Only what the tool declares, in the order it declares it.
fn declared(value: &Value, fields: &[&str]) -> Value {
    let known = fields.iter().filter_map(|field| {
        let found = value.get(field)?;
        Some(((*field).to_owned(), found.clone()))
    });
    Value::Object(known.collect())
}

async fn run_of(workflows: &dyn WorkflowsService, run_id: &str) -> Result<Value, Refusal> {
    let found = workflows.get(run_id).await?;
    Ok(json!({ "run": declared(&found["run"], &RUN_FIELDS), "steps": found["steps"] }))
}

async fn entries(workflows: &dyn WorkflowsService, prefix: &str) -> Result<Value, Refusal> {
    let stored = workflows.stored(prefix).await?.into_iter();
    let stored: Vec<Value> = stored
        .map(|StoredValue { key, value }| json!({ "key": key, "value": value }))
        .collect();
    Ok(json!({ "entries": stored }))
}

fn address(input: &Input) -> Result<SignalAddress, Refusal> {
    let by_run = input.run_id.is_some() || input.wait.is_some();
    let by_channel = input.workflow.is_some() || input.channel.is_some();
    if by_run && by_channel {
        return Err(refused(
            "Address a signal with `runId` and `wait`, or with `workflow` and `channel`, not both.",
        ));
    }
    if let (Some(run_id), Some(wait)) = (&input.run_id, &input.wait) {
        return Ok(SignalAddress::Run {
            run_id: run_id.clone(),
            wait: wait.clone(),
        });
    }
    if let (Some(workflow), Some(channel)) = (&input.workflow, &input.channel) {
        return Ok(SignalAddress::Workflow {
            workflow: workflow.clone(),
            channel: WrittenText::Text(channel.clone()),
        });
    }
    Err(refused(
        "Address a signal with `runId` and `wait`, or `workflow` and `channel`.",
    ))
}

async fn act(workflows: &dyn WorkflowsService, input: Input) -> Result<Value, Refusal> {
    match input.action {
        Action::Questions => {
            let mut questions = workflows.questions().await?;
            if let Some(kind) = &input.kind {
                questions.retain(|question| question["kind"] == kind.as_str());
            }
            let questions = questions.iter();
            let questions = questions.map(|question| declared(question, &QUESTION_FIELDS));
            Ok(json!({ "questions": questions.collect::<Vec<_>>() }))
        }
        Action::Store => entries(workflows, input.key.as_deref().unwrap_or_default()).await,
        Action::List => {
            let filter = ListFilter {
                status: input.status,
                tag: input.tag,
            };
            let runs = workflows.list(Some(filter)).await?;
            let runs = runs.iter().map(|run| declared(run, &RUN_FIELDS));
            Ok(json!({ "runs": runs.collect::<Vec<_>>() }))
        }
        Action::Read => run_of(workflows, &required(input.run_id, "runId")?).await,
        Action::Hooks => Ok(json!({ "hooks": workflows.hooks().await? })),
        Action::Start => {
            let name = required(input.workflow, "workflow")?;
            let options = StartOptions {
                idempotency_key: required(input.idempotency_key, "idempotencyKey")?,
                parent: None,
                version: None,
            };
            let given = input.input.unwrap_or_else(|| json!({}));
            let started = workflows.start(&name, given, options).await?;
            run_of(workflows, &started.run_id).await
        }
        Action::Signal => {
            let value = required(input.value.clone(), "value")?;
            let address = address(&input)?;
            let id = input.signal_id;
            let options = SignalOptions {
                id: id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
                ttl: None,
            };
            let delivery = workflows.signal(address, value, options).await?;
            Ok(json!({ "delivery": outcome_text(delivery) }))
        }
        Action::StoreSet => {
            let key = required(input.key, "key")?;
            let value = required(input.value, "value")?;
            workflows.store_set(&key, value).await?;
            entries(workflows, &key).await
        }
        Action::StoreDelete => {
            let key = required(input.key, "key")?;
            workflows.store_delete(&key).await?;
            entries(workflows, &key).await
        }
        Action::Resume => {
            let run_id = required(input.run_id, "runId")?;
            workflows.resume(&run_id).await?;
            run_of(workflows, &run_id).await
        }
        Action::Cancel => {
            let run_id = required(input.run_id, "runId")?;
            workflows.cancel(&run_id, input.reason.as_deref()).await?;
            run_of(workflows, &run_id).await
        }
    }
}

async fn workflow(call: ToolCall) -> ToolOutcome {
    let Some(input) = decode(call.arguments) else {
        return ToolOutcome::DeferredTool;
    };
    let (Some(running), Some(hosted)) = (call.host.threads(), WORKFLOWS.get()) else {
        return ToolOutcome::DeferredTool;
    };
    let threads = running.runtime.threads.as_ref();
    let access = input.action.access();
    if let Err(refusal) = check_here(&access, &call.scope, threads).await {
        return refusal.into();
    }
    let acted = hosted.run(|gate| async move { act(&gate, input).await });
    match acted.await {
        Ok(Ok(value)) => ToolOutcome::Success(value),
        Ok(Err(refusal)) => refusal.into(),
        Err(_) => {
            tracing::error!("workflow tool stopped before it answered");
            ToolOutcome::Defect
        }
    }
}

/// `ThreadManagementService.stopWorkflow`.
trait StopsWorkflow: Send + Sync {
    fn stop_workflow<'a>(
        &'a self,
        input: &'a StopWorkflowInput,
    ) -> BoxFuture<'a, Result<(), StopWorkflowError>>;
}

impl StopsWorkflow for ThreadManagement {
    fn stop_workflow<'a>(
        &'a self,
        input: &'a StopWorkflowInput,
    ) -> BoxFuture<'a, Result<(), StopWorkflowError>> {
        ThreadManagement::stop_workflow(self, input).boxed()
    }
}

/// `None` where Node would refuse the arguments, trim one, or ask a linked environment.
fn decode_stop(arguments: Map<String, Value>, environment_id: &str) -> Option<StopWorkflowInput> {
    let mut arguments = Value::Object(arguments);
    let environment = take_environment_id("t3_workflow_stop", &mut arguments);
    if environment.is_some_and(|environment| environment != environment_id) {
        return None;
    }
    let arguments = arguments.as_object()?;
    let id = |name: &str| {
        let id = arguments.get(name)?.as_str()?;
        is_trimmed(id).then(|| id.to_owned())
    };
    let input = StopWorkflowInput {
        thread_id: id("threadId")?,
        subagent_id: id("subagentId")?,
    };
    (arguments.len() == 2).then_some(input)
}

async fn stop_in<R: ThreadAccessReads + ?Sized>(
    threads: &R,
    stops: &dyn StopsWorkflow,
    scope: &McpInvocationScope,
    input: &StopWorkflowInput,
) -> ToolOutcome {
    let named = [Some(input.thread_id.as_str())];
    let checked = check_here(&Access::WritesThreads { threads: &named }, scope, threads).await;
    let checked = match checked {
        Ok(checked) => checked,
        Err(refusal) => return refusal.into(),
    };
    let stopping = async {
        read_caller(scope, threads).await?;
        let stopped = stops.stop_workflow(input).await;
        stopped.map_err(|cause| OrchestratorMcpFailure {
            code: match cause.reason {
                StopWorkflowReason::Unavailable | StopWorkflowReason::StopFailed => {
                    "orchestration_error"
                }
                StopWorkflowReason::NotRunning | StopWorkflowReason::Unsupported => {
                    "invalid_request"
                }
            },
            message: cause.to_string(),
        })
    };
    match checked.limited(stopping).await {
        Ok(()) => ToolOutcome::Success(json!({})),
        Err(failure) => checked.escalation_denied().unwrap_or(failure).into(),
    }
}

async fn stop(call: ToolCall) -> ToolOutcome {
    let Some(input) = decode_stop(call.arguments, &call.scope.environment_id) else {
        return ToolOutcome::DeferredTool;
    };
    let Some(running) = call.host.threads() else {
        return ToolOutcome::DeferredTool;
    };
    let threads: &ThreadManagement = &running.runtime.threads;
    stop_in(threads, threads, &call.scope, &input).await
}

#[cfg(test)]
#[path = "handlers_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
