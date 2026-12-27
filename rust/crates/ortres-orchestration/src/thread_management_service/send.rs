//! `sendToThread`.

use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Value, json};

use super::errors::{ThreadManagementError, ThreadManagementFailure};
use super::reads::ProjectThread;
use super::runs::latest_steerable_run;
use super::{
    OrchestratorV2DispatchResult, ThreadManagement, ThreadManagementOrchestrator,
    ThreadManagementSendMode, ThreadRecords,
};
use crate::orchestrator::prelude::{
    find, optional, output_request_problem, required, spread, strings, text,
};

/// `ThreadManagementSendInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct ThreadManagementSendInput {
    pub project_id: String,
    pub command_id: String,
    pub thread_id: String,
    pub message_id: String,
    pub scheduled_task_id: Option<String>,
    pub sender_thread_id: Option<String>,
    /// `OrchestrationV2LinkedSender`.
    pub linked_sender: Option<Value>,
    pub text: String,
    pub attachments: Vec<Value>,
    pub model_selection: Option<Value>,
    pub mode: ThreadManagementSendMode,
    /// Start a new provider session; the orchestrator queues it instead of steering.
    pub fresh_context: bool,
    /// Ask the run for a result as data matching this JSON Schema; it is queued, never steered.
    pub output_schema: Option<Value>,
    pub created_by: String,
    pub creation_source: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendDelivery {
    Started,
    Queued,
    Steered,
    Restarted,
}

impl SendDelivery {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Started => "started",
            Self::Queued => "queued",
            Self::Steered => "steered",
            Self::Restarted => "restarted",
        }
    }
}

/// `ThreadManagementSendResult`.
#[derive(Debug)]
pub struct ThreadManagementSendResult {
    pub dispatch: OrchestratorV2DispatchResult,
    /// Its thread, runs, sent message and user message items.
    pub projection: ThreadRecords,
    pub message: Value,
    pub run: Value,
    pub turn_item: Option<Value>,
    pub delivery: SendDelivery,
}

