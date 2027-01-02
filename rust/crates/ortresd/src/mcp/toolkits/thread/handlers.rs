//! Port of `apps/server/src/mcp/toolkits/thread/handlers.ts`.
//!
//! The arguments are decoded here only as far as they already are what Node's schemas would make of
//! them; anything else goes to Node, which words the refusal or rewrites the value. A call for a
//! linked environment goes to Node too, which forwards it.

use std::future::Future;
use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_orchestration::queued_run_order::{
    QueuedRun, QueuedRunMessage, QueuedRunProjection, queued_runs_in_delivery_order,
};
use ortres_orchestration::thread_management_service::{
    SettleThreadInput, ThreadManagementError, ThreadManagementFailure, ThreadManagementService,
};
use ortres_orchestration::thread_message_intake::{ThreadMessageIntake, ThreadMessageIntakeError};
use ortres_shared::js_text::js_trim;
use ortres_shared::pin_order_key::top_of_pinned_run_order_key;
use ortres_store::model_selection::normalize_model_selection;
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Map, Value, json};

use crate::db::Store;
use crate::mcp::mcp_invocation_context::{
    McpInvocationScope, OrchestratorMcpFailure, thread_link_for,
};
use crate::mcp::mcp_tool_access::{Access, check_here};
use crate::mcp::thread_access::{
    Caller, dispatch_failure, new_command_id, read_caller, read_thread, unavailable,
};
use crate::mcp::tool_handler::{ToolCall, ToolHandler, ToolOutcome};
use crate::orchestrator_runtime::run::RunningThreads;
use crate::scheduled_tasks::host::{Hosted, SCHEDULED_TASKS};

/// What the queued message edit asks of `ThreadMessageIntake`.
pub trait QueuedEdits: Send + Sync {
    /// `withQueuedAttachmentsOnSignOutText`.
    fn with_queued_attachments_on_sign_out_text(
        &self,
        command: Value,
    ) -> BoxFuture<'_, Result<Value, ThreadMessageIntakeError>>;
}

impl QueuedEdits for ThreadMessageIntake {
    fn with_queued_attachments_on_sign_out_text(
        &self,
        command: Value,
    ) -> BoxFuture<'_, Result<Value, ThreadMessageIntakeError>> {
        ThreadMessageIntake::with_queued_attachments_on_sign_out_text(self, command).boxed()
    }
}

impl QueuedEdits for RunningThreads {
    fn with_queued_attachments_on_sign_out_text(
        &self,
        command: Value,
    ) -> BoxFuture<'_, Result<Value, ThreadMessageIntakeError>> {
        self.files
            .intake
            .with_queued_attachments_on_sign_out_text(command)
            .boxed()
    }
}

/// The task and thread `runNow` leaves, as encoded.
pub struct RanTask {
    pub task: Value,
    pub thread_id: Option<String>,
}

/// The two calls of `ScheduledTaskService` this toolkit makes.
pub trait Scheduler: Send + Sync {
    /// `list`: the encoded tasks. `None` when they cannot be read.
    fn list(&self) -> BoxFuture<'_, Option<Vec<Value>>>;

    /// `runNow`; the error is the message of `ScheduledTaskError`.
    /// The error is the scheduler's message; `None` when the run ended without an answer.
    fn run_now(&self, id: String) -> BoxFuture<'_, Result<RanTask, Option<String>>>;
}

impl Scheduler for Hosted {
    fn list(&self) -> BoxFuture<'_, Option<Vec<Value>>> {
        async move {
            let listed = self.run(async move |service| service.list().await).await;
            let mut list = serde_json::to_value(listed.ok()?.ok()?).ok()?;
            match list.get_mut("tasks")?.take() {
                Value::Array(tasks) => Some(tasks),
                _ => None,
            }
        }
        .boxed()
    }

    fn run_now(&self, id: String) -> BoxFuture<'_, Result<RanTask, Option<String>>> {
        async move {
            let ran = self
                .run(async move |service| service.run_now(&id).await)
                .await;
            let ran = ran
                .map_err(|_| {
                    // Not the failure: it holds what a panic said, which can quote arguments.
                    tracing::error!("a scheduled task run ended without an answer");
                    None
                })?
                .map_err(|error| Some(error.message))?;
            Ok(RanTask {
                task: serde_json::to_value(&ran.task).map_err(|error| Some(error.to_string()))?,
                thread_id: ran.thread_id,
            })
        }
        .boxed()
    }
}

/// The services the tools of this toolkit use.
#[derive(Clone)]
pub struct ThreadTools {
    pub threads: Arc<ThreadManagementService>,
    pub intake: Arc<dyn QueuedEdits>,
    pub store: Option<Arc<Store>>,
    pub scheduler: Option<Arc<dyn Scheduler>>,
}

