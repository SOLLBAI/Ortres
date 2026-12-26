use super::run_event;
use super::run_interrupt::Interrupting;
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// The part of `dispatchRunInterrupt` for a run whose provider turn never started: nobody else
    /// will end it. The answer cancels the start, or the restart, that is still queued.
    pub(super) async fn interrupt_before_start(
        &self,
        interrupting: &Interrupting<'_>,
        interrupt_request_item: Value,
        mut other_provider_interrupts: Effects,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched<Option<CancelUnsettledEffects>> {
        let Interrupting {
            command,
            projection,
            run,
            root_node,
            provider_thread,
            now,
        } = *interrupting;
        let run_id = required(run, "id");
        let Some(attempt) = find(&projection.attempts, text(run, "activeAttemptId")) else {
            return Err(dispatch_error(
                command,
                format!("Run {run_id} has no active attempt to interrupt."),
            ));
        };
        let interrupted = json!({"status": "interrupted", "completedAt": now});
        let mut write = |event_type: &str, payload: Value| {
            let event = run_event(command, run, event_type, now, payload);
            self.emit(events, command, event);
        };
        let interrupt_result_item = json!({
            "id": derive::run_signal_turn_item(run_id, "interrupt-result"),
            "threadId": command["threadId"],
            "runId": run_id,
            "nodeId": root_node["id"],
            "providerThreadId": provider_thread["id"],
            "providerTurnId": null,
            "nativeItemRef": null,
            "parentItemId": interrupt_request_item["id"],
            "ordinal": number(&interrupt_request_item, "ordinal") + 1,
            "status": "interrupted",
            "title": "Interrupted",
            "startedAt": now,
            "completedAt": now,
            "updatedAt": now,
            "type": "run_interrupt_result",
            "message": "Run interrupted before provider start",
        });
        write("turn-item.updated", interrupt_request_item);
        write("turn-item.updated", interrupt_result_item);
        let preparation_item = projection.turn_items.iter().find(|item| {
            text(item, "runId") == Some(run_id)
                && text(item, "type") == Some("command_execution")
                && text(item, "input") == Some(WORKSPACE_PREPARATION_INPUT)
                && text(item, "status") == Some("running")
        });
        if let Some(item) = preparation_item {
            let output = text(command, "reason").unwrap_or("Interrupted before provider start");
            let ended = json!({
                "status": "interrupted",
                "title": "Workspace preparation interrupted",
                "output": output,
                "completedAt": now,
                "updatedAt": now,
            });
            write("turn-item.updated", spread(item, ended));
        }
        write("run-attempt.updated", spread(attempt, interrupted.clone()));
        write("node.updated", spread(root_node, interrupted.clone()));
        write("run.updated", spread(run, interrupted));
        // Stop cancels a pending restart, so it must end the turn that restart could not stop.
        let superseded_turn = projection.provider_turns.iter().rfind(|turn| {
            text(turn, "status") == Some("running")
                && projection.attempts.iter().any(|attempt| {
                    attempt["id"] == turn["runAttemptId"] && text(attempt, "runId") == Some(run_id)
                })
        });
        if let Some(turn) = superseded_turn
            && let Some(interrupt) = self.interrupt_of_live_turn(command, projection, turn).await
            && !(other_provider_interrupts.iter()).any(|other| other.id == interrupt.id)
        {
            other_provider_interrupts.push(interrupt);
        }
        self.stop_remaining_work(interrupting, events).await?;
        effects.append(&mut other_provider_interrupts);
        Ok(Some(CancelUnsettledEffects {
            effect_types: vec![
                "provider-turn.start".to_owned(),
                "provider-turn.restart".to_owned(),
            ],
            reason: format!("Run {run_id} was interrupted before its provider turn started."),
        }))
    }
}
