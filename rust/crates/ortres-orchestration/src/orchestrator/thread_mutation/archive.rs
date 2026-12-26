use super::shared::{DetachReason, UpdatedThread, is_live_session};
use crate::orchestrator::delegated_delivery::cohort::DisposeAllDelegatedCompletionCohorts;
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// Cancels the queued and preparing runs of an archived thread, with what they own, and
    /// disposes its delegated completions.
    async fn cancel_unstarted_work(
        &self,
        command: &Value,
        now: &str,
        events: &mut Events,
    ) -> Dispatched {
        use ProjectionRecordField as Field;
        let thread_id = required(command, "threadId");
        let projection = self
            .load_projection_for_command(
                command,
                &[
                    Field::Runs,
                    Field::Attempts,
                    Field::Nodes,
                    Field::Subagents,
                    Field::Messages,
                ],
                ProjectionRecordFilter {
                    turn_item_types: strings(&[]),
                    message_roles: strings(&["user"]),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await?;
        let unstarted: Vec<&Value> = projection
            .runs
            .iter()
            .filter(|run| matches!(text(run, "status"), Some("queued" | "preparing")))
            .collect();
        let unstarted_run = |id: &Value| unstarted.iter().copied().find(|run| run["id"] == *id);
        let preparing: Vec<&Value> = projection
            .runs
            .iter()
            .filter(|run| text(run, "status") == Some("preparing"))
            .collect();
        let preparation_items = if preparing.is_empty() {
            Vec::new()
        } else {
            let run_ids = preparing
                .iter()
                .map(|run| text(run, "id").map(str::to_owned))
                .collect();
            self.load_projection_for_command(
                command,
                &[Field::TurnItems],
                ProjectionRecordFilter {
                    turn_item_types: strings(&["command_execution"]),
                    turn_item_run_ids: Some(run_ids),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await?
            .turn_items
        };
        let cancelled = json!({"status": "cancelled", "completedAt": now});
        for run in &unstarted {
            let changes = json!({"status": "cancelled", "queuePosition": null, "completedAt": now});
            self.emit(
                events,
                command,
                json!({
                    "type": "run.updated",
                    "threadId": thread_id,
                    "runId": run["id"],
                    "providerInstanceId": run["providerInstanceId"],
                    "occurredAt": now,
                    "payload": spread(run, changes),
                }),
            );
        }
        for run in &preparing {
            let Some(item) = preparation_items.iter().find(|item| {
                item["runId"] == run["id"]
                    && text(item, "type") == Some("command_execution")
                    && text(item, "input") == Some(WORKSPACE_PREPARATION_INPUT)
                    && text(item, "status") == Some("running")
            }) else {
                continue;
            };
            let changes = json!({
                "status": "cancelled",
                "title": "Workspace preparation cancelled",
                "completedAt": now,
                "updatedAt": now,
            });
            let mut event = json!({
                "type": "turn-item.updated",
                "threadId": thread_id,
                "runId": run["id"],
                "providerInstanceId": run["providerInstanceId"],
                "occurredAt": now,
                "payload": spread(item, changes),
            });
            if !item["nodeId"].is_null() {
                event["nodeId"] = item["nodeId"].clone();
            }
            self.emit(events, command, event);
        }
        for attempt in &projection.attempts {
            let Some(run) = unstarted_run(&attempt["runId"]) else {
                continue;
            };
            if !matches!(text(attempt, "status"), Some("pending" | "running")) {
                continue;
            }
            self.emit(
                events,
                command,
                json!({
                    "type": "run-attempt.updated",
                    "threadId": thread_id,
                    "runId": attempt["runId"],
                    "nodeId": attempt["rootNodeId"],
                    "providerInstanceId": run["providerInstanceId"],
                    "occurredAt": now,
                    "payload": spread(attempt, cancelled.clone()),
                }),
            );
        }
        for node in &projection.nodes {
            let Some(run) = unstarted_run(&node["runId"]) else {
                continue;
            };
            if !matches!(
                text(node, "status"),
                Some("pending" | "running" | "waiting")
            ) {
                continue;
            }
            self.emit(
                events,
                command,
                json!({
                    "type": "node.updated",
                    "threadId": thread_id,
                    "runId": run["id"],
                    "nodeId": node["id"],
                    "providerInstanceId": run["providerInstanceId"],
                    "occurredAt": now,
                    "payload": spread(node, cancelled.clone()),
                }),
            );
        }
        let pending = self
            .get_projection_with_pending_events(thread_id, events, None)
            .await?;
        self.dispose_all_delegated_completion_cohorts(DisposeAllDelegatedCompletionCohorts {
            command,
            events,
            projection: &pending,
            now,
            cancel_queued_delivery: false,
        });
        Ok(())
    }
}

impl Orchestrator {
    /// `thread.archive` of `dispatchThreadMutation`.
    pub(super) async fn thread_archive(
        &self,
        command: &Value,
        thread: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let thread_id = required(command, "threadId");
        if !thread["archivedAt"].is_null() {
            return Err(dispatch_error(
                command,
                format!("Thread {thread_id} is already archived."),
            ));
        }
        let records = self
            .projection_store
            .get_thread_records(
                thread_id,
                &[ProjectionRecordField::Subagents],
                ProjectionRecordFilter::default(),
            )
            .await
            .map_err(map_dispatch_error(command))?;
        if has_running_delegated_tasks(&records.subagents) {
            return Err(dispatch_error(
                command,
                format!(
                    "Thread {thread_id} has running delegated tasks. Wait for them or cancel them before archiving."
                ),
            ));
        }
        let context = self
            .projection_store
            .get_thread_provider_context(thread_id, None)
            .await
            .map_err(map_dispatch_error(command))?;
        let live_sessions: Vec<Value> = context
            .provider_sessions
            .iter()
            .filter(is_live_session)
            .cloned()
            .collect();
        let now = self.now();
        let mut updated = spread(
            thread,
            json!({
                "archivedAt": now,
                "titleRegeneration": null,
                "guestShare": null,
                "updatedAt": now,
            }),
        );
        if let Some(links) = thread.get("pullRequests").and_then(Value::as_array) {
            let links = links.iter().map(|link| with_pull_request_watch(link, None));
            updated["pullRequests"] = links.collect();
        }
        self.emit_updated_thread(
            command,
            &UpdatedThread {
                event_type: "thread.archived",
                thread,
                updated: &updated,
                now: &now,
            },
            events,
            effects,
        );
        self.cancel_unstarted_work(command, &now, events).await?;
        self.close_pending_link_requests(command, events, thread_id, &now)
            .await?;
        self.detach_live_sessions(
            command,
            &live_sessions,
            DetachReason::Archived,
            &now,
            events,
            effects,
        );
        effects.push(PendingOrchestrationEffectV2 {
            id: format!("effect:{}:terminal.cleanup", command_id(command)),
            command_id: command_id(command).to_owned(),
            thread_id: thread_id.to_owned(),
            request: OrchestrationEffectRequestV2::TerminalCleanup,
            available_at: None,
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests;