pub fn handler(tool: &str) -> Option<ToolHandler> {
    const TOOLS: [(&str, ToolHandler); 8] = [
        ("run_scheduled_task_now", |call| {
            answer(call, "run_scheduled_task_now")
        }),
        ("t3_thread_search", |call| answer(call, "t3_thread_search")),
        ("t3_thread_transfer", |call| {
            answer(call, "t3_thread_transfer")
        }),
        ("t3_thread_configure", |call| {
            answer(call, "t3_thread_configure")
        }),
        ("t3_thread_organize", |call| {
            answer(call, "t3_thread_organize")
        }),
        ("t3_pending_request", |call| {
            answer(call, "t3_pending_request")
        }),
        ("t3_queue", |call| answer(call, "t3_queue")),
        ("t3_submit_output", |call| answer(call, "t3_submit_output")),
    ];
    TOOLS
        .into_iter()
        .find_map(|(name, handler)| (name == tool).then_some(handler))
}

fn answer(call: ToolCall, tool: &'static str) -> BoxFuture<'static, ToolOutcome> {
    async move {
        let Some(running) = call.host.threads() else {
            return ToolOutcome::DeferredTool;
        };
        let services = ThreadTools {
            threads: Arc::clone(&running.runtime.threads),
            intake: running,
            store: call.host.services.store.clone(),
            scheduler: SCHEDULED_TASKS
                .get()
                .map(|hosted| Arc::new(hosted) as Arc<dyn Scheduler>),
        };
        run(services, tool, call.scope, call.arguments).await
    }
    .boxed()
}

/// One call of one tool. `Err` is every outcome but success.
pub(crate) async fn run(
    services: ThreadTools,
    tool: &'static str,
    scope: Arc<McpInvocationScope>,
    arguments: Map<String, Value>,
) -> ToolOutcome {
    let Some(input) = decode(tool, &Arguments(&arguments)) else {
        return ToolOutcome::DeferredTool;
    };
    if let Some(environment_id) = arguments.get("environmentId")
        && environment_id.as_str() != Some(scope.environment_id.as_str())
    {
        return ToolOutcome::DeferredTool;
    }
    let reads = input.reads();
    let work = async move {
        let outcome = handle(&services, &scope, input).await;
        outcome.map_or_else(Into::into, ToolOutcome::Success)
    };
    // A write ends even when its caller goes away.
    if reads {
        work.await
    } else {
        detached(work).await
    }
}

/// Runs `work` in its own task, so that dropping the caller does not stop it half way.
pub(crate) async fn detached(
    work: impl Future<Output = ToolOutcome> + Send + 'static,
) -> ToolOutcome {
    match tokio::spawn(work).await {
        Ok(outcome) => outcome,
        Err(_) => {
            // Not what it panicked with: that can quote the arguments.
            tracing::error!("an MCP tool call ended without an answer");
            ToolOutcome::Defect
        }
    }
}

pub(crate) struct Arguments<'a>(pub &'a Map<String, Value>);

impl Arguments<'_> {
    /// The key, when present; `None` outside means Node has to look at it.
    pub(crate) fn optional<T>(
        &self,
        key: &str,
        decode: impl FnOnce(&Value) -> Option<T>,
    ) -> Option<Option<T>> {
        match self.0.get(key) {
            None => Some(None),
            Some(value) => decode(value).map(Some),
        }
    }

    pub(crate) fn required<T>(
        &self,
        key: &str,
        decode: impl FnOnce(&Value) -> Option<T>,
    ) -> Option<T> {
        decode(self.0.get(key)?)
    }
}

/// `TrimmedNonEmptyString` that trimming leaves as it is.
pub(crate) fn id(value: &Value) -> Option<String> {
    let text = value.as_str()?;
    (!text.is_empty() && js_trim(text) == text).then(|| text.to_owned())
}

/// `Schema.String.check(Schema.isMaxLength(max))`.
pub(crate) fn text(max: usize) -> impl FnOnce(&Value) -> Option<String> {
    move |value| {
        let text = value.as_str()?;
        (text.encode_utf16().count() <= max).then(|| text.to_owned())
    }
}

fn literal(allowed: &'static [&'static str]) -> impl FnOnce(&Value) -> Option<&'static str> {
    move |value| {
        let text = value.as_str()?;
        allowed.iter().copied().find(|&allowed| allowed == text)
    }
}

fn integer(value: &Value) -> Option<u64> {
    let number = value.as_f64()?;
    // `Number.MAX_SAFE_INTEGER`.
    (number.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(&number))
        .then_some(number as u64)
}

fn source_point(value: &Value) -> Option<Value> {
    match value.get("type")?.as_str()? {
        "latest_stable" => Some(json!({ "type": "latest_stable" })),
        "run" => Some(json!({ "type": "run", "runId": id(value.get("runId")?)? })),
        "checkpoint" => Some(json!({
            "type": "checkpoint",
            "checkpointId": id(value.get("checkpointId")?)?,
        })),
        _ => None,
    }
}

