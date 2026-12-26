use super::prelude::*;

impl Orchestrator {
    /// `dispatchThreadCreate`.
    pub(crate) async fn dispatch_thread_create(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched {
        let thread_id = required(command, "threadId");
        // Tombstones reserve their ids too; recreating one would overwrite its history.
        if self.find_thread(thread_id).await?.is_some() {
            return Err(OrchestratorError::ThreadAlreadyExists {
                command_id: command_id(command).to_owned(),
                thread_id: thread_id.to_owned(),
            });
        }
        let planned = crate::thread_create::plan(command, &self.now(), || {
            let event = self.make_event(command, json!({"threadId": thread_id}));
            Ok(required(&event, "id").to_owned())
        })
        .map_err(map_dispatch_error(command))?;
        events.extend(planned.events);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
