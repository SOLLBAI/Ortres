//! What goes wrong upstream of Codex: its own retries, the turns this adapter goes on with when a
//! model is at capacity, and how a failed run shows.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use jiff::Timestamp;
use ortres_provider::adapter_event::{
    FailedTurnStatus, OrchestrationV2ProviderFailure, OrchestrationV2ProviderFailureClass,
    OrchestrationV2ProviderRetry, PromptSuggestionUpdated, ProviderAdapterV2Event,
    SettledTurnStatus, ThreadDisposition, TurnTerminal, TurnTerminalFailed, TurnTerminalSettled,
};
use ortres_provider::codex_failure::{
    classify_codex_managed_error, codex_error_http_status, codex_error_info_code,
    codex_terminal_error_needs_evidence, codex_terminal_failure_class, codex_usage_limit_error,
    parse_codex_retry_progress, with_codex_managed_failure,
};
use ortres_provider::codex_items::provider_turn_status_to_terminal;
use ortres_provider::provider_adapter_input::ProviderAdapterV2TurnInput;
use ortres_provider::provider_core::server_id_allocator::derive;
use ortres_provider::provider_core::server_usage_limits::ProviderUsageLimitsUpdate;
use ortres_provider::provider_failure::{
    PROVIDER_RETRY_BUDGET_MS, ProviderFailureTurnItemInput, ProviderRetryTurnItemInput,
    RetryTurnItemStatus, make_provider_failure_turn_item, make_provider_retry_turn_item,
};
use ortres_provider::provider_failure_text::{ProviderFailureInput, make_provider_failure};
use ortres_provider::provider_options::{OptionValue, ProviderOptionSelection};
use regex::Regex;
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio::time::Instant;

use super::super::{CODEX_PROVIDER, now_iso};
use super::turns::TurnContext;
use super::{ActiveTurn, Chore, State, text_of, turn_item_updated};
use crate::provider::codex_usage_limits::{
    active_codex_usage_limit, codex_message_reset_at, codex_rate_limits_to_update,
    codex_usage_limit_reset_at, merge_codex_rate_limits,
};

/// `CODEX_CAPACITY_MAX_RETRIES`.
const CAPACITY_MAX_RETRIES: u64 = 5;
const CAPACITY_CODE: &str = "serverOverloaded";

/// A failure as Codex reported it, and as it shows.
#[derive(Clone)]
pub(super) struct NoticedFailure {
    native_message: String,
    native_code: Option<String>,
    error_info: Option<Value>,
    failure: OrchestrationV2ProviderFailure,
}

/// `ActiveCodexProviderRetry`.
#[derive(Clone)]
pub(super) struct ProviderRetry {
    /// Tells it from the notices before and after it.
    id: u64,
    /// The turn that failed, once another turn goes on for it. The row stays with that turn.
    context: Option<Arc<TurnContext>>,
    noticed: NoticedFailure,
    native_details: Option<String>,
    retry: OrchestrationV2ProviderRetry,
    started_at: String,
    started: Instant,
    item_ordinal: u64,
    item_id: Option<String>,
}

/// `capacityRetryPending`: the provider turn that goes on for one at capacity, or that none does.
/// Only its first answer counts.
#[derive(Clone)]
pub struct NextAttempt(Arc<watch::Sender<Option<Option<String>>>>);

impl NextAttempt {
    fn new() -> Self {
        Self(Arc::new(watch::Sender::new(None)))
    }

    pub(super) fn settle(&self, provider_turn_id: Option<String>) {
        self.0.send_if_modified(|next| {
            let first = next.is_none();
            if first {
                *next = Some(provider_turn_id);
            }
            first
        });
    }

    pub async fn wait(&self) -> Option<String> {
        let mut next = self.0.subscribe();
        let next = next.wait_for(Option::is_some).await.ok()?;
        next.clone().flatten()
    }
}

/// A turn at capacity that waits for its next attempt.
pub struct CapacityFailure {
    pub native_thread_id: String,
    native_turn_id: String,
    completed_at: String,
    error: Value,
    retry: ProviderRetry,
}

