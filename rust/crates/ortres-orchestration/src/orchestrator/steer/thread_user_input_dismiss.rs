use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchThreadUserInputDismiss`.
    pub(crate) async fn dispatch_thread_user_input_dismiss(
        &self,
        command: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let thread_id = required(command, "threadId");
        let request = self
            .projection_store
            .get_runtime_request(thread_id, required(command, "requestId"))
            .await
            .map_err(projection_error(thread_id))?
            .filter(|request| text(request, "status") == Some("pending"));
        let Some(request) = request else {
            return Err(dispatch_error(
                command,
                "This question has already been answered.",
            ));
        };
        if text(&request, "kind") != Some("user_input")
            || text(&request["responseCapability"], "type") != Some("message")
        {
            return Err(dispatch_error(
                command,
                "This question needs an answer. Answer it or stop the turn.",
            ));
        }
        let respond = json!({
            "type": "runtime-request.respond",
            "commandId": command["commandId"],
            "threadId": command["threadId"],
            "requestId": command["requestId"],
            "decision": "cancel",
        });
        self.dispatch_runtime_request_respond(&respond, events, effects)
            .await
    }
}

#[cfg(test)]
mod tests;
