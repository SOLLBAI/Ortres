use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchRemoteDelegatedTaskStop`: only `remoteChild.stoppedThere` changes, so the result
    /// and its delivery stand.
    pub(crate) async fn dispatch_remote_delegated_task_stop(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched {
        let parent_thread_id = required(command, "parentThreadId");
        let task_id = required(command, "taskId");
        let parent = self
            .projection_store
            .get_thread_records(
                parent_thread_id,
                &[ProjectionRecordField::Subagents],
                ProjectionRecordFilter::default(),
            )
            .await
            .map_err(projection_error(parent_thread_id))?;
        let finished = find(&parent.subagents, Some(task_id))
            .filter(|task| text(task, "origin") == Some("app_owned") && !task["result"].is_null());
        let Some((task, remote_child)) =
            finished.and_then(|task| Some((task, task.get("remoteChild")?)))
        else {
            return Err(dispatch_error(
                command,
                format!(
                    "Delegated task {task_id} is not a finished remote task of thread \
                     {parent_thread_id}."
                ),
            ));
        };
        self.emit_remote_stop_owed(command, task, remote_child, events)
    }
}