/// An entry of `capacityContinuations`: the next attempt is starting.
pub(super) struct CapacityContinuation {
    context: Arc<TurnContext>,
    retry: ProviderRetry,
    attempts: u64,
    next: NextAttempt,
    /// How the run ends when the attempt does not start.
    terminal: TurnTerminal,
}

/// An entry of `limitedTurnItems`: a usage limit whose reset may still become known.
pub(super) struct LimitedItem {
    failure: OrchestrationV2ProviderFailure,
    turn_item: Value,
}

fn error_info_of(error: &Value) -> Option<&Value> {
    error.get("codexErrorInfo").filter(|info| !info.is_null())
}

/// The explicit quota text Codex writes when the account allowance is spent.
static QUOTA_MESSAGE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)\byou['’]ve hit your usage limit\b").ok());

fn is_quota_message(message: &str) -> bool {
    QUOTA_MESSAGE
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(message))
}

/// Sharing caps have no reset timestamp in the ordinary Codex allowance snapshot.
fn is_sharing_cap(failure: &OrchestrationV2ProviderFailure) -> bool {
    classify_codex_managed_error(&json!(failure.code)).is_some_and(|managed| managed.usage_limit)
}

fn is_usage_limit(failure: &OrchestrationV2ProviderFailure) -> bool {
    failure.class == OrchestrationV2ProviderFailureClass::UsageLimit
}

fn retry_status(status: &str) -> RetryTurnItemStatus {
    match provider_turn_status_to_terminal(status) {
        Some("completed") => RetryTurnItemStatus::Completed,
        Some("interrupted") => RetryTurnItemStatus::Interrupted,
        Some("cancelled") => RetryTurnItemStatus::Cancelled,
        _ => RetryTurnItemStatus::Failed,
    }
}

fn is_compact_command(input: &ProviderAdapterV2TurnInput) -> bool {
    input.message.attachments.is_empty()
        && input.message.text.trim().eq_ignore_ascii_case("/compact")
}

impl ProviderRetry {
    /// `codexRetryTurnItem`.
    fn row(
        &self,
        context: &TurnContext,
        status: RetryTurnItemStatus,
        updated_at: &str,
    ) -> ProviderAdapterV2Event {
        let context = self.context.as_deref().unwrap_or(context);
        turn_item_updated(make_provider_retry_turn_item(&ProviderRetryTurnItemInput {
            id: self.item_id.as_deref(),
            driver: CODEX_PROVIDER,
            thread_id: &context.thread_id,
            run_id: context.run_id.as_deref(),
            node_id: Some(&context.node_id),
            provider_thread_id: context.provider_thread_id(),
            provider_turn_id: &context.provider_turn_id,
            item_ordinal: self.item_ordinal,
            failure: &self.noticed.failure,
            retry: &self.retry,
            status,
            started_at: &self.started_at,
            updated_at,
        }))
    }
}

impl ActiveTurn {
    /// `codexFailureItemKey`: each retry episode after a recovery gets its own row, placed after the
    /// turn's progress so far.
    fn failure_item_key(&self) -> String {
        let key = format!("terminal-failure:{}", self.context.provider_turn_id);
        match self.recovered_retries {
            0 => key,
            recovered => format!("{key}:{recovered}"),
        }
    }

    /// `codexFailureItemId`.
    fn failure_item_id(&self) -> Option<String> {
        (self.recovered_retries > 0)
            .then(|| derive::turn_item_from_provider_item(CODEX_PROVIDER, &self.failure_item_key()))
    }

    fn failure_item_ordinal(&self) -> u64 {
        self.context.position(&self.failure_item_key(), None).0
    }

    /// Makes `noticed` the turn's retry, in the row of the retry before it.
    fn begin_retry(
        &mut self,
        id: u64,
        noticed: NoticedFailure,
        native_details: Option<String>,
        retry: OrchestrationV2ProviderRetry,
        started_at: &str,
    ) -> ProviderRetry {
        let next = match self.retry.take() {
            Some(previous) => ProviderRetry {
                id,
                noticed,
                native_details,
                retry,
                ..previous
            },
            None => ProviderRetry {
                id,
                context: None,
                noticed,
                native_details,
                retry,
                started_at: started_at.to_owned(),
                started: Instant::now(),
                item_ordinal: self.failure_item_ordinal(),
                item_id: self.failure_item_id(),
            },
        };
        self.retry = Some(next.clone());
        next
    }
}

