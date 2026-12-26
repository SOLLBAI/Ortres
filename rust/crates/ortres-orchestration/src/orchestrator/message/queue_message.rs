use std::collections::HashSet;

use crate::command_policy::ensure_queued_messages::ensure_queued_messages;
use crate::orchestrator::message::ChosenDispatch;
use crate::orchestrator::message::records::{NewRunIds, run_origin_fields};
use crate::orchestrator::prelude::*;

fn queue_position(run: &Value) -> i64 {
    run["queuePosition"]
        .as_i64()
        .unwrap_or_else(|| number(run, "ordinal"))
}

/// The position behind these runs.
fn behind<'a>(runs: impl Iterator<Item = &'a Value>) -> i64 {
    runs.map(queue_position).fold(0, i64::max) + 1
}

fn is_queued(run: &Value) -> bool {
    text(run, "status") == Some("queued")
}

fn is_prompt_of(item: &Value, message_id: &Value) -> bool {
    text(item, "type") == Some("user_message") && item["messageId"] == *message_id
}

/// `steerFollowUpQueuePosition`: a declined steer goes behind what was queued before its run ended
/// and behind the steers that were sent before it.
fn steer_follow_up_queue_position(command: &Value, projection: &ThreadRecords) -> Option<i64> {
    let after_run_ordinal = command.get("steerFollowUpAfterRunOrdinal")?.as_i64()?;
    let steer_ordinal = projection
        .turn_items
        .iter()
        .find(|item| is_prompt_of(item, &command["messageId"]))
        .map_or(-1, |item| number(item, "ordinal"));
    // Earlier declined steers have newer runs but retain their original turn-item ordinals.
    let earlier_steer_message_ids: HashSet<&str> = projection
        .turn_items
        .iter()
        .filter(|item| {
            text(item, "type") == Some("user_message") && number(item, "ordinal") < steer_ordinal
        })
        .filter_map(|item| text(item, "messageId"))
        .collect();
    let ahead = projection.runs.iter().filter(|run| {
        is_queued(run)
            && (number(run, "ordinal") <= after_run_ordinal
                || earlier_steer_message_ids.contains(required(run, "userMessageId")))
    });
    Some(behind(ahead))
}

