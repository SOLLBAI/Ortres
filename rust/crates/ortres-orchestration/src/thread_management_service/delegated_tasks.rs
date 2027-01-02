//! `stopDelegatedTasks`.

use std::collections::HashSet;

use futures::future::BoxFuture;
use ortres_shared::orchestration_timing::is_orchestration_v2_work_active;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Value, json};

use super::errors::ThreadManagementFailure;
use super::{ThreadManagement, ThreadManagementOrchestrator, ThreadRecords};
use crate::orchestrator::DispatchDescendant;
use crate::orchestrator::prelude::{list, optional, required, spread, strings, text};
use crate::orchestrator::stop::has_pending_background_work;

/// The input of `stopDelegatedTasks`.
#[derive(Clone, Copy)]
pub struct StopDelegatedTasksInput<'a, 'd> {
    /// Sends the commands for tasks in a linked environment, in place of `dispatch`.
    pub remote_dispatch: Option<&'a DispatchDescendant<'d>>,
    pub thread_id: &'a str,
    pub command_id: &'a str,
    pub reason: Option<&'a str>,
}

fn is_work_active(task: &Value) -> bool {
    text(task, "status").is_some_and(is_orchestration_v2_work_active)
}

fn is_app_owned(task: &Value) -> bool {
    text(task, "origin") == Some("app_owned")
}

/// Whether a thread's own records hold running or queued work, or work waiting on a tool.
pub(super) fn records_have_active_work(child: &ThreadRecords) -> bool {
    if !child.thread["deletedAt"].is_null() {
        return false;
    }
    let active_run = child.runs.iter().any(|run| {
        matches!(
            text(run, "status"),
            Some("preparing" | "starting" | "running" | "queued")
        ) || !run["delegatedCompletion"]["delivery"].is_null()
    });
    let active_subagent = child.subagents.iter().any(is_work_active);
    let active_item = child.turn_items.iter().any(|item| {
        matches!(
            text(item, "type"),
            Some("command_execution" | "dynamic_tool" | "subagent" | "link_request")
        ) && matches!(
            text(item, "status"),
            Some("pending" | "running" | "waiting")
        )
    });
    active_run || active_subagent || active_item
}

/// `childNeedsStop`. Mirrors what the orchestrator's `thread.stop` would change; a clause missing
/// here leaves that work running.
fn child_needs_stop(child: &ThreadRecords) -> bool {
    if !child.thread["deletedAt"].is_null() {
        return false;
    }
    let status = |run: &Value| text(run, "status").unwrap_or_default().to_owned();
    let latest_run = child.runs.iter().rfind(|run| status(run) != "queued");
    let has_stoppable_run = child.runs.iter().any(|run| {
        matches!(
            status(run).as_str(),
            "preparing" | "starting" | "running" | "queued"
        ) || !run["delegatedCompletion"]["delivery"].is_null()
    });
    let limit_recovery = &child.thread["limitRecovery"];
    let has_pending_recovery = latest_run.is_some_and(|run| match status(run).as_str() {
        "cancelled" => true,
        "failed" => {
            run.get("restartContinuationOfRunId").is_some()
                || limit_recovery["runId"] != run["id"]
                || limit_recovery["autoResume"] != false
        }
        _ => false,
    });
    let has_pending_subagent = child.subagents.iter().any(|task| {
        let of_a_run = !task["runId"].is_null();
        match text(task, "origin") {
            Some("provider_native") => of_a_run && is_work_active(task),
            Some("app_owned") => {
                is_work_active(task)
                    || (of_a_run
                        && !matches!(
                            text(&task["completionDelivery"], "state"),
                            Some("acknowledged" | "delivered" | "disposed")
                        ))
            }
            _ => false,
        }
    });
    has_stoppable_run
        || has_pending_recovery
        || limit_recovery["autoResume"] == true
        || list(&child.thread, "pullRequests")
            .iter()
            .any(|link| link.get("watch").is_some())
        || has_pending_background_work(child, latest_run)
        || child.turn_items.iter().any(|item| {
            text(item, "type") == Some("link_request")
                && text(item, "linkStatus") == Some("pending")
        })
        || has_pending_subagent
}

