//! Port of `packages/provider-pi/src/server/adapter.ts` lines 2233–2974 (#2606): the events of the
//! live session and the pump that takes them one at a time.

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{Map, Value, json};

use super::{
    ActivePiTurn, PendingPromptResponse, PiFailure, PiGate, PiProviderRetryState, PiSession,
    PiThreadState, PiWake, PumpEvent, SETTLE_PROBE_MAX_ATTEMPTS, lock, native_thread_id, now_iso,
    patched,
};
use crate::adapter_event::{
    OrchestrationV2ProviderFailure, OrchestrationV2ProviderFailureClass,
    OrchestrationV2ProviderRetry, SteerStatus,
};
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_core::server_provider_continuation_requests::{
    ContinuationDelivery, ProviderContinuationRequest,
};
use crate::provider_failure::RetryTurnItemStatus;
use crate::provider_failure_text::{ProviderFailureInput, make_provider_failure};
use crate::server_adapter_driver::PiToolPhase;
use crate::server_adapter_extension_ui::js_string_slice;
use crate::server_adapter_prompt_resolution::PiPromptSendKind;
use crate::server_adapter_session_events::{
    PI_COMPACTING_PROMPT_REJECTION, PI_UNSOLICITED_ACTIVITY_ERROR, non_negative_integer,
};
use crate::server_adapter_stream::{PiCompactionState, PiCompactionStatus, PiStreamItemKind};
use crate::server_adapter_tool_output::content_text;
use crate::server_rpc::{PiRpcError, pi_record_field, pi_record_number, pi_record_string};

const INTERACTIVE_METHODS: [&str; 4] = ["select", "confirm", "input", "editor"];

fn provider_error(
    message: Option<&str>,
    fallback: &str,
    retryable: Option<bool>,
) -> OrchestrationV2ProviderFailure {
    make_provider_failure(&ProviderFailureInput {
        cause: None,
        message: Some(message.unwrap_or(fallback)),
        code: None,
        class: Some(OrchestrationV2ProviderFailureClass::ProviderError),
        retryable,
        reset_at: None,
    })
}

/// `Math.trunc(recordNumber(input, key))`.
fn whole_number(input: &Value, key: &str) -> Option<i64> {
    pi_record_number(input, key).map(|value| value as i64)
}

fn positive(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0).max(1)
}

/// `recordString(event, "error")?.length`.
fn error_length(event: &Value) -> Value {
    json!({
        "errorLength": pi_record_string(event, "error").map(|error| error.encode_utf16().count()),
    })
}

/// What a probe of the native state was sent for.
struct SettleProbe {
    provider_turn_id: String,
    settle_after_agent_activity: bool,
    settle_probe_generation: u64,
    attempt: u64,
}

impl PiSession {
    /// `adoptLiveSessionFile`. Extensions can move Pi to another session file (ctx.newSession);
    /// resume that one.
    pub fn adopt_live_session_file(&self, state: &PiThreadState, state_data: &Value) {
        let Some(session_file) = pi_record_string(state_data, "sessionFile") else {
            return;
        };
        {
            let mut fields = state.fields();
            let previous = native_thread_id(&fields.provider_thread).map(str::to_owned);
            if previous.as_deref() == Some(session_file) {
                return;
            }
            fields.superseded_session_files.extend(previous);
            fields.superseded_session_files.remove(session_file);
            let provider_thread = std::mem::take(&mut fields.provider_thread);
            fields.provider_thread = patched(
                provider_thread,
                json!({ "nativeThreadRef": self.provider_ref(session_file) }),
            );
        }
        self.state().last_native_thread_id = Some(session_file.to_owned());
    }

    /// `scheduleSettleProbe`, for its first attempt.
    pub fn schedule_settle_probe(
        self: &Arc<Self>,
        turn: &ActivePiTurn,
        settle_after_agent_activity: bool,
    ) {
        self.fork_settle_probe(turn, settle_after_agent_activity, 1, Duration::ZERO);
    }

    fn fork_settle_probe(
        self: &Arc<Self>,
        turn: &ActivePiTurn,
        settle_after_agent_activity: bool,
        attempt: u64,
        delay: Duration,
    ) {
        let provider_turn_id = turn.provider_turn_id().to_owned();
        let settle_probe_generation = turn.fields().settle_probe_generation;
        let session = Arc::clone(self);
        self.spawn(async move {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            let state = json!({ "type": "get_state" });
            let timeout = session.services.timeouts.short_request;
            // Failed probes must reach the pump; command-only turns emit no agent events to settle
            // them.
            let data = session.request_within(state, timeout).await.ok();
            session.offer_to_pump(PumpEvent::SettleProbe {
                provider_turn_id,
                settle_after_agent_activity,
                settle_probe_generation,
                attempt,
                data,
            });
        });
    }