impl State {
    fn next_retry_id(&mut self) -> u64 {
        self.last_retry_id += 1;
        self.last_retry_id
    }

    /// `error`: Codex tries again by itself, or says what ends the turn.
    pub fn error_noticed(&mut self, payload: &Value) {
        let id = self.next_retry_id();
        let Some(turn) = text_of(payload, "turnId").and_then(|id| self.turns.active.get_mut(id))
        else {
            return;
        };
        let error = &payload["error"];
        let native_message = text_of(error, "message").unwrap_or_default().to_owned();
        let details = text_of(error, "additionalDetails").filter(|text| !text.trim().is_empty());
        let error_info = error_info_of(error);
        let native_code = codex_error_info_code(error_info);
        let code = native_code.as_deref();
        let will_retry = payload["willRetry"] == true;
        let class = if !will_retry {
            codex_terminal_failure_class(error_info, code)
        } else if codex_usage_limit_error(code, error_info) {
            OrchestrationV2ProviderFailureClass::UsageLimit
        } else if code
            .is_some_and(|code| code.starts_with("http") || code.starts_with("responseStream"))
        {
            OrchestrationV2ProviderFailureClass::TransportError
        } else {
            OrchestrationV2ProviderFailureClass::ProviderError
        };
        let failure = make_provider_failure(&ProviderFailureInput {
            message: Some(details.map_or(native_message.as_str(), str::trim)),
            code,
            class: Some(class),
            retryable: will_retry.then_some(true),
            ..ProviderFailureInput::default()
        });
        let noticed = NoticedFailure {
            failure: with_codex_managed_failure(&failure, error),
            native_code,
            error_info: error_info.cloned(),
            native_message: native_message.clone(),
        };
        if !will_retry {
            turn.latest_failure = Some(noticed);
            return;
        }
        let progress = parse_codex_retry_progress(&native_message);
        let previous_attempt = turn.retry.as_ref().map_or(0, |retry| retry.retry.attempt);
        let retry = OrchestrationV2ProviderRetry {
            attempt: progress.map_or(previous_attempt + 1, |progress| progress.attempt.into()),
            // Codex drops the count once it starts waiting for the network, which has no limit.
            max_attempts: progress.map(|progress| progress.max_attempts.into()),
            retry_delay_ms: None,
        };
        let details = details.map_or(native_message, str::to_owned);
        let updated_at = now_iso();
        let retry = turn.begin_retry(id, noticed, Some(details), retry, &updated_at);
        let context = Arc::clone(&turn.context);
        // Every notice aims at the same deadline, so repeated notices cannot extend it.
        let budget = Duration::from_millis(PROVIDER_RETRY_BUDGET_MS);
        self.chore(Chore::FailStalledRetry {
            native_thread_id: context.native_thread_id().unwrap_or_default().to_owned(),
            native_turn_id: context.native_turn_id.clone(),
            retry_id: id,
            after: budget.saturating_sub(retry.started.elapsed()),
        });
        self.emit(retry.row(&context, RetryTurnItemStatus::Running, &updated_at));
    }