impl<O: ThreadManagementOrchestrator> ThreadManagement<O> {
    /// `sendToThread`.
    pub async fn send_to_thread(
        &self,
        input: &ThreadManagementSendInput,
    ) -> Result<ThreadManagementSendResult, ThreadManagementFailure> {
        use ThreadManagementSendMode as Mode;

        let thread_id = &input.thread_id;
        let thread = ProjectThread {
            project_id: &input.project_id,
            thread_id,
        };
        let target = self
            .get_project_thread_records(
                thread,
                &[
                    ProjectionRecordField::Runs,
                    ProjectionRecordField::ProviderTurns,
                ],
                ProjectionRecordFilter::default(),
            )
            .await?;
        if !target.thread["archivedAt"].is_null() {
            return Err(ThreadManagementError::ThreadArchived {
                thread_id: thread_id.clone(),
            }
            .into());
        }
        if let Some(schema) = &input.output_schema {
            let message = json!({ "text": input.text, "attachments": input.attachments });
            let compile = |schema: &Value| self.services.output_schemas.compile(schema);
            if let Some(problem) = output_request_problem(schema, &message, compile) {
                return Err(ThreadManagementError::RunOutputRejected {
                    thread_id: thread_id.clone(),
                    problem,
                    cause: None,
                }
                .into());
            }
        }
        let steerable_run = latest_steerable_run(&target.runs, &target.provider_turns);
        // A fresh send, or one that asks for a result, never joins a running turn.
        let mode = match input.mode {
            Mode::Steer | Mode::Restart if input.fresh_context || input.output_schema.is_some() => {
                Mode::Queue
            }
            mode => mode,
        };
        let explicit_steer = matches!(mode, Mode::Steer | Mode::Restart);
        let missing_steering_target = explicit_steer && steerable_run.is_none();
        // A command receipt outlives its target turn. Dispatch validates and replays it.
        if missing_steering_target && !self.has_receipt(&input.command_id).await {
            return Err(ThreadManagementError::NoSteerableRun {
                thread_id: thread_id.clone(),
                mode,
            }
            .into());
        }

        let joined = steerable_run.filter(|_| explicit_steer || mode == Mode::Auto);
        let dispatch_mode = match (joined, mode) {
            (Some(run), Mode::Restart) => {
                json!({ "type": "restart_active", "targetRunId": run["id"] })
            }
            (Some(run), _) => json!({ "type": "steer_active", "targetRunId": run["id"] }),
            (None, Mode::Queue) => json!({ "type": "queue_after_active" }),
            (None, _) => json!({ "type": "start_immediately" }),
        };

        // Turn start would fail on its own after the send reported success; a replay keeps its
        // answer. A live steer and a receipt replay without a target turn need no workspace.
        if !missing_steering_target
            && text(&dispatch_mode, "type") != Some("steer_active")
            && let Err(cause) = self.services.worktree_restore.restore(&target.thread).await
            && !self.has_receipt(&input.command_id).await
        {
            return Err(ThreadManagementError::WorktreeRestore {
                thread_id: thread_id.clone(),
                cause,
            }
            .into());
        }

        let mut command = json!({
            "type": "message.dispatch",
            "commandId": input.command_id,
            "threadId": thread_id,
            "messageId": input.message_id,
        });
        for fields in [
            optional("scheduledTaskId", input.scheduled_task_id.clone()),
            optional("senderThreadId", input.sender_thread_id.clone()),
            optional("linkedSender", input.linked_sender.clone()),
            json!({ "text": input.text, "attachments": input.attachments }),
            optional("modelSelection", input.model_selection.clone()),
            optional("freshContext", input.fresh_context.then_some(true)),
            optional("outputSchema", input.output_schema.clone()),
            json!({ "dispatchMode": dispatch_mode }),
            optional("deliveryIntent", (mode == Mode::Auto).then_some("auto")),
            json!({ "createdBy": input.created_by, "creationSource": input.creation_source }),
        ] {
            command = spread(&command, fields);
        }
        let dispatched = self.dispatch(&command).await?;
        let projection = self
            .get_project_thread_records(
                thread,
                &[
                    ProjectionRecordField::Runs,
                    ProjectionRecordField::Messages,
                    ProjectionRecordField::TurnItems,
                ],
                ProjectionRecordFilter {
                    message_ids: strings(&[&input.message_id]),
                    turn_item_types: strings(&["user_message"]),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await?;
        let message = find(&projection.messages, Some(&input.message_id)).cloned();
        let run = message
            .as_ref()
            .and_then(|message| find(&projection.runs, text(message, "runId")))
            .cloned();
        let turn_item = projection
            .turn_items
            .iter()
            .find(|item| {
                text(item, "type") == Some("user_message")
                    && text(item, "messageId") == Some(input.message_id.as_str())
            })
            .cloned();
        let (Some(message), Some(run)) = (message, run) else {
            return Err(durable_run_projection_error(input));
        };
        if turn_item.is_none() && text(&run, "status") != Some("queued") {
            return Err(durable_run_projection_error(input));
        }
        // A provider without interrupt-and-restart stops the turn and runs the restart as the next
        // turn. Read from this command's own events, so a replay agrees.
        let restarted_as_next_turn = mode == Mode::Restart
            && dispatched.stored_events.iter().any(|stored| {
                let event = &stored["event"];
                text(event, "type") == Some("turn-item.updated")
                    && text(&event["payload"], "type") == Some("run_interrupt_request")
                    && event["payload"]["runId"] != run["id"]
            });
        let input_intent = turn_item.as_ref().map(|item| required(item, "inputIntent"));
        let delivery = match input_intent {
            _ if restarted_as_next_turn => SendDelivery::Restarted,
            None | Some("queued_turn") => SendDelivery::Queued,
            Some("turn_start") => SendDelivery::Started,
            Some(_) if mode == Mode::Restart => SendDelivery::Restarted,
            Some(_) => SendDelivery::Steered,
        };
        Ok(ThreadManagementSendResult {
            dispatch: dispatched,
            projection,
            message,
            run,
            turn_item,
            delivery,
        })
    }
}

fn durable_run_projection_error(input: &ThreadManagementSendInput) -> ThreadManagementFailure {
    ThreadManagementError::DurableRunProjection {
        thread_id: input.thread_id.clone(),
        message_id: input.message_id.clone(),
    }
    .into()
}
