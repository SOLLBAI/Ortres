use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchCheckpointRollbackFail`: shows on the thread why its current rollback failed.
    pub(crate) async fn dispatch_checkpoint_rollback_fail(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched {
        let thread_id = required(command, "threadId");
        let request_id = required(command, "requestId");
        let thread = self
            .projection_store
            .get_thread(thread_id)
            .await
            .map_err(map_dispatch_error(command))?;
        if !thread["deletedAt"].is_null() {
            return Ok(());
        }
        if text(&thread, "rollbackRequestId") != Some(request_id) {
            return Err(dispatch_error(
                command,
                format!("Rollback {request_id} is no longer the thread's current rollback."),
            ));
        }
        let now = self.now();
        let failed = json!({
            "rollbackFailure": {"requestId": request_id, "message": command["message"]},
            "updatedAt": now,
        });
        self.emit(
            events,
            command,
            json!({
                "type": "thread.metadata-updated",
                "threadId": thread_id,
                "providerInstanceId": thread["providerInstanceId"],
                "occurredAt": now,
                "payload": spread(&thread, failed),
            }),
        );
        Ok(())
    }
}
