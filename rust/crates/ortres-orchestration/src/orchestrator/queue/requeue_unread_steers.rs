use crate::effect_outbox::EffectOutboxV2Shape;
use crate::orchestrator::message::records::picked;
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `requeueUnreadSteers`: a steer still pending after its run ended was never read, so it runs
    /// next. `run_ids` limits it to the steers of these runs.
    pub(crate) async fn requeue_unread_steers(
        &self,
        thread_id: &str,
        run_ids: Option<Vec<String>>,
    ) -> Dispatched {
        let records = self
            .projection_store
            .get_thread_records(
                thread_id,
                &[ProjectionRecordField::TurnItems],
                ProjectionRecordFilter {
                    turn_item_types: strings(&["user_message"]),
                    turn_item_statuses: strings(&["pending"]),
                    turn_item_run_ids: run_ids.map(|ids| ids.into_iter().map(Some).collect()),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await
            .map_err(projection_error(thread_id))?;
        let unread: Vec<Value> = records
            .turn_items
            .into_iter()
            .filter(|item| {
                matches!(
                    text(item, "inputIntent"),
                    Some("steer" | "promoted_queued_to_steer")
                )
            })
            .collect();
        if unread.is_empty() {
            return Ok(());
        }
        self.requeue_steers(thread_id, unread).await
    }

    /// The rest of `requeueUnreadSteers`, from `unread` on.
    async fn requeue_steers(&self, thread_id: &str, unread: Vec<Value>) -> Dispatched {
        let message_ids = unread
            .iter()
            .filter_map(|item| text(item, "messageId"))
            .map(str::to_owned);
        let projection = self
            .projection_store
            .get_thread_records(
                thread_id,
                &[ProjectionRecordField::Runs, ProjectionRecordField::Messages],
                ProjectionRecordFilter {
                    message_ids: Some(message_ids.collect()),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await
            .map_err(projection_error(thread_id))?;
        for steer in self.place_steers(thread_id, &projection, &unread).await? {
            let command = steer.requeue(thread_id);
            let requeued = self.dispatch_with_receipt_effect(&command, &[], None).await;
            if let Err(cause) = requeued {
                tracing::warn!(
                    thread_id,
                    message_id = required(steer.message, "id"),
                    %cause,
                    "Failed to requeue an unread steer"
                );
            }
        }
        Ok(())
    }

    /// The steers of `unread` to send again, in that order. Drops those that a Stop reached.
    async fn place_steers<'a>(
        &self,
        thread_id: &str,
        projection: &'a ThreadRecords,
        unread: &'a [Value],
    ) -> Dispatched<Vec<PlacedSteer<'a>>> {
        let mut placed = Vec::new();
        for item in unread {
            let run = find(&projection.runs, text(item, "runId"));
            let message = find(&projection.messages, text(item, "messageId"))
                .filter(|message| message["runId"] == item["runId"]);
            let (Some(run), Some(message)) = (run, message) else {
                continue;
            };
            if is_active_run(run) || self.awaits_checkpoint_capture(run).await {
                continue;
            }
            let was_stopped = self
                .projection_store
                .has_run_interrupt_request(thread_id, required(run, "id"))
                .await
                .map_err(projection_error(thread_id))?;
            // Stop drops a steer it reached; say so, as the adapter does for steers it still held.
            if was_stopped {
                let events = dropped_steer_events(item, run, message, &self.now());
                self.write_system_events(events, Vec::new())
                    .await
                    .map_err(projection_error(thread_id))?;
                self.notify_dropped_steer_sender(thread_id, message).await?;
                continue;
            }
            placed.push(self.place_steer(projection, item, run, message).await?);
        }
        // Each requeue starts the queue once it commits, so earlier places go first.
        placed.sort_by_key(|steer| (steer.after_run_ordinal, number(steer.item, "ordinal")));
        Ok(placed)
    }

    /// Tells the thread that sent a steer that Stop ended the receiving run before it was read.
    /// The id derives from the message, so a repeated reaction sends one notice.
    async fn notify_dropped_steer_sender(&self, thread_id: &str, message: &Value) -> Dispatched {
        let Some(sender_thread_id) = text(message, "senderThreadId") else {
            return Ok(());
        };
        if sender_thread_id == thread_id {
            return Ok(());
        }
        let sender = self
            .projection_store
            .get_thread_shell(sender_thread_id)
            .await
            .map_err(projection_error(thread_id))?;
        let Some(sender) = sender else {
            return Ok(());
        };
        if !sender["archivedAt"].is_null() || !sender["deletedAt"].is_null() {
            return Ok(());
        }
        let message_id = required(message, "id");
        let key = format!("{thread_id}:{message_id}");
        let command = json!({
            "type": "message.dispatch",
            "commandId": format!("server:dropped-steer:{key}"),
            "threadId": sender_thread_id,
            "messageId": format!("message:dropped-steer:{key}"),
            "text": format!(
                "Your steer to thread {thread_id} may not have been delivered: Stop ended its turn before the agent confirmed reading it, though the agent may already have acted on it. Read that thread with t3_thread_read before you send it again with t3_thread_send: \"{}\"",
                text(message, "text").unwrap_or_default(),
            ),
            "notification": {
                "source": {"kind": "system"},
                "outcome": "unknown",
                "summary": "Steer delivery not confirmed",
            },
            "attachments": [],
            "dispatchMode": {"type": "queue_after_active"},
            "createdBy": "agent",
            "creationSource": "server",
        });
        if let Err(cause) = self.dispatch_with_receipt_effect(&command, &[], None).await {
            tracing::warn!(
                thread_id,
                sender_thread_id,
                message_id,
                %cause,
                "Failed to tell a sender its steer was dropped"
            );
        }
        Ok(())
    }

    /// Where the queue takes the steer in. Its first steer effect recorded which runs were queued
    /// before it was sent; a queued message that was promoted also stays behind only the runs
    /// queued before its own.
    async fn place_steer<'a>(
        &self,
        projection: &'a ThreadRecords,
        item: &'a Value,
        run: &'a Value,
        message: &'a Value,
    ) -> Dispatched<PlacedSteer<'a>> {
        let message_id = required(message, "id");
        let first_steer = self
            .services
            .event_sink
            .effect_outbox
            .first_steer(
                required(&projection.thread, "id").to_owned(),
                message_id.to_owned(),
            )
            .await
            .map_err(projection_error(required(&projection.thread, "id")))?;
        let (steered_model, steered_after) = match first_steer.map(|effect| effect.request) {
            Some(OrchestrationEffectRequestV2::ProviderTurnSteer {
                model_selection,
                steer_follow_up_after_run_ordinal,
                ..
            }) => (model_selection, steer_follow_up_after_run_ordinal),
            _ => (None, None),
        };
        let ordinals = projection.runs.iter().map(|run| number(run, "ordinal"));
        let after_run_ordinal = steered_after
            .and_then(|ordinal| i64::try_from(ordinal).ok())
            .or_else(|| ordinals.max())
            .into_iter()
            .chain(
                projection
                    .runs
                    .iter()
                    .filter(|run| text(run, "userMessageId") == Some(message_id))
                    .map(|run| number(run, "ordinal") - 1),
            )
            .min()
            .unwrap_or_default()
            .max(0);
        Ok(PlacedSteer {
            item,
            run,
            message,
            model_selection: steered_model.unwrap_or_else(|| run["modelSelection"].clone()),
            after_run_ordinal,
        })
    }
}