    /// `failStalledProviderRetry` up to its request: false when the retry ended or moved on.
    /// Only an explicit quota message or a spent allowance makes a stalled 429 a usage limit.
    pub fn fail_stalled_retry(&mut self, native_turn_id: &str, retry_id: u64) -> bool {
        if self.interrupting.contains(native_turn_id) {
            return false;
        }
        let Some(turn) = self.turns.active.get_mut(native_turn_id) else {
            return false;
        };
        let Some(retry) = turn.retry.as_ref().filter(|retry| retry.id == retry_id) else {
            return false;
        };
        let mut stalled = retry.noticed.clone();
        let generic_429 = stalled.failure.class
            == OrchestrationV2ProviderFailureClass::TransportError
            && stalled.failure.code == stalled.native_code
            && codex_error_http_status(stalled.error_info.as_ref()) == Some(429);
        let quota_message = generic_429 && is_quota_message(&stalled.failure.message);
        stalled.failure.retryable = Some(false);
        if quota_message {
            stalled.failure.class = OrchestrationV2ProviderFailureClass::UsageLimit;
        }
        let needs_quota_check = generic_429 && !quota_message;
        stalled.error_info = None;
        let provider_turn_id = turn.context.provider_turn_id.clone();
        let is_root = turn.context.subagent.is_none();
        turn.latest_failure = Some(stalled);
        if needs_quota_check && is_root {
            self.quota_checks.insert(provider_turn_id);
        }
        self.finalize_turn(
            native_turn_id,
            "failed",
            &now_iso(),
            &Value::Null,
            false,
            false,
        );
        true
    }

    /// `completeProviderRetry`. Only new model output proves recovery; a local `item/completed` can
    /// arrive during upstream retries.
    pub(super) fn recovered(&mut self, native_turn_id: &str) {
        let Some(turn) = self.turns.active.get_mut(native_turn_id) else {
            return;
        };
        let Some(retry) = turn.retry.take() else {
            return;
        };
        turn.recovered_retries += 1;
        let row = retry.row(&turn.context, RetryTurnItemStatus::Completed, &now_iso());
        self.emit(row);
    }

    /// The last row of a turn's retry. A failed root turn shows its failure there instead.
    pub(super) fn end_retry(
        &self,
        turn: &ActiveTurn,
        retry: &ProviderRetry,
        status: &str,
        completed_at: &str,
    ) {
        if retry.context.is_none() && status == "failed" && turn.context.subagent.is_none() {
            return;
        }
        let of_earlier_turn = retry
            .context
            .as_ref()
            .is_some_and(|context| !Arc::ptr_eq(context, &turn.context));
        let shown = if status == "failed" && of_earlier_turn {
            RetryTurnItemStatus::Interrupted
        } else {
            retry_status(status)
        };
        self.emit(retry.row(&turn.context, shown, completed_at));
    }

    // Models at capacity.

    /// `retryCapacityFailure`. Codex can end an overloaded turn without retry advice; its persisted
    /// history then goes on with empty input instead of the user's message again. False when the
    /// failure ends the turn.
    pub(super) fn retry_at_capacity(
        &mut self,
        native_turn_id: &str,
        completed_at: &str,
        error: &Value,
    ) -> bool {
        let id = self.next_retry_id();
        let interrupting = self.interrupting.contains(native_turn_id);
        let Some(turn) = self.turns.active.get_mut(native_turn_id) else {
            return false;
        };
        let latest = turn.latest_failure.as_ref();
        let code = match error_info_of(error) {
            Some(info) => codex_error_info_code(Some(info)),
            None => latest.and_then(|failure| failure.native_code.clone()),
        };
        let context = Arc::clone(&turn.context);
        if code.as_deref() != Some(CAPACITY_CODE)
            || context.subagent.is_some()
            || is_compact_command(&context.input)
        {
            return false;
        }
        if turn.capacity_pending.is_some() {
            return true;
        }
        let Some(native_thread_id) = context.native_thread_id() else {
            return false;
        };
        if turn.capacity_attempts >= CAPACITY_MAX_RETRIES || interrupting {
            return false;
        }
        let message = text_of(error, "message");
        let noticed = NoticedFailure {
            native_message: message
                .or(latest.map(|failure| failure.native_message.as_str()))
                .unwrap_or("Selected model is at capacity.")
                .to_owned(),
            failure: make_provider_failure(&ProviderFailureInput {
                message: latest
                    .map(|failure| failure.failure.message.as_str())
                    .or(message),
                code: code.as_deref(),
                class: Some(OrchestrationV2ProviderFailureClass::ProviderError),
                retryable: Some(true),
                ..ProviderFailureInput::default()
            }),
            native_code: code,
            error_info: None,
        };
        turn.capacity_attempts += 1;
        turn.capacity_pending = Some(NextAttempt::new());
        let attempt = turn.capacity_attempts;
        let delay_ms = (1_000_u64 << attempt).min(30_000);
        let retry = OrchestrationV2ProviderRetry {
            attempt,
            max_attempts: Some(CAPACITY_MAX_RETRIES),
            retry_delay_ms: Some(delay_ms),
        };
        let now = now_iso();
        let mut retry = turn.begin_retry(id, noticed, None, retry, &now);
        if retry.context.is_none() {
            retry.context = Some(Arc::clone(&context));
            turn.retry = Some(retry.clone());
        }
        let row = retry.row(&context, RetryTurnItemStatus::Running, &now);
        self.emit(row);
        self.chore(Chore::RetryAtCapacity {
            failure: Box::new(CapacityFailure {
                native_thread_id: native_thread_id.to_owned(),
                native_turn_id: native_turn_id.to_owned(),
                completed_at: completed_at.to_owned(),
                error: error.clone(),
                retry,
            }),
            after: Duration::from_millis(delay_ms),
        });
        true
    }