enum Input {
    RunScheduledTask {
        task_id: String,
    },
    Search {
        query: String,
        limit: Option<usize>,
        project_id: Option<String>,
    },
    TransferStatus {
        thread_id: Option<String>,
    },
    Transfer {
        merge_back: bool,
        thread_id: Option<String>,
        source_point: Option<Value>,
        target_thread_id: Option<String>,
        title: Option<String>,
    },
    Configuration {
        thread_id: Option<String>,
    },
    Configure {
        thread_id: Option<String>,
        model_selection: Value,
    },
    Organize {
        thread_id: Option<String>,
        action: &'static str,
        snoozed_until: Option<String>,
    },
    PendingRequests {
        thread_id: Option<String>,
        /// `read` when present, `list` otherwise.
        read: bool,
        request_id: Option<String>,
    },
    Respond {
        thread_id: Option<String>,
        request_id: Option<String>,
        answers: Option<Value>,
    },
    Queue(Queue),
    SubmitOutput {
        json: String,
    },
}

struct Queue {
    action: &'static str,
    thread_id: Option<String>,
    queued_run_id: Option<String>,
    text: Option<String>,
    before_run_id: Option<Option<String>>,
    target_run_id: Option<String>,
    cursor: Option<u64>,
    limit: Option<u64>,
}

impl Input {
    fn reads(&self) -> bool {
        match self {
            Self::Search { .. }
            | Self::TransferStatus { .. }
            | Self::Configuration { .. }
            | Self::PendingRequests { .. } => true,
            Self::Queue(queue) => matches!(queue.action, "list" | "read"),
            _ => false,
        }
    }
}

fn decode(tool: &str, arguments: &Arguments<'_>) -> Option<Input> {
    let declared: &[&str] = match tool {
        "run_scheduled_task_now" => &["environmentId", "taskId"],
        "t3_thread_search" => &["environmentId", "query", "limit", "projectId"],
        "t3_thread_transfer" => &[
            "action",
            "environmentId",
            "threadId",
            "sourcePoint",
            "targetThreadId",
            "title",
        ],
        "t3_thread_configure" => &["environmentId", "threadId", "modelSelection"],
        "t3_thread_organize" => &["environmentId", "threadId", "action", "snoozedUntil"],
        "t3_pending_request" => &[
            "action",
            "environmentId",
            "threadId",
            "requestId",
            "answers",
        ],
        "t3_queue" => &[
            "action",
            "environmentId",
            "threadId",
            "queuedRunId",
            "text",
            "beforeRunId",
            "targetRunId",
            "cursor",
            "limit",
        ],
        "t3_submit_output" => &["json"],
        _ => return None,
    };
    if arguments
        .0
        .keys()
        .any(|key| !declared.contains(&key.as_str()))
    {
        return None;
    }
    arguments.optional("environmentId", id)?;
    let thread_id = arguments.optional("threadId", id)?;
    Some(match tool {
        "run_scheduled_task_now" => Input::RunScheduledTask {
            task_id: arguments.required("taskId", id)?,
        },
        "t3_thread_search" => {
            let query = arguments.required("query", id)?;
            if !(2..=200).contains(&query.encode_utf16().count()) {
                return None;
            }
            let limit = arguments.optional("limit", |value| {
                integer(value).filter(|limit| (1..=50).contains(limit))
            })?;
            Input::Search {
                query,
                limit: limit.and_then(|limit| usize::try_from(limit).ok()),
                project_id: arguments.optional("projectId", id)?,
            }
        }
        "t3_thread_transfer" => {
            let action =
                arguments.required("action", literal(&["fork", "merge_back", "status"]))?;
            let source_point = arguments.optional("sourcePoint", source_point)?;
            let target_thread_id = arguments.optional("targetThreadId", id)?;
            let title = arguments.optional("title", id)?;
            if action == "status" {
                Input::TransferStatus { thread_id }
            } else {
                Input::Transfer {
                    merge_back: action == "merge_back",
                    thread_id,
                    source_point,
                    target_thread_id,
                    title,
                }
            }
        }
        "t3_thread_configure" => {
            match arguments.optional("modelSelection", normalize_model_selection)? {
                None => Input::Configuration { thread_id },
                Some(model_selection) => Input::Configure {
                    thread_id,
                    model_selection,
                },
            }
        }
        "t3_thread_organize" => Input::Organize {
            thread_id,
            action: arguments.required(
                "action",
                literal(&[
                    "pin",
                    "unpin",
                    "snooze",
                    "unsnooze",
                    "settle",
                    "unsettle",
                    "archive",
                    "unarchive",
                    "mark_unread",
                ]),
            )?,
            snoozed_until: arguments
                .optional("snoozedUntil", |value| value.as_str().map(str::to_owned))?,
        },
        "t3_pending_request" => {
            let action = arguments.required("action", literal(&["list", "read", "respond"]))?;
            let request_id = arguments.optional("requestId", id)?;
            let answers =
                arguments.optional("answers", |value| value.is_object().then(|| value.clone()))?;
            if action == "respond" {
                Input::Respond {
                    thread_id,
                    request_id,
                    answers,
                }
            } else {
                Input::PendingRequests {
                    thread_id,
                    read: action == "read",
                    request_id,
                }
            }
        }
        "t3_queue" => Input::Queue(Queue {
            action: arguments.required(
                "action",
                literal(&[
                    "list",
                    "read",
                    "edit",
                    "cancel",
                    "reorder",
                    "promote_to_steer",
                ]),
            )?,
            thread_id,
            queued_run_id: arguments.optional("queuedRunId", id)?,
            text: arguments.optional("text", text(100_000))?,
            before_run_id: arguments.optional("beforeRunId", |value| match value {
                Value::Null => Some(None),
                value => id(value).map(Some),
            })?,
            target_run_id: arguments.optional("targetRunId", id)?,
            cursor: arguments.optional("cursor", integer)?,
            // `clampedPositiveInt(100)`.
            limit: arguments.optional("limit", |value| {
                integer(value)
                    .filter(|limit| *limit > 0)
                    .map(|limit| limit.min(100))
            })?,
        }),
        "t3_submit_output" => Input::SubmitOutput {
            json: arguments.required("json", text(200_000))?,
        },
        _ => return None,
    })
}