impl Orchestrator {
    /// O:8175–8532: queues the message behind `queue_behind_run`.
    pub(super) async fn queue_message(
        &self,
        command: &Value,
        chosen: &ChosenDispatch,
        queue_behind_run: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched<Option<CancelUnsettledEffects>> {
        let thread_id = required(command, "threadId");
        let projection = &chosen.projection;
        let model_selection = &chosen.model_selection;
        let instance_id = required(model_selection, "instanceId");
        if !chosen.pending_merge_back_transfers.is_empty() {
            return Err(dispatch_error(
                command,
                format!(
                    "Thread {thread_id} has a pending merge-back transfer; queued merge-back consumption is not implemented yet."
                ),
            ));
        }
        let queue_provider_thread = chosen.active_provider_thread.as_ref().or_else(|| {
            find(
                &projection.provider_threads,
                text(queue_behind_run, "providerThreadId"),
            )
        });
        let Some(queue_provider_thread) = queue_provider_thread else {
            return Err(dispatch_error(
                command,
                format!(
                    "Active run {} has no provider thread for queued dispatch.",
                    required(queue_behind_run, "id")
                ),
            ));
        };
        let now = self.now();
        let now = now.as_str();
        let ordinal = next_run_ordinal(&projection.runs);
        let run_id = derive::run(thread_id, ordinal);
        let target_provider_thread = if chosen.fresh_context {
            None
        } else if text(queue_provider_thread, "providerInstanceId") == Some(instance_id) {
            Some(queue_provider_thread)
        } else {
            root_provider_threads_for_provider(projection, instance_id)
                .first()
                .copied()
        };
        let queued_adapter = self
            .services
            .provider_adapters
            .get(instance_id)
            .await
            .map_err(map_dispatch_error(command))?;
        let selected_provider_session = target_provider_thread
            .and_then(|thread| text(thread, "providerSessionId"))
            .and_then(|session_id| find(&projection.provider_sessions, Some(session_id)));
        let queued_capabilities = match selected_provider_session {
            Some(session) => session["capabilities"].clone(),
            None => queued_adapter
                .get_capabilities()
                .await
                .map_err(map_dispatch_error(command))?,
        };
        ensure_queued_messages(
            command_id(command),
            thread_id,
            instance_id,
            &policy_capabilities(&queued_capabilities),
        )
        .map_err(map_dispatch_error(command))?;
        let queued_provider_thread = target_provider_thread.cloned().unwrap_or_else(|| {
            let driver = queued_adapter.driver();
            json!({
                "id": derive::provider_thread(driver, None, &format!("pending:{run_id}")),
                "driver": driver,
                "providerInstanceId": instance_id,
                "providerSessionId": null,
                "appThreadId": thread_id,
                "ownerNodeId": null,
                "nativeThreadRef": null,
                "nativeConversationHeadRef": null,
                "status": "not_loaded",
                "firstRunOrdinal": null,
                "lastRunOrdinal": null,
                "handoffIds": [],
                "forkedFrom": null,
                "createdAt": now,
                "updatedAt": now,
            })
        });
        let attempt_id = derive::run_attempt(&run_id, 1);
        let root_node_id = derive::root_node(&run_id);
        let ids = NewRunIds {
            thread_id,
            run_id: &run_id,
            attempt_id: &attempt_id,
            root_node_id: &root_node_id,
            provider_instance_id: instance_id,
            provider_thread_id: required(&queued_provider_thread, "id"),
        };
        let checkpoint_scope = if text(queue_behind_run, "status") == Some("preparing")
            || chosen.worktree_missing_run.is_some()
        {
            None
        } else {
            let scope = PrepareRunScope {
                command,
                thread: &projection.thread,
                model_selection,
                run_id: &run_id,
                root_node_id: &root_node_id,
                provider_thread_id: ids.provider_thread_id,
                session_cwd: selected_provider_session.and_then(|session| text(session, "cwd")),
                created_at: now,
            };
            Some(self.prepare_run_scope(scope).await?)
        };
        let steer_follow_up_queue_position = steer_follow_up_queue_position(command, projection);
        let run = self
            .queued_message_run(
                command,
                chosen,
                &ids,
                ordinal,
                steer_follow_up_queue_position,
                now,
            )
            .await?;

        let mut emit = |event| self.emit(events, command, event);
        if target_provider_thread.is_none() {
            emit(json!({
                "type": "provider-thread.updated",
                "threadId": thread_id,
                "providerInstanceId": instance_id,
                "occurredAt": now,
                "payload": queued_provider_thread,
            }));
        }
        emit(ids.event("run.created", now, &run));
        if let Some(position) = steer_follow_up_queue_position {
            let pushed_back = projection
                .runs
                .iter()
                .filter(|run| is_queued(run) && queue_position(run) >= position);
            for queued in pushed_back {
                let mut moved = queued.clone();
                if chosen
                    .held_runs_to_release
                    .iter()
                    .any(|released| released["id"] == queued["id"])
                {
                    moved["queueHeld"] = json!(false);
                }
                moved["queuePosition"] = json!(queue_position(queued) + 1);
                emit(json!({
                    "type": "run.updated",
                    "threadId": thread_id,
                    "runId": queued["id"],
                    "providerInstanceId": queued["providerInstanceId"],
                    "occurredAt": now,
                    "payload": moved,
                }));
            }
        }
        self.complete_source_plan(command, events, chosen.source_plan.as_ref(), now);
        let mut emit = |event| self.emit(events, command, event);
        emit(ids.event("run-attempt.created", now, &ids.attempt()));
        emit(ids.event(
            "node.updated",
            now,
            &ids.root_node(checkpoint_scope.as_ref()),
        ));
        if let Some(scope) = &checkpoint_scope {
            emit(ids.event("checkpoint-scope.created", now, scope));
        }
        emit(ids.event("message.updated", now, &chosen.message(command, &ids, now)));
        let existing_item = projection
            .turn_items
            .iter()
            .find(|item| is_prompt_of(item, &command["messageId"]));
        if let Some(existing_item) = existing_item {
            let queued_item = spread(
                existing_item,
                json!({
                    "runId": run_id,
                    "nodeId": root_node_id,
                    "providerThreadId": ids.provider_thread_id,
                    "providerTurnId": null,
                    "inputIntent": "queued_turn",
                    "status": "pending",
                    "startedAt": null,
                    "completedAt": null,
                    "updatedAt": now,
                }),
            );
            emit(ids.event("turn-item.updated", now, &queued_item));
        }
        let Some(queued_run_stop) = &chosen.queued_run_stop else {
            return Ok(None);
        };
        let projection = self
            .get_projection_with_pending_events(thread_id, events, None)
            .await?;
        self.stop_run_for_queued_command(StopRunForQueuedCommand {
            command,
            events,
            effects,
            projection: &projection,
            queued_run_id: &run_id,
            target_run_id: Some(&queued_run_stop.run_id),
            reason: queued_run_stop.reason,
            now,
        })
        .await
    }

    /// `run`, which waits for its turn.
    async fn queued_message_run(
        &self,
        command: &Value,
        chosen: &ChosenDispatch,
        ids: &NewRunIds<'_>,
        ordinal: i64,
        steer_follow_up_queue_position: Option<i64>,
        now: &str,
    ) -> Dispatched<Value> {
        let projection = &chosen.projection;
        let queue_is_held = projection
            .runs
            .iter()
            .any(|run| is_queued(run) && run["queueHeld"] == true);
        // Buffered wakes need a T3 run for output the CLI already started producing. Stop still
        // holds wakes that arrive before the active run settles.
        let wake_skips_hold = match &chosen.active_run {
            Some(active_run)
                if !chosen.worktree_setup_unresolved
                    && queue_is_held
                    && text(command, "createdBy") == Some("agent")
                    && text(command, "creationSource") == Some("provider") =>
            {
                !self
                    .stop_reached_run(command, ids.thread_id, required(active_run, "id"))
                    .await?
            }
            _ => false,
        };
        let queued_run_stop = chosen.queued_run_stop.as_ref();
        // A restart cancels its run; nobody knows whether the provider read the steer, so a person
        // decides.
        let of_a_cancelled_run = chosen
            .steer_follow_up_source
            .as_ref()
            .is_some_and(|source| text(source, "status") == Some("cancelled"));
        let queue_held = chosen.worktree_missing_run.is_some()
            || of_a_cancelled_run
            || (chosen.held_runs_to_release.is_empty()
                && queue_is_held
                && !wake_skips_hold
                && !queued_run_stop.is_some_and(|stop| stop.skips_held_queue));
        let queue_position = if queued_run_stop.is_some() {
            1
        } else {
            steer_follow_up_queue_position
                .unwrap_or_else(|| behind(projection.runs.iter().filter(|run| is_queued(run))))
        };
        let mut run = json!({
            "id": ids.run_id,
            "threadId": ids.thread_id,
            "ordinal": ordinal,
            "providerInstanceId": ids.provider_instance_id,
            "modelSelection": chosen.model_selection,
            "providerThreadId": ids.provider_thread_id,
            "userMessageId": command["messageId"],
            "rootNodeId": ids.root_node_id,
            "activeAttemptId": ids.attempt_id,
            "status": "queued",
        });
        run = spread(
            &run,
            optional(
                "steerWhenReadyRunId",
                chosen.steer_when_ready_run_id.clone(),
            ),
        );
        if queue_held {
            run["queueHeld"] = json!(true);
        }
        run = spread(
            &run,
            json!({
                "queuePosition": queue_position,
                "requestedAt": now,
                "startedAt": null,
                "completedAt": null,
                "checkpointId": null,
                "contextHandoffId": null,
            }),
        );
        run = spread(&run, run_origin_fields(command));
        run = spread(
            &run,
            optional("delegatedTaskId", chosen.continued_task_id.clone()),
        );
        if chosen.fresh_context {
            run["freshContext"] = json!(true);
        }
        Ok(spread(
            &run,
            optional("outputSchema", chosen.output_schema.clone()),
        ))
    }
}

#[cfg(test)]
pub(super) mod tests;
