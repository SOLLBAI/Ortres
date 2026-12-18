//! Provider retries (`api_retry` frames, `completeProviderRetry` and the retry item of
//! `finalizeActiveTurn` in `ClaudeAdapterV2.ts`).
//!
//! Each `api_retry` frame updates one running `error` item ("Provider retry") at the turn's
//! terminal-failure ordinal. The next model output (a stream's `message_start`, or an assistant
//! snapshot from a real model) completes it as "Provider recovered"; a turn that ends first
//! settles it with the turn's status, and a failed turn carries the retry on its terminal.

use serde_json::Value;

use super::{ClaudeSessionHost, ClaudeSessionRuntime, TurnContext, iso, number_field};
use crate::adapter_event::{OrchestrationV2ProviderFailure, OrchestrationV2ProviderRetry};
use crate::claude_result_failure::provider_failure_from_api_retry;
use crate::provider_failure::{
    ProviderRetryTurnItemInput, RetryTurnItemStatus, make_provider_retry_turn_item,
};

/// `ActiveClaudeProviderRetry`.
#[derive(Debug, Clone)]
pub(super) struct ProviderRetryState {
    pub(super) retry: OrchestrationV2ProviderRetry,
    pub(super) failure: OrchestrationV2ProviderFailure,
    pub(super) started_at: i64,
    pub(super) item_ordinal: u64,
}

/// `Math.max(floor, Math.trunc(value))`; a missing value is `NaN` in TS, which serializes as
/// `null`.
fn truncated_at_least(message: &Value, key: &str, floor: f64) -> Option<u64> {
    let value = number_field(message, key)?;
    if !value.is_finite() {
        return None;
    }
    Some(value.trunc().max(floor) as u64)
}

impl<H: ClaudeSessionHost> ClaudeSessionRuntime<H> {
    /// A root `api_retry` frame.
    pub(super) fn handle_api_retry(&mut self, context: &mut TurnContext, message: &Value) {
        let updated_at = self.now();
        let previous = context.provider_retry.take();
        let retry = OrchestrationV2ProviderRetry {
            attempt: truncated_at_least(message, "attempt", 1.0).unwrap_or(1),
            max_attempts: truncated_at_least(message, "max_retries", 1.0),
            retry_delay_ms: truncated_at_least(message, "retry_delay_ms", 0.0),
        };
        let failure = provider_failure_from_api_retry(message);
        let item_ordinal = match &previous {
            Some(previous) => previous.item_ordinal,
            None => {
                let key = format!("terminal-failure:{}", context.provider_turn_id);
                context.resolve_item_ordinal(&key)
            }
        };
        let state = ProviderRetryState {
            retry,
            failure,
            started_at: previous
                .as_ref()
                .map_or(updated_at, |state| state.started_at),
            item_ordinal,
        };
        let item = retry_turn_item(context, &state, RetryTurnItemStatus::Running, updated_at);
        context.provider_retry = Some(state);
        self.emit_turn_item(item);
        // TODO(#967): the first retry starts the retry budget (`failExpiredProviderRetry` after
        // `PROVIDER_RETRY_BUDGET_MS`), which stops the turn and fails it with this failure.
    }

    /// `completeProviderRetry`: model output proves the API answered again.
    pub(super) fn complete_provider_retry(&mut self, context: &mut TurnContext) {
        let Some(state) = context.provider_retry.take() else {
            return;
        };
        let updated_at = self.now();
        let item = retry_turn_item(context, &state, RetryTurnItemStatus::Completed, updated_at);
        self.emit_turn_item(item);
    }
}

/// `makeProviderRetryTurnItem` for the turn's pending retry.
pub(super) fn retry_turn_item(
    context: &TurnContext,
    state: &ProviderRetryState,
    status: RetryTurnItemStatus,
    updated_at: i64,
) -> Value {
    make_provider_retry_turn_item(&ProviderRetryTurnItemInput {
        id: None,
        driver: super::CLAUDE_PROVIDER,
        thread_id: &context.thread_id,
        run_id: Some(&context.run_id),
        node_id: Some(&context.root_node_id),
        provider_thread_id: &context.provider_thread_id,
        provider_turn_id: &context.provider_turn_id,
        item_ordinal: state.item_ordinal,
        failure: &state.failure,
        retry: &state.retry,
        status,
        started_at: &iso(state.started_at),
        updated_at: &iso(updated_at),
    })
}