/// Why a call has no result. Smaller than the [`ToolOutcome`] it becomes.
#[derive(Debug)]
pub(crate) enum Stop {
    Failure(Value),
    /// Logged where it happened.
    Defect,
    DeferredTool,
}

impl From<OrchestratorMcpFailure> for Stop {
    fn from(failure: OrchestratorMcpFailure) -> Self {
        serde_json::to_value(failure).map_or(Self::Defect, Self::Failure)
    }
}

impl From<Stop> for ToolOutcome {
    fn from(stop: Stop) -> Self {
        match stop {
            Stop::Failure(failure) => Self::Failure(failure),
            Stop::Defect => Self::Defect,
            Stop::DeferredTool => Self::DeferredTool,
        }
    }
}

type Answer = Result<Value, Stop>;

pub(crate) fn refused(code: &'static str, message: impl Into<String>) -> Stop {
    OrchestratorMcpFailure {
        code,
        message: message.into(),
    }
    .into()
}

/// A field the chosen action needs.
fn needed<T>(value: Option<T>, name: &str) -> Result<T, Stop> {
    value.ok_or_else(|| refused("invalid_request", format!("This action needs `{name}`.")))
}

/// `Effect.mapError(dispatchFailure)`: a defect stays one.
pub(crate) fn failed(error: &ThreadManagementFailure) -> Stop {
    if error.to_value().is_none() {
        tracing::error!(%error, "an MCP tool could not change a thread");
        return Stop::Defect;
    }
    dispatch_failure(error).into()
}

fn not_read(error: &impl std::fmt::Display) -> Stop {
    tracing::warn!(%error, "an MCP tool could not read the threads");
    unavailable().into()
}

fn text_of<'a>(record: &'a Value, key: &str) -> &'a str {
    record.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn link(scope: &McpInvocationScope, thread_id: &str, title: Option<&str>) -> Result<String, Stop> {
    thread_link_for(
        &scope.environment_id,
        scope.client.as_ref(),
        thread_id,
        title,
    )
    .map_err(|error| {
        tracing::error!(%error, "an MCP tool could not link a thread");
        Stop::Defect
    })
}

async fn handle(services: &ThreadTools, scope: &McpInvocationScope, input: Input) -> Answer {
    let threads = services.threads.as_ref();
    let own_thread = scope
        .thread
        .as_ref()
        .map(|thread| thread.thread_id.as_str());
    let named: [Option<&str>; 2] = match &input {
        Input::Transfer {
            thread_id,
            target_thread_id,
            ..
        } => [thread_id.as_deref(), target_thread_id.as_deref()],
        Input::Configure { thread_id, .. }
        | Input::Organize { thread_id, .. }
        | Input::Respond { thread_id, .. }
        | Input::Queue(Queue { thread_id, .. }) => [thread_id.as_deref(), None],
        _ => [None, None],
    };
    let access = match &input {
        Input::RunScheduledTask { .. } => Access::WritesEnvironment {
            linked_callers_allowed: false,
        },
        Input::SubmitOutput { .. } => Access::ActsAsCaller,
        input if input.reads() => Access::Reads,
        _ => Access::WritesThreads { threads: &named },
    };
    let checked = check_here(&access, scope, threads).await?;
    let outcome = checked
        .limited(write_or_read(services, scope, own_thread, &input))
        .await;
    outcome.map_err(|error| match error {
        Stop::DeferredTool => Stop::DeferredTool,
        error => checked.escalation_denied().map_or(error, Into::into),
    })
}

