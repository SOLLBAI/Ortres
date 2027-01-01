//! What `secret_request.record` and `link_request.record` share.

use crate::orchestrator::prelude::*;

/// A card that a run asks the user with, and the run.
pub(super) struct Card<'a> {
    pub projection: &'a ThreadRecords,
    pub run: &'a Value,
    /// The stored card, when the command updates one.
    pub existing: Option<&'a Value>,
    /// `existing?.nodeId ?? command.nodeId`.
    pub node_id: &'a Value,
}

impl Orchestrator {
    /// The fields of a card's turn item that both kinds fill alike. An update keeps where the card
    /// was asked, even after a restart.
    pub(super) async fn card_position(
        &self,
        card: &Card<'_>,
        pending: bool,
        now: &str,
    ) -> Dispatched<Value> {
        let run = card.run;
        let (provider_thread_id, provider_turn_id) = match card.existing {
            None => {
                let turn = provider_turn_for_run(card.projection, run);
                let turn_id = turn.map_or(Value::Null, |turn| turn["id"].clone());
                (run["providerThreadId"].clone(), turn_id)
            }
            Some(existing) => (
                existing["providerThreadId"].clone(),
                existing["providerTurnId"].clone(),
            ),
        };
        let ordinal = match card.existing {
            Some(existing) => existing["ordinal"].clone(),
            None => json!(self.next_turn_item_ordinal(card.projection).await?),
        };
        let started_at = card
            .existing
            .and_then(|existing| text(existing, "startedAt"));
        Ok(json!({
            "providerThreadId": provider_thread_id,
            "providerTurnId": provider_turn_id,
            "nativeItemRef": null,
            "parentItemId": null,
            "ordinal": ordinal,
            "startedAt": started_at.unwrap_or(now),
            "completedAt": (!pending).then_some(now),
            "updatedAt": now,
        }))
    }

    /// The answer that closes a card brings its snoozed thread back.
    pub(super) fn unsnooze_for_card(
        &self,
        command: &Value,
        events: &mut Events,
        thread: &Value,
        now: &str,
    ) {
        if !is_snoozed(thread) {
            return;
        }
        let awake = woke_snooze(
            thread,
            json!({"snoozedUntil": null, "snoozedAt": null, "updatedAt": now}),
        );
        self.emit(
            events,
            command,
            json!({
                "type": "thread.unsnoozed",
                "threadId": command["threadId"],
                "providerInstanceId": thread["providerInstanceId"],
                "occurredAt": now,
                "payload": spread(thread, awake),
            }),
        );
    }

    pub(super) fn emit_card(
        &self,
        command: &Value,
        events: &mut Events,
        card: &Card<'_>,
        turn_item: &Value,
        now: &str,
    ) {
        self.emit(
            events,
            command,
            json!({
                "type": "turn-item.updated",
                "threadId": command["threadId"],
                "runId": command["runId"],
                "nodeId": card.node_id,
                "providerInstanceId": card.run["providerInstanceId"],
                "occurredAt": now,
                "payload": turn_item,
            }),
        );
    }
}
