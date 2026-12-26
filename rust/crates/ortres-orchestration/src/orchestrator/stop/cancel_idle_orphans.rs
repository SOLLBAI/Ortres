use std::collections::HashMap;

use ortres_shared::orchestration_timing::is_orchestration_v2_work_active;
use ortres_store::control_reads::ControlReadError;

use super::{ACTIVE_STATUSES, BACKGROUND_ITEM_TYPES};
use crate::orchestrator::prelude::*;

/// `command` is a `run.interrupt` or a `thread.stop`.
pub(crate) struct CancelIdleOrphans<'a> {
    pub command: &'a Value,
    pub events: &'a mut Events,
    pub projection: &'a ThreadRecords,
}

impl Orchestrator {
    /// `cancelIdleOrphans`: ends the tasks of idle children that no run of the child will answer.
    /// Whatever fails is a projection error.
    pub(crate) async fn cancel_idle_orphans(&self, input: CancelIdleOrphans<'_>) -> Dispatched {
        let CancelIdleOrphans {
            command,
            events,
            projection,
        } = input;
        let parent_thread_id = thread_id(command);
        let pending: HashMap<String, Value> = events
            .iter()
            .filter(|event| text(event, "type") == Some("subagent.updated"))
            .map(|event| &event["payload"])
            .map(|task| (required(task, "id").to_owned(), task.clone()))
            .collect();
        let mut children: HashMap<&str, Option<ThreadRecords>> = HashMap::new();
        let mut idle_children: HashMap<&str, bool> = HashMap::new();
        let mut nodes: Option<Vec<Value>> = None;
        for recorded in &projection.subagents {
            let task = pending.get(required(recorded, "id")).unwrap_or(recorded);
            let Some(child_thread_id) = text(task, "childThreadId") else {
                continue;
            };
            if text(task, "origin") != Some("app_owned")
                || !is_orchestration_v2_work_active(required(task, "status"))
            {
                continue;
            }
            if !children.contains_key(child_thread_id) {
                let child = self.read_orphan_child(child_thread_id).await?;
                children.insert(child_thread_id, child);
            }
            let Some(Some(child)) = children.get(child_thread_id) else {
                continue;
            };
            let lineage = &child.thread["lineage"];
            if text(lineage, "parentThreadId") != Some(parent_thread_id)
                || text(lineage, "relationshipToParent") != Some("subagent")
                || is_bound_to_child_run(task, child)
            {
                continue;
            }
            let idle = match idle_children.get(child_thread_id) {
                Some(idle) => *idle,
                None => self
                    .is_idle_child(child)
                    .await
                    .map_err(projection_error(parent_thread_id))?,
            };
            idle_children.insert(child_thread_id, idle);
            if !idle {
                continue;
            }
            // Stop can cancel an idle orphan without guessing which completed run owned its
            // result.
            let now = self.now();
            if nodes.is_none() {
                let records = self
                    .projection_store
                    .get_thread_records(
                        parent_thread_id,
                        &[ProjectionRecordField::Nodes],
                        ProjectionRecordFilter::default(),
                    )
                    .await
                    .map_err(projection_error(parent_thread_id))?;
                nodes = Some(records.nodes);
            }
            self.write_app_owned_task(WriteAppOwnedTask {
                command,
                events: &mut *events,
                task: &cancelled_app_owned_task(task, &now),
                nodes: nodes.as_deref().unwrap_or_default(),
                turn_items: &projection.turn_items,
                now: &now,
            })
            .await?;
        }
        Ok(())
    }

    /// The child of a task, or `None` when its thread is gone.
    async fn read_orphan_child(&self, child_thread_id: &str) -> Dispatched<Option<ThreadRecords>> {
        use ProjectionRecordField as Field;
        let child = self
            .projection_store
            .get_thread_records(
                child_thread_id,
                &[
                    Field::Runs,
                    Field::ProviderThreads,
                    Field::RuntimeRequests,
                    Field::TurnItems,
                ],
                ProjectionRecordFilter {
                    turn_item_types: strings(&BACKGROUND_ITEM_TYPES),
                    turn_item_statuses: strings(&ACTIVE_STATUSES),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await;
        match child {
            Ok(child) => Ok(Some(child)),
            Err(ControlReadError::ThreadNotFound(_)) => Ok(None),
            Err(cause) => Err(projection_error(child_thread_id)(cause)),
        }
    }

    async fn is_idle_child(&self, child: &ThreadRecords) -> Result<bool, WriteCause> {
        let busy = child
            .runs
            .iter()
            .any(|run| text(run, "status") == Some("queued") || is_active_run(run))
            || child.provider_threads.iter().any(|thread| {
                text(thread, "status") == Some("active")
                    || !list(thread, "pendingBackgroundTasks").is_empty()
            })
            || child
                .runtime_requests
                .iter()
                .any(|request| text(request, "status") == Some("pending"))
            || !child.turn_items.is_empty();
        if busy {
            return Ok(false);
        }
        for run in &child.runs {
            if self
                .awaits_restart_continuation(required(run, "id"))
                .await?
            {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// Whether a run of the child answers `task`: the child was made for it, or a run names it.
pub(super) fn is_bound_to_child_run(task: &Value, child: &ThreadRecords) -> bool {
    let forked_from = &child.thread["forkedFrom"];
    (text(forked_from, "type") == Some("node") && forked_from["nodeId"] == task["id"])
        || child
            .runs
            .iter()
            .any(|run| run.get("delegatedTaskId") == task.get("id"))
}