async fn write_or_read(
    services: &ThreadTools,
    scope: &McpInvocationScope,
    own_thread: Option<&str>,
    input: &Input,
) -> Answer {
    let threads = services.threads.as_ref();
    match input {
        Input::RunScheduledTask { task_id } => run_scheduled_task(services, scope, task_id).await,
        Input::Search {
            query,
            limit,
            project_id,
        } => search(services, scope, query, *limit, project_id.as_deref()).await,
        Input::TransferStatus { thread_id } => {
            let (_, records) = read(
                services,
                scope,
                thread_id.as_deref(),
                &[ProjectionRecordField::ContextTransfers],
            )
            .await?;
            let transfers: Vec<Value> = records
                .context_transfers
                .iter()
                .map(|transfer| {
                    picked(
                        transfer,
                        &["id", "sourceThreadId", "targetThreadId", "status"],
                    )
                })
                .collect();
            Ok(json!({ "transfers": transfers }))
        }
        Input::Transfer {
            merge_back,
            thread_id,
            source_point,
            target_thread_id,
            title,
        } => {
            let source_point = source_point
                .clone()
                .unwrap_or_else(|| json!({ "type": "latest_stable" }));
            let (_, records) = read(services, scope, thread_id.as_deref(), &[]).await?;
            let command_id = new_command_id();
            let source = text_of(&records.thread, "id");
            let (kind, target) = if *merge_back {
                let target = needed(target_thread_id.clone(), "targetThreadId")?;
                read(services, scope, Some(&target), &[]).await?;
                ("thread.merge_back", target)
            } else {
                ("thread.fork", format!("{command_id}:fork"))
            };
            let mut command = json!({
                "type": kind,
                "commandId": command_id,
                "sourceThreadId": source,
                "targetThreadId": target,
                "sourcePoint": source_point,
                "createdBy": "agent",
                "creationSource": "mcp",
            });
            if !*merge_back && let Some(title) = title {
                command["title"] = json!(title);
            }
            let result = threads.dispatch(&command).await;
            let result = result.map_err(|error| failed(&error))?;
            Ok(json!({ "sequence": result.sequence, "targetThreadId": target }))
        }
        Input::Configuration { thread_id } => {
            let (_, records) = read(services, scope, thread_id.as_deref(), &[]).await?;
            let thread = &records.thread;
            Ok(json!({
                "threadId": thread["id"],
                "modelSelection": thread["modelSelection"],
                "runtimeMode": thread["runtimeMode"],
                "interactionMode": thread["interactionMode"],
            }))
        }
        Input::Configure {
            thread_id,
            model_selection,
        } => {
            let (_, records) = read(services, scope, thread_id.as_deref(), &[]).await?;
            let thread = &records.thread;
            // `modelSelectionCommandType`.
            let kind = if thread["providerInstanceId"] == model_selection["instanceId"] {
                "thread.model-selection.set"
            } else {
                "provider.switch"
            };
            dispatch(
                threads,
                &json!({
                    "type": kind,
                    "threadId": thread["id"],
                    "commandId": new_command_id(),
                    "modelSelection": model_selection,
                }),
            )
            .await
        }
        Input::Organize {
            thread_id,
            action,
            snoozed_until,
        } => {
            organize(
                services,
                scope,
                thread_id.as_deref(),
                action,
                snoozed_until.as_deref(),
            )
            .await
        }
        Input::PendingRequests {
            thread_id,
            read: true,
            request_id,
        } => {
            let request_id = needed(request_id.as_deref(), "requestId")?;
            let (_, item) = question(services, scope, thread_id.as_deref(), request_id).await?;
            Ok(json!({
                "requestId": request_id,
                "questions": questions(&item["questions"]),
            }))
        }
        Input::PendingRequests { thread_id, .. } => {
            let (_, records) = read(
                services,
                scope,
                thread_id.as_deref(),
                &[ProjectionRecordField::RuntimeRequests],
            )
            .await?;
            let ids: Vec<&Value> = records
                .runtime_requests
                .iter()
                .filter(|request| request["kind"] == "user_input" && request["status"] == "pending")
                .map(|request| &request["id"])
                .collect();
            Ok(json!({ "requestIds": ids }))
        }
        Input::Respond {
            thread_id,
            request_id,
            answers,
        } => {
            let request_id = needed(request_id.as_deref(), "requestId")?;
            let answers = needed(answers.as_ref(), "answers")?;
            let (records, _) = question(services, scope, thread_id.as_deref(), request_id).await?;
            dispatch(
                threads,
                &json!({
                    "type": "runtime-request.respond",
                    "threadId": records.thread["id"],
                    "commandId": new_command_id(),
                    "requestId": request_id,
                    "answers": answers,
                }),
            )
            .await
        }
        Input::Queue(queue) => queued(services, scope, queue).await,
        Input::SubmitOutput { json: output } => {
            // `readCaller`, then the thread: a client from outside has none.
            read_caller(scope, threads).await?;
            let thread_id = own_thread.ok_or_else(unavailable)?;
            let submitted = threads
                .submit_run_output(thread_id, &new_command_id(), output)
                .await;
            match submitted {
                Ok(run_id) => Ok(json!({ "runId": run_id })),
                Err(error) => Err(rejected_output(&error)),
            }
        }
    }
}