    /// Ends the turn at capacity without its run, and answers the input of its next attempt; `None`
    /// when a Stop came first.
    pub fn claim_capacity_retry(
        &mut self,
        failure: CapacityFailure,
    ) -> Option<Arc<ProviderAdapterV2TurnInput>> {
        let CapacityFailure {
            native_thread_id,
            native_turn_id,
            completed_at,
            error,
            retry,
        } = failure;
        if self.goal_is_stopping(&native_thread_id) || self.interrupting.contains(&native_turn_id) {
            return None;
        }
        let turn = self.turns.active.get(&native_turn_id)?;
        let next = turn.capacity_pending.clone()?;
        let context = Arc::clone(&turn.context);
        let mut input = (*context.input).clone();
        input.provider_turn_ordinal = context.ordinal + 1;
        // A speed changed during the failed attempt outlives the retry.
        if let Some(service_tier) = &turn.applied_service_tier {
            let options = input.model_selection.options.get_or_insert_default();
            options.retain(|option| option.id != "serviceTier" && option.id != "fastMode");
            options.push(ProviderOptionSelection {
                id: "serviceTier".to_owned(),
                value: OptionValue::String(service_tier.clone()),
            });
        }
        let terminal = self.root_terminal(turn, "failed", &completed_at, &error, Some(&retry));
        let continuation = CapacityContinuation {
            attempts: turn.capacity_attempts,
            context,
            retry,
            next,
            terminal,
        };
        self.capacity_continuations
            .insert(native_thread_id, continuation);
        self.finalize_turn(
            &native_turn_id,
            "failed",
            &completed_at,
            &error,
            false,
            true,
        );
        Some(Arc::new(input))
    }

    /// The next attempt did not start, which ends the run; false when it did after all.
    pub fn capacity_retry_failed(&mut self, native_thread_id: &str) -> bool {
        let Some(continuation) = self.capacity_continuations.remove(native_thread_id) else {
            return false;
        };
        let CapacityContinuation {
            context,
            retry,
            next,
            terminal,
            ..
        } = continuation;
        self.emit(retry.row(&context, RetryTurnItemStatus::Failed, &now_iso()));
        next.settle(None);
        self.end_root(&context, terminal);
        true
    }

    /// Hands what the turn at capacity had to the attempt that just began.
    pub(super) fn adopt_capacity_retry(
        &mut self,
        continuation: CapacityContinuation,
        native_turn_id: &str,
    ) {
        let Some(turn) = self.turns.active.get_mut(native_turn_id) else {
            return;
        };
        turn.capacity_attempts = continuation.attempts;
        turn.retry = Some(continuation.retry);
        let context = Arc::clone(&turn.context);
        self.continue_run(continuation.context, Arc::clone(&context));
        continuation
            .next
            .settle(Some(context.provider_turn_id.clone()));
    }

    pub(super) fn capacity_retry_starts(&self, native_thread_id: Option<&str>) -> bool {
        native_thread_id.is_some_and(|id| self.capacity_continuations.contains_key(id))
    }

