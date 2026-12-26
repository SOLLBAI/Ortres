use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `closePendingLinkRequests`.
    pub(crate) async fn close_pending_link_requests(
        &self,
        command: &Value,
        events: &mut Events,
        thread_id: &str,
        now: &str,
    ) -> Dispatched {
        let records = self
            .projection_store
            .get_thread_records(
                thread_id,
                &[ProjectionRecordField::TurnItems],
                ProjectionRecordFilter {
                    turn_item_types: strings(&["link_request"]),
                    turn_item_statuses: strings(&["waiting"]),
                    message_roles: strings(&[]),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await
            .map_err(map_dispatch_error(command))?;
        for item in &records.turn_items {
            if text(item, "type") != Some("link_request")
                || text(item, "linkStatus") != Some("pending")
            {
                continue;
            }
            let mut event = json!({"type": "turn-item.updated", "threadId": thread_id});
            for field in ["runId", "nodeId"] {
                if !item[field].is_null() {
                    event[field] = item[field].clone();
                }
            }
            let cancelled = json!({
                "status": "cancelled",
                "linkStatus": "cancelled",
                "completedAt": now,
                "updatedAt": now,
            });
            self.emit(
                events,
                command,
                spread(
                    &event,
                    json!({"occurredAt": now, "payload": spread(item, cancelled)}),
                ),
            );
        }
        Ok(())
    }
}
