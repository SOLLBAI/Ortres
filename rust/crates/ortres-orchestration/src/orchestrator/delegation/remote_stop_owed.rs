use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `emitRemoteStopOwed`: the end that `dispatchRemoteDelegatedTaskComplete` and
    /// `dispatchRemoteDelegatedTaskStop` share. `remote_child` is `task`'s.
    pub(super) fn emit_remote_stop_owed(
        &self,
        command: &Value,
        task: &Value,
        remote_child: &Value,
        events: &mut Events,
    ) -> Dispatched {
        let stop_count = number(remote_child, "stopCount") + 1;
        let owed = json!({"stoppedThere": false, "stopCount": stop_count});
        let now = &self.now();
        let updated = json!({"remoteChild": spread(remote_child, owed), "updatedAt": now});
        let updated = spread(task, updated);
        self.emit(
            events,
            command,
            remote_task_event(command, task, &updated, now),
        );
        Ok(())
    }
}

/// A `subagent.updated` event that stores `updated` for the remote `task`, without its `id`.
pub(super) fn remote_task_event(
    command: &Value,
    task: &Value,
    updated: &Value,
    now: &str,
) -> Value {
    let run_id = task.get("runId").filter(|run_id| !run_id.is_null());
    spread(
        &json!({
            "type": "subagent.updated",
            "threadId": command["parentThreadId"],
            "nodeId": task["id"],
            "driver": task["driver"],
            "occurredAt": now,
            "payload": updated,
        }),
        optional("runId", run_id.cloned()),
    )
}
