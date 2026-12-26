use ortres_shared::orchestration_timing::is_orchestration_v2_work_active;

use super::end_native_subagent_trees::dying_native_subagent;
use super::{ACTIVE_STATUSES, BACKGROUND_ITEM_TYPES, has_pending_background_work};
use crate::orchestrator::prelude::*;

/// `staleNative`: record and item are written together, so an active record without a live item
/// lost its end.
fn stale_native_subagents(projection: &ThreadRecords) -> Vec<&Value> {
    let has_live_item = |subagent: &Value| {
        projection.turn_items.iter().any(|item| {
            text(item, "type") == Some("subagent") && item["subagentId"] == subagent["id"]
        })
    };
    projection
        .subagents
        .iter()
        .filter(|subagent| {
            text(subagent, "origin") == Some("provider_native")
                && !subagent["runId"].is_null()
                && is_orchestration_v2_work_active(required(subagent, "status"))
                && !has_live_item(subagent)
        })
        .collect()
}

impl Orchestrator {
    /// `dispatchThreadStop`.
    pub(crate) async fn dispatch_thread_stop(
        &self,
        command: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched<Option<CancelUnsettledEffects>> {
        use ProjectionRecordField as Field;
        let projection = self
            .load_projection_for_command(
                command,
                &[
                    Field::Runs,
                    Field::ProviderThreads,
                    Field::TurnItems,
                    Field::Subagents,
                ],
                ProjectionRecordFilter {
                    turn_item_types: strings(&BACKGROUND_ITEM_TYPES),
                    turn_item_statuses: strings(&ACTIVE_STATUSES),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await?;
        if !projection.thread["deletedAt"].is_null() {
            return Ok(None);
        }
        let has_delegated_tasks = projection.subagents.iter().any(|task| {
            text(task, "origin") == Some("app_owned")
                && (!task["childThreadId"].is_null() || task.get("remoteChild").is_some())
        });
        // Queued after the interrupt, since a thread's effects run in order.
        let stop_delegated_tasks = (command["stopDelegatedTasks"] != false && has_delegated_tasks)
            .then(|| delegated_tasks_stop_effect(command));
        let runs = &projection.runs;
        let target = runs.iter().rfind(|run| is_live_run(run)).or_else(|| {
            let latest_run = runs
                .iter()
                .rfind(|run| text(run, "status") != Some("queued"));
            latest_run.filter(|_| has_pending_background_work(&projection, latest_run))
        });
        if let Some(target) = target {
            let interrupt = spread(
                &json!({
                    "type": "run.interrupt",
                    "commandId": command["commandId"],
                    "threadId": command["threadId"],
                    "runId": target["id"],
                    "holdQueue": true,
                }),
                optional("reason", text(command, "reason")),
            );
            let mut written = Vec::new();
            let mut enqueued = Vec::new();
            let interrupted = self
                .dispatch_run_interrupt(&interrupt, &mut written, &mut enqueued)
                .await;
            match interrupted {
                Ok(cancels) => {
                    events.append(&mut written);
                    effects.append(&mut enqueued);
                    self.cancel_idle_orphans(CancelIdleOrphans {
                        command,
                        events,
                        projection: &projection,
                    })
                    .await?;
                    effects.extend(stop_delegated_tasks);
                    return Ok(cancels);
                }
                // A failed interrupt may have written part of its events, so they are kept apart.
                Err(cause) => tracing::warn!(
                    thread_id = thread_id(command),
                    run_id = required(target, "id"),
                    %cause,
                    "thread.stop could not interrupt the running turn"
                ),
            }
        }
        let now = self.now();
        // Record that Stop reached the turn it could not interrupt and the thread's last executed
        // run, so a late tool call from their agent starts nothing.
        let executed = latest_executed_run(runs)
            .filter(|run| !is_live_run(run))
            .filter(|run| target.is_none_or(|target| target["id"] != run["id"]));
        for run in target.into_iter().chain(executed) {
            self.mark_stopped_run(MarkStoppedRun {
                command,
                events: &mut *events,
                thread: &projection.thread,
                run,
                now: &now,
            })
            .await?;
        }
        let stale_native = match target {
            None => stale_native_subagents(&projection),
            Some(_) => Vec::new(),
        };
        if !stale_native.is_empty() {
            let nodes = self
                .projection_store
                .get_thread_records(
                    thread_id(command),
                    &[Field::Nodes],
                    ProjectionRecordFilter::default(),
                )
                .await
                .map_err(map_dispatch_error(command))?
                .nodes;
            let thread_projection = ThreadRecords {
                nodes,
                subagents: projection.subagents.clone(),
                turn_items: projection.turn_items.clone(),
                ..ThreadRecords::default()
            };
            let dying: Vec<Value> = stale_native
                .into_iter()
                .map(|subagent| {
                    dying_native_subagent(&thread_projection, &native_subagent_ref(subagent))
                })
                .collect();
            self.end_native_subagent_trees(EndNativeSubagentTrees {
                command,
                events: &mut *events,
                dying: &dying,
                child_thread_ids: &mut Vec::new(),
                now: &now,
            })
            .await?;
        }
        self.hold_stopped_thread(HoldStoppedThread {
            command,
            events: &mut *events,
            projection: &projection,
            cohort_run_ids: &[],
            now: &now,
        })
        .await?;
        self.cancel_idle_orphans(CancelIdleOrphans {
            command,
            events,
            projection: &projection,
        })
        .await?;
        effects.extend(stop_delegated_tasks);
        Ok(None)
    }
}

#[cfg(test)]
mod tests;