/// An unread steer and its place in the queue.
struct PlacedSteer<'a> {
    item: &'a Value,
    run: &'a Value,
    message: &'a Value,
    model_selection: Value,
    after_run_ordinal: i64,
}

impl PlacedSteer<'_> {
    /// The command that sends the message again.
    fn requeue(&self, thread_id: &str) -> Value {
        let message = self.message;
        let (run_id, message_id) = (required(self.run, "id"), required(message, "id"));
        let mut command = json!({
            "type": "message.dispatch",
            "commandId": format!("command:unread-steer:{run_id}:{message_id}"),
            "threadId": thread_id,
            "messageId": message_id,
            "steerFollowUpOfRunId": run_id,
            "steerFollowUpAfterRunOrdinal": self.after_run_ordinal,
            "text": message["text"],
            "attachments": message["attachments"],
            "dispatchMode": {"type": "queue_after_active"},
            "createdBy": message["createdBy"],
            "creationSource": message["creationSource"],
        });
        if message["followsThreadSelection"] != true {
            command["modelSelection"] = self.model_selection.clone();
        }
        spread(
            &command,
            picked(
                message,
                &[
                    "context",
                    "delegatedCompletion",
                    "notification",
                    "scheduledTaskId",
                    "senderThreadId",
                    "linkedSender",
                ],
            ),
        )
    }
}

/// The steer is cancelled, and a notice tells the user to send it again.
fn dropped_steer_events(item: &Value, run: &Value, message: &Value, now: &str) -> Vec<Value> {
    let run_id = required(run, "id");
    let event = |payload: Value| {
        let mut event = json!({
            "type": "turn-item.updated",
            "threadId": run["threadId"],
            "runId": run_id,
            "providerInstanceId": run["providerInstanceId"],
            "occurredAt": now,
            "payload": payload,
        });
        if !item["nodeId"].is_null() {
            event["nodeId"] = item["nodeId"].clone();
        }
        event
    };
    let cancelled = json!({"status": "cancelled", "completedAt": now, "updatedAt": now});
    let signal = format!("unread-steer:{}", required(message, "id"));
    let notice = json!({
        "id": derive::run_signal_turn_item(run_id, &signal),
        "threadId": run["threadId"],
        "runId": run_id,
        "nodeId": item["nodeId"],
        "providerThreadId": item["providerThreadId"],
        "providerTurnId": item["providerTurnId"],
        "nativeItemRef": null,
        "parentItemId": null,
        "ordinal": item["ordinal"],
        "type": "system_notice",
        "status": "completed",
        "title": "Steer delivery not confirmed",
        "message": format!(
            "The agent did not confirm reading your steer before Stop. It may not have been delivered. Resend it if needed: \"{}\"",
            required(message, "text"),
        ),
        "startedAt": now,
        "completedAt": now,
        "updatedAt": now,
    });
    vec![event(spread(item, cancelled)), event(notice)]
}

#[cfg(test)]
mod tests;
