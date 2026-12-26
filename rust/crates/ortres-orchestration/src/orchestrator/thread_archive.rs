use super::prelude::*;
use super::thread_delete::side_chat_command;

impl Orchestrator {
    async fn archived_at(&self, thread_id: &str) -> Dispatched<Value> {
        let thread = self.find_thread(thread_id).await?;
        Ok(thread.map_or(Value::Null, |thread| thread["archivedAt"].clone()))
    }

    /// The `thread.archive` and `thread.unarchive` arm of `dispatchOnce`: the parent, and then the
    /// side chats that follow it.
    pub(super) async fn dispatch_thread_archive(
        &self,
        command: &Value,
        side_chat_ids: &[String],
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let archives = command_type(command) == "thread.archive";
        let parent = json!({"at": self.archived_at(required(command, "threadId")).await?});
        self.dispatch_thread_mutation(command, events, effects)
            .await?;
        // Unarchive restores the side chats this parent's archive took, not ones archived before
        // it.
        for thread_id in side_chat_ids {
            let side_chat = json!({"at": self.archived_at(thread_id).await?});
            let follows = if archives {
                side_chat["at"].is_null()
            } else {
                !side_chat["at"].is_null()
                    && !parent["at"].is_null()
                    && millis(&side_chat, "at") >= millis(&parent, "at")
            };
            if !follows {
                continue;
            }
            // Archive refuses a side chat still waiting on delegated tasks, so it stays active.
            if archives {
                let records = self
                    .projection_store
                    .get_thread_records(
                        thread_id,
                        &[ProjectionRecordField::Subagents],
                        ProjectionRecordFilter::default(),
                    )
                    .await
                    .map_err(map_dispatch_error(command))?;
                if has_running_delegated_tasks(&records.subagents) {
                    continue;
                }
            }
            let mutation = side_chat_command(command, thread_id);
            self.dispatch_thread_mutation(&mutation, events, effects)
                .await?;
        }
        Ok(())
    }
}
