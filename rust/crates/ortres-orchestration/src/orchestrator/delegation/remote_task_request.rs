use super::task_records::{follow_up_owner_run, task_node, task_turn_item};
use crate::orchestrator::message::records::picked;
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchRemoteDelegatedTaskRequest`: the task, its node and its turn item, as a local
    /// delegation records them, but no child thread here.
    pub(crate) async fn dispatch_remote_delegated_task_request(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched {
        let parent_thread_id = required(command, "parentThreadId");
        let parent_run_id = required(command, "parentRunId");
        let parent = self
            .projection_store
            .get_thread_records(
                parent_thread_id,
                &[
                    ProjectionRecordField::Runs,
                    ProjectionRecordField::ProviderTurns,
                    ProjectionRecordField::Attempts,
                    ProjectionRecordField::Subagents,
                ],
                ProjectionRecordFilter::default(),
            )
            .await
            .map_err(projection_error(parent_thread_id))?;
        let remote_child = &command["remoteChild"];
        // A follow-up to a finished task there binds as one to a child here does.
        let follows_up = parent.subagents.iter().any(|task| {
            !task["result"].is_null()
                && task.get("remoteChild").is_some_and(|child| {
                    child["environmentId"] == remote_child["environmentId"]
                        && child["threadId"] == remote_child["threadId"]
                })
        });
        let parent_run = if follows_up {
            follow_up_owner_run(&parent.runs)?.filter(|run| run["id"] == command["parentRunId"])
        } else {
            find(&parent.runs, Some(parent_run_id)).filter(|run| is_active_run(run))
        };
        let Some(parent_run) = parent_run.filter(|run| !run["rootNodeId"].is_null()) else {
            return Err(dispatch_error(
                command,
                format!("Parent run {parent_run_id} is not active."),
            ));
        };
        if self
            .stop_reached_run(command, parent_thread_id, parent_run_id)
            .await?
        {
            return Err(dispatch_error(
                command,
                format!("Parent run {parent_run_id} is stopping."),
            ));
        }
        let now = &self.now();
        let model_selection = &command["modelSelection"];
        let task_title = &self.delegated_task_title(command, &parent.thread).await?;
        let task = json!({
            "id": derive::delegated_task_node(command_id(command)),
            "threadId": parent_thread_id,
            "runId": parent_run_id,
            "parentNodeId": command["parentNodeId"],
            "origin": "app_owned",
            "createdBy": "agent",
            "driver": command["driver"],
            "providerInstanceId": model_selection["instanceId"],
            "providerThreadId": null,
            "childThreadId": null,
            "remoteChild": remote_child,
            "nativeTaskRef": null,
            "prompt": command["task"],
            "title": command["title"],
            "model": model_selection["model"],
            "modelSelection": model_selection,
            "status": "running",
            "result": null,
            "startedAt": now,
            "completedAt": null,
            "updatedAt": now,
        });
        let task = spread(&task, picked(command, &["completionWake"]));
        let turn_item = task_turn_item(
            command,
            &task,
            parent_run,
            &parent,
            self.next_turn_item_ordinal(&parent).await?,
            text(command, "title").unwrap_or(task_title),
        );
        self.emit_task(
            events,
            command,
            &task,
            task_node(&task, parent_run),
            turn_item,
        );
        Ok(())
    }
}
