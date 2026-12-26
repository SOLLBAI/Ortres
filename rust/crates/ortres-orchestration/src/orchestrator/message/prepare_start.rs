use std::collections::HashSet;

use crate::context_boundary::context_boundary_ordinal;
use crate::orchestrator::message::{ChosenDispatch, MessageStart};
use crate::orchestrator::prelude::*;
use crate::provider_session_transition_policy::ProviderSessionTransition;

impl Orchestrator {
    /// O:8533–8683: what a start needs whether or not another conversation is handed over.
    pub(super) async fn prepare_message_start(
        &self,
        command: &Value,
        chosen: &ChosenDispatch,
        events: &mut Events,
    ) -> Dispatched<MessageStart> {
        let thread_id = required(command, "threadId");
        let projection = &chosen.projection;
        let thread = &projection.thread;
        let model_selection = &chosen.model_selection;
        let instance_id = required(model_selection, "instanceId");
        let fresh_context = chosen.fresh_context;
        // A scheduled fresh run is a side conversation, so it must not drop the fork's context.
        let supersedes_fork_transfer = fresh_context && command.get("scheduledTaskId").is_none();
        let pending_fork_transfer = if supersedes_fork_transfer {
            None
        } else {
            pending_fork_transfer_for_thread(projection)
        };
        let merge_backs = &chosen.pending_merge_back_transfers;
        let sources: HashSet<_> = merge_backs
            .iter()
            .map(|transfer| text(transfer, "sourceThreadId"))
            .collect();
        if sources.len() > 1 {
            return Err(dispatch_error(
                command,
                format!("Thread {thread_id} has pending merge-back transfers from multiple forks."),
            ));
        }
        let pending_merge_back_transfer = latest_context_transfer(merge_backs);
        let superseded_merge_back_transfers = merge_backs
            .iter()
            .filter(|transfer| {
                pending_merge_back_transfer.is_none_or(|latest| latest["id"] != transfer["id"])
            })
            .cloned()
            .collect();
        let now = self.now();
        let same_instance = text(thread, "providerInstanceId") == Some(instance_id);
        if !same_instance || !model_selections_equal(&thread["modelSelection"], model_selection) {
            let selected = json!({
                "providerInstanceId": instance_id,
                "modelSelection": model_selection,
                "updatedAt": now,
            });
            self.emit(
                events,
                command,
                json!({
                    "type": if same_instance {
                        "thread.model-selection-updated"
                    } else {
                        "thread.provider-switched"
                    },
                    "threadId": thread_id,
                    "providerInstanceId": instance_id,
                    "occurredAt": now,
                    "payload": spread(thread, selected),
                }),
            );
        }
        if fresh_context
            && (pending_fork_transfer.is_some() || pending_merge_back_transfer.is_some())
        {
            return Err(dispatch_error(
                command,
                if pending_merge_back_transfer.is_some() {
                    "Send a message without /clear to apply the merged context first."
                } else {
                    "A fresh session can't start while a fork or merge is still being applied."
                },
            ));
        }
        let ordinal = next_run_ordinal(&projection.runs);
        let run_id = derive::run(thread_id, ordinal);
        let context_boundary = if fresh_context {
            ordinal
        } else {
            context_boundary_ordinal(&projection.runs, &projection.turn_items)
        };
        let latest_completed_run = projection
            .runs
            .iter()
            .rfind(|run| text(run, "status") == Some("completed"));
        let latest_handoff_run = projection
            .runs
            .iter()
            .rfind(|run| is_handoff_source_run(run));
        let legacy_import_items =
            if text(thread, "historyOrigin") == Some("v1_import") && context_boundary == 0 {
                self.read_handoff_items(thread_id, Some(vec![None])).await?
            } else {
                Vec::new()
            };
        let active_provider_thread = chosen.active_provider_thread.as_ref();
        let switched_from = active_provider_thread
            .filter(|active| text(active, "providerInstanceId") != Some(instance_id));
        // Account overlays share native history. Selection commands may already have updated the
        // app thread, so classify against the native thread's owner.
        let provider_switch_plan = match switched_from {
            None => None,
            Some(active) => {
                let mut classified = projection_value(projection);
                classified["thread"]["modelSelection"]["instanceId"] =
                    active["providerInstanceId"].clone();
                let plan = self
                    .provider_switch_service
                    .plan(&classified, model_selection)
                    .await
                    .map_err(map_dispatch_error(command))?;
                Some(plan)
            }
        };
        let can_resume_across_instances = !fresh_context
            && switched_from.is_some_and(|active| !active["nativeThreadRef"].is_null())
            && provider_switch_plan
                .as_ref()
                .is_some_and(|plan| plan.transition == ProviderSessionTransition::RestartAndResume);
        let released = projection.provider_sessions.iter().filter(|session| {
            !matches!(text(session, "status"), Some("stopped" | "error"))
                && provider_switch_plan.as_ref().is_some_and(|plan| {
                    plan.release_provider_session_ids
                        .iter()
                        .any(|id| text(session, "id") == Some(id))
                })
        });
        let released_by_fresh_context = if fresh_context {
            sessions_released_by_fresh_context(
                &projection.provider_sessions,
                active_provider_thread,
            )
        } else {
            Vec::new()
        };
        let mut sessions_to_detach = Vec::new();
        for detaching in unique_sessions(released.chain(released_by_fresh_context)) {
            if self
                .session_has_background_work(detaching, &projection.provider_threads)
                .await
            {
                // A schedule has nobody to wait or press Stop; like a queued fresh start, leave it
                // running.
                if fresh_context && command.get("scheduledTaskId").is_some() {
                    continue;
                }
                return Err(dispatch_error(
                    command,
                    if fresh_context {
                        "The current session is still running background agents or commands, and a fresh session would end them. Wait for them to finish, or press Stop, then send the message again."
                    } else {
                        "The previous provider is still running background agents or commands, and switching would end them. Wait for them to finish, or press Stop, then send the message again."
                    },
                ));
            }
            sessions_to_detach.push(detaching.clone());
        }
        Ok(MessageStart {
            pending_fork_transfer: pending_fork_transfer.cloned(),
            pending_merge_back_transfer: pending_merge_back_transfer.cloned(),
            superseded_merge_back_transfers,
            supersedes_fork_transfer,
            now,
            ordinal,
            run_id,
            context_boundary,
            latest_completed_run: latest_completed_run.cloned(),
            latest_handoff_run: latest_handoff_run.cloned(),
            legacy_import_items,
            is_provider_switch: switched_from.is_some(),
            can_resume_across_instances,
            sessions_to_detach,
        })
    }
}
