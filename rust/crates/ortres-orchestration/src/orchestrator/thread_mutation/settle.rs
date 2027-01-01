use ortres_shared::agent_awareness::background_work_holds_completion;
use ortres_store::pending_background_work::{
    PendingTurnItem, PendingWorkInput, derive_pending_background_work,
};
use ortres_store::provider_thread_payload::decode_shell_provider_thread;
use ortres_store::shell_turn_item::decode_shell_turn_item;

use super::shared::{DetachReason, UpdatedThread, encoded_time, is_live_session, refuse_archived};
use crate::orchestrator::prelude::*;
use crate::orchestrator::queue::queued_run_cancel::Disposes;

impl Orchestrator {
    /// Refuses a settle that would end work, and answers what only waits: message-mode questions
    /// and queued messages that no user sent.
    async fn settle_waiting_work(
        &self,
        command: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        use ProjectionRecordField as Field;
        let thread_id = required(command, "threadId");
        let projection = self
            .load_projection_for_command(
                command,
                &[
                    Field::Runs,
                    Field::RuntimeRequests,
                    Field::ProviderThreads,
                    Field::TurnItems,
                ],
                ProjectionRecordFilter {
                    turn_item_types: strings(&["command_execution", "dynamic_tool", "subagent"]),
                    turn_item_statuses: strings(&["pending", "running", "waiting"]),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await?;
        if let Some(expected) = text(command, "expectedLatestRunId") {
            let latest = projection.runs.iter().reduce(|latest, run| {
                if number(run, "ordinal") > number(latest, "ordinal") {
                    run
                } else {
                    latest
                }
            });
            if latest.and_then(|run| text(run, "id")) != Some(expected) {
                return Err(dispatch_error(
                    command,
                    "The thread received another run before settlement.",
                ));
            }
        }
        let queued: Vec<&Value> = projection
            .runs
            .iter()
            .filter(|run| text(run, "status") == Some("queued"))
            .collect();
        let message_ids: Vec<String> = queued
            .iter()
            .map(|run| required(run, "userMessageId").to_owned())
            .collect();
        let messages = self
            .projection_store
            .get_messages_by_id(thread_id, &message_ids)
            .await
            .map_err(map_dispatch_error(command))?;
        let automatic = |run: &Value| {
            messages
                .get(required(run, "userMessageId"))
                .is_some_and(|message| {
                    text(message, "role") == Some("user")
                        && (text(message, "createdBy") != Some("user")
                            || ["scheduledTaskId", "notification", "delegatedCompletion"]
                                .iter()
                                .any(|key| message.get(key).is_some()))
                })
        };
        let pending_requests: Vec<&Value> = projection
            .runtime_requests
            .iter()
            .filter(|request| text(request, "status") == Some("pending"))
            .collect();
        let running = projection.runs.iter().any(is_active_run);
        let blocker = if pending_requests.iter().any(|request| {
            text(request, "kind") != Some("user_input")
                || text(&request["responseCapability"], "type") != Some("message")
        }) {
            Some("is waiting on an approval or question. Answer it before settling.")
        } else if running {
            Some("is still running. Stop it before settling.")
        } else if queued.iter().any(|run| !automatic(run)) {
            Some("has a queued message. Send it or remove it from the queue before settling.")
        } else if session_work_is_awaited(&projection) {
            // Settling detaches the provider session, which ends the work running inside it.
            // Delegated tasks run in their own thread and survive.
            Some(
                "is still running background agents or commands, and settling would end them. Wait for them to finish, or press Stop, then settle.",
            )
        } else {
            None
        };
        if let Some(blocker) = blocker {
            return Err(dispatch_error(
                command,
                format!("Thread {thread_id} {blocker}"),
            ));
        }
        for request in pending_requests {
            let respond = json!({
                "type": "runtime-request.respond",
                "commandId": command["commandId"],
                "threadId": command["threadId"],
                "requestId": request["id"],
                "decision": "cancel",
            });
            self.dispatch_runtime_request_respond(&respond, events, effects)
                .await?;
        }
        for run in queued.into_iter().filter(|run| automatic(run)) {
            let cancel = json!({
                "type": "queued-run.cancel",
                "commandId": command["commandId"],
                "threadId": command["threadId"],
                "runId": run["id"],
            });
            self.dispatch_queued_run_cancel(&cancel, events, Disposes::Cohort)
                .await?;
        }
        Ok(())
    }
}

/// Whether the session of a thread with no active run holds work that auto-settle waits on.
fn session_work_is_awaited(projection: &ThreadRecords) -> bool {
    let items = pending_background_turn_items(&projection.turn_items, &projection.runs);
    let turn_items: Vec<PendingTurnItem> = items
        .into_iter()
        .filter(|item| {
            !(text(item, "type") == Some("subagent") && text(item, "origin") == Some("app_owned"))
        })
        .filter_map(|item| decode_shell_turn_item(&item.to_string()))
        .map(|item| PendingTurnItem {
            item,
            owning_provider_instance_id: None,
        })
        .collect();
    let provider_threads: Vec<_> = projection
        .provider_threads
        .iter()
        .filter_map(|thread| decode_shell_provider_thread(&thread.to_string()))
        .collect();
    let latest_run = projection
        .runs
        .iter()
        .rfind(|run| text(run, "status") != Some("queued"));
    background_work_holds_completion(&derive_pending_background_work(&PendingWorkInput {
        latest_run_status: latest_run.and_then(|run| text(run, "status")),
        has_active_run: false,
        active_provider_thread_id: text(&projection.thread, "activeProviderThreadId"),
        provider_threads: &provider_threads,
        turn_items: &turn_items,
        pull_requests: &[],
    }))
}

impl Orchestrator {
    /// `thread.settle` of `dispatchThreadMutation`.
    pub(super) async fn thread_settle(
        &self,
        command: &Value,
        thread: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        refuse_archived(command, thread)?;
        self.settle_waiting_work(command, events, effects).await?;
        let context = self
            .projection_store
            .get_thread_provider_context(required(command, "threadId"), None)
            .await
            .map_err(map_dispatch_error(command))?;
        let live_sessions: Vec<Value> = context
            .provider_sessions
            .iter()
            .filter(is_live_session)
            .cloned()
            .collect();
        let now = self.now();
        let was_pinned = !thread["pinnedAt"].is_null();
        let already_settled = text(thread, "settledOverride") == Some("settled")
            && !thread["settledAt"].is_null()
            && !was_pinned;
        let settled_at = if already_settled {
            thread["settledAt"].clone()
        } else {
            match text(command, "settledAt").and_then(encoded_time) {
                Some(settled_at) => json!(settled_at),
                None => json!(now),
            }
        };
        let mut updated = spread(
            thread,
            woke_snooze(
                thread,
                json!({
                    "settledOverride": "settled",
                    "settledAt": settled_at,
                    "unsettledAt": null,
                    "pinnedAt": null,
                    "pinOrderKey": null,
                    "activeOrderKey": null,
                    "snoozedUntil": null,
                    "snoozedAt": null,
                }),
            ),
        );
        // Settled threads refuse recovery, so an armed resume would stay hidden until un-settled.
        if !thread["limitRecovery"].is_null() {
            let changes = json!({"autoResume": false, "snooze": false});
            updated["limitRecovery"] = spread(&thread["limitRecovery"], changes);
        }
        if let Some(links) = thread.get("pullRequests").and_then(Value::as_array) {
            let links = links.iter().map(|link| with_pull_request_watch(link, None));
            updated["pullRequests"] = links.collect();
        }
        if !(already_settled
            && thread["snoozedUntil"].is_null()
            && thread["snoozedAt"].is_null()
            && !snoozed_indefinitely(thread))
        {
            updated["updatedAt"] = json!(now);
        }
        self.emit_updated_thread(
            command,
            &UpdatedThread {
                event_type: "thread.settled",
                thread,
                updated: &updated,
                now: &now,
            },
            events,
            effects,
        );
        self.close_pending_link_requests(command, events, required(command, "threadId"), &now)
            .await?;
        self.detach_live_sessions(
            command,
            &live_sessions,
            DetachReason::Settled,
            &now,
            events,
            effects,
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests;
