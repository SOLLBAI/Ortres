use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchThreadProjectAdoptFolder`.
    pub(crate) async fn dispatch_thread_project_adopt_folder(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched {
        let thread_id = required(command, "threadId");
        let refuse = |cause: &str| dispatch_error(command, format!("Thread {thread_id} {cause}"));
        let projection = self
            .projection_store
            .get_thread_records(
                thread_id,
                &[
                    ProjectionRecordField::Runs,
                    ProjectionRecordField::RuntimeRequests,
                ],
                ProjectionRecordFilter {
                    turn_item_types: strings(&[]),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await
            .map_err(projection_error(thread_id))?;
        let thread = &projection.thread;
        if !thread["deletedAt"].is_null() {
            return Err(refuse("is deleted."));
        }
        if thread_has_unfinished_work(&projection) {
            return Err(refuse(
                "still has work in progress. Finish or stop it first.",
            ));
        }
        let current = self
            .projection_store
            .get_project(required(thread, "projectId"))
            .await
            .map_err(map_dispatch_error(command))?;
        let project_id = required(command, "projectId");
        let target = self
            .projection_store
            .get_project(project_id)
            .await
            .map_err(map_dispatch_error(command))?;
        let Some(target) = target.filter(|project| project.deleted_at.is_none()) else {
            return Err(refuse(&format!(
                "cannot move to missing project {project_id}."
            )));
        };
        // The thread always lands in the project root, so the move must not change its cwd.
        let cwd = text(thread, "worktreePath").or_else(|| {
            current
                .as_ref()
                .map(|project| project.workspace_root.as_str())
        });
        if cwd != Some(target.workspace_root.as_str()) {
            return Err(refuse(&format!(
                "does not work in {}.",
                target.workspace_root
            )));
        }
        let now = self.now();
        let changes = json!({"projectId": project_id, "worktreePath": null, "updatedAt": now});
        self.emit(
            events,
            command,
            json!({
                "type": "thread.metadata-updated",
                "threadId": thread_id,
                "providerInstanceId": thread["providerInstanceId"],
                "occurredAt": now,
                "payload": spread(thread, changes),
            }),
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests;
