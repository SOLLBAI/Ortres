use super::shared::{UpdatedThread, refuse_archived};
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `thread.pull-request.sync` of `dispatchThreadMutation`.
    pub(super) async fn thread_pull_request_sync(
        &self,
        command: &Value,
        thread: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        refuse_archived(command, thread)?;
        let now = self.now();
        let project_id = required(command, "projectId");
        let project = self
            .projection_store
            .get_project(project_id)
            .await
            .map_err(map_dispatch_error(command))?;
        let thread_id = required(command, "threadId");
        let sequence = self
            .services
            .event_sink
            .latest_sequence(Some(thread_id.to_owned()))
            .await
            .map_err(projection_error(thread_id))?;
        let expected = &command["expected"];
        let linked = command.get("linkedPullRequest");
        let project_matches = project.is_some_and(|project| {
            project.deleted_at.is_none()
                && text(expected, "workspaceRoot") == Some(project.workspace_root.as_str())
        });
        // A replacement rewrites pullRequests, which the expected fields do not capture.
        let replaced_since = linked.is_some()
            && command["snapshotSequence"]
                .as_f64()
                .is_some_and(|snapshot| sequence > snapshot);
        if !project_matches
            || replaced_since
            || thread["projectId"] != command["projectId"]
            || thread["branch"] != expected["branch"]
            || thread["worktreePath"] != expected["worktreePath"]
            || !thread_pull_request_links_equal(
                &thread["linkedPullRequest"],
                &expected["linkedPullRequest"],
            )
            || !thread_pull_request_links_equal(
                &thread["branchPullRequest"],
                &expected["branchPullRequest"],
            )
        {
            return Err(dispatch_error(
                command,
                format!("Thread {thread_id} changed before pull request discovery."),
            ));
        }
        let mut updated = spread(
            thread,
            json!({"branchPullRequest": command["branchPullRequest"]}),
        );
        if let Some(linked) = linked {
            let changes = self.replaced_linked_pull_request(thread, linked, &now);
            updated = spread(&updated, changes);
        }
        self.emit_updated_thread(
            command,
            &UpdatedThread {
                event_type: "thread.pull-request-synced",
                thread,
                updated: &updated,
                now: &now,
            },
            events,
            effects,
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests;
