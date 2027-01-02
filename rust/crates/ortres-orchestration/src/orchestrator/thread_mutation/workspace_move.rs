use super::shared::{DetachReason, UpdatedThread, is_live_session};
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `thread.workspace.move` of `dispatchThreadMutation`.
    pub(super) async fn thread_workspace_move(
        &self,
        command: &Value,
        thread: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let thread_id = required(command, "threadId");
        let reject = |cause: &str| dispatch_error(command, cause.to_owned());
        if matches!(
            text(&thread["handoff"], "state"),
            Some("pending" | "departing" | "departed")
        ) {
            return Err(reject("This thread cannot change workspace."));
        }
        if command["expectedProjectId"] != thread["projectId"]
            || command["expectedWorktreePath"] != thread["worktreePath"]
        {
            return Err(reject("The thread's workspace changed. Try again."));
        }
        if !thread["archivedAt"].is_null()
            || text(&thread["lineage"], "relationshipToParent") == Some("subagent")
        {
            return Err(reject(
                "Only active threads outside a subagent session can change workspace.",
            ));
        }
        let records = self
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
        if thread_has_unfinished_work(&records) {
            return Err(reject(
                "Finish or stop the thread's current work before moving it.",
            ));
        }
        let project_id = required(command, "projectId");
        let target = self
            .projection_store
            .get_project(project_id)
            .await
            .map_err(map_dispatch_error(command))?;
        if !target
            .as_ref()
            .is_some_and(|project| project.deleted_at.is_none() && project.archived_at.is_none())
        {
            return Err(reject("The destination project is unavailable."));
        }
        let workspace_changed = project_id != required(thread, "projectId")
            || command["worktreePath"] != thread["worktreePath"];
        let context = self
            .projection_store
            .get_thread_provider_context(thread_id, None)
            .await
            .map_err(map_dispatch_error(command))?;
        let live_sessions: Vec<Value> = context
            .provider_sessions
            .iter()
            .filter(is_live_session)
            .cloned()
            .collect();
        let now = self.now();
        let mut changes = json!({
            "projectId": project_id,
            "worktreePath": command["worktreePath"],
        });
        if workspace_changed {
            changes = spread(
                &changes,
                json!({"branch": null, "branchPullRequest": null, "updatedAt": now}),
            );
        }
        let updated = spread(thread, changes);
        self.emit_updated_thread(
            command,
            &UpdatedThread {
                event_type: "thread.metadata-updated",
                thread,
                updated: &updated,
                now: &now,
            },
            events,
            effects,
        );
        self.detach_live_sessions(
            command,
            &live_sessions,
            DetachReason::WorkspaceChanged,
            &now,
            events,
            effects,
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests;
