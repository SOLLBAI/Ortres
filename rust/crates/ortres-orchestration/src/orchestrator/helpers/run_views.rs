//! One run as each module that declares its own `Run` reads it.

use ortres_store::thread_records::records::ThreadRecords;
use serde_json::Value;

use super::values::{number, text};
use crate::checkpoint_capture_service;
use crate::command_policy::{self, RunStatus};
use crate::event_sink::write_effect::WriteCause;
use crate::model_switch;
use crate::notification_mailbox;
use crate::orchestrator::errors::OrchestratorError;
use crate::queued_run_order::{QueuedRun, QueuedRunMessage, QueuedRunProjection};
use crate::restart_background_note;
use crate::run_interrupt_result;

fn undecodable(run: &Value, cause: WriteCause) -> OrchestratorError {
    OrchestratorError::Projection {
        thread_id: text(run, "threadId").unwrap_or_default().to_owned(),
        cause: Some(cause),
    }
}

fn required(run: &Value, key: &str) -> Result<String, OrchestratorError> {
    text(run, key)
        .map(str::to_owned)
        .ok_or_else(|| undecodable(run, format!("Missing or invalid {key} in a run.").into()))
}

fn ordinal(run: &Value) -> Result<i64, OrchestratorError> {
    run.get("ordinal")
        .and_then(Value::as_i64)
        .ok_or_else(|| undecodable(run, "Missing or invalid ordinal in a run.".into()))
}

fn optional(run: &Value, key: &str) -> Option<String> {
    text(run, key).map(str::to_owned)
}

pub fn model_switch_run(run: &Value) -> Result<model_switch::Run, OrchestratorError> {
    Ok(model_switch::Run {
        id: required(run, "id")?,
        ordinal: ordinal(run)?,
        status: required(run, "status")?,
        completed_at: optional(run, "completedAt"),
        context_handoff_id: optional(run, "contextHandoffId"),
        user_message_id: required(run, "userMessageId")?,
        model_selection: serde_json::from_value(run["modelSelection"].clone())
            .map_err(|error| undecodable(run, Box::new(error)))?,
        started_at: optional(run, "startedAt"),
    })
}

pub fn queued_run(run: &Value) -> Result<QueuedRun, OrchestratorError> {
    Ok(QueuedRun {
        id: required(run, "id")?,
        ordinal: ordinal(run)?,
        queue_position: run.get("queuePosition").and_then(Value::as_i64),
        requested_at_ms: super::values::millis(run, "requestedAt"),
        status: required(run, "status")?,
        user_message_id: required(run, "userMessageId")?,
    })
}

/// The `Pick<…, "runs" | "messages">` that `QueuedRunOrder.ts` takes.
pub fn queued_run_projection(
    projection: &ThreadRecords,
) -> Result<QueuedRunProjection, OrchestratorError> {
    Ok(QueuedRunProjection {
        runs: projection
            .runs
            .iter()
            .map(queued_run)
            .collect::<Result<_, _>>()?,
        messages: projection
            .messages
            .iter()
            .map(|message| QueuedRunMessage {
                id: text(message, "id").unwrap_or_default().to_owned(),
                delegated_completion: message.get("delegatedCompletion").cloned(),
            })
            .collect(),
    })
}

pub fn notification_mailbox_run(
    run: &Value,
) -> Result<notification_mailbox::OrchestrationV2Run, OrchestratorError> {
    Ok(notification_mailbox::OrchestrationV2Run {
        id: required(run, "id")?,
        user_message_id: required(run, "userMessageId")?,
        status: required(run, "status")?,
        active_attempt_id: optional(run, "activeAttemptId"),
    })
}

pub fn run_interrupt_result_run(
    run: &Value,
) -> Result<run_interrupt_result::OrchestrationV2Run, OrchestratorError> {
    Ok(run_interrupt_result::OrchestrationV2Run {
        id: required(run, "id")?,
        thread_id: required(run, "threadId")?,
        ordinal: number(run, "ordinal"),
    })
}

