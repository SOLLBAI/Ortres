//! `dispatchThreadMutation`: one file for every command type. Each function plans the whole of its
//! command, from its own checks to its effects; what several of them share is in [`shared`].

mod active_reorder;
mod archive;
mod auto_settle_set;
mod group_set;
mod interaction_mode_set;
mod issue_link;
mod issue_unlink;
mod mark_unread;
mod metadata_update;
mod model_selection_set;
mod pin;
mod pin_reorder;
mod pull_request_link;
mod pull_request_link_sync;
mod pull_request_sync;
mod pull_request_unlink;
mod pull_request_watch;
mod pull_request_watch_checks_reopen;
mod pull_request_watch_sync;
mod runtime_mode_set;
mod settle;
mod shared;
mod snooze;
mod tag_set;
mod title_regeneration_complete;
mod unarchive;
mod unpin;
mod unsettle;
mod unsnooze;
mod workspace_move;

use super::prelude::*;

impl Orchestrator {
    /// `dispatchThreadMutation`: reads the thread, refuses a deleted one, and hands it on.
    pub(crate) async fn dispatch_thread_mutation(
        &self,
        command: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let thread_id = required(command, "threadId");
        let thread = self
            .projection_store
            .get_thread(thread_id)
            .await
            .map_err(projection_error(thread_id))?;
        if !thread["deletedAt"].is_null() {
            return Err(dispatch_error(
                command,
                format!("Thread {thread_id} is deleted."),
            ));
        }
        let thread = &thread;
        match command_type(command) {
            "thread.archive" => self.thread_archive(command, thread, events, effects).await,
            "thread.unarchive" => {
                self.thread_unarchive(command, thread, events, effects)
                    .await
            }
            "thread.settle" => self.thread_settle(command, thread, events, effects).await,
            "thread.unsettle" => self.thread_unsettle(command, thread, events, effects).await,
            "thread.snooze" => self.thread_snooze(command, thread, events, effects).await,
            "thread.unsnooze" => self.thread_unsnooze(command, thread, events, effects).await,
            "thread.auto-settle.set" => {
                self.thread_auto_settle_set(command, thread, events, effects)
                    .await
            }
            "thread.pin" => self.thread_pin(command, thread, events, effects).await,
            "thread.unpin" => self.thread_unpin(command, thread, events, effects).await,
            "thread.pin.reorder" => {
                self.thread_pin_reorder(command, thread, events, effects)
                    .await
            }
            "thread.active.reorder" => {
                self.thread_active_reorder(command, thread, events, effects)
                    .await
            }
            "thread.tag.set" => self.thread_tag_set(command, thread, events, effects).await,
            "thread.group.set" => {
                self.thread_group_set(command, thread, events, effects)
                    .await
            }
            "thread.mark-unread" => {
                self.thread_mark_unread(command, thread, events, effects)
                    .await
            }
            "thread.metadata.update" => {
                self.thread_metadata_update(command, thread, events, effects)
                    .await
            }
            "thread.workspace.move" => {
                self.thread_workspace_move(command, thread, events, effects)
                    .await
            }
            "thread.pull-request.link" => {
                self.thread_pull_request_link(command, thread, events, effects)
                    .await
            }
            "thread.pull-request.unlink" => {
                self.thread_pull_request_unlink(command, thread, events, effects)
                    .await
            }
            "thread.pull-request-link.sync" => {
                self.thread_pull_request_link_sync(command, thread, events, effects)
                    .await
            }
            "thread.issue.link" => {
                self.thread_issue_link(command, thread, events, effects)
                    .await
            }
            "thread.issue.unlink" => {
                self.thread_issue_unlink(command, thread, events, effects)
                    .await
            }
            "thread.pull-request.watch" => {
                self.thread_pull_request_watch(command, thread, events, effects)
                    .await
            }
            "thread.pull-request-watch.sync" => {
                self.thread_pull_request_watch_sync(command, thread, events, effects)
                    .await
            }
            "thread.pull-request-watch.checks-reopen" => {
                self.thread_pull_request_watch_checks_reopen(command, thread, events, effects)
                    .await
            }
            "thread.pull-request.sync" => {
                self.thread_pull_request_sync(command, thread, events, effects)
                    .await
            }
            "thread.title.regeneration.complete" => {
                self.thread_title_regeneration_complete(command, thread, events, effects)
                    .await
            }
            "thread.runtime-mode.set" => {
                self.thread_runtime_mode_set(command, thread, events, effects)
                    .await
            }
            "thread.interaction-mode.set" => {
                self.thread_interaction_mode_set(command, thread, events, effects)
                    .await
            }
            "thread.model-selection.set" | "provider.switch" => {
                self.thread_model_selection_set(command, thread, events, effects)
                    .await
            }
            _ => Err(dispatch_unsupported(command)),
        }
    }
}