impl<O: ThreadManagementOrchestrator> ThreadManagement<O> {
    /// `stopDelegatedTasks`. A task that cannot be stopped does not keep the others running: its
    /// failure is answered once all were tried.
    pub fn stop_delegated_tasks<'a, 'd: 'a>(
        &'a self,
        input: StopDelegatedTasksInput<'a, 'd>,
    ) -> BoxFuture<'a, Result<(), ThreadManagementFailure>> {
        Box::pin(async move {
            let subagents = self
                .services
                .orchestrator
                .get_thread_records(
                    input.thread_id,
                    &[ProjectionRecordField::Subagents],
                    ProjectionRecordFilter::default(),
                )
                .await?
                .subagents;
            let candidate_ids: Vec<String> = subagents
                .iter()
                .filter(|task| is_app_owned(task))
                .filter_map(|task| text(task, "childThreadId"))
                .map(str::to_owned)
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            let mut active_children: HashSet<String> = subagents
                .iter()
                .filter(|task| is_app_owned(task) && is_work_active(task))
                .filter_map(|task| text(task, "childThreadId"))
                .map(str::to_owned)
                .collect();
            if !candidate_ids.is_empty() {
                active_children.extend(
                    self.services
                        .orchestrator
                        .list_children_with_active_work(&candidate_ids)
                        .await?,
                );
            }
            let mut first_failure = None;
            let mut stopped_children = HashSet::new();
            for task in subagents.iter().filter(|task| is_app_owned(task)) {
                let stopped = match text(task, "childThreadId") {
                    // A task in a linked environment ends here; its follower then stops it there.
                    // One with its result keeps it, but its thread there may run follow-up work.
                    None if task.get("remoteChild").is_none() => continue,
                    None => self.stop_remote_task(&input, task).await,
                    // Follow-up tasks reuse a child thread; walk its subtree only once.
                    Some(child) if !stopped_children.insert(child) => continue,
                    Some(child) if !active_children.contains(child) => continue,
                    Some(child) => self.stop_child_thread(&input, child, true).await,
                };
                let Err(error) = stopped else { continue };
                if error.is_defect() {
                    return Err(error);
                }
                tracing::warn!(
                    parent_thread_id = input.thread_id,
                    task_id = text(task, "id"),
                    child_thread_id = text(task, "childThreadId"),
                    %error,
                    "Unable to stop a delegated task"
                );
                first_failure.get_or_insert(error);
            }
            first_failure.map_or(Ok(()), Err)
        })
    }

    async fn stop_remote_task(
        &self,
        input: &StopDelegatedTasksInput<'_, '_>,
        task: &Value,
    ) -> Result<(), ThreadManagementFailure> {
        let command_id = format!("{}:stop:{}", input.command_id, required(task, "id"));
        let command = if task["result"].is_null() {
            json!({
                "type": "delegated_task.remote.complete",
                "commandId": command_id,
                "parentThreadId": input.thread_id,
                "taskId": task["id"],
                "status": "interrupted",
                "result": match input.reason {
                    None => "Stopped with its parent.".to_owned(),
                    Some(reason) => format!("Stopped with its parent: {reason}"),
                },
            })
        } else {
            json!({
                "type": "delegated_task.remote.stop",
                "commandId": command_id,
                "parentThreadId": input.thread_id,
                "taskId": task["id"],
            })
        };
        match input.remote_dispatch {
            Some(remote_dispatch) => remote_dispatch(command).await.map(drop)?,
            None => self.dispatch(&command).await.map(drop)?,
        }
        Ok(())
    }

    /// Stops a child thread when it works, and then what it delegated.
    async fn stop_child_thread(
        &self,
        input: &StopDelegatedTasksInput<'_, '_>,
        thread_id: &str,
        is_active: bool,
    ) -> Result<(), ThreadManagementFailure> {
        let (should_stop, has_app_owned_children) = if is_active {
            (true, true)
        } else {
            let child = self
                .services
                .orchestrator
                .get_thread_records(
                    thread_id,
                    &[
                        ProjectionRecordField::Runs,
                        ProjectionRecordField::ProviderThreads,
                        ProjectionRecordField::TurnItems,
                        ProjectionRecordField::Subagents,
                    ],
                    ProjectionRecordFilter {
                        turn_item_types: strings(&[
                            "command_execution",
                            "dynamic_tool",
                            "subagent",
                            "link_request",
                        ]),
                        turn_item_statuses: strings(&["pending", "running", "waiting"]),
                        ..ProjectionRecordFilter::default()
                    },
                )
                .await?;
            (
                child_needs_stop(&child),
                child.subagents.iter().any(is_app_owned),
            )
        };
        if should_stop {
            let command = json!({
                "type": "thread.stop",
                "commandId": format!("{}:stop:{thread_id}", input.command_id),
                "threadId": thread_id,
                "stopDelegatedTasks": false,
            });
            self.dispatch(&spread(&command, optional("reason", input.reason)))
                .await?;
        }
        if has_app_owned_children {
            self.stop_delegated_tasks(StopDelegatedTasksInput {
                remote_dispatch: None,
                thread_id,
                command_id: input.command_id,
                reason: input.reason,
            })
            .await?;
        }
        Ok(())
    }
}
