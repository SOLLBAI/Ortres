use crate::orchestrator::prelude::*;

/// `command` is a `run.interrupt`, a `thread.stop` or a `subagent.stop`.
pub(crate) struct WriteAppOwnedTask<'a> {
    pub command: &'a Value,
    pub events: &'a mut Events,
    pub task: &'a Value,
    pub nodes: &'a [Value],
    pub turn_items: &'a [Value],
    pub now: &'a str,
}

impl Orchestrator {
    /// `writeAppOwnedTask`: writes a parent's app-owned task, and sets its node and turn items to
    /// the task's status.
    pub(crate) async fn write_app_owned_task(&self, input: WriteAppOwnedTask<'_>) -> Dispatched {
        let WriteAppOwnedTask {
            command,
            events,
            task,
            now,
            ..
        } = input;
        let mut write = |event_type: &str, payload: Value| {
            let event = json!({
                "type": event_type,
                "threadId": command["threadId"],
                "nodeId": task["id"],
                "occurredAt": now,
                "payload": payload,
            });
            self.emit(events, command, event);
        };
        let ended = json!({"status": task["status"], "completedAt": task["completedAt"]});
        write("subagent.updated", task.clone());
        if let Some(node) = find(input.nodes, text(task, "id")) {
            write("node.updated", spread(node, ended.clone()));
        }
        for item in input.turn_items {
            if text(item, "type") != Some("subagent") || item["subagentId"] != task["id"] {
                continue;
            }
            let item = spread(item, ended.clone());
            write(
                "turn-item.updated",
                spread(&item, json!({"updatedAt": now})),
            );
        }
        Ok(())
    }
}