fn rejected_output(error: &ThreadManagementFailure) -> Stop {
    match error {
        ThreadManagementFailure::Management(
            management @ ThreadManagementError::RunOutputRejected { .. },
        ) => {
            let message = match management.cause() {
                // The agent wrote the value, so it is told what in it did not fit.
                Some(cause) => {
                    let cause = cause.to_string();
                    let units: Vec<u16> = cause.encode_utf16().take(2000).collect();
                    format!("{management}\n{}", String::from_utf16_lossy(&units))
                }
                None => management.to_string(),
            };
            refused("invalid_request", message)
        }
        error if error.to_value().is_none() => failed(error),
        error => not_read(error),
    }
}

/// `readThread`.
async fn read<'a>(
    services: &ThreadTools,
    scope: &'a McpInvocationScope,
    thread_id: Option<&str>,
    fields: &[ProjectionRecordField],
) -> Result<(Caller<'a>, ThreadRecords), Stop> {
    let threads = services.threads.as_ref();
    let filter = ProjectionRecordFilter::default();
    Ok(read_thread(scope, threads, thread_id, fields, filter).await?)
}

async fn dispatch(threads: &ThreadManagementService, command: &Value) -> Answer {
    let result = threads.dispatch(command).await;
    let result = result.map_err(|error| failed(&error))?;
    Ok(json!({ "sequence": result.sequence }))
}

/// The keys of an encoded struct, in the order of its schema.
fn picked(record: &Value, keys: &[&str]) -> Value {
    let picked = keys
        .iter()
        .filter_map(|&key| Some((key.to_owned(), record.get(key)?.clone())));
    Value::Object(picked.collect())
}

fn questions(stored: &Value) -> Vec<Value> {
    let Some(stored) = stored.as_array() else {
        return Vec::new();
    };
    stored
        .iter()
        .map(|question| {
            let mut encoded = picked(
                question,
                &[
                    "id",
                    "header",
                    "question",
                    "options",
                    "multiSelect",
                    "allowCustomAnswer",
                    "initialAnswer",
                    "required",
                    "minSelections",
                    "maxSelections",
                ],
            );
            if let Some(options) = encoded.get_mut("options").and_then(Value::as_array_mut) {
                for option in options {
                    *option = picked(option, &["label", "description", "value", "preview"]);
                }
            }
            encoded
        })
        .collect()
}

/// `readQuestion`: the thread's records and the turn item of its pending question.
async fn question(
    services: &ThreadTools,
    scope: &McpInvocationScope,
    thread_id: Option<&str>,
    request_id: &str,
) -> Result<(ThreadRecords, Value), Stop> {
    let (_, records) = read(
        services,
        scope,
        thread_id,
        &[
            ProjectionRecordField::RuntimeRequests,
            ProjectionRecordField::TurnItems,
        ],
    )
    .await?;
    let request = records
        .runtime_requests
        .iter()
        .find(|request| request["id"] == request_id && request["kind"] == "user_input");
    let item = records
        .turn_items
        .iter()
        .find(|item| item["type"] == "user_input_request" && item["requestId"] == request_id);
    let (Some(request), Some(item)) = (request, item) else {
        return Err(refused(
            "invalid_request",
            "The pending user-input request was not found.",
        ));
    };
    match text_of(request, "status") {
        "pending" => {}
        "resolved" => {
            return Err(refused(
                "invalid_request",
                "The user-input request was already answered.",
            ));
        }
        status => {
            return Err(refused(
                "invalid_request",
                format!("The user-input request is no longer pending ({status})."),
            ));
        }
    }
    let item = item.clone();
    Ok((records, item))
}

async fn run_scheduled_task(
    services: &ThreadTools,
    scope: &McpInvocationScope,
    task_id: &str,
) -> Answer {
    let scheduler = services.scheduler.as_ref().ok_or(Stop::DeferredTool)?;
    let tasks = scheduler.list().await.ok_or_else(unavailable)?;
    if !tasks.iter().any(|task| task["id"] == task_id) {
        return Err(refused(
            "invalid_request",
            "The scheduled task was not found.",
        ));
    }
    let ran = scheduler.run_now(task_id.to_owned()).await;
    let ran = ran.map_err(|message| {
        message.map_or(Stop::Defect, |message| {
            refused("orchestration_error", message)
        })
    })?;
    let mut result = json!({ "taskId": ran.task["id"], "threadId": ran.thread_id });
    if let Some(thread_id) = &ran.thread_id {
        result["link"] = json!(link(scope, thread_id, None)?);
    }
    for key in ["lastRunStatus", "lastRunError", "runCount", "nextRunAt"] {
        result[key] = ran.task[key].clone();
    }
    Ok(result)
}

