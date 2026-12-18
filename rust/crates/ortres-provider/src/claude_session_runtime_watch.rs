//! The turn's stall timers (`failUnansweredRequest`, `failExpiredProviderRetry` and
//! `failStalledTurn` in `ClaudeAdapterV2.ts`).
//!
//! Both budgets are `PROVIDER_RETRY_BUDGET_MS`:
//! - the unanswered-request watch starts when the CLI reports a request (`status: requesting`)
//!   or starts the turn's prompt, and any later root frame clears it;
//! - the retry budget starts at a turn's first `api_retry` and ends when the API answers again.
//!
//! The runtime does no I/O, so the caller owns the clock: it asks
//! [`ClaudeSessionRuntime::next_stall_check_at_ms`] when to look, and calls
//! [`ClaudeSessionRuntime::check_stalled_turn`] then. A stalled turn is stopped: the runtime
//! records the stop and the failure, and the caller sends the interrupt control request. If the
//! CLI does not confirm the stop within [`CLAUDE_STOP_CONFIRM_TIMEOUT_MS`] and
//! [`ClaudeSessionRuntime::is_still_stalled`] says so, the caller closes the query and reports
//! its end with [`ClaudeSessionRuntime::query_exited`]. Either way the turn settles as `failed`
//! with the stall's failure instead of `interrupted`.

use super::{ClaudeSessionHost, ClaudeSessionRuntime, TurnContext};
use crate::adapter_event::{OrchestrationV2ProviderFailure, OrchestrationV2ProviderFailureClass};
use crate::provider_failure::PROVIDER_RETRY_BUDGET_MS;
use crate::provider_failure_text::{ProviderFailureInput, make_provider_failure};

/// `CLAUDE_STOP_CONFIRM_TIMEOUT_MS`: how long the caller waits for the CLI to confirm a stop.
pub const CLAUDE_STOP_CONFIRM_TIMEOUT_MS: u64 = 10_000;

fn budget_ms() -> i64 {
    i64::try_from(PROVIDER_RETRY_BUDGET_MS).unwrap_or(i64::MAX)
}

/// Which budget ran out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaudeStallKind {
    /// The request was never answered (`failUnansweredRequest`).
    UnansweredRequest { since_ms: i64 },
    /// The API kept failing (`failExpiredProviderRetry`).
    ProviderRetry { started_at_ms: i64 },
}

/// A turn [`ClaudeSessionRuntime::check_stalled_turn`] stopped: send the interrupt control
/// request for it.
#[derive(Debug, Clone, PartialEq)]
pub struct ClaudeStalledTurn {
    pub provider_turn_id: String,
    pub kind: ClaudeStallKind,
    pub failure: OrchestrationV2ProviderFailure,
}

impl TurnContext {
    fn unanswered_deadline(&self) -> Option<i64> {
        self.unanswered_request_since
            .map(|since| since.saturating_add(budget_ms()))
    }

    fn retry_deadline(&self) -> Option<i64> {
        self.provider_retry
            .as_ref()
            .map(|retry| retry.started_at.saturating_add(budget_ms()))
    }
}

impl<H: ClaudeSessionHost> ClaudeSessionRuntime<H> {
    /// When the active turn's next stall budget runs out, in milliseconds since 1970.
    pub fn next_stall_check_at_ms(&self) -> Option<i64> {
        let context = self.active.as_ref()?;
        if context.retry_budget_failure.is_some() {
            return None;
        }
        match (context.unanswered_deadline(), context.retry_deadline()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Stops the active turn if one of its budgets ran out (at the host's clock). A turn the user
    /// already stopped keeps its interrupted outcome.
    pub fn check_stalled_turn(&mut self) -> Option<ClaudeStalledTurn> {
        let now = self.now();
        let context = self.active.as_ref()?;
        if context.retry_budget_failure.is_some()
            || self.interrupted_turns.contains(&context.provider_turn_id)
        {
            return None;
        }
        let retry_due = context.retry_deadline().filter(|due| *due <= now);
        let unanswered_due = context.unanswered_deadline().filter(|due| *due <= now);
        // Each budget is its own timer: the one that ran out first fires.
        let retry_first = match (retry_due, unanswered_due) {
            (Some(retry), Some(unanswered)) => retry <= unanswered,
            (retry, _) => retry.is_some(),
        };
        let (kind, failure) = if let Some(retry) =
            context.provider_retry.as_ref().filter(|_| retry_first)
        {
            (
                ClaudeStallKind::ProviderRetry {
                    started_at_ms: retry.started_at,
                },
                OrchestrationV2ProviderFailure {
                    retryable: Some(false),
                    ..retry.failure.clone()
                },
            )
        } else if let Some(since) = context
            .unanswered_request_since
            .filter(|_| unanswered_due.is_some())
        {
            let minutes = PROVIDER_RETRY_BUDGET_MS / 60_000;
            let message = format!(
                "Claude sent nothing for {minutes} minutes. The API or a gateway in front of it is not responding."
            );
            (
                ClaudeStallKind::UnansweredRequest { since_ms: since },
                make_provider_failure(&ProviderFailureInput {
                    cause: None,
                    message: Some(&message),
                    code: Some("claude_request_unanswered"),
                    class: Some(OrchestrationV2ProviderFailureClass::TransportError),
                    retryable: Some(false),
                    reset_at: None,
                }),
            )
        } else {
            return None;
        };
        let provider_turn_id = context.provider_turn_id.clone();
        if let Some(context) = self.active.as_mut() {
            context.retry_budget_failure = Some(failure.clone());
        }
        self.interrupted_turns.insert(provider_turn_id.clone());
        Some(ClaudeStalledTurn {
            provider_turn_id,
            kind,
            failure,
        })
    }

    /// `stillStalled`: whether the stopped turn is still waiting on the same stall, so the
    /// caller must close the query that did not confirm the stop.
    pub fn is_still_stalled(&self, stalled: &ClaudeStalledTurn) -> bool {
        let Some(context) = self.active.as_ref() else {
            return false;
        };
        if context.provider_turn_id != stalled.provider_turn_id {
            return false;
        }
        match stalled.kind {
            // Once the stop is sent, a frame clearing the silence must not skip forced
            // settlement.
            ClaudeStallKind::UnansweredRequest { .. } => true,
            ClaudeStallKind::ProviderRetry { started_at_ms } => context
                .provider_retry
                .as_ref()
                .is_some_and(|retry| retry.started_at == started_at_ms),
        }
    }

    /// Closing a stalled turn's query: it is stopping, so its end settles the turn.
    pub fn stop_stalled_query(&mut self) {
        if let Some(query) = self.query.as_mut() {
            query.stopping = true;
        }
    }
}