    /// `stopPendingWake`.
    pub async fn stop_pending_wake(&self, wake: &Arc<PiWake>) {
        {
            let mut state = self.state();
            let is_pending = state
                .pending_wake
                .as_ref()
                .is_some_and(|pending| Arc::ptr_eq(pending, wake));
            let is_bound = state
                .thread_state
                .as_ref()
                .is_some_and(|thread| Arc::ptr_eq(thread, &wake.state));
            if !is_pending || !is_bound || state.closed {
                return;
            }
            state.pending_wake = None;
            state.stop_requested = true;
        }
        self.cancel_pending_prompts(&now_iso()).await;
        self.connection().terminate().await;
    }

    /// `handleSessionEvent`. The caller holds the event permit.
    pub fn handle_session_event<'a>(
        self: &'a Arc<Self>,
        event: PumpEvent,
    ) -> BoxFuture<'a, Result<(), PiFailure>> {
        match event {
            PumpEvent::Native(event) => {
                Box::pin(async move { self.handle_native_event(&event).await })
            }
            PumpEvent::ExtensionStatusReset(ready) => Box::pin(async move {
                self.reset_extension_statuses(&ready);
                Ok(())
            }),
            PumpEvent::UiRequestExpired {
                request_id,
                pending,
            } => Box::pin(async move {
                let expired = {
                    let mut state = self.state();
                    let index = state.pending_prompts.iter().position(|(id, current)| {
                        *id == request_id && Arc::ptr_eq(current, &pending)
                    });
                    index.map(|index| state.pending_prompts.remove(index))
                };
                if let Some((_, pending)) = expired {
                    self.cancel_prompt(&pending, &now_iso()).await;
                }
                Ok(())
            }),
            PumpEvent::FlushExtensionErrors => Box::pin(async move {
                let errors = std::mem::take(&mut self.state().out_of_turn_extension_errors);
                for error in &errors {
                    self.emit_extension_error(error);
                }
                Ok(())
            }),
            PumpEvent::RollbackBarrier(barrier) => Box::pin(async move {
                let is_current = self
                    .state()
                    .rollback_barrier
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &barrier));
                if is_current {
                    barrier.succeed();
                }
                Ok(())
            }),
            PumpEvent::SettleProbe {
                provider_turn_id,
                settle_after_agent_activity,
                settle_probe_generation,
                attempt,
                data,
            } => Box::pin(async move {
                let probe = SettleProbe {
                    provider_turn_id,
                    settle_after_agent_activity,
                    settle_probe_generation,
                    attempt,
                };
                self.settle_probe_answered(probe, data).await;
                Ok(())
            }),
        }
    }

    fn reset_extension_statuses(&self, ready: &Arc<PiGate>) {
        let is_current = {
            let mut state = self.state();
            let statuses = state.extension_statuses.clone();
            match &mut state.extension_status_reset {
                Some(reset) if Arc::ptr_eq(&reset.ready, ready) => {
                    reset.previous = statuses;
                    reset.touched.clear();
                    true
                }
                _ => false,
            }
        };
        if is_current {
            if let Some(thread) = self.thread_state() {
                thread.fields().settled_turn = None;
            }
            self.clear_extension_statuses();
            ready.succeed();
        }
    }

    async fn handle_native_event(self: &Arc<Self>, event: &Value) -> Result<(), PiFailure> {
        let kind = event["type"].as_str().unwrap_or_default();
        let is_ui_request = kind == "extension_ui_request";
        let method = event["method"].as_str().unwrap_or_default();
        // A native wake may wait for a turn owner; status belongs to the live session immediately.
        if is_ui_request && method == "setStatus" {
            self.update_extension_status(event);
            return Ok(());
        }
        let state = self.thread_state();
        let turn = state.as_ref().and_then(|state| state.active_turn());
        // Model hooks can show dialogs before turn ownership; keep requests session-scoped and
        // buffer output.
        let is_dialog = is_ui_request && INTERACTIVE_METHODS.contains(&method);
        if state.is_some()
            && turn.is_none()
            && !is_dialog
            && !kind.starts_with("t3.")
            && kind != "response"
            && self.buffer_wake_event(event)
        {
            match kind {
                "agent_start" => self.update_provider_session("running", None),
                "agent_settled" => self.update_provider_session("ready", None),
                _ => {}
            }
            return Ok(());
        }
        match (kind, turn) {
            ("agent_start", None) => self.start_native_wake(state, event).await,
            ("agent_start", Some(turn)) => {
                let mut fields = turn.fields();
                fields.saw_agent_activity = true;
                fields.native_aborted = false;
                fields.settle_probe_generation += 1;
            }
            ("message_start", Some(turn)) => self.message_started(&turn, event),
            ("message_update", Some(turn)) => self.message_updated(&turn, event),
            ("message_end", turn) => {
                self.message_ended(state.as_ref(), turn.as_ref(), &event["message"]);
            }
            ("tool_execution_start", Some(turn)) => {
                turn.fields().saw_agent_activity = true;
                self.emit_tool_item(&turn, event, PiToolPhase::Start);
            }
            ("tool_execution_update", Some(turn)) => {
                self.emit_tool_item(&turn, event, PiToolPhase::Update);
            }
            ("tool_execution_end", Some(turn)) => {
                self.emit_tool_item(&turn, event, PiToolPhase::End);
            }
            ("compaction_start", Some(turn)) => self.compaction_started(&turn),
            ("compaction_end", Some(turn)) => self.compaction_ended(&turn, event),
            ("auto_retry_start", Some(turn)) => self.auto_retry_started(&turn, event),
            ("auto_retry_end", Some(turn)) => self.auto_retry_ended(&turn, event),
            ("extension_ui_request", _) => self.handle_extension_ui_request(event).await?,
            ("extension_error", _) => self.emit_extension_error(event),
            ("agent_settled", Some(turn)) => self.agent_settled(state, &turn, event).await,
            ("response", turn) => self.response_received(state, turn, event).await,
            _ => {}
        }
        Ok(())
    }

    /// `pendingWake.events.push(event)`; false without a pending wake.
    fn buffer_wake_event(&self, event: &Value) -> bool {
        let wake = self.state().pending_wake.clone();
        let Some(wake) = wake else {
            return false;
        };
        lock(&wake.events).push(event.clone());
        true
    }

    /// `agent_start` without a turn: Pi began work by itself.
    async fn start_native_wake(self: &Arc<Self>, state: Option<Arc<PiThreadState>>, event: &Value) {
        let owner = state.and_then(|state| Some((state.app_thread_id()?, state)));
        let requests = self.options.continuation_requests.clone();
        let is_open = {
            let session = self.state();
            !session.closed && !session.stop_requested
        };
        let (Some((app_thread_id, state)), Some(requests), true) = (owner, requests, is_open)
        else {
            self.state().unsolicited_activity_detected = true;
            self.update_provider_session("error", Some(PI_UNSOLICITED_ACTIVITY_ERROR));
            self.connection().terminate().await;
            return;
        };
        let provider_thread_id = state.provider_thread_id();
        let wake = Arc::new(PiWake {
            state,
            events: std::sync::Mutex::new(vec![event.clone()]),
        });
        let is_rolling_back = {
            let mut session = self.state();
            session.pending_wake = Some(Arc::clone(&wake));
            session.rollback_barrier.is_some()
        };
        if is_rolling_back {
            self.stop_pending_wake(&wake).await;
            return;
        }
        self.update_provider_session("running", None);
        let mut request = ProviderContinuationRequest::new(
            app_thread_id,
            provider_thread_id,
            self.driver.clone(),
            None,
        );
        request.delivery = Some(ContinuationDelivery::AdapterBuffered);
        // Weak: an undelivered request must not keep a closed session.
        let session = Arc::downgrade(self);
        let current = Arc::downgrade(&wake);
        request.dispatch_if_current = Some(Arc::new(move |dispatch| {
            let (session, wake) = (session.upgrade(), current.upgrade());
            Box::pin(async move {
                let (session, wake) = (session?, wake?);
                let _permit = session.session_event_permit.lock().await;
                if !session.owns_wake(&wake) {
                    return None;
                }
                let exit = dispatch.await;
                if exit.is_err() {
                    session.stop_pending_wake(&wake).await;
                }
                Some(exit)
            })
        }));
        let session = Arc::downgrade(self);
        let current = Arc::downgrade(&wake);
        request.clear_if_current = Some(Arc::new(move || {
            let (session, wake) = (session.upgrade(), current.upgrade());
            Box::pin(async move {
                if let (Some(session), Some(wake)) = (session, wake) {
                    let _permit = session.session_event_permit.lock().await;
                    session.stop_pending_wake(&wake).await;
                }
            })
        }));
        requests.offer(request);
    }

    fn owns_wake(&self, wake: &Arc<PiWake>) -> bool {
        let state = self.state();
        let is = |pending: &Arc<PiWake>| Arc::ptr_eq(pending, wake);
        let is_bound = |thread: &Arc<PiThreadState>| Arc::ptr_eq(thread, &wake.state);
        !state.closed
            && state.pending_wake.as_ref().is_some_and(is)
            && state.thread_state.as_ref().is_some_and(is_bound)
    }

    fn message_started(&self, turn: &ActivePiTurn, event: &Value) {
        match pi_record_string(&event["message"], "role") {
            Some("assistant") => {
                let mut fields = turn.fields();
                fields.saw_agent_activity = true;
                fields.message_ordinal += 1;
            }
            Some("user") => {
                let read = turn.fields().unread_steers.pop_front();
                if let Some(message_id) = read {
                    self.emit_steer_status(turn, &message_id, SteerStatus::Completed);
                }
            }
            _ => {}
        }
    }

    fn message_updated(self: &Arc<Self>, turn: &Arc<ActivePiTurn>, event: &Value) {
        let retry = {
            let mut fields = turn.fields();
            fields.saw_agent_activity = true;
            fields.active_provider_retry.take()
        };
        // Pi sends auto_retry_end only after the message ends; streamed output is recovery.
        if let Some(retry) = retry {
            self.emit_provider_retry(turn, &retry, RetryTurnItemStatus::Completed, &now_iso());
        }
        self.report_live_usage(turn, &event["usage"]);
        let delta = &event["assistantMessageEvent"];
        let content_index = whole_number(delta, "contentIndex").unwrap_or(0);
        let kind = pi_record_string(delta, "type").unwrap_or_default();
        let item_kind = if kind.starts_with("text_") {
            PiStreamItemKind::AssistantMessage
        } else {
            PiStreamItemKind::Reasoning
        };
        match kind {
            "text_start" | "thinking_start" => {
                // A provider that reconnects mid-block starts it again; its earlier text is
                // abandoned.
                let id = turn.stream_item_id(content_index);
                let mut fields = turn.fields();
                let restarted = fields
                    .stream_items
                    .iter_mut()
                    .find(|item| item.native_item_id == id && !item.completed);
                if let Some(item) = restarted {
                    item.text.clear();
                }
            }
            "text_delta" | "thinking_delta" => {
                let id = self.stream_item_for(turn, item_kind, content_index);
                let text = pi_record_string(delta, "delta").unwrap_or_default();
                {
                    let mut fields = turn.fields();
                    let item = fields
                        .stream_items
                        .iter_mut()
                        .find(|item| item.native_item_id == id);
                    if let Some(item) = item {
                        item.text.push_str(text);
                    }
                }
                self.schedule_stream_flush(turn, &id);
            }
            "text_end" | "thinking_end" => {
                let id = self.stream_item_for(turn, item_kind, content_index);
                let text = pi_record_string(delta, "content")
                    .or_else(|| pi_record_string(delta, "thinking"));
                self.complete_stream_item(turn, &id, text);
            }
            _ => {}
        }
    }

    fn message_ended(
        &self,
        state: Option<&Arc<PiThreadState>>,
        turn: Option<&Arc<ActivePiTurn>>,
        message: &Value,
    ) {
        if pi_record_string(message, "role") == Some("custom") && message["display"] == true {
            let text = content_text(pi_record_field(message, "content").unwrap_or(&Value::Null));
            let target = state.and_then(|state| state.extension_output_turn());
            if let Some(target) = target.filter(|_| !text.is_empty()) {
                let ordinal = target.fields().next_item_ordinal;
                let native_item_id = format!("custom:{}:{ordinal}", target.provider_turn_id());
                self.emit_system_notice(&target, &native_item_id, &text, Some("info"));
            }
            return;
        }
        let Some(turn) = turn else {
            return;
        };
        if pi_record_string(message, "role") != Some("assistant") {
            return;
        }
        self.complete_open_stream_items(turn);
        let named = |key| pi_record_string(message, key).filter(|value| !value.is_empty());
        let reported = named("provider").zip(named("model"));
        let mut fields = turn.fields();
        if let Some((provider, model)) = reported {
            fields.reported_model = Some(format!("{provider}/{model}"));
        }
        if pi_record_string(message, "stopReason") == Some("error") && fields.failure.is_none() {
            fields.failure = Some(provider_error(
                pi_record_string(message, "errorMessage"),
                "Pi reported a model error.",
                None,
            ));
        }
    }

    fn compaction_started(&self, turn: &ActivePiTurn) {
        let previous = {
            let mut fields = turn.fields();
            fields.settle_probe_generation += 1;
            fields.active_compaction.take()
        };
        if let Some(previous) = previous {
            self.emit_compaction(turn, &previous, PiCompactionStatus::Cancelled, Map::new());
        }
        let compaction = PiCompactionState {
            native_item_id: turn.compaction_native_item_id(),
            started_at: now_iso(),
        };
        turn.fields().active_compaction = Some(compaction.clone());
        self.emit_compaction(turn, &compaction, PiCompactionStatus::Running, Map::new());
    }

    fn compaction_ended(self: &Arc<Self>, turn: &ActivePiTurn, event: &Value) {
        let aborted = event["aborted"] == true;
        let active = {
            let mut fields = turn.fields();
            fields.compaction_cancelled = aborted;
            fields.active_compaction.take()
        };
        let compaction = active.unwrap_or_else(|| PiCompactionState {
            native_item_id: turn.compaction_native_item_id(),
            started_at: now_iso(),
        });
        let mut details = Map::new();
        let result = &event["result"];
        let status = if result.is_null() && aborted {
            PiCompactionStatus::Cancelled
        } else if result.is_null() {
            let message =
                pi_record_string(event, "errorMessage").unwrap_or("Pi context compaction failed.");
            details.insert("summary".to_owned(), json!(js_string_slice(message, 1_000)));
            PiCompactionStatus::Failed
        } else {
            let after = non_negative_integer(result, "estimatedTokensAfter");
            {
                let mut fields = turn.fields();
                // Clear overflow failures only when compaction will retry; ordinary compaction must
                // retain exhausted retries.
                if event["willRetry"] == true {
                    fields.failure = None;
                }
                fields.latest_compaction_after_tokens = after;
            }
            if let Some(summary) = pi_record_string(result, "summary") {
                details.insert("summary".to_owned(), json!(summary));
            }
            if let Some(before) = non_negative_integer(result, "tokensBefore") {
                details.insert("beforeTokenCount".to_owned(), json!(before));
            }
            if let Some(after) = after {
                details.insert("afterTokenCount".to_owned(), json!(after));
            }
            PiCompactionStatus::Completed
        };
        self.emit_compaction(turn, &compaction, status, details);
        let (settle_when_idle, saw_agent_activity) = {
            let fields = turn.fields();
            (fields.settle_when_idle, fields.saw_agent_activity)
        };
        let was_released =
            self.state().released_prompt_turn_id.as_deref() == Some(turn.provider_turn_id());
        if (settle_when_idle || !saw_agent_activity) && !was_released {
            self.schedule_settle_probe(turn, settle_when_idle);
        }
    }

    fn terminal_failure_ordinal(turn: &ActivePiTurn) -> u64 {
        turn.item_ordinal(&format!("terminal-failure:{}", turn.provider_turn_id()))
    }

    fn auto_retry_started(&self, turn: &ActivePiTurn, event: &Value) {
        let emitted_at = now_iso();
        let attempt = positive(whole_number(event, "attempt").unwrap_or(1));
        let max_attempts =
            whole_number(event, "maxAttempts").map_or(attempt, |most| positive(most).max(attempt));
        let delay = u64::try_from(whole_number(event, "delayMs").unwrap_or(0)).unwrap_or(0);
        let current = turn.fields().active_provider_retry.clone();
        let (started_at, item_ordinal) = match current {
            Some(current) => (current.started_at, current.item_ordinal),
            None => (emitted_at.clone(), Self::terminal_failure_ordinal(turn)),
        };
        let retry = PiProviderRetryState {
            retry: OrchestrationV2ProviderRetry {
                attempt,
                max_attempts: Some(max_attempts),
                retry_delay_ms: Some(delay),
            },
            failure: provider_error(
                pi_record_string(event, "errorMessage"),
                "Pi provider request failed.",
                Some(true),
            ),
            started_at,
            item_ordinal,
        };
        turn.fields().active_provider_retry = Some(retry.clone());
        self.emit_provider_retry(turn, &retry, RetryTurnItemStatus::Running, &emitted_at);
    }

    fn auto_retry_ended(&self, turn: &ActivePiTurn, event: &Value) {
        let emitted_at = now_iso();
        let attempt = whole_number(event, "attempt").map(positive);
        if event["success"] == true {
            // Successful retries supersede the failure agent_settled would reuse.
            let recovered = {
                let mut fields = turn.fields();
                fields.failure = None;
                fields.active_provider_retry.take()
            };
            if let Some(mut recovered) = recovered {
                recovered.retry.attempt = attempt.unwrap_or(recovered.retry.attempt.max(1));
                let status = RetryTurnItemStatus::Completed;
                self.emit_provider_retry(turn, &recovered, status, &emitted_at);
            }
            return;
        }
        let failure = provider_error(
            pi_record_string(event, "finalError"),
            "Pi auto-retry failed.",
            Some(false),
        );
        let attempt = attempt.unwrap_or(1);
        let current = turn.fields().active_provider_retry.clone();
        let retry = match current {
            Some(current) => PiProviderRetryState {
                retry: OrchestrationV2ProviderRetry {
                    attempt,
                    max_attempts: current.retry.max_attempts.or(Some(attempt)),
                    retry_delay_ms: current.retry.retry_delay_ms,
                },
                failure: failure.clone(),
                ..current
            },
            None => PiProviderRetryState {
                retry: OrchestrationV2ProviderRetry {
                    attempt,
                    max_attempts: Some(attempt),
                    retry_delay_ms: None,
                },
                failure: failure.clone(),
                started_at: emitted_at.clone(),
                item_ordinal: Self::terminal_failure_ordinal(turn),
            },
        };
        {
            let mut fields = turn.fields();
            fields.active_provider_retry = Some(retry.clone());
            fields.failure = Some(failure);
        }
        self.emit_provider_retry(turn, &retry, RetryTurnItemStatus::Failed, &emitted_at);
    }

    async fn agent_settled(
        self: &Arc<Self>,
        state: Option<Arc<PiThreadState>>,
        turn: &Arc<ActivePiTurn>,
        event: &Value,
    ) {
        let interrupted = turn.fields().interrupted;
        if interrupted {
            let stop_requested = self.state().stop_requested;
            if stop_requested {
                return;
            }
            let Some(state) = state else {
                return;
            };
            let timeout = self.services.timeouts.short_request;
            let live_state = self
                .request_within(json!({ "type": "get_state" }), timeout)
                .await
                .unwrap_or_default();
            self.adopt_live_session_file(&state, &live_state);
            self.finalize_turn(&state, true).await;
            return;
        }
        let adopted_wake = {
            let mut fields = turn.fields();
            fields.native_aborted = event["aborted"] == true;
            fields.settle_when_idle = true;
            fields.settle_probe_generation += 1;
            fields.adopted_wake
        };
        let awaits_its_prompt = adopted_wake
            && self.state().pending_prompt_responses.iter().any(|pending| {
                pending.prompt.provider_turn_id == turn.provider_turn_id()
                    && pending.prompt.kind == PiPromptSendKind::TurnStart
            });
        if !awaits_its_prompt {
            self.schedule_settle_probe(turn, true);
        }
    }

    async fn response_received(
        self: &Arc<Self>,
        state: Option<Arc<PiThreadState>>,
        turn: Option<Arc<ActivePiTurn>>,
        event: &Value,
    ) {
        if pi_record_string(event, "command") == Some("compact") {
            self.compact_answered(state, turn, event).await;
        } else {
            self.prompt_answered(state, turn, event).await;
        }
    }

    /// `turn.settleWhenIdle || (turn.promptMayBeCommandOnly && !turn.sawAgentActivity)`.
    fn may_be_idle(turn: &ActivePiTurn) -> bool {
        let fields = turn.fields();
        fields.settle_when_idle || (fields.prompt_may_be_command_only && !fields.saw_agent_activity)
    }

    fn probe_as_idle(self: &Arc<Self>, turn: &ActivePiTurn) {
        let settle_when_idle = turn.fields().settle_when_idle;
        self.schedule_settle_probe(turn, settle_when_idle);
    }

    async fn compact_answered(
        self: &Arc<Self>,
        state: Option<Arc<PiThreadState>>,
        turn: Option<Arc<ActivePiTurn>>,
        event: &Value,
    ) {
        let pending = self.state().pending_compact_responses.pop_front();
        let Some((pending, turn)) = pending
            .zip(turn)
            .filter(|(pending, turn)| pending.provider_turn_id == turn.provider_turn_id())
        else {
            return;
        };
        turn.fields().manual_compact_in_flight = false;
        if event["success"] == true {
            if Self::may_be_idle(&turn) {
                self.probe_as_idle(&turn);
            }
            return;
        }
        let (is_compacting, compaction_cancelled, saw_agent_activity) = {
            let fields = turn.fields();
            (
                fields.active_compaction.is_some(),
                fields.compaction_cancelled,
                fields.saw_agent_activity,
            )
        };
        if event["success"] != false || is_compacting {
            return;
        }
        if pending.kind == PiPromptSendKind::Steer {
            self.log_warning("Pi rejected a compact steer.", error_length(event));
            if Self::may_be_idle(&turn) {
                self.probe_as_idle(&turn);
            }
            return;
        }
        if !compaction_cancelled {
            let error = pi_record_string(event, "error");
            turn.fields().failure = Some(provider_error(error, "Pi compact failed.", None));
            if let Some(state) = state {
                self.finalize_turn(&state, true).await;
            }
            return;
        }
        if !saw_agent_activity {
            self.schedule_settle_probe(&turn, false);
        }
    }

    /// Takes the prompt this response answers, and opens the gate after the last one.
    fn take_answered_prompt(&self, event: &Value) -> Option<PendingPromptResponse> {
        if pi_record_string(event, "command") != Some("prompt") {
            return None;
        }
        let (prompt, drained) = {
            let mut state = self.state();
            let index = match pi_record_string(event, "id") {
                None if state.pending_prompt_responses.is_empty() => return None,
                None => 0,
                Some(id) => state
                    .pending_prompt_responses
                    .iter()
                    .position(|pending| pending.id == id)?,
            };
            let prompt = state.pending_prompt_responses.remove(index);
            let drained = if state.pending_prompt_responses.is_empty() {
                state.pending_prompt_responses_drained.take()
            } else {
                None
            };
            (prompt, drained)
        };
        if let Some(drained) = drained {
            drained.succeed();
        }
        Some(prompt)
    }

    async fn prompt_answered(
        self: &Arc<Self>,
        state: Option<Arc<PiThreadState>>,
        turn: Option<Arc<ActivePiTurn>>,
        event: &Value,
    ) {
        let command = pi_record_string(event, "command");
        let error = pi_record_string(event, "error");
        let answered = self.take_answered_prompt(event);
        let prompt = answered.as_ref().map(|answered| &answered.prompt);
        let kind = prompt.map(|prompt| prompt.kind);
        let succeeded = event["success"] == true;
        let response_turn = turn.as_ref().filter(|turn| {
            prompt.is_some_and(|prompt| prompt.provider_turn_id == turn.provider_turn_id())
        });
        if event["success"] == false
            && error.is_some_and(|error| error.starts_with(PI_COMPACTING_PROMPT_REJECTION))
            && response_turn.is_some()
            && let Some(prompt) = prompt
        {
            let mut session = self.state();
            if session.native_compacting {
                let index = session.rejected_held_count.min(session.held_prompts.len());
                session.held_prompts.insert(index, prompt.clone());
                session.rejected_held_count += 1;
                return;
            }
        }
        let disposition =
            pi_record_field(event, "data").and_then(|data| pi_record_string(data, "disposition"));
        let is_turn_start = kind == Some(PiPromptSendKind::TurnStart);
        if succeeded
            && is_turn_start
            && disposition == Some("handled")
            && let Some(turn) = response_turn
        {
            turn.fields().prompt_may_be_command_only = true;
        }
        let is_idle_candidate = response_turn.is_some_and(|turn| {
            Self::may_be_idle(turn)
                && !self
                    .state()
                    .pending_prompt_responses
                    .iter()
                    .any(|pending| pending.prompt.provider_turn_id == turn.provider_turn_id())
        });
        if succeeded {
            let Some(turn) = response_turn else {
                return;
            };
            if disposition == Some("queued")
                && let Some(message_id) = prompt.and_then(|prompt| prompt.message_id.as_deref())
            {
                turn.fields().unread_steers.push_back(message_id.to_owned());
                self.emit_steer_status(turn, message_id, SteerStatus::Pending);
            }
            let (adopted_wake, settle_when_idle, command_only) = {
                let fields = turn.fields();
                (
                    fields.adopted_wake,
                    fields.settle_when_idle,
                    fields.prompt_may_be_command_only,
                )
            };
            // Consumed input may emit no agent_settled; probe idle behind preceding native events.
            if is_idle_candidate
                || (is_turn_start && adopted_wake && (settle_when_idle || command_only))
            {
                self.schedule_settle_probe(turn, adopted_wake || settle_when_idle);
            }
            return;
        }
        if event["success"] != false {
            return;
        }
        if command == Some("steer") || kind == Some(PiPromptSendKind::Steer) {
            // A rejected steer refuses only that message; its target turn keeps running.
            self.log_warning("Pi rejected a steer message.", error_length(event));
            if is_idle_candidate && let Some(turn) = response_turn {
                self.probe_as_idle(turn);
            }
            return;
        }
        let is_prompt = command == Some("prompt");
        let failed_turn = if is_prompt && is_turn_start {
            response_turn
        } else if command == Some("parse") {
            turn.as_ref()
        } else {
            None
        };
        let Some(failed_turn) = failed_turn else {
            return;
        };
        let failure = provider_error(error, "Pi rejected the prompt.", None);
        let adopted_wake = failed_turn.fields().adopted_wake;
        if adopted_wake && is_prompt {
            {
                let mut fields = failed_turn.fields();
                fields.rejected_prompt_failure = Some(failure);
                fields.settle_when_idle = true;
            }
            self.schedule_settle_probe(failed_turn, true);
        } else {
            failed_turn.fields().failure = Some(failure);
            if let Some(state) = state {
                self.finalize_turn(&state, true).await;
            }
        }
    }

    async fn settle_probe_answered(self: &Arc<Self>, probe: SettleProbe, data: Option<Value>) {
        let Some(state) = self.thread_state() else {
            return;
        };
        let Some(turn) = state.active_turn() else {
            return;
        };
        let turn_id = turn.provider_turn_id();
        let manual_compact_in_flight = {
            let fields = turn.fields();
            if turn_id != probe.provider_turn_id
                || fields.settle_probe_generation != probe.settle_probe_generation
                || (!probe.settle_after_agent_activity && fields.saw_agent_activity)
                || fields.active_compaction.is_some()
            {
                return;
            }
            fields.manual_compact_in_flight
        };
        let awaits_response = {
            let session = self.state();
            session
                .pending_compact_responses
                .iter()
                .any(|pending| pending.provider_turn_id == turn_id)
                || session
                    .pending_prompt_responses
                    .iter()
                    .any(|pending| pending.prompt.provider_turn_id == turn_id)
        };
        if manual_compact_in_flight || awaits_response {
            turn.fields().settle_when_idle = true;
            return;
        }
        let Some(data) = data else {
            if !probe.settle_after_agent_activity {
                self.finalize_turn(&state, true).await;
            } else if probe.attempt < SETTLE_PROBE_MAX_ATTEMPTS {
                let delay = self.services.timeouts.settle_probe_retry_delay;
                self.fork_settle_probe(&turn, true, probe.attempt + 1, delay);
            } else {
                self.state().stop_requested = true;
                self.connection().terminate().await;
            }
            return;
        };
        let is_busy = |key| pi_record_field(&data, key) == Some(&Value::Bool(true));
        if !is_busy("isStreaming")
            && !is_busy("isCompacting")
            && pi_record_number(&data, "pendingMessageCount").unwrap_or(0.0) == 0.0
        {
            turn.fields().settle_when_idle = false;
            self.adopt_live_session_file(&state, &data);
            self.finalize_turn(&state, true).await;
        }
    }

    /// Forks the event pump. It ends when Pi's transport does, and then retires the runtime.
    pub fn start_event_pump(self: &Arc<Self>) {
        let session = Arc::clone(self);
        self.spawn(async move {
            let error = session.pump_events().await;
            session.retire(error).await;
        });
    }

    async fn pump_events(self: &Arc<Self>) -> PiFailure {
        loop {
            let connection = self.connection();
            let record = match connection.next_event().await {
                Some(Ok(record)) => record,
                ended => {
                    // Let activation replace the failed startup before publishing its transport
                    // error.
                    let is_pending = self.state().initial_activation_pending;
                    if is_pending && let Err(error) = self.initial_activation_done.wait().await {
                        return PiFailure::Adapter(error);
                    }
                    if !self.is_connection(&connection) {
                        continue;
                    }
                    let error = ended.and_then(Result::err);
                    return PiFailure::Rpc(error.unwrap_or_else(|| PiRpcError::new("read")));
                }
            };
            let event = self.pump_event(record);
            if !self.is_connection(&connection) {
                continue;
            }
            if let Some(event) = event
                && let Err(error) = self.handle_pumped_event(event).await
            {
                return error;
            }
        }
    }

    fn handle_pumped_event<'a>(
        self: &'a Arc<Self>,
        event: PumpEvent,
    ) -> BoxFuture<'a, Result<(), PiFailure>> {
        Box::pin(async move {
            let _permit = self.session_event_permit.lock().await;
            let kind = match &event {
                PumpEvent::Native(event) => event["type"].as_str(),
                _ => None,
            };
            // Tracked here rather than in handle_session_event, which also replays buffered wake
            // events after they were observed.
            match kind {
                Some("compaction_start") => self.state().native_compacting = true,
                Some("compaction_end") => self.send_held_prompts().await?,
                _ => {}
            }
            let handled = self.handle_session_event(event).await;
            self.state().released_prompt_turn_id = None;
            handled
        })
    }

    /// Sends before the handler can probe settlement, so Pi sees the prompt first. Prompts whose
    /// turn ended or is stopping are dropped.
    async fn send_held_prompts(&self) -> Result<(), PiFailure> {
        let held_prompts = {
            let mut state = self.state();
            state.native_compacting = false;
            state.rejected_held_count = 0;
            std::mem::take(&mut state.held_prompts)
        };
        for held in held_prompts {
            let is_wanted = self.active_turn().is_some_and(|turn| {
                turn.provider_turn_id() == held.provider_turn_id && !turn.fields().interrupted
            });
            if !is_wanted || self.state().stop_requested {
                continue;
            }
            let provider_turn_id = held.provider_turn_id.clone();
            self.send_prompt(held).await?;
            self.state().released_prompt_turn_id = Some(provider_turn_id);
        }
        Ok(())
    }

    /// The pump's `catchCause`: Pi's transport ended, or an event could not be handled.
    fn retire<'a>(self: &'a Arc<Self>, error: PiFailure) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let _permit = self.session_event_permit.lock().await;
            let thread = self.thread_state();
            let turn = thread.as_ref().and_then(|thread| thread.active_turn());
            let (idle, waiting) = {
                let mut state = self.state();
                state.runtime_retired = true;
                // Pi ending while nothing is in flight is an idle exit, not a failure.
                let idle = thread.is_some()
                    && turn.is_none()
                    && state.pending_wake.is_none()
                    && state.pi_async_runs.is_empty()
                    && state.pending_prompts.is_empty()
                    && !state.native_compacting
                    && !state.registration_in_progress
                    && state.rollback_barrier.is_none()
                    && state.extension_status_reset.is_none()
                    && state.pending_prompt_responses_drained.is_none();
                state.closed = true;
                state.pending_wake = None;
                let reset = state.extension_status_reset.as_ref();
                let waiting = [
                    (
                        state.pending_prompt_responses_drained.clone(),
                        "Pi transport closed while awaiting prompt acknowledgment",
                    ),
                    (
                        reset.map(|reset| Arc::clone(&reset.ready)),
                        "Pi transport closed during status reset",
                    ),
                    (
                        state.rollback_barrier.clone(),
                        "Pi transport closed during rollback",
                    ),
                ];
                (idle, waiting)
            };
            for (gate, detail) in waiting {
                if let Some(gate) = gate {
                    gate.fail(self.protocol_error(detail));
                }
            }
            let interrupted = turn.as_ref().is_some_and(|turn| turn.fields().interrupted);
            if let (Some(thread), Some(turn)) = (&thread, &turn) {
                let failure = (!interrupted).then(|| {
                    make_provider_failure(&ProviderFailureInput {
                        cause: Some(&error.to_cause()),
                        message: Some("Pi process exited unexpectedly."),
                        code: None,
                        class: Some(OrchestrationV2ProviderFailureClass::TransportError),
                        retryable: None,
                        reset_at: None,
                    })
                });
                turn.fields().failure = failure;
                self.finalize_turn(thread, false).await;
            } else {
                self.cancel_pending_prompts(&now_iso()).await;
            }
            let (unsolicited, stop_requested) = {
                let state = self.state();
                (state.unsolicited_activity_detected, state.stop_requested)
            };
            if unsolicited {
                self.update_provider_session("error", Some(PI_UNSOLICITED_ACTIVITY_ERROR));
                self.events.end();
            } else if stop_requested || idle {
                self.update_provider_session("stopped", None);
                self.events.end();
            } else {
                let last_error = if interrupted {
                    "Pi process was stopped."
                } else {
                    "Pi process exited unexpectedly."
                };
                self.update_provider_session("error", Some(last_error));
                self.events.fail(ProviderAdapterV2Error::EventStream {
                    driver: self.driver.clone(),
                    provider_session_id: self.input.provider_session_id.clone(),
                    detached_thread_id: None,
                    raised_by_t3: None,
                    cause: None,
                });
            }
        })
    }
}
