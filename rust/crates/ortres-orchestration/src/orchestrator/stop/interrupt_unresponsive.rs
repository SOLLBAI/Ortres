use ortres_store::thread_records::records::ProjectionProviderControlTarget;

use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchInterruptUnresponsive`.
    pub(crate) async fn dispatch_interrupt_unresponsive(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched {
        let store = &self.projection_store;
        let target = ProjectionProviderControlTarget {
            provider_thread_id: required(command, "providerThreadId").to_owned(),
            provider_turn_id: required(command, "providerTurnId").to_owned(),
            ..ProjectionProviderControlTarget::default()
        };
        let context = store
            .get_provider_control_context(thread_id(command), &target)
            .await
            .map_err(map_dispatch_error(command))?;
        let runs = store
            .get_thread_records(
                thread_id(command),
                &[ProjectionRecordField::Runs],
                ProjectionRecordFilter::default(),
            )
            .await
            .map_err(map_dispatch_error(command))?
            .runs;
        let run = context.provider_turn.as_ref().and_then(|turn| {
            runs.iter()
                .find(|run| run["activeAttemptId"] == turn["runAttemptId"])
        });
        // A settled run still counts: Stop may have targeted its background work.
        let Some(run) = run else {
            return Ok(());
        };
        let items = store
            .get_thread_records(
                thread_id(command),
                &[ProjectionRecordField::TurnItems],
                ProjectionRecordFilter {
                    turn_item_types: strings(&["run_interrupt_request", "run_interrupt_result"]),
                    turn_item_run_ids: Some(vec![text(run, "id").map(str::to_owned)]),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await
            .map_err(map_dispatch_error(command))?
            .turn_items;
        let item_of = |kind| items.iter().find(|item| text(item, "type") == Some(kind));
        // A provider that stopped late already wrote the result; it needs no Force stop.
        if item_of("run_interrupt_result").is_some() {
            return Ok(());
        }
        let request = item_of("run_interrupt_request")
            .filter(|request| request.get("unresponsiveAt").is_none());
        let Some(request) = request else {
            return Ok(());
        };
        let now = self.now();
        let mut event = json!({
            "type": "turn-item.updated",
            "threadId": command["threadId"],
            "runId": run["id"],
        });
        if !request["nodeId"].is_null() {
            event["nodeId"] = request["nodeId"].clone();
        }
        event["providerInstanceId"] = run["providerInstanceId"].clone();
        event["occurredAt"] = json!(now);
        event["payload"] = spread(request, json!({"unresponsiveAt": now, "updatedAt": now}));
        self.emit(events, command, event);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
