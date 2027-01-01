//! `waitForThread`, `sendToThread` and `interruptThread`.

use std::sync::Arc;

use ortres_orchestration::orchestrator::{
    OrchestratorError, dispatch_mode_limit, user_facing_orchestrator_error_message,
    with_dispatch_mode_limit,
};
use ortres_orchestration::restart_background_note::{Run, run_outcome};
use ortres_orchestration::thread_management_service::{
    StopDelegatedTasksInput, ThreadManagement, ThreadManagementFailure,
    ThreadManagementInterruptInput, ThreadManagementInterruptResult, ThreadManagementSendInput,
    ThreadManagementSendMode, ThreadManagementWaitInput,
};
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Map, Value, json};

use super::inputs::{Arguments, boolean, client_request_id, optional, trimmed, trimmed_within};
use super::task_state::stable_operation_message_id;
use super::views::{object, or_null};
use super::{
    OrchestratorMcpError, OrchestratorMcpService, Result, ScopedThread, failure, field, link_for,
    orchestration_error, request_key, stable_command_id, text_of, thread_management_error,
    thread_management_failure, unset,
};
use crate::mcp::mcp_invocation_context::McpInvocationScope;
use crate::mcp::thread_access::assert_target_within_limits;

const DEFAULT_WAIT_TIMEOUT_MS: f64 = 30_000.0;
const MAX_WAIT_TIMEOUT_MS: f64 = 45_000.0;
const RUNNING_TASK_NEXT: &str = "Completion wakes this thread. Do not wait on it or poll it. Continue other work, and end your turn when none is left.";

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ThreadWaitInput {
    pub thread_id: String,
    pub run_id: Option<String>,
    pub timeout_ms: Option<f64>,
    pub until_delegated_work_settled: Option<bool>,
    pub until_output: Option<bool>,
}

