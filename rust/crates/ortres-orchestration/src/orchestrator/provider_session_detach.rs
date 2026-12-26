use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchProviderSessionDetach`.
    pub(crate) async fn dispatch_provider_session_detach(
        &self,
        command: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let thread_id = required(command, "threadId");
        let projection = self
            .projection_store
            .get_thread_records(
                thread_id,
                &[ProjectionRecordField::ProviderSessions],
                ProjectionRecordFilter::default(),
            )
            .await
            .map_err(projection_error(thread_id))?;
        let session_id = required(command, "providerSessionId");
        let Some(session) = find(&projection.provider_sessions, Some(session_id)) else {
            return Err(dispatch_error(
                command,
                format!("Provider session {session_id} does not belong to thread {thread_id}."),
            ));
        };
        let now = self.now();
        let reason = text(command, "reason");
        let payload = spread(
            &json!({"providerSessionId": session["id"], "detachedAt": now}),
            optional("reason", reason),
        );
        self.emit(
            events,
            command,
            json!({
                "type": "provider-session.detached",
                "threadId": thread_id,
                "driver": session["driver"],
                "providerInstanceId": session["providerInstanceId"],
                "occurredAt": now,
                "payload": payload,
            }),
        );
        effects.push(PendingOrchestrationEffectV2 {
            id: format!(
                "effect:{}:provider-session.detach:{session_id}",
                command_id(command)
            ),
            command_id: command_id(command).to_owned(),
            thread_id: thread_id.to_owned(),
            request: OrchestrationEffectRequestV2::ProviderSessionDetach {
                provider_session_id: session_id.to_owned(),
                detail: reason.map(str::to_owned),
                revoke_mcp_credential: None,
            },
            available_at: None,
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests;
