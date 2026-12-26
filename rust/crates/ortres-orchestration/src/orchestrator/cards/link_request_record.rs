use super::card::Card;
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchLinkRequestRecord`: records or updates the card for a link an agent asked the user
    /// to make. The pairing code goes straight to the link and never through orchestration.
    pub(crate) async fn dispatch_link_request_record(
        &self,
        command: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let thread_id = required(command, "threadId");
        let run_id = required(command, "runId");
        let node_id = required(command, "nodeId");
        let turn_item_id = required(command, "turnItemId");
        let projection = self
            .projection_store
            .get_run_card_records(thread_id, run_id, node_id, "link_request")
            .await
            .map_err(projection_error(thread_id))?;
        let Some(run) = find(&projection.runs, Some(run_id)) else {
            return Err(dispatch_error(
                command,
                format!("Run {run_id} was not found."),
            ));
        };
        let existing = find(&projection.turn_items, Some(turn_item_id));
        if existing.is_some_and(|item| text(item, "type") != Some("link_request")) {
            return Err(dispatch_error(
                command,
                format!("Turn item {turn_item_id} is not a link request."),
            ));
        }
        if existing.is_some_and(|item| text(item, "runId") != Some(run_id)) {
            return Err(dispatch_error(
                command,
                format!("Link request {turn_item_id} belongs to another run."),
            ));
        }
        // Only a new card needs its run's current root and a live run. An answer may land long
        // after a steer restarted the run or the run ended, and the link it reports is already
        // made.
        if existing.is_none() && text(run, "rootNodeId") != Some(node_id) {
            return Err(dispatch_error(
                command,
                format!("Node {node_id} is not the root of run {run_id}."),
            ));
        }
        if existing.is_none()
            && (!is_active_run(run) || self.stop_reached_run(command, thread_id, run_id).await?)
        {
            return Err(dispatch_error(
                command,
                format!("Run {run_id} is not active."),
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
        let link_status = required(command, "linkStatus");
        let pending = link_status == "pending";
        // A request is answered once, and a retry finds its card as it was asked: either one
        // records the card unchanged.
        let unchanged =
            existing.filter(|item| pending || text(item, "linkStatus") != Some("pending"));
        let turn_item = match unchanged {
            Some(existing) => existing.clone(),
            None => {
                let title = text(command, "label").or_else(|| text(command, "url"));
                let position = self.card_position(&card, pending, now).await?;
                let mut turn_item = spread(
                    &spread(&asked_fields(command), position),
                    json!({
                        "id": turn_item_id,
                        "status": match link_status {
                            "pending" => "waiting",
                            "linked" => "completed",
                            "failed" => "failed",
                            _ => "cancelled",
                        },
                        "title": title.unwrap_or("Link an environment"),
                        "type": "link_request",
                    }),
                );
                if let Some(existing) = existing {
                    turn_item["nodeId"] = existing["nodeId"].clone();
                }
                turn_item
            }
        };
        let links = unchanged.is_none() && link_status == "linked";
        if links {
            self.unsnooze_for_card(command, events, &projection.thread, now);
        }
        self.emit_card(command, events, &card, &turn_item, now);
        if links {
            self.close_answered_link_requests(command, events, &projection, &turn_item, now);
        }
        // The agent asked without waiting, so the answer reaches it as a notification: it starts a
        // turn, or follows the one running. Only the answer that closes the card wakes it, and
        // never a closed thread.
        let thread = &projection.thread;
        let Some(wake) = command.get("wake") else {
            return Ok(());
        };
        if unchanged.is_some() || !thread["archivedAt"].is_null() || !thread["deletedAt"].is_null()
        {
            return Ok(());
        }
        let message = json!({
            "type": "message.dispatch",
            "commandId": command["commandId"],
            "threadId": thread_id,
            "messageId": wake["messageId"],
            "text": wake["text"],
            "notification": wake["notification"],
            "attachments": [],
            "dispatchMode": {"type": "queue_after_active"},
            "createdBy": "agent",
            "creationSource": "server",
        });
        self.dispatch_message(&message, events, effects).await?;
        Ok(())
    }

    /// The link answers the older cards that asked for the same machine and access. They end
    /// without waking anyone: the agent hears this link. A card still being answered stays open for
    /// its own answer to end.
    fn close_answered_link_requests(
        &self,
        command: &Value,
        events: &mut Events,
        projection: &ThreadRecords,
        turn_item: &Value,
        now: &str,
    ) {
        let answering = list(command, "answeringTurnItemIds");
        for item in &projection.turn_items {
            if text(item, "type") != Some("link_request")
                || text(item, "linkStatus") != Some("pending")
                || number(item, "ordinal") >= number(turn_item, "ordinal")
                || answering.contains(&item["id"])
                || !asked_for_linked_machine(item, command)
            {
                continue;
            }
            self.cancel_link_request(command, events, item, now);
        }
    }

    /// Ends a link card that still waits for the user.
    pub(super) fn cancel_link_request(
        &self,
        command: &Value,
        events: &mut Events,
        item: &Value,
        now: &str,
    ) {
        let mut event = json!({"type": "turn-item.updated", "threadId": item["threadId"]});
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
}

/// The fields of the command that its card keeps.
fn asked_fields(command: &Value) -> Value {
    let mut fields = command.clone();
    if let Some(fields) = fields.as_object_mut() {
        for key in [
            "type",
            "commandId",
            "turnItemId",
            "answeringTurnItemIds",
            "wake",
        ] {
            fields.shift_remove(key);
        }
    }
    fields
}

#[cfg(test)]
mod tests;
