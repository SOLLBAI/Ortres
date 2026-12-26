use std::collections::HashSet;

use ortres_shared::orchestration_timing::is_orchestration_v2_work_active;

use crate::orchestrator::delegated_child::task_runs::{
    awaits_work, delegated_task_runs, run_outcome,
};
use crate::orchestrator::prelude::*;

/// `command` is the child's `thread.stop`.
pub(crate) struct CancelDelegatedTask<'a> {
    pub parent_thread_id: &'a str,
    pub task_id: &'a str,
    pub command: &'a Value,
    pub stop_descendants: StopDescendants<'a>,
}

/// The latest run that a follow-up of the child started for the task.
fn follow_up_run<'a>(child: &'a ThreadRecords, task_id: &str) -> Option<&'a Value> {
    child
        .runs
        .iter()
        .filter(|run| text(run, "delegatedTaskId") == Some(task_id))
        .max_by_key(|run| number(run, "ordinal"))
}

/// Whether the task still waits for its child.
fn is_unsettled(child: &ThreadRecords, task_id: &str) -> Dispatched<bool> {
    let Some(run) = follow_up_run(child, task_id) else {
        let forked_from = &child.thread["forkedFrom"];
        return Ok(text(forked_from, "type") == Some("node")
            && text(forked_from, "nodeId") == Some(task_id)
            && text(&progress_after_turn(child), "state") != Some("result_available"));
    };
    if delegated_task_terminal_status(&run_outcome(run)?).is_none() {
        return Ok(true);
    }
    awaits_work(child, &delegated_task_runs(child, task_id)?, false)
}

/// The run that the cancelled task ends with.
fn cancelled_run(child: &ThreadRecords, task_id: &str) -> Option<Value> {
    if let Some(run) = follow_up_run(child, task_id) {
        return Some(run.clone());
    }
    let monitor_run_ids: HashSet<&str> = child
        .messages
        .iter()
        .filter(|message| text(&message["notification"]["source"], "kind") == Some("monitor"))
        .filter_map(|message| text(message, "runId"))
        .collect();
    let active_run = child
        .runs
        .iter()
        .filter(|run| is_live_run(run) && !monitor_run_ids.contains(required(run, "id")))
        .max_by_key(|run| number(run, "ordinal"));
    active_run
        .cloned()
        .or_else(|| Some(progress_after_turn(child)["resultRun"].clone()))
        .filter(|run| !run.is_null())
}

impl Orchestrator {
    /// `cancelDelegatedTask`: stops the child and marks its task cancelled in one commit.
    pub(crate) async fn cancel_delegated_task(&self, input: CancelDelegatedTask<'_>) -> Dispatched {
        let CancelDelegatedTask {
            parent_thread_id,
            task_id,
            command,
            stop_descendants,
        } = input;
        let child_thread_id = required(command, "threadId");
        self.with_thread_lock(parent_thread_id, async {
            let tasks = self
                .projection_store
                .get_thread_records(
                    parent_thread_id,
                    &[ProjectionRecordField::Subagents],
                    ProjectionRecordFilter {
                        subagent_ids: strings(&[task_id]),
                        ..ProjectionRecordFilter::default()
                    },
                )
                .await
                .map_err(map_dispatch_error(command))?
                .subagents;
            let task = find(&tasks, Some(task_id)).filter(|task| {
                text(task, "origin") == Some("app_owned")
                    && text(task, "childThreadId") == Some(child_thread_id)
                    && is_orchestration_v2_work_active(required(task, "status"))
            });
            let child = self.read_cancelled_child(command).await?;
            let is_unsettled = is_unsettled(&child, task_id)?;
            let task = task.filter(|_| is_unsettled);
            let stop = self.stop_cancelled_child(command, task_id, task, stop_descendants);
            self.with_thread_lock(child_thread_id, stop).await?;
            self.finalize_app_owned_subagent(
                child_thread_id,
                FinalizeAppOwnedSubagent {
                    settled_continuation_of: None,
                    sync_run_id: None,
                },
            )
            .await
            .map_err(map_dispatch_error(command))
        })
        .await
    }

    async fn read_cancelled_child(&self, command: &Value) -> Dispatched<ThreadRecords> {
        use ProjectionRecordField as Field;
        self.projection_store
            .get_thread_records(
                required(command, "threadId"),
                &[
                    Field::Runs,
                    Field::Messages,
                    Field::Subagents,
                    Field::ProviderThreads,
                ],
                ProjectionRecordFilter {
                    message_roles: strings(&["user"]),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await
            .map_err(map_dispatch_error(command))
    }

    /// Runs under the child's lock. `task` is the task to mark, if it still waits.
    async fn stop_cancelled_child(
        &self,
        command: &Value,
        task_id: &str,
        task: Option<&Value>,
        stop_descendants: StopDescendants<'_>,
    ) -> Dispatched {
        let child_thread_id = required(command, "threadId");
        // Hold intake closed until descendants stop and this thread's Stop commits.
        stop_descendants(Box::new(move |command| {
            Box::pin(async move {
                if command_thread_id(&command) == Some(child_thread_id) {
                    self.dispatch_with_receipt_effect(&command, &[], None).await
                } else {
                    self.dispatch_with_receipt(&command).await
                }
            })
        }))
        .await?;
        let child = self.read_cancelled_child(command).await?;
        let cancelled_run = cancelled_run(&child, task_id);
        let cancelled_task = task.zip(cancelled_run).map(|(task, run)| {
            spread(
                task,
                json!({"cancelledRunId": run["id"], "updatedAt": self.now()}),
            )
        });
        // The marker, Stop receipt and interrupt outbox commit together under both locks.
        self.dispatch_with_receipt_effect(command, &[], cancelled_task.as_ref())
            .await?;
        Ok(())
    }
}
