//! `dispatchOnce`: one arm for every command type.

use super::prelude::*;
use crate::guest_share_decider::without_guest_attribution;

impl Orchestrator {
    /// `dispatchOnce`: plans `command` and writes nothing. The caller holds the locks of the thread
    /// and of `side_chat_ids`.
    pub(super) async fn dispatch_once(
        &self,
        command: &Value,
        side_chat_ids: &[String],
    ) -> Dispatched<Plan> {
        let mut plan = Plan::default();
        let (events, effects) = (&mut plan.events, &mut plan.effects);
        let mut cancels = None;
        let mut completion_only_run_id = None;
        match command_type(command) {
            "thread.create" => {
                self.dispatch_thread_create(command, events).await?;
                if let Some(initial_message) = thread_create_initial_message(command) {
                    let initial_message = without_guest_attribution(&initial_message);
                    cancels = self
                        .dispatch_message(&initial_message, events, effects)
                        .await?;
                }
            }
            "thread.visit" => self.dispatch_thread_visit(command, events).await?,
            "thread.auto-settle" => {
                self.dispatch_thread_auto_settle(command, events, effects)
                    .await?;
            }
            "thread.delete" => {
                self.dispatch_thread_delete(command, side_chat_ids, events, effects)
                    .await?;
            }
            "thread.archive" | "thread.unarchive" => {
                self.dispatch_thread_archive(command, side_chat_ids, events, effects)
                    .await?;
            }
            "thread.settle"
            | "thread.unsettle"
            | "thread.snooze"
            | "thread.unsnooze"
            | "thread.auto-settle.set"
            | "thread.pin"
            | "thread.unpin"
            | "thread.pin.reorder"
            | "thread.active.reorder"
            | "thread.tag.set"
            | "thread.mark-unread"
            | "thread.pull-request.link"
            | "thread.pull-request.unlink"
            | "thread.pull-request-link.sync"
            | "thread.issue.link"
            | "thread.issue.unlink"
            | "thread.pull-request.watch"
            | "thread.pull-request.sync"
            | "thread.title.regeneration.complete"
            | "thread.runtime-mode.set"
            | "thread.interaction-mode.set"
            | "thread.model-selection.set"
            | "provider.switch"
            | "thread.pull-request-watch.checks-reopen" => {
                self.dispatch_thread_mutation(command, events, effects)
                    .await?;
            }
            "thread.metadata.update" => {
                let continuation = metadata_update_continuation(command);
                if continuation.is_some() {
                    self.refuse_native_subagent_message(command).await?;
                }
                self.dispatch_thread_mutation(command, events, effects)
                    .await?;
                if let Some(continuation) = continuation {
                    cancels = self
                        .dispatch_message(&continuation, events, effects)
                        .await?;
                    self.record_subagent_followup(&continuation, events)
                        .await
                        .map_err(map_dispatch_error(command))?;
                }
            }
            "thread.pull-request-watch.sync" => {
                self.dispatch_pull_request_watch_sync(command, events, effects)
                    .await?;
            }
            "thread.guest-share.open"
            | "thread.guest-share.redeem"
            | "thread.guest-share.close"
            | "thread.guest-message.submit"
            | "thread.guest-message.dismiss" => {
                self.dispatch_guest_share(command, events, effects).await?;
            }
            "provider-session.detach" => {
                self.dispatch_provider_session_detach(command, events, effects)
                    .await?;
            }
            "thread.project.adopt-folder" => {
                self.dispatch_thread_project_adopt_folder(command, events)
                    .await?;
            }
            "message.dispatch" => {
                let thread = self.refuse_native_subagent_message(command).await?;
                let dispatched = match text(command, "guestMessageId") {
                    None => without_guest_attribution(command),
                    Some(guest_message_id) => {
                        let guest_send = self
                            .emit_guest_message_sent(command, guest_message_id, &thread, events)
                            .await?;
                        let context =
                            json!({"version": 1, "records": [], "guest": guest_send.guest});
                        spread(
                            command,
                            json!({"text": guest_send.text, "context": context}),
                        )
                    }
                };
                cancels = self.dispatch_message(&dispatched, events, effects).await?;
                self.record_subagent_followup(&dispatched, events)
                    .await
                    .map_err(map_dispatch_error(command))?;
            }
            "notification.delivery.accept" => {
                completion_only_run_id =
                    self.dispatch_notification_accepted(command, events).await?;
            }
            "prepared-run.release" => {
                self.dispatch_prepared_run_release(command, events, effects)
                    .await?;
            }
            "prepared-run.progress" => {
                self.dispatch_prepared_run_progress(command, events).await?;
            }
            "prepared-run.fail" => self.dispatch_prepared_run_fail(command, events).await?,
            "prepared-run.retry" => self.dispatch_prepared_run_retry(command, events).await?,
            "runtime-request.respond" => {
                self.dispatch_runtime_request_respond(command, events, effects)
                    .await?;
            }
            "thread.user-input.dismiss" => {
                self.dispatch_thread_user_input_dismiss(command, events, effects)
                    .await?;
            }
            "subagent.stop" => {
                self.dispatch_subagent_stop(command, events, effects)
                    .await?;
            }
            "run.interrupt" => {
                cancels = self
                    .dispatch_run_interrupt(command, events, effects)
                    .await?;
                if command["holdQueue"] == true {
                    self.cancel_orphans_of_a_stop(command, events).await;
                    effects.push(delegated_tasks_stop_effect(command));
                }
            }
            "thread.stop" => cancels = self.dispatch_thread_stop(command, events, effects).await?,
            "queued-message.promote-to-steer" => {
                cancels = self
                    .dispatch_queued_message_promote_to_steer(command, events, effects)
                    .await?;
            }
            "queued-run.start" | "queue.resume" => {
                self.dispatch_queue_resume(command, events).await?;
            }
            "queued-run.reorder" => self.dispatch_queued_run_reorder(command, events).await?,
            "queued-run.cancel" => {
                self.dispatch_queued_run_cancel(command, events, Disposes::Wake)
                    .await?;
            }
            "queued-run.edit" => {
                self.dispatch_queued_run_edit(command, events, effects)
                    .await?;
            }
            "run.output.submit" => self.dispatch_run_output_submit(command, events).await?,
            "checkpoint.rollback" => {
                self.dispatch_checkpoint_rollback(command, events, effects)
                    .await?;
            }
            "checkpoint.rollback.fail" => {
                self.dispatch_checkpoint_rollback_fail(command, events)
                    .await?;
            }
            "runtime-request.delivery.fail" => {
                self.dispatch_runtime_request_delivery_fail(command, events)
                    .await?;
            }
            "thread.background-work.settle" => {
                self.dispatch_background_work_settle(command, events, effects)
                    .await?;
            }
            "thread.interrupt.unresponsive" => {
                self.dispatch_interrupt_unresponsive(command, events)
                    .await?;
            }
            "thread.fork" => self.dispatch_thread_fork(command, events).await?,
            "thread.merge_back" => self.dispatch_thread_merge_back(command, events).await?,
            "delegated_task.request" => {
                self.dispatch_delegated_task_request(command, events, effects)
                    .await?;
            }
            "delegated_task.remote.request" => {
                self.dispatch_remote_delegated_task_request(command, events)
                    .await?;
            }
            "delegated_task.remote.complete" => {
                self.dispatch_remote_delegated_task_complete(command, events)
                    .await?;
            }
            "delegated_task.remote.stop" => {
                self.dispatch_remote_delegated_task_stop(command, events)
                    .await?;
            }
            "delegated_task.wake-policy" => {
                completion_only_run_id = self
                    .dispatch_delegated_task_wake_policy(command, events)
                    .await?;
            }
            "delegated_task.completion-delivery.acknowledge"
            | "delegated_task.completion-delivery.dispose" => {
                completion_only_run_id = self
                    .dispatch_delegated_task_completion_delivery_resolution(command, events)
                    .await?;
            }
            "thread.created.record" => {
                self.dispatch_created_thread_record(command, events).await?;
            }
            "secret_request.record" => {
                self.dispatch_secret_request_record(command, events).await?;
            }
            "link_request.record" => {
                self.dispatch_link_request_record(command, events, effects)
                    .await?;
            }
            _ => return Err(dispatch_unsupported(command)),
        }
        plan.cancel_unsettled_effects = cancels;
        plan.update_delegated_completion_only_run_id = completion_only_run_id;
        Ok(plan)
    }

    /// The repair of a `run.interrupt` that holds the queue. Stop must still commit when a child
    /// can't be read, so a failed repair's partial events are dropped.
    async fn cancel_orphans_of_a_stop(&self, command: &Value, events: &mut Events) {
        let mut repair_events = events.clone();
        let repaired = async {
            let projection = self
                .load_projection_for_command(
                    command,
                    &[
                        ProjectionRecordField::Subagents,
                        ProjectionRecordField::TurnItems,
                    ],
                    ProjectionRecordFilter {
                        turn_item_types: strings(&["subagent"]),
                        turn_item_statuses: strings(&["pending", "running", "waiting"]),
                        ..ProjectionRecordFilter::default()
                    },
                )
                .await?;
            self.cancel_idle_orphans(CancelIdleOrphans {
                command,
                events: &mut repair_events,
                projection: &projection,
            })
            .await
        }
        .await;
        match repaired {
            Ok(()) => *events = repair_events,
            Err(cause) => tracing::warn!(
                thread_id = required(command, "threadId"),
                %cause,
                "Stop could not cancel orphaned delegated follow-ups"
            ),
        }
    }
}
