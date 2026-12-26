use super::card::Card;
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchSecretRequestRecord`.
    pub(crate) async fn dispatch_secret_request_record(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched {
        let thread_id = required(command, "threadId");
        let run_id = required(command, "runId");
        let node_id = required(command, "nodeId");
        let turn_item_id = required(command, "turnItemId");
        let projection = self
            .projection_store
            .get_run_card_records(thread_id, run_id, node_id, "secret_request")
            .await
            .map_err(projection_error(thread_id))?;
        let Some(run) = find(&projection.runs, Some(run_id)) else {
            return Err(dispatch_error(
                command,
                format!("Run {run_id} was not found."),
            ));
        };
        let existing = find(&projection.turn_items, Some(turn_item_id));
        // Only a new card needs its run's current root. A steer restarts the run under a new root,
        // and the card asked before it must still close.
        if existing.is_none() && text(run, "rootNodeId") != Some(node_id) {
            return Err(dispatch_error(
                command,
                format!("Node {node_id} is not the root of run {run_id}."),
            ));
        }
        if existing.is_some_and(|item| text(item, "type") != Some("secret_request")) {
            return Err(dispatch_error(
                command,
                format!("Turn item {turn_item_id} is not a secret request."),
            ));
        }
        if existing.is_some_and(|item| text(item, "runId") != Some(run_id)) {
            return Err(dispatch_error(
                command,
                format!("Secret request {turn_item_id} belongs to another run."),
            ));
        }
        let card = Card {
            projection: &projection,
            run,
            existing,
            node_id: existing
                .map(|item| &item["nodeId"])
                .filter(|node_id| !node_id.is_null())
                .unwrap_or(&command["nodeId"]),
        };
        let now = &self.now();
        let secret_status = required(command, "secretStatus");
        let pending = secret_status == "pending";
        let unchanged =
            existing.filter(|item| pending || text(item, "secretStatus") != Some("pending"));
        let turn_item = match unchanged {
            Some(existing) => existing.clone(),
            None => {
                let mut turn_item = spread(
                    &self.card_position(&card, pending, now).await?,
                    json!({
                        "id": turn_item_id,
                        "threadId": thread_id,
                        "runId": run_id,
                        "nodeId": card.node_id,
                        "status": match secret_status {
                            "pending" => "waiting",
                            "saved" => "completed",
                            _ => "cancelled",
                        },
                        "title": command["label"],
                        "type": "secret_request",
                        "label": command["label"],
                        "reason": command["reason"],
                        "secretStatus": secret_status,
                    }),
                );
                for field in ["url", "placeholder", "delivery", "fields"] {
                    if let Some(value) = command.get(field) {
                        turn_item[field] = value.clone();
                    }
                }
                turn_item
            }
        };
        if unchanged.is_none() && secret_status == "saved" {
            self.unsnooze_for_card(command, events, &projection.thread, now);
        }
        self.emit_card(command, events, &card, &turn_item, now);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
