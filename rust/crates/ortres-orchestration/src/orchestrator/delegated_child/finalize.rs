use std::collections::HashSet;

use crate::orchestrator::delegated_child::finalize_task::FinalizeAppOwnedSubagentTask;
use crate::orchestrator::delegated_child::task_runs::run_outcome;
use crate::orchestrator::prelude::*;

/// The options of `finalizeAppOwnedSubagent`.
pub(crate) struct FinalizeAppOwnedSubagent<'a> {
    pub settled_continuation_of: Option<&'a str>,
    pub sync_run_id: Option<&'a str>,
}

impl Orchestrator {
    /// `finalizeAppOwnedSubagent`: records on the parent what the tasks of this child came to.
    /// Callers hold the parent's lock.
    pub(crate) fn finalize_app_owned_subagent<'a>(
        &'a self,
        child_thread_id: &'a str,
        options: FinalizeAppOwnedSubagent<'a>,
    ) -> BoxFuture<'a, Dispatched> {
        Box::pin(async move {
            let child = self
                .projection_store
                .get_thread_records(
                    child_thread_id,
                    &[ProjectionRecordField::ContextTransfers],
                    ProjectionRecordFilter::default(),
                )
                .await
                .map_err(projection_error(child_thread_id))?;
            let lineage = &child.thread["lineage"];
            let forked_from = &child.thread["forkedFrom"];
            let (Some("subagent"), Some(parent_thread_id), Some("node")) = (
                text(lineage, "relationshipToParent"),
                text(lineage, "parentThreadId"),
                text(forked_from, "type"),
            ) else {
                return Ok(());
            };
            let first_task_id = required(forked_from, "nodeId");
            // Each task of this child names it, so the parent's other tasks stay unread.
            let tasks = self
                .projection_store
                .get_thread_records(
                    parent_thread_id,
                    &[ProjectionRecordField::Subagents],
                    ProjectionRecordFilter {
                        subagent_child_thread_ids: strings(&[child_thread_id]),
                        ..ProjectionRecordFilter::default()
                    },
                )
                .await
                .map_err(projection_error(parent_thread_id))?
                .subagents;
            let result_sent = child.context_transfers.iter().any(|transfer| {
                text(transfer, "type") == Some("subagent_result")
                    && text(transfer, "sourceThreadId") == Some(child_thread_id)
                    && text(transfer, "targetThreadId") == Some(parent_thread_id)
            });
            let open_tasks: Vec<&Value> = tasks
                .iter()
                .filter(|task| {
                    text(task, "origin") == Some("app_owned")
                        && text(task, "childThreadId") == Some(child_thread_id)
                        && (task["result"].is_null() || !result_sent)
                })
                .collect();
            let open_task_ids: Vec<String> = open_tasks
                .iter()
                .map(|task| required(task, "id").to_owned())
                .collect();
            let read = self
                .read_delegated_child_controls(child_thread_id, &open_task_ids)
                .await?;
            let progress = &read.progress;
            let has_result = text(progress, "state") == Some("result_available");
            let cancel_awaits_work =
                text(progress, "state") == Some("working") && progress["onlyAwaitsUserRun"] != true;
            let result_run = Some(&progress["resultRun"]).filter(|run| !run.is_null());
            for task in open_tasks {
                // A cancelled task does not wait for the work its cancel is stopping.
                let awaits_work = if task.get("cancelledRunId").is_some() {
                    cancel_awaits_work
                } else {
                    !has_result
                };
                if text(task, "id") == Some(first_task_id) && awaits_work {
                    continue;
                }
                self.finalize_app_owned_subagent_task(
                    &read.controls,
                    FinalizeAppOwnedSubagentTask {
                        settled_continuation_of: options.settled_continuation_of,
                        sync_run_id: options.sync_run_id,
                        task,
                        result_run,
                    },
                )
                .await?;
            }

            // Only the run a cancelled task settled from ends with it. The row read above has no such
            // run yet when this call settled the task, from the same result run.
            let Some(result_run) = result_run else {
                return Ok(());
            };
            let result_task_id = text(result_run, "delegatedTaskId").unwrap_or(first_task_id);
            let task_cancelled = find(&tasks, Some(result_task_id))
                .and_then(|task| text(task, "cancelledRunId"))
                .is_some_and(|run_id| run_id == required(result_run, "id"));
            let awaits_work = if task_cancelled {
                cancel_awaits_work
            } else {
                !has_result
            };
            if awaits_work {
                return Ok(());
            }
            let was_stopped = matches!(
                delegated_task_terminal_status(&run_outcome(result_run)?),
                Some("interrupted" | "cancelled")
            );
            if !was_stopped && !task_cancelled {
                return Ok(());
            }
            let awaits_continuation = self
                .child_awaits_restart_continuation(
                    &read.controls.records.runs,
                    result_run,
                    options.settled_continuation_of,
                )
                .await
                .map_err(projection_error(child_thread_id))?;
            if awaits_continuation {
                return Ok(());
            }
            self.dismiss_task_questions(child_thread_id, &read.controls.records.runs, result_run)
                .await
        })
    }

    /// Dismisses the questions that the stopped `result_run` left open. Callers hold the parent
    /// lock; dismiss takes the child lock, as follow-up intake does.
    async fn dismiss_task_questions(
        &self,
        child_thread_id: &str,
        runs: &[Value],
        result_run: &Value,
    ) -> Dispatched {
        let read = |field: ProjectionRecordField| async move {
            self.projection_store
                .get_thread_records(child_thread_id, &[field], ProjectionRecordFilter::default())
                .await
                .map_err(projection_error(child_thread_id))
        };
        let mut questions = read(ProjectionRecordField::RuntimeRequests)
            .await?
            .runtime_requests;
        questions.retain(|request| {
            text(request, "status") == Some("pending")
                && text(request, "kind") == Some("user_input")
                && text(&request["responseCapability"], "type") == Some("message")
        });
        if questions.is_empty() {
            return Ok(());
        }
        let nodes = read(ProjectionRecordField::Nodes).await?.nodes;
        let mut result_run_ids: HashSet<String> = HashSet::new();
        let mut run = Some(result_run.clone());
        while let Some(current) =
            run.filter(|run| result_run_ids.insert(required(run, "id").to_owned()))
        {
            run = match text(&current, "restartContinuationOfRunId") {
                None => None,
                Some(previous) => match find(runs, Some(previous)) {
                    Some(previous) => Some(previous.clone()),
                    None => self
                        .projection_store
                        .get_run(child_thread_id, previous)
                        .await
                        .map_err(projection_error(child_thread_id))?,
                },
            };
        }
        for request in &questions {
            let request_id = required(request, "id");
            let is_of_result = nodes.iter().any(|node| {
                node["id"] == request["nodeId"]
                    && text(node, "runId").is_some_and(|run_id| result_run_ids.contains(run_id))
            });
            if !is_of_result {
                continue;
            }
            let dismiss = json!({
                "type": "thread.user-input.dismiss",
                "commandId": format!("command:system:delegated-task-question:{request_id}"),
                "threadId": child_thread_id,
                "requestId": request_id,
            });
            if let Err(cause) = self.dispatch_with_receipt(&dismiss).await {
                tracing::warn!(request_id, %cause, "Failed to dismiss task question");
            }
        }
        Ok(())
    }
}
