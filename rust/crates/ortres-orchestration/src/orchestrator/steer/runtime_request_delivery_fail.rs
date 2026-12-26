use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchRuntimeRequestDeliveryFail`.
    ///
    /// Respond resolves the request before delivery, and a failed delivery cannot tell whether the
    /// provider is still waiting, so the answer stays recorded and the timeline shows the failure
    /// instead of a run spinning with no question.
    pub(crate) async fn dispatch_runtime_request_delivery_fail(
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
        let context = self
            .projection_store
            .get_runtime_response_context(thread_id, request_id)
            .await
            .map_err(map_dispatch_error(command))?;
        let Some(node) = context.node else {
            return Ok(());
        };
        let now = self.now();
        let provider_instance_id = thread["providerInstanceId"].clone();
        let ordinal = self
            .next_turn_item_ordinal(&ThreadRecords {
                thread,
                ..ThreadRecords::default()
            })
            .await?;
        let event = json!({
            "type": "turn-item.updated",
            "threadId": thread_id,
            "nodeId": node["id"],
            "providerInstanceId": provider_instance_id,
            "occurredAt": now,
            "payload": {
                "id": format!("turn-item:runtime-request-delivery-failure:{request_id}"),
                "threadId": thread_id,
                "runId": node["runId"],
                "nodeId": node["id"],
                "providerThreadId": node["providerThreadId"],
                "providerTurnId": node["providerTurnId"],
                "nativeItemRef": null,
                "parentItemId": null,
                "ordinal": ordinal,
                "status": "failed",
                "title": "Answer delivery not confirmed",
                "startedAt": now,
                "completedAt": now,
                "updatedAt": now,
                "type": "error",
                "failure": {
                    "class": "transport_error",
                    "message": RUNTIME_REQUEST_DELIVERY_FAILED_MESSAGE,
                    "code": null,
                    "retryable": null,
                },
            },
        });
        let run_id = optional("runId", text(&node, "runId"));
        self.emit(events, command, spread(&event, run_id));
        Ok(())
    }
}

#[cfg(test)]
mod tests;
