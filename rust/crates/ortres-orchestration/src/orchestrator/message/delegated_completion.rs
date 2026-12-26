use crate::notification_mailbox::{self, is_undelivered_mailbox_steer};
use crate::orchestrator::message::DispatchMode;
use crate::orchestrator::prelude::*;

/// The records that `isUndeliveredMailboxSteer` reads about one message.
pub(crate) fn mailbox_of(
    projection: &ThreadRecords,
    message: &Value,
) -> Dispatched<notification_mailbox::OrchestrationV2ThreadProjection> {
    let run = find(&projection.runs, text(message, "runId"));
    let provider_turns = projection.provider_turns.iter();
    Ok(notification_mailbox::OrchestrationV2ThreadProjection {
        messages: vec![notification_mailbox_message(message)],
        runs: run
            .map(notification_mailbox_run)
            .transpose()?
            .into_iter()
            .collect(),
        provider_turns: provider_turns
            .map(|turn| notification_mailbox::OrchestrationV2ProviderTurn {
                run_attempt_id: text(turn, "runAttemptId").map(str::to_owned),
                ordinal: number(turn, "ordinal"),
                status: required(turn, "status").to_owned(),
            })
            .collect(),
    })
}

impl Orchestrator {
    /// O:7823–7864: the `delegatedCompletion` of the message, `{parentRunId, generation, taskIds}`.
    /// The command has one.
    pub(super) fn message_delegated_completion(
        &self,
        command: &Value,
        projection: &ThreadRecords,
        dispatch_mode: &DispatchMode,
    ) -> Dispatched<Value> {
        let requested = &command["delegatedCompletion"];
        if text(command, "createdBy") != Some("agent")
            || text(command, "creationSource") != Some("server")
            || *dispatch_mode != DispatchMode::QueueAfterActive
        {
            return Err(dispatch_error(
                command,
                "Delegated completion delivery must be a server-created queued message.",
            ));
        }
        let cohort = find(&projection.runs, text(requested, "parentRunId"))
            .map_or(&Value::Null, |run| &run["delegatedCompletion"]);
        let delivery = &cohort["delivery"];
        let message_id = required(command, "messageId");
        let was_delivered = match find(&projection.messages, Some(message_id)) {
            Some(message) if command.get("steerFollowUpOfRunId").is_none() => {
                !is_undelivered_mailbox_steer(&mailbox_of(projection, message)?, message_id)
            }
            _ => false,
        };
        if text(cohort, "disposition") != Some("open")
            || delivery.is_null()
            || delivery["generation"] != requested["generation"]
            || text(delivery, "messageId") != Some(message_id)
            || was_delivered
        {
            return Err(dispatch_error(
                command,
                "Delegated completion delivery is no longer dispatchable.",
            ));
        }
        Ok(json!({
            "parentRunId": requested["parentRunId"],
            "generation": delivery["generation"],
            "taskIds": delivery["taskIds"],
        }))
    }
}

#[cfg(test)]
pub(super) mod tests;