async fn search(
    services: &ThreadTools,
    scope: &McpInvocationScope,
    query: &str,
    limit: Option<usize>,
    project_id: Option<&str>,
) -> Answer {
    let caller = read_caller(scope, services.threads.as_ref()).await?;
    let project_id = project_id
        .or_else(|| caller.shell.as_ref()?.get("projectId")?.as_str())
        .map(str::to_owned);
    let store = services.store.clone().ok_or(Stop::DeferredTool)?;
    let query = query.to_owned();
    let found = tokio::task::spawn_blocking(move || {
        let database = store.open_separate()?;
        let now = crate::thread_search_rpcs::now_ms();
        crate::thread_search_rpcs::search_threads(
            &database.into_connection(),
            &query,
            limit,
            project_id.as_deref(),
            now,
        )
    })
    .await;
    let found = match found {
        Ok(found) => found.ok_or(Stop::DeferredTool)?,
        Err(error) => {
            tracing::error!(%error, "the thread search did not end");
            return Err(Stop::Defect);
        }
    };
    let matches = found["matches"].as_array().ok_or(Stop::DeferredTool)?;
    let mut linked = Vec::with_capacity(matches.len());
    for found in matches {
        let thread_id = text_of(found, "threadId");
        let link = link(scope, thread_id, found["title"].as_str())?;
        let mut entry = picked(found, &["threadId", "projectId", "title"]);
        entry["link"] = json!(link);
        for key in ["source", "snippet", "messageCreatedAt"] {
            if let Some(value) = found.get(key) {
                entry[key] = value.clone();
            }
        }
        linked.push(entry);
    }
    let current = scope.thread.as_ref().map(|thread| &thread.thread_id);
    Ok(json!({ "currentThreadId": current, "matches": linked }))
}

async fn organize(
    services: &ThreadTools,
    scope: &McpInvocationScope,
    thread_id: Option<&str>,
    action: &str,
    snoozed_until: Option<&str>,
) -> Answer {
    let threads = services.threads.as_ref();
    let (caller, records) = read(services, scope, thread_id, &[]).await?;
    let command_id = new_command_id();
    let thread_id = text_of(&records.thread, "id").to_owned();
    if action == "settle" {
        let by_own_agent = caller
            .shell
            .as_ref()
            .is_some_and(|shell| text_of(shell, "id") == thread_id);
        let input = SettleThreadInput {
            thread_id,
            command_id,
            by_own_agent,
        };
        let settled = threads.settle_thread(&input).await;
        return Ok(settled.map_err(|error| failed(&error))?.to_value());
    }
    if action == "archive"
        && caller
            .shell
            .as_ref()
            .is_some_and(|shell| text_of(shell, "id") == thread_id)
    {
        let input = SettleThreadInput {
            thread_id,
            command_id,
            by_own_agent: true,
        };
        let archived = threads.archive_thread(&input).await;
        return Ok(archived.map_err(|error| failed(&error))?.to_value());
    }
    let kind = match action {
        "mark_unread" => "thread.mark-unread".to_owned(),
        action => format!("thread.{action}"),
    };
    let mut command = json!({ "commandId": command_id, "threadId": thread_id, "type": kind });
    match action {
        "snooze" => {
            let until = snoozed_until
                .ok_or_else(|| refused("invalid_request", "snooze requires snoozedUntil."))?;
            command["snoozedUntil"] = json!(until);
        }
        "unsnooze" | "unsettle" => command["reason"] = json!("user"),
        // Always with a key, as a client sends it: a projection read before this command can be
        // stale if an unpin commits in between.
        "pin" => {
            if let Some(key) = top_of_pinned_run_key(threads).await {
                command["orderKey"] = json!(key);
            }
        }
        _ => {}
    }
    dispatch(threads, &command).await
}

/// `topOfPinnedRunKey`. Best effort: without the index the pin lands without a key.
async fn top_of_pinned_run_key(threads: &ThreadManagementService) -> Option<String> {
    let index = threads.list_active_shell_index().await.ok()?;
    let pinned = index
        .iter()
        .filter(|entry| entry.pinned_at.is_some())
        .map(|entry| entry.pin_order_key.as_deref());
    top_of_pinned_run_order_key(pinned).filter(|key| !key.is_empty())
}