    /// What tells which turn goes on for a turn at capacity.
    pub fn next_attempt(
        &self,
        native_thread_id: &str,
        provider_turn_id: &str,
    ) -> Option<NextAttempt> {
        let mut active = self.turns.active.values();
        if let Some(turn) = active.find(|turn| turn.context.provider_turn_id == provider_turn_id) {
            return turn.capacity_pending.clone();
        }
        let starting = self.starting_retry(native_thread_id, provider_turn_id)?;
        Some(starting.1)
    }

    /// The turn at capacity whose next attempt is starting, when it is `provider_turn_id`.
    pub fn starting_retry(
        &self,
        native_thread_id: &str,
        provider_turn_id: &str,
    ) -> Option<(Arc<TurnContext>, NextAttempt)> {
        let continuation = self.capacity_continuations.get(native_thread_id)?;
        (continuation.context.provider_turn_id == provider_turn_id)
            .then(|| (Arc::clone(&continuation.context), continuation.next.clone()))
    }

    /// Whether Codex ended the turn already, and only its next attempt is awaited.
    pub fn waits_for_capacity(&self, context: &TurnContext) -> bool {
        self.turns
            .active
            .get(&context.native_turn_id)
            .is_some_and(|turn| turn.capacity_pending.is_some())
    }

    /// Codex took a new service tier for the thread's turns.
    pub fn service_tier_applied(&mut self, native_thread_id: &str, service_tier: &str) {
        for turn in self.turns.active.values_mut() {
            if turn.context.native_thread_id() == Some(native_thread_id) {
                turn.applied_service_tier = Some(service_tier.to_owned());
            }
        }
    }

    // Usage limits.

    /// `account/rateLimits/updated`: what changed for the user, if anything.
    pub fn rate_limits_updated(&mut self, limits: &Value) -> Option<ProviderUsageLimitsUpdate> {
        let previous = self.rate_limits.take();
        self.rate_limits = merge_codex_rate_limits(previous.as_ref(), limits);
        let mut items = std::mem::take(&mut self.limited_items);
        for item in items.values_mut() {
            if item.failure.reset_at.as_ref().is_some_and(Option::is_some) {
                continue;
            }
            let Some(reset_at) = self.failure_reset_at(&item.failure, None) else {
                continue;
            };
            item.turn_item["updatedAt"] = json!(now_iso());
            item.turn_item["failure"]["resetAt"] = json!(reset_at);
            item.failure.reset_at = Some(Some(reset_at));
            self.emit(turn_item_updated(item.turn_item.clone()));
        }
        self.limited_items = items;
        codex_rate_limits_to_update(limits, previous.as_ref())
    }

    pub fn rate_limits(&self) -> Option<Value> {
        self.rate_limits.clone()
    }

    /// The answer to `account/rateLimits/read`. A notification that landed since the snapshot was
    /// `sent` is newer than it.
    pub fn rate_limits_read(&mut self, sent: Option<&Value>, answer: &Value) {
        if self.rate_limits.as_ref() != sent {
            return;
        }
        let main = &answer["rateLimitsByLimitId"]["codex"];
        let read = if main.is_null() {
            &answer["rateLimits"]
        } else {
            main
        };
        self.rate_limits = merge_codex_rate_limits(sent, read);
    }

    /// `failureResetAt`; `failed_at` also reads the reset from the failure's text.
    fn failure_reset_at(
        &self,
        failure: &OrchestrationV2ProviderFailure,
        failed_at: Option<&str>,
    ) -> Option<String> {
        if is_sharing_cap(failure) {
            return None;
        }
        let failed_at_time: Option<Timestamp> = failed_at.and_then(|at| at.parse().ok());
        active_codex_usage_limit(self.rate_limits.as_ref(), failed_at_time)
            .and_then(|limit| limit.reset_at)
            .or_else(|| codex_message_reset_at(&failure.message, failed_at_time?, &self.time_zone))
    }

