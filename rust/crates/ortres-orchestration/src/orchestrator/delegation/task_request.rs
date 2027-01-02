use ortres_provider::provider_core::server_subagent_projection::{
    MakeSubagentChildThreadInput, SubagentThreadTitleInput, make_subagent_child_thread,
    subagent_thread_title,
};
use ortres_store::payload_scalars::iso_time;

use super::task_records::{task_node, task_turn_item};
use crate::orchestrator::message::records::picked;
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchDelegatedTaskRequest`.
    pub(crate) async fn dispatch_delegated_task_request(
        &self,
        command: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let parent_thread_id = required(command, "parentThreadId");
        let parent_run_id = required(command, "parentRunId");
        let parent_node_id = required(command, "parentNodeId");
        let parent = self
            .projection_store
            .get_run_provider_records(parent_thread_id, parent_run_id, parent_node_id)
            .await
            .map_err(projection_error(parent_thread_id))?;
        let parent_run = match find(&parent.runs, Some(parent_run_id)) {
            Some(run)
                if is_active_run(run) || self.background_subagent_outlives_run(run).await? =>
            {
                run
            }
            _ => {
                return Err(dispatch_error(
                    command,
                    format!("Parent run {parent_run_id} is not active."),
                ));
            }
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
        let belongs = find(&parent.nodes, Some(parent_node_id))
            .is_some_and(|node| node["runId"] == parent_run["id"]);
        if !belongs || parent_run["rootNodeId"].is_null() {
            return Err(dispatch_error(
                command,
                format!("Parent node {parent_node_id} is not part of active run {parent_run_id}."),
            ));
        }

        let model_selection = &command["modelSelection"];
        let instance_id = required(model_selection, "instanceId");
        let adapter = self
            .services
            .provider_adapters
            .get(instance_id)
            .await
            .map_err(|cause| OrchestratorError::ProviderAdapter {
                command_id: command_id(command).to_owned(),
                provider_instance_id: instance_id.to_owned(),
                cause: Some(cause.into()),
            })?;

        let now = &iso_time(&command["createdAt"]).unwrap_or_else(|| self.now());
        let task_id = &derive::delegated_task_node(command_id(command));
        let child_thread_id = &derive::delegated_task_thread(command_id(command));
        let task_title = &self.delegated_task_title(command, &parent.thread).await?;
        let child_thread = spread(
            &make_subagent_child_thread(&MakeSubagentChildThreadInput {
                parent_thread: parent.thread.clone(),
                child_thread_id: child_thread_id.clone(),
                parent_node_id: task_id.clone(),
                active_provider_thread_id: None,
                provider_instance_id: instance_id.to_owned(),
                model_selection: model_selection.clone(),
                title: task_title.clone(),
                now: json!(now),
                created_by: command["createdBy"].clone(),
                creation_source: command["creationSource"].clone(),
            }),
            json!({
                "runtimeMode": command["runtimeMode"],
                "interactionMode": command["interactionMode"],
            }),
        );
        let child_thread = match command.get("projectId") {
            Some(project_id) => spread(
                &child_thread,
                json!({
                    "projectId": project_id,
                    "branch": null,
                    "worktreePath": null,
                }),
            ),
            None => child_thread,
        };
        let (child_thread, dispatch_mode) = match command.get("workspaceStrategy") {
            None => (child_thread, json!({"type": "start_immediately"})),
            Some(strategy) => (
                spread(&child_thread, json!({"branch": null, "worktreePath": null})),
                json!({"type": "defer_start", "workspaceStrategy": strategy}),
            ),
        };
        let task = json!({
            "id": task_id,
            "threadId": parent_thread_id,
            "runId": parent_run_id,
            "parentNodeId": parent_node_id,
            "origin": "app_owned",
            "createdBy": command["createdBy"],
            "driver": adapter.driver(),
            "providerInstanceId": instance_id,
            "providerThreadId": null,
            "childThreadId": child_thread_id,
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

        let child_event = json!({
            "type": "thread.created",
            "threadId": child_thread_id,
            "driver": adapter.driver(),
            "providerInstanceId": instance_id,
            "occurredAt": now,
            "payload": child_thread,
        });
        self.emit(events, command, child_event);
        self.emit_task(
            events,
            command,
            &task,
            task_node(&task, parent_run),
            turn_item,
        );

        let child_message = json!({
            "type": "message.dispatch",
            "createdBy": command["createdBy"],
            "creationSource": command["creationSource"],
            "commandId": command["commandId"],
            "threadId": child_thread_id,
            "senderThreadId": parent_thread_id,
            "messageId": derive::delegated_task_message(command_id(command)),
            "text": command["task"],
            "attachments": [],
            "modelSelection": model_selection,
            "dispatchMode": dispatch_mode,
        });
        self.dispatch_message(&child_message, events, effects)
            .await?;

        let child = self
            .get_projection_with_pending_events(child_thread_id, events, None)
            .await?;
        let Some(child_run) = child.runs.first() else {
            return Err(dispatch_error(
                command,
                format!("Delegated child thread {child_thread_id} did not create a run."),
            ));
        };
        let transfer_id = self.services.id_allocator.context_transfer(
            parent_thread_id,
            child_thread_id,
            "subagent_spawn",
        );
        let source_point = spread(
            &context_source_point_for_run(&parent, parent_run),
            json!({"turnItemId": derive::delegated_task_turn_item(command_id(command))}),
        );
        let transfer = json!({
            "type": "context-transfer.created",
            "threadId": child_thread_id,
            "runId": child_run["id"],
            "providerInstanceId": instance_id,
            "occurredAt": now,
            "payload": {
                "id": transfer_id,
                "type": "subagent_spawn",
                "sourceThreadId": parent_thread_id,
                "targetThreadId": child_thread_id,
                "sourcePoint": source_point,
                "basePoint": null,
                "sourceProviderInstanceId": parent_run["providerInstanceId"],
                "targetProviderInstanceId": instance_id,
                "targetRunId": child_run["id"],
                "status": "consumed",
                "resolution": null,
                "createdBy": command["createdBy"],
                "error": null,
                "createdAt": now,
                "updatedAt": now,
                "consumedAt": now,
            },
        });
        self.emit(events, command, transfer);
        Ok(())
    }

    /// The title of a task on `parent`, from the command that starts it.
    pub(super) async fn delegated_task_title(
        &self,
        command: &Value,
        parent: &Value,
    ) -> Dispatched<String> {
        let ordinal = self.subagent_count(required(parent, "id")).await? + 1;
        Ok(subagent_thread_title(&SubagentThreadTitleInput {
            parent_title: required(parent, "title").to_owned(),
            title: text(command, "title").map(str::to_owned),
            prompt: required(command, "task").to_owned(),
            ordinal,
        }))
    }

    /// The node, the record and the turn item of a new `task`, in this order.
    pub(super) fn emit_task(
        &self,
        events: &mut Events,
        command: &Value,
        task: &Value,
        node: Value,
        turn_item: Value,
    ) {
        for (event_type, payload) in [
            ("node.updated", node),
            ("subagent.updated", task.clone()),
            ("turn-item.updated", turn_item),
        ] {
            let event = json!({
                "type": event_type,
                "threadId": task["threadId"],
                "runId": task["runId"],
                "nodeId": task["id"],
                "driver": task["driver"],
                "providerInstanceId": task["providerInstanceId"],
                "occurredAt": task["startedAt"],
                "payload": payload,
            });
            self.emit(events, command, event);
        }
    }
}

#[cfg(test)]
mod tests;
