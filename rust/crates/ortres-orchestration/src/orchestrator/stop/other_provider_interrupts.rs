use crate::orchestrator::prelude::*;

/// A `provider-turn.interrupt` of a turn on `provider_thread`.
pub(super) fn provider_turn_interrupt(
    command: &Value,
    provider_session_id: &str,
    provider_thread_id: &str,
    provider_turn_id: &str,
) -> PendingOrchestrationEffectV2 {
    PendingOrchestrationEffectV2 {
        id: format!(
            "effect:{}:provider-turn.interrupt:{provider_turn_id}",
            command_id(command)
        ),
        command_id: command_id(command).to_owned(),
        thread_id: thread_id(command).to_owned(),
        request: OrchestrationEffectRequestV2::ProviderTurnInterrupt {
            provider_session_id: provider_session_id.to_owned(),
            provider_thread_id: provider_thread_id.to_owned(),
            provider_turn_id: provider_turn_id.to_owned(),
            subagent: None,
        },
        available_at: None,
    }
}

/// `latestTurnByProviderThread`: each provider thread's latest turn with pending work, so that
/// settlement covers all its work. The item's provider turn counts: native subagent items name the
/// child thread but the parent turn, and interrupting the parent turn reaches the subagent.
fn latest_turn_by_provider_thread<'a>(
    projection: &'a ThreadRecords,
    stopped_provider_thread_id: &str,
) -> Vec<&'a Value> {
    let run_ordinal_of = |item: &Value| {
        find(&projection.runs, text(item, "runId")).map_or(-1, |run| number(run, "ordinal"))
    };
    let mut latest: Vec<(&Value, i64)> = Vec::new();
    for item in pending_background_turn_items(&projection.turn_items, &projection.runs) {
        let Some(turn) = find(&projection.provider_turns, text(item, "providerTurnId")) else {
            continue;
        };
        if text(turn, "providerThreadId") == Some(stopped_provider_thread_id) {
            continue;
        }
        let run_ordinal = run_ordinal_of(item);
        let known = latest
            .iter_mut()
            .find(|(known, _)| known["providerThreadId"] == turn["providerThreadId"]);
        match known {
            None => latest.push((turn, run_ordinal)),
            Some(known) if run_ordinal > known.1 => *known = (turn, run_ordinal),
            Some(_) => {}
        }
    }
    latest.into_iter().map(|(turn, _)| turn).collect()
}

impl Orchestrator {
    /// The interrupt of `turn`, when the session of its provider thread is alive.
    pub(super) async fn interrupt_of_live_turn(
        &self,
        command: &Value,
        projection: &ThreadRecords,
        turn: &Value,
    ) -> Option<PendingOrchestrationEffectV2> {
        let owner = find(&projection.provider_threads, text(turn, "providerThreadId"))?;
        let session_id = text(owner, "providerSessionId")?;
        self.is_live_session(Some(session_id)).await.then(|| {
            provider_turn_interrupt(
                command,
                session_id,
                required(owner, "id"),
                required(turn, "id"),
            )
        })
    }

    /// `otherProviderInterrupts`: Stop also ends work that other provider threads of the thread
    /// still do.
    pub(super) async fn other_provider_interrupts(
        &self,
        command: &Value,
        projection: &ThreadRecords,
        stopped_provider_thread_id: &str,
    ) -> Effects {
        let mut interrupts = Vec::new();
        for turn in latest_turn_by_provider_thread(projection, stopped_provider_thread_id) {
            interrupts.extend(self.interrupt_of_live_turn(command, projection, turn).await);
        }
        interrupts
    }
}
