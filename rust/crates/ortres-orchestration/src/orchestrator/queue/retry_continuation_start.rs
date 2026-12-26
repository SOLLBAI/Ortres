use ortres_store::payload_scalars::format_iso_millis;

use crate::effect_outbox::EffectOutboxV2Shape;
use crate::orchestrator::prelude::*;
use crate::restart_background_note::{
    ErrorTurnItemRef, ProviderTurnState, continuation_start_retry_delay_ms,
};

fn provider_turn_state(turn: &Value) -> ProviderTurnState {
    ProviderTurnState {
        run_attempt_id: required(turn, "runAttemptId").to_owned(),
        provider_thread_id: text(turn, "providerThreadId").map(str::to_owned),
        status: required(turn, "status").to_owned(),
        prompt_dropped: !is_delivered_provider_turn(turn),
    }
}

fn error_turn_item(item: &Value) -> ErrorTurnItemRef {
    ErrorTurnItemRef {
        id: required(item, "id").to_owned(),
        run_id: text(item, "runId").map(str::to_owned),
        node_id: text(item, "nodeId").map(str::to_owned),
        status: required(item, "status").to_owned(),
        ordinal: number(item, "ordinal"),
        updated_at: required(item, "updatedAt").to_owned(),
        failure_class: text(&item["failure"], "class").map(str::to_owned),
    }
}

impl Orchestrator {
    /// `retryContinuationStart`: under load a resumed provider can time out before taking the
    /// prompt; the restart still owes the turn.
    pub(crate) async fn retry_continuation_start(
        &self,
        thread_id: &str,
        run_id: &str,
    ) -> Dispatched {
        use ProjectionRecordField as Field;
        let projection = self
            .projection_store
            .get_thread_records(
                thread_id,
                &[Field::Runs, Field::ProviderTurns, Field::TurnItems],
                ProjectionRecordFilter {
                    turn_item_types: strings(&["error"]),
                    turn_item_run_ids: Some(vec![Some(run_id.to_owned())]),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await
            .map_err(projection_error(thread_id))?;
        let Some(run) = find(&projection.runs, Some(run_id)) else {
            return Ok(());
        };
        let runs = projection
            .runs
            .iter()
            .map(restart_background_note_run)
            .collect::<Result<Vec<_>, _>>()?;
        let provider_turns: Vec<_> = projection
            .provider_turns
            .iter()
            .map(provider_turn_state)
            .collect();
        let errors: Vec<_> = projection.turn_items.iter().map(error_turn_item).collect();
        let delay_ms = continuation_start_retry_delay_ms(
            &restart_background_note_run(run)?,
            &runs,
            &provider_turns,
            &errors,
        );
        let Some(delay_ms) = delay_ms.and_then(|delay| i64::try_from(delay).ok()) else {
            return Ok(());
        };
        // A start retry is not a crash: carry the crash budget forward unchanged.
        let previous = match text(run, "restartContinuationOfRunId") {
            None => None,
            Some(source_run_id) => self
                .services
                .event_sink
                .effect_outbox
                .get(format!("effect:restart-continuation:{source_run_id}"))
                .await
                .map_err(projection_error(thread_id))?,
        };
        let process_loss_count = match previous.map(|effect| effect.request) {
            Some(OrchestrationEffectRequestV2::ProviderRuntimeContinue {
                process_loss_count,
                ..
            }) => process_loss_count,
            _ => None,
        };
        let effect = PendingOrchestrationEffectV2 {
            id: format!("effect:restart-continuation:{run_id}"),
            command_id: format!("command:restart-continuation-retry:{run_id}"),
            thread_id: thread_id.to_owned(),
            request: OrchestrationEffectRequestV2::ProviderRuntimeContinue {
                source_run_id: run_id.to_owned(),
                process_loss_count,
                cause: None,
            },
            available_at: Some(format_iso_millis(self.services.clock.now() + delay_ms)),
        };
        self.write_system_events(Vec::new(), vec![effect])
            .await
            .map_err(projection_error(thread_id))
    }
}

#[cfg(test)]
mod tests;
