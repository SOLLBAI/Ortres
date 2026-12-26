use ortres_store::control_reads::ControlReadError;

use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `onlyMaintenanceHistory`: the recent runs of a compacted thread can hold only a `/compact`
    /// while an older prompt exists, so when every loaded prompt is one, every user message is
    /// checked.
    async fn only_maintenance_history(
        &self,
        command: &Value,
        projection: &ThreadRecords,
    ) -> Dispatched<bool> {
        let user_messages = || {
            projection
                .messages
                .iter()
                .filter(|message| text(message, "role") == Some("user"))
        };
        let prompts = projection
            .turn_items
            .iter()
            .filter(|item| text(item, "type") == Some("user_message"));
        if !user_messages()
            .chain(prompts)
            .all(is_native_maintenance_command)
        {
            return Ok(false);
        }
        let stored = self
            .projection_store
            .get_thread_records(
                required(command, "threadId"),
                &[ProjectionRecordField::Messages],
                ProjectionRecordFilter {
                    message_roles: strings(&["user"]),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await;
        let stored = match stored {
            Ok(records) => records.messages,
            // A thread this command creates has no stored messages yet.
            Err(ControlReadError::ThreadNotFound(_)) => Vec::new(),
            Err(cause) => return Err(map_dispatch_error(command)(cause)),
        };
        let mut all = stored.iter().chain(user_messages()).peekable();
        Ok(all.peek().is_some() && all.all(is_native_maintenance_command))
    }

    /// O:7606–7658: seeds the title of an untitled thread from its first message, and asks for a
    /// better one.
    pub(super) async fn seed_thread_title(
        &self,
        command: &Value,
        projection: ThreadRecords,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched<ThreadRecords> {
        let thread_id = required(command, "threadId");
        let title_seed = text(command, "titleSeed");
        // A thread named before its first message (for example by an MCP launch that tracks an
        // issue) keeps that name instead of a title generated from a terse prompt such as "work on
        // this".
        let seeds_untitled_thread = title_seed.is_some()
            && self
                .projection_store
                .get_message_count(thread_id)
                .await
                .map_err(map_dispatch_error(command))?
                == 0
            && !has_title_set_before_first_message(&projection.thread, title_seed);
        if is_native_maintenance_command(command) {
            return Ok(projection);
        }
        let retitles = seeds_untitled_thread
            || (text(command, "createdBy") == Some("user")
                // A draft opened by `/compact` is titled after it, so only a chosen title stays.
                && projection.thread["titleRenamed"] != true
                && self.only_maintenance_history(command, &projection).await?);
        if !retitles {
            return Ok(projection);
        }
        let now = self.now();
        let thread = spread(
            &projection.thread,
            json!({
                "title": title_seed.unwrap_or(required(&projection.thread, "title")),
                "titleRegeneration": {"requestId": command_id(command), "startedAt": now},
                "updatedAt": now,
            }),
        );
        let event = json!({
            "type": "thread.metadata-updated",
            "threadId": thread_id,
            "providerInstanceId": thread["providerInstanceId"],
            "occurredAt": now,
            "payload": thread,
        });
        effects.push(pending_thread_title_generation_effect(
            command_id(command),
            thread_id,
            json!({"type": "initial", "messageId": command["messageId"]}),
        ));
        Ok(self.emit_and_apply(command, events, projection, event))
    }
}