    /// Whether Codex must be asked first when the usage limit that ended a run resets. The account
    /// only tells the ordinary allowance, never a sharing cap's reset.
    pub(super) fn awaits_reset(&self, context: &TurnContext, terminal: &TurnTerminal) -> bool {
        let TurnTerminal::Failed(failed) = terminal else {
            return false;
        };
        if self.quota_checks.contains(&context.provider_turn_id) {
            return active_codex_usage_limit(self.rate_limits.as_ref(), Some(Timestamp::now()))
                .and_then(|limit| limit.reset_at)
                .is_none();
        }
        is_usage_limit(&failed.failure)
            && failed.failure.reset_at.as_ref().is_none_or(Option::is_none)
            && !is_sharing_cap(&failed.failure)
            && codex_usage_limit_reset_at(self.rate_limits.as_ref()).is_none()
    }

    /// `publishRootTerminal`.
    pub fn publish_root_terminal(&mut self, context: &TurnContext, mut terminal: TurnTerminal) {
        let needs_quota_check = self.quota_checks.remove(&context.provider_turn_id);
        if let TurnTerminal::Failed(failed) = &mut terminal {
            if needs_quota_check {
                // A stalled 429 alone is inconclusive. Use the latest allowance after the account read.
                match active_codex_usage_limit(self.rate_limits.as_ref(), Some(Timestamp::now())) {
                    Some(limit) => {
                        failed.failure.class = OrchestrationV2ProviderFailureClass::UsageLimit;
                        failed.failure.reset_at = Some(limit.reset_at);
                    }
                    None => {
                        let message = format!(
                            "The provider rate-limited the request and the retry timed out.\n{}",
                            failed.failure.message
                        );
                        let code = failed.failure.code.clone();
                        failed.failure = make_provider_failure(&ProviderFailureInput {
                            message: Some(&message),
                            code: code.as_deref(),
                            class: Some(OrchestrationV2ProviderFailureClass::ProviderError),
                            retryable: Some(false),
                            ..ProviderFailureInput::default()
                        });
                    }
                }
            } else if is_usage_limit(&failed.failure)
                && failed.failure.reset_at.as_ref().is_none_or(Option::is_none)
            {
                let reset_at = self.failure_reset_at(&failed.failure, None);
                failed.failure.reset_at = Some(reset_at);
            }
        }
        let limited = match &terminal {
            TurnTerminal::Failed(failed) if is_usage_limit(&failed.failure) => Some(LimitedItem {
                turn_item: make_provider_failure_turn_item(&ProviderFailureTurnItemInput {
                    id: failed.failure_item_id.as_deref(),
                    driver: CODEX_PROVIDER,
                    thread_id: &context.input.thread_id,
                    run_id: Some(&context.input.run_id),
                    node_id: Some(&context.input.root_node_id),
                    provider_thread_id: &failed.provider_thread_id,
                    provider_turn_id: &failed.provider_turn_id,
                    item_ordinal: failed.failure_item_ordinal,
                    failure: &failed.failure,
                    retry: None,
                    retry_started_at: None,
                    occurred_at: &now_iso(),
                }),
                failure: failed.failure.clone(),
            }),
            _ => None,
        };
        self.emit(ProviderAdapterV2Event::TurnTerminal(terminal));
        if let Some(item) = limited {
            self.limited_items
                .insert(context.provider_thread_id().to_owned(), item);
        }
    }

    // How a root turn ends.

    /// What the user may want to send after the run of `context`.
    pub fn suggest_prompt(&self, context: &TurnContext, text: &str) {
        self.emit(ProviderAdapterV2Event::PromptSuggestionUpdated(
            PromptSuggestionUpdated {
                driver: CODEX_PROVIDER.to_owned(),
                thread_id: context.thread_id.clone(),
                run_id: context.input.run_id.clone(),
                text: text.to_owned(),
            },
        ));
    }

