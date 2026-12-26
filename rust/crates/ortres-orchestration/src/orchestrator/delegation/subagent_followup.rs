use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `recordSubagentFollowup`: a message that starts a turn of a subagent this app owns gives
    /// its parent a task. `command` is the `message.dispatch` that `events` answer.
    pub(crate) async fn record_subagent_followup(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched {
        if !may_start_subagent_followup(command) {
            return Ok(());
        }
        let message = events
            .iter()
            .rfind(|event| {
                text(event, "type") == Some("message.updated")
                    && event["payload"]["id"] == command["messageId"]
            })
            .map(|event| event["payload"].clone());
        let Some(message) = message.filter(|message| !message["runId"].is_null()) else {
            return Ok(());
        };
        let run_id = &message["runId"];
        // Only new attempts can own tasks; steers join an existing snapshot that cannot settle
        // newly bound tasks.
        let starts_attempt = events.iter().any(|event| match text(event, "type") {
            Some("run.created") => &event["payload"]["id"] == run_id,
            Some("run-attempt.created") => &event["payload"]["runId"] == run_id,
            _ => false,
        });
        if !starts_attempt {
            return Ok(());
        }
        let thread_id = required(command, "threadId");
        let child = self
            .projection_store
            .get_thread(thread_id)
            .await
            .map_err(projection_error(thread_id))?;
        let Some(parent_thread_id) = text(&child["lineage"], "parentThreadId") else {
            return Ok(());
        };
        // A send with no sender thread comes from a client acting for the owner, like a user send.
        let from_another_thread = command.get("notification").is_none()
            && text(command, "createdBy") != Some("user")
            && command.get("usageLimitContinuationOfRunId").is_none()
            && text(command, "senderThreadId").is_some_and(|sender| sender != parent_thread_id);
        if text(&child["lineage"], "relationshipToParent") != Some("subagent")
            || from_another_thread
        {
            return Ok(());
        }
        self.record_followup(command, &child, &message, events)
            .await
    }

    /// The rest of `recordSubagentFollowup`, for the subagent thread `child`.
    async fn record_followup(
        &self,
        command: &Value,
        child: &Value,
        message: &Value,
        events: &mut Events,
    ) -> Dispatched {
        let _ = (child, message, events);
        Err(unported(command, "recordSubagentFollowup"))
    }
}
