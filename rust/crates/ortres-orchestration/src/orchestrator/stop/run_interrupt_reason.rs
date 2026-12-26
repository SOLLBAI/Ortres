use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `runInterruptReason`: the message of the run's stop request, one of this command first.
    pub(crate) async fn run_interrupt_reason(
        &self,
        command: &Value,
        events: &Events,
        run_id: &str,
    ) -> Dispatched<Option<String>> {
        let is_request = |item: &Value| {
            text(item, "runId") == Some(run_id)
                && text(item, "type") == Some("run_interrupt_request")
        };
        let message = |item: &Value| text(item, "message").map(str::to_owned);
        let pending = events
            .iter()
            .filter(|event| text(event, "type") == Some("turn-item.updated"))
            .map(|event| &event["payload"])
            .rfind(|item| is_request(item));
        if let Some(pending) = pending {
            return Ok(message(pending));
        }
        let records = self
            .projection_store
            .get_thread_records(
                thread_id(command),
                &[ProjectionRecordField::TurnItems],
                ProjectionRecordFilter {
                    turn_item_types: strings(&["run_interrupt_request"]),
                    turn_item_run_ids: Some(vec![Some(run_id.to_owned())]),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await
            .map_err(map_dispatch_error(command))?;
        let request = records.turn_items.iter().find(|item| is_request(item));
        Ok(request.and_then(message))
    }
}