fn queued_run(run: &Value) -> Option<QueuedRun> {
    Some(QueuedRun {
        id: run.get("id")?.as_str()?.to_owned(),
        ordinal: run.get("ordinal")?.as_i64()?,
        queue_position: run.get("queuePosition").and_then(Value::as_i64),
        // Delivery order does not read it.
        requested_at_ms: 0,
        status: run.get("status")?.as_str()?.to_owned(),
        user_message_id: run.get("userMessageId")?.as_str()?.to_owned(),
    })
}

/// `queueEntry`.
fn queue_entry(
    runs: &[Value],
    messages: &std::collections::HashMap<String, Value>,
    run_id: &str,
    limit: usize,
) -> Option<Value> {
    let run = runs
        .iter()
        .find(|run| run["id"] == run_id && run["status"] == "queued")?;
    let message = messages.get(run["userMessageId"].as_str()?)?;
    let mut characters = message["text"].as_str()?.chars();
    let text: String = characters.by_ref().take(limit).collect();
    Some(json!({
        "queuedRunId": run["id"],
        "text": text,
        "truncated": characters.next().is_some(),
    }))
}

async fn queued(services: &ThreadTools, scope: &McpInvocationScope, queue: &Queue) -> Answer {
    let threads = services.threads.as_ref();
    let thread_id = queue.thread_id.as_deref();
    if matches!(queue.action, "list" | "read") {
        let filter = ProjectionRecordFilter {
            run_statuses: Some(vec!["queued".to_owned()]),
            ..ProjectionRecordFilter::default()
        };
        let fields = [ProjectionRecordField::Runs];
        let (_, records) = read_thread(scope, threads, thread_id, &fields, filter).await?;
        let ids: Vec<String> = records
            .runs
            .iter()
            .filter_map(|run| run["userMessageId"].as_str().map(str::to_owned))
            .collect();
        let thread_id = text_of(&records.thread, "id");
        let messages = threads.get_messages_by_id(thread_id, &ids).await;
        let messages = messages.map_err(|error| not_read(&error))?;
        if queue.action == "read" {
            let run_id = needed(queue.queued_run_id.as_deref(), "queuedRunId")?;
            return queue_entry(&records.runs, &messages, run_id, 16_000)
                .ok_or_else(|| refused("invalid_request", "The queued message was not found."));
        }
        let projection = QueuedRunProjection {
            runs: records.runs.iter().filter_map(queued_run).collect(),
            messages: messages
                .iter()
                .map(|(id, message)| QueuedRunMessage {
                    id: id.clone(),
                    delegated_completion: message.get("delegatedCompletion").cloned(),
                })
                .collect(),
        };
        let runs = queued_runs_in_delivery_order(&projection);
        let cursor = usize::try_from(queue.cursor.unwrap_or(0)).unwrap_or(usize::MAX);
        let limit = usize::try_from(queue.limit.unwrap_or(20)).unwrap_or(usize::MAX);
        let end = cursor.saturating_add(limit);
        let items: Vec<Value> = runs
            .iter()
            .skip(cursor)
            .take(limit)
            .filter_map(|run| queue_entry(&records.runs, &messages, &run.id, 1000))
            .collect();
        let next_cursor = (end < runs.len()).then_some(end);
        return Ok(json!({ "items": items, "nextCursor": next_cursor }));
    }
    let run_id = needed(queue.queued_run_id.as_deref(), "queuedRunId")?;
    let mut command = match queue.action {
        "edit" => {
            let text = needed(queue.text.as_deref(), "text")?;
            json!({ "type": "queued-run.edit", "runId": run_id, "text": text })
        }
        "reorder" => {
            let before = needed(queue.before_run_id.as_ref(), "beforeRunId")?;
            json!({ "type": "queued-run.reorder", "runId": run_id, "beforeRunId": before })
        }
        "promote_to_steer" => {
            let target = needed(queue.target_run_id.as_deref(), "targetRunId")?;
            json!({
                "type": "queued-message.promote-to-steer",
                "queuedRunId": run_id,
                "targetRunId": target,
            })
        }
        _ => json!({ "type": "queued-run.cancel", "runId": run_id }),
    };
    let (_, records) = read(services, scope, thread_id, &[]).await?;
    command["commandId"] = json!(new_command_id());
    command["threadId"] = records.thread["id"].clone();
    if queue.action == "edit" {
        // An agent must not turn a person's queued message into a provider sign-out.
        let guarded = services
            .intake
            .with_queued_attachments_on_sign_out_text(command)
            .await;
        command = guarded.map_err(|error| match error {
            ThreadMessageIntakeError::MissingScope(_) => refused(
                "invalid_request",
                "A queued message cannot be edited into a provider sign-out.",
            ),
            ThreadMessageIntakeError::Dispatch(error) => failed(&error),
            error => not_read(&error),
        })?;
    }
    dispatch(threads, &command).await
}

#[cfg(test)]
#[path = "handlers_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