impl ThreadWaitInput {
    pub fn decode(arguments: &Arguments) -> Option<Self> {
        Some(Self {
            thread_id: trimmed(arguments.get("threadId")?)?,
            run_id: optional(arguments, "runId", trimmed)?,
            timeout_ms: optional(arguments, "timeoutMs", Value::as_f64)?,
            until_delegated_work_settled: optional(
                arguments,
                "untilDelegatedWorkSettled",
                boolean,
            )?,
            until_output: optional(arguments, "untilOutput", boolean)?,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ThreadSendInput {
    pub thread_id: String,
    pub message: String,
    pub mode: Option<ThreadManagementSendMode>,
    pub fresh_context: Option<bool>,
    pub output_schema: Option<Map<String, Value>>,
    pub client_request_id: Option<String>,
}

fn send_mode(value: &Value) -> Option<ThreadManagementSendMode> {
    match value.as_str()? {
        "auto" => Some(ThreadManagementSendMode::Auto),
        "queue" => Some(ThreadManagementSendMode::Queue),
        "steer" => Some(ThreadManagementSendMode::Steer),
        "restart" => Some(ThreadManagementSendMode::Restart),
        _ => None,
    }
}

impl ThreadSendInput {
    pub fn decode(arguments: &Arguments) -> Option<Self> {
        Some(Self {
            thread_id: trimmed(arguments.get("threadId")?)?,
            message: trimmed_within(120_000)(arguments.get("message")?)?,
            mode: optional(arguments, "mode", send_mode)?,
            fresh_context: optional(arguments, "freshContext", boolean)?,
            output_schema: optional(arguments, "outputSchema", |value| {
                value.as_object().cloned()
            })?,
            client_request_id: client_request_id(arguments)?,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ThreadInterruptInput {
    pub thread_id: String,
    pub run_id: Option<String>,
    pub reason: Option<String>,
    pub stop: Option<bool>,
    pub client_request_id: Option<String>,
}

impl ThreadInterruptInput {
    pub fn decode(arguments: &Arguments) -> Option<Self> {
        Some(Self {
            thread_id: trimmed(arguments.get("threadId")?)?,
            run_id: optional(arguments, "runId", trimmed)?,
            reason: optional(arguments, "reason", |value| {
                let reason = value.as_str()?;
                (reason.encode_utf16().count() <= 2_000).then(|| reason.to_owned())
            })?,
            stop: optional(arguments, "stop", boolean)?,
            client_request_id: client_request_id(arguments)?,
        })
    }
}

/// `agentStopReason`.
fn agent_stop_reason(reason: Option<&str>) -> String {
    match reason {
        Some(reason) if !reason.is_empty() => format!("Stopped by an agent: {reason}"),
        _ => "Stopped by an agent".to_owned(),
    }
}

fn outcome(run: &Value) -> Result<String> {
    let run: Run = serde_json::from_value(run.clone())
        .map_err(|error| OrchestratorMcpError::Defect(error.to_string()))?;
    Ok(run_outcome(&run))
}

/// `userFacingDispatchErrorMessage(error) ?? errorMessage(error)`.
pub(super) fn dispatch_error_message(error: &OrchestratorError) -> String {
    user_facing_orchestrator_error_message(error).unwrap_or_else(|| error.to_string())
}

/// A failed write as `<prefix>: <why>`, or as the thread management error it is.
fn write_failure(prefix: &str, error: &ThreadManagementFailure) -> OrchestratorMcpError {
    match error {
        ThreadManagementFailure::Management(error) => thread_management_error(error),
        ThreadManagementFailure::Orchestrator(error) => failure(
            "orchestration_error",
            format!("{prefix}: {}", dispatch_error_message(error)),
        ),
        ThreadManagementFailure::Defect(_) => thread_management_failure(error),
    }
}

/// Runs a write of several steps to its end, also when the call is dropped. The task keeps the
/// caller's dispatch mode limit.
pub(super) async fn finish<T: Send + 'static>(
    write: impl Future<Output = Result<T>> + Send + 'static,
) -> Result<T> {
    let task = match dispatch_mode_limit() {
        Some(limit) => tokio::spawn(with_dispatch_mode_limit(limit, write)),
        None => tokio::spawn(write),
    };
    task.await
        .map_err(|error| OrchestratorMcpError::Defect(error.to_string()))?
}

/// Stops the thread as its Stop button does, and the tasks it delegated. Answers the run this stop
/// interrupted, from its own events, so a retry reports the same run.
async fn stop_thread(
    threads: Arc<ThreadManagement>,
    thread_id: String,
    command_id: String,
    reason: String,
) -> Result<Option<String>> {
    // The cause goes to the log; the caller learns only that the stop failed.
    let stop_failed = |error: ThreadManagementFailure| {
        tracing::warn!(
            thread_id,
            error = %error,
            "orchestrator-mcp.thread-stop-failed"
        );
        failure(
            "orchestration_error",
            format!("Unable to stop thread {thread_id}."),
        )
    };
    let command = json!({
        "type": "thread.stop",
        "commandId": command_id,
        "threadId": thread_id,
        "reason": reason,
    });
    let stopped = threads.dispatch(&command).await.map_err(stop_failed)?;
    // A retry with the same clientRequestId repeats only the stops that failed.
    threads
        .stop_delegated_tasks(StopDelegatedTasksInput {
            remote_dispatch: None,
            thread_id: &thread_id,
            command_id: &command_id,
            reason: Some(&reason),
        })
        .await
        .map_err(stop_failed)?;
    // Stop also holds queued runs and marks runs it could not interrupt, with no provider turn;
    // neither is the run it interrupted.
    let interrupted = stopped
        .stored_events
        .iter()
        .map(|stored| &stored["event"])
        .find(|event| {
            let payload = &event["payload"];
            (event["type"] == "run.updated" && payload["status"] == "interrupted")
                || (event["type"] == "turn-item.updated"
                    && payload["type"] == "run_interrupt_request"
                    && !payload["providerTurnId"].is_null())
        });
    Ok(interrupted
        .and_then(|event| field(event, "runId"))
        .map(str::to_owned))
}

impl OrchestratorMcpService {
    /// Loads a thread the caller may write to.
    async fn load_writable_thread(
        &self,
        scope: &McpInvocationScope,
        thread_id: &str,
    ) -> Result<ScopedThread> {
        let fields = [ProjectionRecordField::Runs];
        let loaded = self.load_scoped_thread(scope, thread_id, &fields).await?;
        self.assert_live_caller_for_other_thread(scope, loaded.parent.as_ref(), thread_id)
            .await?;
        assert_target_within_limits(loaded.limits, &loaded.target)?;
        Ok(loaded)
    }

    pub async fn send_to_thread(
        &self,
        scope: &McpInvocationScope,
        input: ThreadSendInput,
    ) -> Result<Value> {
        let ScopedThread { parent, target, .. } =
            self.load_writable_thread(scope, &input.thread_id).await?;
        let key = request_key(input.client_request_id.as_deref());
        let message_id = stable_operation_message_id(scope, &key, "thread-send");
        let link = link_for(scope, &input.thread_id, text_of(&target, "title"))?;
        let command_id = stable_command_id(scope, &key, "thread-send", None);
        let sender = parent
            .as_ref()
            .and_then(|parent| field(&parent.thread, "id"))
            .map(str::to_owned);
        // A linked environment's agent has no thread here; the link names it.
        let linked_sender = match (&parent, &scope.client) {
            (None, Some(client)) => client
                .sender_thread
                .as_ref()
                .map(serde_json::to_value)
                .transpose()
                .map_err(|error| OrchestratorMcpError::Defect(error.to_string()))?,
            _ => None,
        };
        let project_id = text_of(&target, "projectId").to_owned();
        let threads = Arc::clone(&self.threads);
        let thread_id = input.thread_id.clone();
        let sent_id = message_id.clone();
        let expected_message = input.message.clone();
        let result = finish(async move {
            let send = ThreadManagementSendInput {
                project_id: project_id.clone(),
                command_id,
                thread_id: thread_id.clone(),
                message_id: sent_id,
                scheduled_task_id: None,
                sender_thread_id: sender,
                linked_sender,
                text: input.message,
                attachments: Vec::new(),
                model_selection: None,
                mode: input.mode.unwrap_or(ThreadManagementSendMode::Auto),
                fresh_context: input.fresh_context == Some(true),
                output_schema: input.output_schema.map(Value::Object),
                created_by: "agent".to_owned(),
                creation_source: "mcp".to_owned(),
            };
            threads.send_to_thread(&send).await.map_err(|error| {
                write_failure(&format!("Unable to send to thread {thread_id}"), &error)
            })
        })
        .await?;
        if result.dispatch.replayed {
            let sent = result.dispatch.stored_events.iter().find_map(|stored| {
                let event = &stored["event"];
                (event["type"] == "message.updated" && event["payload"]["id"] == json!(message_id))
                    .then(|| event["payload"].clone())
            });
            if let Some(sent) = sent {
                let same_text = sent["text"].as_str() == Some(expected_message.as_str());
                let same_attachments = sent["attachments"].as_array().is_none_or(Vec::is_empty);
                if !same_text || !same_attachments {
                    return Err(failure(
                        "invalid_request",
                        format!(
                            "clientRequestId {} was already used for a different message, so this message was not sent. Use a new clientRequestId.",
                            input.client_request_id.as_deref().unwrap_or_default()
                        ),
                    ));
                }
            }
        }
        let mut shown = object([
            ("threadId", json!(input.thread_id)),
            ("link", json!(link)),
            ("messageId", json!(message_id)),
            ("runId", or_null(&result.run, "id")),
        ]);
        if let Some(task_id) = field(&result.run, "delegatedTaskId") {
            shown.insert("taskId".to_owned(), json!(task_id));
        }
        shown.insert("status".to_owned(), or_null(&result.run, "status"));
        shown.insert("delivery".to_owned(), json!(result.delivery.as_str()));
        Ok(Value::Object(shown))
    }

    pub async fn wait_for_thread(
        &self,
        scope: &McpInvocationScope,
        input: ThreadWaitInput,
    ) -> Result<Value> {
        let ScopedThread { parent, target, .. } = self
            .load_scoped_thread(scope, &input.thread_id, &[])
            .await?;
        let timeout = input
            .timeout_ms
            .unwrap_or(DEFAULT_WAIT_TIMEOUT_MS)
            .clamp(1.0, MAX_WAIT_TIMEOUT_MS);
        let wait = ThreadManagementWaitInput {
            project_id: text_of(&target, "projectId").to_owned(),
            thread_id: input.thread_id.clone(),
            run_id: input.run_id,
            timeout_ms: timeout as u64,
            until_delegated_work_settled: input.until_delegated_work_settled == Some(true),
            until_output: input.until_output == Some(true),
            until_input: true,
        };
        let result = self.threads.wait_for_thread(&wait).await;
        let result = result.map_err(|error| thread_management_error(&error))?;
        let run = result.run.as_ref();
        let status = match run {
            None => "idle".to_owned(),
            Some(run) => outcome(run)?,
        };
        let run_id = run.map_or(Value::Null, |run| or_null(run, "id"));
        // A task's first run carries no task id; the child's untagged runs continue that task
        // until it has a result.
        let forked = &target["forkedFrom"];
        let delegated = run.and_then(|run| field(run, "delegatedTaskId"));
        let task_id = delegated.or_else(|| {
            (forked["type"] == "node")
                .then(|| field(forked, "nodeId"))
                .flatten()
        });
        let mut linked_task = None;
        if let (Some(parent), Some(task_id)) = (&parent, task_id) {
            let parent_id = text_of(&parent.thread, "id");
            let tasks = self.load_tasks(parent_id, &[task_id.to_owned()]).await?;
            linked_task = tasks.into_iter().find(|task| {
                field(task, "id") == Some(task_id)
                    && task["origin"] == "app_owned"
                    && field(task, "threadId") == Some(parent_id)
                    && field(task, "childThreadId") == Some(&input.thread_id)
                    && task["completionDelivery"]["state"] != "disposed"
            });
        }
        let mut shown = object([
            ("threadId", json!(input.thread_id)),
            ("runId", run_id),
            ("status", json!(status)),
        ]);
        // A thread blocked on a question needs an answer before it can continue, so surface it
        // now instead of waiting out the run.
        if let Some(pending) = &result.pending_request_ids {
            shown.insert("timedOut".to_owned(), json!(true));
            shown.insert("needsInput".to_owned(), json!(true));
            shown.insert("pendingRequestIds".to_owned(), json!(pending));
            return Ok(Value::Object(shown));
        }
        let owned_task = result.timed_out
            && status != "waiting"
            && linked_task
                .as_ref()
                .is_some_and(|task| delegated.is_some() || unset(task, "result"));
        // A child waiting on a question or approval needs an answer, not a wake.
        let mut wakes_caller = owned_task;
        if owned_task {
            let fields = [ProjectionRecordField::RuntimeRequests];
            let records = self
                .threads
                .get_thread_records(&input.thread_id, &fields, ProjectionRecordFilter::default())
                .await
                .map_err(|error| orchestration_error(&error))?;
            wakes_caller = !records.runtime_requests.iter().any(|request| {
                request["status"] == "pending" && request["responseCapability"]["type"] == "live"
            });
        }
        shown.insert("timedOut".to_owned(), json!(result.timed_out));
        if wakes_caller {
            shown.insert("next".to_owned(), json!(RUNNING_TASK_NEXT));
        }
        if let Some(result_run) = &result.result_run {
            shown.insert(
                "resultRun".to_owned(),
                json!({ "runId": result_run["id"], "status": outcome(result_run)? }),
            );
        }
        if let Some(value) = run.and_then(|run| run.get("output")?.get("value")) {
            shown.insert("output".to_owned(), value.clone());
        }
        Ok(Value::Object(shown))
    }

    pub async fn interrupt_thread(
        &self,
        scope: &McpInvocationScope,
        input: ThreadInterruptInput,
    ) -> Result<Value> {
        let ScopedThread { target, .. } =
            self.load_writable_thread(scope, &input.thread_id).await?;
        let key = request_key(input.client_request_id.as_deref());
        let reason = agent_stop_reason(input.reason.as_deref());
        let threads = Arc::clone(&self.threads);
        let thread_id = input.thread_id.clone();
        let answer = |run_id: Value, status: Value| json!({ "threadId": input.thread_id, "runId": run_id, "status": status });
        // A peer from before `stop` drops it when decoding, so it interrupts the run instead.
        if input.stop == Some(true) {
            let command_id = stable_command_id(scope, &key, "thread-stop", None);
            let interrupted = finish(stop_thread(threads, thread_id, command_id, reason)).await?;
            let status = if interrupted.is_some() {
                "interrupt_requested"
            } else {
                "no_active_run"
            };
            return Ok(answer(json!(interrupted), json!(status)));
        }
        let interrupt = ThreadManagementInterruptInput {
            project_id: text_of(&target, "projectId").to_owned(),
            command_id: stable_command_id(scope, &key, "thread-interrupt", None),
            thread_id: thread_id.clone(),
            run_id: input.run_id.clone(),
            reason: Some(reason),
        };
        let result = finish(async move {
            threads.interrupt_thread(&interrupt).await.map_err(|error| {
                write_failure(&format!("Unable to interrupt thread {thread_id}"), &error)
            })
        })
        .await?;
        Ok(match result {
            ThreadManagementInterruptResult::NoActiveRun => {
                answer(Value::Null, json!("no_active_run"))
            }
            ThreadManagementInterruptResult::AlreadyTerminal { run } => {
                answer(or_null(&run, "id"), or_null(&run, "status"))
            }
            ThreadManagementInterruptResult::InterruptRequested { run, .. } => {
                answer(or_null(&run, "id"), json!("interrupt_requested"))
            }
        })
    }
}