    /// `makeRootTerminalEvent`.
    pub(super) fn root_terminal(
        &self,
        turn: &ActiveTurn,
        status: &str,
        completed_at: &str,
        error: &Value,
        retry: Option<&ProviderRetry>,
    ) -> TurnTerminal {
        let context = &turn.context;
        let provider_thread_id = context.provider_thread_id().to_owned();
        let settled = match provider_turn_status_to_terminal(status) {
            Some("completed") => SettledTurnStatus::Completed,
            Some("interrupted") => SettledTurnStatus::Interrupted,
            Some("cancelled") => SettledTurnStatus::Cancelled,
            _ => {
                let mut failure = turn.terminal_failure(error, retry);
                if is_usage_limit(&failure) {
                    let reset_at = self.failure_reset_at(&failure, Some(completed_at));
                    failure.reset_at = Some(reset_at);
                }
                return TurnTerminal::Failed(TurnTerminalFailed {
                    driver: CODEX_PROVIDER.to_owned(),
                    provider_thread_id,
                    provider_turn_id: context.provider_turn_id.clone(),
                    run_ordinal: context.input.run_ordinal,
                    failure_item_ordinal: turn.failure_item_ordinal(),
                    failure_item_id: turn.failure_item_id(),
                    status: FailedTurnStatus::Failed,
                    failure,
                    retry: retry.map(|retry| retry.retry),
                    retry_started_at: retry.map(|retry| retry.started_at.clone()),
                    thread_disposition: ThreadDisposition::Reusable,
                    prompt_dropped: None,
                    child_turns_continue: None,
                    retained_runtime_request_ids: None,
                });
            }
        };
        TurnTerminal::Settled(TurnTerminalSettled {
            driver: CODEX_PROVIDER.to_owned(),
            provider_thread_id,
            provider_turn_id: context.provider_turn_id.clone(),
            run_ordinal: context.input.run_ordinal,
            status: settled,
            failure: None,
            reason: turn.hook_stop_reason.clone(),
            thread_disposition: ThreadDisposition::Reusable,
            prompt_dropped: None,
            retained_runtime_request_ids: None,
        })
    }
}

impl ActiveTurn {
    /// The failure of the completion, or the notice before it when that says more.
    fn terminal_failure(
        &self,
        error: &Value,
        retry: Option<&ProviderRetry>,
    ) -> OrchestrationV2ProviderFailure {
        let message = text_of(error, "message");
        let error_info = error_info_of(error);
        let code = codex_error_info_code(error_info);
        let class = codex_terminal_failure_class(error_info, code.as_deref());
        // Retry exhaustion without a status cannot replace the notification's evidence.
        let has_class =
            code.is_some() && !codex_terminal_error_needs_evidence(error_info, code.as_deref());
        let notice = self.latest_failure.as_ref();
        let previous = notice
            .or(retry.map(|retry| &retry.noticed))
            .filter(|previous| {
                message.is_none_or(|message| message == previous.native_message)
                    && (code.is_none() || code == previous.native_code)
                    && (!has_class || previous.failure.class == class)
            });
        let mut failure = match previous {
            Some(previous) => previous.failure.clone(),
            None => with_codex_managed_failure(
                &make_provider_failure(&ProviderFailureInput {
                    message,
                    code: code.as_deref(),
                    class: Some(class),
                    ..ProviderFailureInput::default()
                }),
                &json!(message),
            ),
        };
        // Codex 0.164 reports an exhausted stream error as `other` with the same details.
        let transport = OrchestrationV2ProviderFailureClass::TransportError;
        let unexplained = codex_terminal_error_needs_evidence(error_info, failure.code.as_deref())
            && failure.class == OrchestrationV2ProviderFailureClass::ProviderError
            && notice.is_none_or(|notice| {
                notice.failure.class == transport
                    || codex_terminal_error_needs_evidence(
                        notice.error_info.as_ref(),
                        notice.native_code.as_deref(),
                    )
            });
        let retried_transport = retry.is_some_and(|retry| {
            message.is_some()
                && message == retry.native_details.as_deref()
                && codex_terminal_failure_class(
                    retry.noticed.error_info.as_ref(),
                    retry.noticed.native_code.as_deref(),
                ) == transport
        });
        let noticed_transport = notice.is_some_and(|notice| {
            notice.failure.class == transport && message == Some(notice.native_message.as_str())
        });
        if unexplained && (retried_transport || noticed_transport) {
            failure.class = transport;
        }
        failure
    }
}
