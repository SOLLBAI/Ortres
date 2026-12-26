use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchCreatedThreadRecord`.
    pub(crate) async fn dispatch_created_thread_record(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched {
        let parent_thread_id = required(command, "parentThreadId");
        let target_thread_id = required(command, "targetThreadId");
        let parent_projection = self.read_created_thread(parent_thread_id).await?;
        let target_projection = self.read_created_thread(target_thread_id).await?;
        let parent_run_id = required(command, "parentRunId");
        let parent_node_id = required(command, "parentNodeId");
        let parent_run = find(&parent_projection.runs, Some(parent_run_id));
        let parent_node = find(&parent_projection.nodes, Some(parent_node_id));
        let parent_run = parent_run.filter(|run| {
            text(run, "rootNodeId") == Some(parent_node_id)
                && parent_node.is_some_and(|node| text(node, "runId") == Some(parent_run_id))
        });
        let Some(parent_run) = parent_run else {
            return Err(dispatch_error(
                command,
                format!("Parent node {parent_node_id} is not the root of run {parent_run_id}."),
            ));
        };
        let target = &target_projection.thread;
        if parent_projection.thread["projectId"] != target["projectId"] {
            return Err(dispatch_error(
                command,
                format!("Target thread {target_thread_id} belongs to another project."),
            ));
        }
        if let Some(target_run_id) = text(command, "targetRunId")
            && find(&target_projection.runs, Some(target_run_id)).is_none()
        {
            return Err(dispatch_error(
                command,
                format!("Target run {target_run_id} does not belong to thread {target_thread_id}."),
            ));
        }

        let now = self.now();
        let provider_turn = provider_turn_for_run(&parent_projection, parent_run);
        let turn_item = json!({
            "id": derive::created_thread_turn_item(command_id(command)),
            "threadId": parent_thread_id,
            "runId": parent_run_id,
            "nodeId": parent_node_id,
            "providerThreadId": parent_run["providerThreadId"],
            "providerTurnId": provider_turn.map(|turn| &turn["id"]),
            "nativeItemRef": null,
            "parentItemId": null,
            "ordinal": self.next_turn_item_ordinal(&parent_projection).await?,
            "status": "completed",
            "title": target["title"],
            "startedAt": now,
            "completedAt": now,
            "updatedAt": now,
            "type": "thread_created",
            "targetThreadId": target_thread_id,
            "targetRunId": command["targetRunId"],
            "targetProviderInstanceId": target["modelSelection"]["instanceId"],
            "targetModel": target["modelSelection"]["model"],
        });
        self.emit(
            events,
            command,
            json!({
                "type": "turn-item.updated",
                "threadId": parent_thread_id,
                "runId": parent_run_id,
                "nodeId": parent_node_id,
                "providerInstanceId": parent_run["providerInstanceId"],
                "occurredAt": now,
                "payload": turn_item,
            }),
        );
        Ok(())
    }

    async fn read_created_thread(&self, thread_id: &str) -> Dispatched<ThreadRecords> {
        use ProjectionRecordField as Field;
        self.projection_store
            .get_thread_records(
                thread_id,
                &[
                    Field::Runs,
                    Field::Nodes,
                    Field::TurnItems,
                    Field::Attempts,
                    Field::ProviderTurns,
                ],
                ProjectionRecordFilter {
                    turn_item_types: strings(&[]),
                    message_roles: strings(&["user"]),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await
            .map_err(projection_error(thread_id))
    }
}

#[cfg(test)]
mod tests;
