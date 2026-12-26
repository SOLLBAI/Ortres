use super::prelude::*;
use crate::thread_deletion::plan_thread_deletion;

/// `command` as each side chat gets it.
pub(super) fn side_chat_command(command: &Value, thread_id: &str) -> Value {
    let command_id = format!("{}:side-chat:{thread_id}", command_id(command));
    spread(
        command,
        json!({"commandId": command_id, "threadId": thread_id}),
    )
}

impl Orchestrator {
    /// The `thread.delete` arm of `dispatchOnce`. The caller holds each side chat's lock, so none
    /// can commit after this plan.
    pub(super) async fn dispatch_thread_delete(
        &self,
        command: &Value,
        side_chat_ids: &[String],
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        use ProjectionRecordField as Field;
        let now = self.now();
        // Checked under the thread lock: a message sent since the client looked keeps the thread.
        if command["onlyIfUnused"] == true {
            let usage = self
                .load_projection_for_command(
                    command,
                    &[Field::Runs, Field::Messages],
                    ProjectionRecordFilter::default(),
                )
                .await?;
            if !usage.runs.is_empty() || !usage.messages.is_empty() {
                return Ok(());
            }
        }
        self.plan_deletion(command, command, &now, events, effects)
            .await?;
        for thread_id in side_chat_ids {
            let deletion = side_chat_command(command, thread_id);
            self.plan_deletion(command, &deletion, &now, events, effects)
                .await?;
        }
        Ok(())
    }

    /// `planDeletion(deletion)`.
    async fn plan_deletion(
        &self,
        command: &Value,
        deletion: &Value,
        now: &str,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        use ProjectionRecordField as Field;
        let projection = self
            .load_projection_for_command(
                deletion,
                &[
                    Field::Runs,
                    Field::Attempts,
                    Field::Nodes,
                    Field::RuntimeRequests,
                    Field::Subagents,
                    Field::ProviderSessions,
                    Field::ProviderThreads,
                ],
                ProjectionRecordFilter::default(),
            )
            .await?;
        let attachment_ids = self
            .projection_store
            .get_thread_attachment_ids(required(deletion, "threadId"))
            .await
            .map_err(map_dispatch_error(command))?;
        let plan = plan_thread_deletion(
            deletion,
            &projection_value(&projection),
            &attachment_ids,
            now,
            |thread_id, command_id| {
                let event = self.make_event(
                    &json!({"commandId": command_id}),
                    json!({"threadId": thread_id}),
                );
                Ok(required(&event, "id").to_owned())
            },
        )
        .map_err(map_dispatch_error(command))?;
        events.extend(plan.events);
        for effect in plan.effects {
            effects.push(serde_json::from_value(effect).map_err(map_dispatch_error(command))?);
        }
        Ok(())
    }
}
