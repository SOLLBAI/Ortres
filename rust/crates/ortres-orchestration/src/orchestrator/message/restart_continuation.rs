use crate::orchestrator::prelude::*;
use crate::restart_background_note::{
    ProviderTurnState, RestartNoteSource, RunStartState, cancelled_before_start,
    continuation_failed_before_prompt, is_restart_continuation_source,
};

/// The turns that some attempt has, which are the ones the restart checks look for.
fn provider_turn_states(provider_turns: &[Value]) -> Vec<ProviderTurnState> {
    provider_turns
        .iter()
        .filter_map(|turn| {
            Some(ProviderTurnState {
                run_attempt_id: text(turn, "runAttemptId")?.to_owned(),
                provider_thread_id: text(turn, "providerThreadId").map(str::to_owned),
                status: required(turn, "status").to_owned(),
                prompt_dropped: !is_delivered_provider_turn(turn),
            })
        })
        .collect()
}

/// Whether work of the thread ran after `source`.
fn moved_on(runs: &[Value], source: &Value) -> bool {
    runs.iter().any(|run| {
        let state = RunStartState {
            status: required(run, "status"),
            started_at: text(run, "startedAt"),
            restart_continuation_of_run_id: text(run, "restartContinuationOfRunId"),
        };
        run["id"] != source["id"]
            && state.status != "queued"
            && !cancelled_before_start(&state)
            && run_ran_after(run, source)
    })
}

impl Orchestrator {
    /// O:7465–7497: whether the run that a restart cut short is still the thread's latest work. The
    /// command has a `restartContinuationOfRunId`.
    pub(super) async fn restart_continuation_applies(
        &self,
        command: &Value,
        projection: &ThreadRecords,
    ) -> Dispatched<bool> {
        let thread = &projection.thread;
        let source = find(
            &projection.runs,
            text(command, "restartContinuationOfRunId"),
        );
        let Some(source) = source else {
            return Ok(false);
        };
        let source_run = restart_background_note_run(source)?;
        let provider_turns = provider_turn_states(&projection.provider_turns);
        let continues = is_restart_continuation_source(
            &RestartNoteSource::from_run(&source_run),
            &provider_turns,
        ) || continuation_failed_before_prompt(&source_run, &provider_turns);
        if !continues
            || !thread["archivedAt"].is_null()
            || !thread["deletedAt"].is_null()
            || thread["providerInstanceId"] != source["providerInstanceId"]
            || moved_on(&projection.runs, source)
        {
            return Ok(false);
        }
        let stopped = self
            .stop_reached_run(
                command,
                required(command, "threadId"),
                required(source, "id"),
            )
            .await?;
        Ok(!stopped)
    }
}

#[cfg(test)]
mod tests;