pub fn command_policy_run(
    run: &Value,
) -> Result<command_policy::OrchestrationV2Run, OrchestratorError> {
    let status: RunStatus = serde_json::from_value(run["status"].clone())
        .map_err(|error| undecodable(run, Box::new(error)))?;
    Ok(command_policy::OrchestrationV2Run {
        id: required(run, "id")?,
        status,
        provider_thread_id: optional(run, "providerThreadId"),
        active_attempt_id: optional(run, "activeAttemptId"),
        user_message_id: optional(run, "userMessageId"),
        ordinal: ordinal(run)?,
        started_at: optional(run, "startedAt"),
        completed_at: optional(run, "completedAt"),
    })
}

pub fn restart_background_note_run(
    run: &Value,
) -> Result<restart_background_note::Run, OrchestratorError> {
    serde_json::from_value(run.clone()).map_err(|error| undecodable(run, Box::new(error)))
}

/// A turn without an attempt is one of a run without one: `null === null`.
pub fn provider_turn_state(turn: &Value) -> restart_background_note::ProviderTurnState {
    restart_background_note::ProviderTurnState {
        run_attempt_id: optional(turn, "runAttemptId"),
        provider_thread_id: optional(turn, "providerThreadId"),
        status: optional(turn, "status").unwrap_or_default(),
        prompt_dropped: !super::is_delivered_provider_turn(turn),
    }
}

pub fn checkpoint_capture_run(
    run: &Value,
) -> Result<checkpoint_capture_service::Run, OrchestratorError> {
    serde_json::from_value(run.clone()).map_err(|error| undecodable(run, Box::new(error)))
}

/// The fields of a message that the mailbox checks read. Messages decode with every field, so a
/// missing one only fails the check.
pub fn notification_mailbox_message(
    message: &Value,
) -> notification_mailbox::OrchestrationV2ConversationMessage {
    let string = |key| optional(message, key).unwrap_or_default();
    notification_mailbox::OrchestrationV2ConversationMessage {
        id: string("id"),
        run_id: optional(message, "runId"),
        created_by: string("createdBy"),
        creation_source: string("creationSource"),
        notification: message.get("notification").cloned(),
        delegated_completion: message.get("delegatedCompletion").cloned(),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    fn run() -> Value {
        json!({
            "id": "run", "threadId": "thread", "ordinal": 2, "status": "queued",
            "providerInstanceId": "codex", "userMessageId": "message", "queuePosition": 1,
            "modelSelection": {"instanceId": "codex", "model": "gpt"},
            "requestedAt": "1970-01-01T00:00:01.000Z", "startedAt": null, "completedAt": null,
            "activeAttemptId": null, "rootNodeId": null, "providerThreadId": null,
            "checkpointId": null,
        })
    }

    #[test]
    fn every_view_reads_the_same_run() {
        let run = run();
        assert_eq!(model_switch_run(&run).unwrap().model_selection.model, "gpt");
        assert_eq!(queued_run(&run).unwrap().requested_at_ms, 1000);
        assert_eq!(notification_mailbox_run(&run).unwrap().status, "queued");
        assert_eq!(run_interrupt_result_run(&run).unwrap().thread_id, "thread");
        assert_eq!(command_policy_run(&run).unwrap().status, RunStatus::Queued);
        assert_eq!(restart_background_note_run(&run).unwrap().ordinal, 2);
        assert_eq!(checkpoint_capture_run(&run).unwrap().thread_id, "thread");
    }

    #[test]
    fn a_run_without_its_message_is_refused_for_its_thread() {
        let mut run = run();
        run.as_object_mut().unwrap().remove("userMessageId");
        let error = queued_run(&run).expect_err("refused");
        assert_eq!(
            error.to_string(),
            "Failed to load orchestration projection for thread thread."
        );
    }
}
