#![allow(dead_code)]

//! Port of the `packages/provider-pi/src/server/adapter.ts` session-event
//! routing group (`handleSessionEvent`, lines 2288–~2870, plus the wake
//! buffer and `nonNegativeInteger`/`piMessageTokenUsage` helpers at lines
//! 951–973). Slice 9 of #1432 (C8). The pure classification/decision logic
//! is ported as data (`SessionRoute`); emission happens over injected
//! slices reusing slices 6–8. Finalization, settle probing, and the
//! `makePiAdapterV2` driver are later slices and stay injected.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::{Value, json};

use crate::server_adapter_stream::{
    ActivePiTurn, PiCompactionState, PiCompactionStatus, PiProviderRetryState,
    PiProviderRetryStatus, compaction_native_item_id, emit_compaction, emit_provider_retry,
    item_ordinal,
};
use crate::server_rpc::{pi_record_field, pi_record_number, pi_record_string};

/// `PI_UNSOLICITED_ACTIVITY_ERROR` (line 108–109).
pub const PI_UNSOLICITED_ACTIVITY_ERROR: &str = "Pi started agent work outside an active T3 turn. The session was stopped to prevent invisible tool execution.";
/// `PI_COMPACTING_PROMPT_REJECTION` (line 448).
pub const PI_COMPACTING_PROMPT_REJECTION: &str =
    "Cannot submit a prompt while compaction is in progress";

/// `nonNegativeInteger` (lines 951–954).
pub fn non_negative_integer(input: &Value, key: &str) -> Option<i64> {
    pi_record_number(input, key).map(|value| value.max(0.0) as i64)
}

/// `PiMessageTokenUsage` (lines 368–371, 957–973): Pi counts uncached input,
/// cache reads and cache writes separately; input includes all three.
pub fn pi_message_token_usage(usage: &Value) -> Value {
    let uncached = non_negative_integer(usage, "input");
    let cached = non_negative_integer(usage, "cacheRead");
    let output = non_negative_integer(usage, "output");
    let mut result = serde_json::Map::new();
    if let Some(uncached) = uncached {
        result.insert(
            "inputTokens".to_string(),
            json!(
                uncached
                    + cached.unwrap_or(0)
                    + non_negative_integer(usage, "cacheWrite").unwrap_or(0)
            ),
        );
    }
    if let Some(cached) = cached {
        result.insert("cachedInputTokens".to_string(), json!(cached));
    }
    if let Some(output) = output {
        result.insert("outputTokens".to_string(), json!(output));
    }
    Value::Object(result)
}

/// Wake buffer (`PiWake`, event pre-routing while no turn owns the session).
#[derive(Debug, Clone)]
pub struct PiWake {
    pub events: Vec<Value>,
    pub buffered: Vec<Value>,
}

/// Session-routing decision for one native event (pure part of
/// `handleSessionEvent`, lines 2288–2322).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionRoute {
    /// `t3.extension_status_reset` with the live reset token.
    ExtensionStatusReset,
    /// Extension `setStatus` UI request (session-scoped, never buffered).
    ExtensionStatus,
    /// Buffered into the pending wake (no active turn).
    BufferWake,
    /// Wake continuation offer on `agent_start` without a turn.
    OfferWake,
    /// Unsolicited activity without a turn: session error + terminate.
    UnsolicitedActivity,
    /// Dispatch to the active turn's switch.
    Dispatch,
    /// Wake events pass through untouched (`t3.*` / `response` when idle).
    PassThrough,
}

/// Classify one event before the turn switch (lines 2289–2322).
pub fn classify_session_event(
    event: &Value,
    has_active_turn: bool,
    has_pending_wake: bool,
    has_app_thread: bool,
    continuation_available: bool,
    closed_or_stopped: bool,
) -> SessionRoute {
    let event_type = pi_record_string(event, "type").unwrap_or("");
    if event_type == "t3.extension_status_reset" {
        return SessionRoute::ExtensionStatusReset;
    }
    if event_type == "extension_ui_request"
        && pi_record_string(event, "method") == Some("setStatus")
    {
        return SessionRoute::ExtensionStatus;
    }
    let interactive_ui_request = event_type == "extension_ui_request"
        && matches!(
            pi_record_string(event, "method"),
            Some("select" | "confirm" | "input" | "editor")
        );
    if !has_active_turn
        && has_pending_wake
        && !interactive_ui_request
        && !event_type.starts_with("t3.")
        && event_type != "response"
    {
        return SessionRoute::BufferWake;
    }
    if event_type == "agent_start" && !has_active_turn {
        if has_app_thread && continuation_available && !closed_or_stopped {
            return SessionRoute::OfferWake;
        }
        return SessionRoute::UnsolicitedActivity;
    }
    if event_type.starts_with("t3.")
        || event_type == "response"
        || has_active_turn
        || interactive_ui_request
    {
        return SessionRoute::Dispatch;
    }
    SessionRoute::PassThrough
}

/// Turn-switch decision for `message_update` deltas (lines 2394–2426).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MessageUpdateAction {
    /// `text_start`/`thinking_start`: clear an unfinished restarted block.
    RestartBlock { content_index: i64 },
    /// `text_delta`/`thinking_delta`: append + schedule flush.
    AppendDelta {
        content_index: i64,
        reasoning: bool,
        delta: String,
    },
    /// `text_end`/`thinking_end`: complete with replacement text.
    CompleteBlock {
        content_index: i64,
        reasoning: bool,
        replacement: Option<String>,
    },
    /// Unknown delta type: usage reporting only.
    Ignore,
}

/// Classify a `message_update` event (lines 2394–2426).
pub fn classify_message_update(event: &Value) -> MessageUpdateAction {
    let delta = pi_record_field(event, "assistantMessageEvent")
        .cloned()
        .unwrap_or(Value::Null);
    let delta_type = pi_record_string(&delta, "type").unwrap_or("");
    let content_index = pi_record_number(&delta, "contentIndex").unwrap_or(0.0) as i64;
    match delta_type {
        "text_start" | "thinking_start" => MessageUpdateAction::RestartBlock { content_index },
        "text_delta" | "thinking_delta" => MessageUpdateAction::AppendDelta {
            content_index,
            reasoning: delta_type == "thinking_delta",
            delta: pi_record_string(&delta, "delta").unwrap_or("").to_string(),
        },
        "text_end" | "thinking_end" => MessageUpdateAction::CompleteBlock {
            content_index,
            reasoning: delta_type == "thinking_end",
            replacement: pi_record_string(&delta, "content")
                .or_else(|| pi_record_string(&delta, "thinking"))
                .map(str::to_string),
        },
        _ => MessageUpdateAction::Ignore,
    }
}

/// `message_start` effect decision (lines 2372–2383).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageStartEffect {
    pub bump_message_ordinal: bool,
    pub completed_steer: Option<String>,
}

/// Classify `message_start`: assistant bumps the ordinal; a user message
/// consumes the oldest unread steer (completed when a turn is active).
pub fn classify_message_start(
    event: &Value,
    has_turn: bool,
    unread_steers: &[String],
) -> MessageStartEffect {
    let role =
        pi_record_field(event, "message").and_then(|message| pi_record_string(message, "role"));
    MessageStartEffect {
        bump_message_ordinal: has_turn && role == Some("assistant"),
        completed_steer: if has_turn && role == Some("user") {
            unread_steers.first().cloned()
        } else {
            None
        },
    }
}

/// `auto_retry_start` construction (lines 2527–2552).
pub fn retry_start_state(
    event: &Value,
    current: Option<&PiProviderRetryState>,
    emitted_at: &str,
    fallback_ordinal: i64,
) -> PiProviderRetryState {
    let attempt = pi_record_number(event, "attempt")
        .map(|value| value as i64)
        .unwrap_or(1)
        .max(1);
    let max_attempts = pi_record_number(event, "maxAttempts")
        .map(|value| value as i64)
        .unwrap_or(attempt)
        .max(attempt);
    let retry_delay_ms = pi_record_number(event, "delayMs")
        .map(|value| value.max(0.0) as i64)
        .unwrap_or(0);
    PiProviderRetryState {
        retry: json!({"attempt": attempt, "maxAttempts": max_attempts, "retryDelayMs": retry_delay_ms}),
        failure: json!({
            "message": pi_record_string(event, "errorMessage").unwrap_or("Pi provider request failed."),
            "class": "provider_error",
            "retryable": true,
        }),
        started_at: current
            .map(|found| found.started_at.clone())
            .unwrap_or_else(|| emitted_at.to_string()),
        item_ordinal: current
            .map(|found| found.item_ordinal)
            .unwrap_or(fallback_ordinal),
    }
}

/// `auto_retry_end` success construction (lines 2557–2575).
pub fn retry_recovered_state(
    event: &Value,
    current: &PiProviderRetryState,
) -> PiProviderRetryState {
    let attempt = pi_record_number(event, "attempt")
        .map(|value| value as i64)
        .unwrap_or_else(|| {
            current
                .retry
                .get("attempt")
                .and_then(Value::as_i64)
                .unwrap_or(1)
        })
        .max(1);
    let mut recovered = current.clone();
    if let Value::Object(map) = &mut recovered.retry {
        map.insert("attempt".to_string(), json!(attempt));
    }
    recovered
}

/// `auto_retry_end` failure construction (lines 2576–2598).
pub fn retry_failure_state(
    event: &Value,
    current: Option<&PiProviderRetryState>,
    emitted_at: &str,
    fallback_ordinal: i64,
) -> (PiProviderRetryState, Value) {
    let attempt = pi_record_number(event, "attempt")
        .map(|value| value as i64)
        .unwrap_or(1)
        .max(1);
    let failure = json!({
        "message": pi_record_string(event, "finalError").unwrap_or("Pi auto-retry failed."),
        "class": "provider_error",
        "retryable": false,
    });
    let state = PiProviderRetryState {
        retry: json!({
            "attempt": attempt,
            "maxAttempts": current.and_then(|found| found.retry.get("maxAttempts")).cloned().unwrap_or(json!(attempt)),
            "retryDelayMs": current.and_then(|found| found.retry.get("retryDelayMs")).cloned().unwrap_or(Value::Null),
        }),
        failure: failure.clone(),
        started_at: current
            .map(|found| found.started_at.clone())
            .unwrap_or_else(|| emitted_at.to_string()),
        item_ordinal: current
            .map(|found| found.item_ordinal)
            .unwrap_or(fallback_ordinal),
    };
    (state, failure)
}

/// `compaction_end` decision (lines 2473–2526), pure part.
#[derive(Debug, Clone, PartialEq)]
pub enum CompactionEndAction {
    /// Null result + aborted: cancelled (settle probe may follow).
    Cancelled,
    /// Null result + error message (truncated to 1000 chars).
    Failed { summary: String },
    /// Completed with optional summary/token counts.
    Completed {
        summary: Option<String>,
        before_token_count: Option<i64>,
        after_token_count: Option<i64>,
        will_retry: bool,
    },
}

/// Classify `compaction_end` (lines 2482–2525).
pub fn classify_compaction_end(event: &Value) -> CompactionEndAction {
    let result = pi_record_field(event, "result");
    match result {
        None | Some(Value::Null) => {
            if pi_record_field(event, "aborted") == Some(&Value::Bool(true)) {
                CompactionEndAction::Cancelled
            } else {
                let error_message = pi_record_string(event, "errorMessage")
                    .unwrap_or("Pi context compaction failed.");
                CompactionEndAction::Failed {
                    summary: truncate_js(error_message, 1_000),
                }
            }
        }
        Some(result) => CompactionEndAction::Completed {
            summary: pi_record_string(result, "summary").map(str::to_string),
            before_token_count: non_negative_integer(result, "tokensBefore"),
            after_token_count: non_negative_integer(result, "estimatedTokensAfter"),
            will_retry: pi_record_field(event, "willRetry") == Some(&Value::Bool(true)),
        },
    }
}

fn truncate_js(value: &str, max_units: usize) -> String {
    // String.prototype.slice counts UTF-16 code units.
    let mut units = 0usize;
    let mut out = String::new();
    for character in value.chars() {
        let width = character.len_utf16();
        if units + width > max_units {
            break;
        }
        units += width;
        out.push(character);
    }
    out
}

/// Turn fields the routing switch mutates (subset of `ActivePiTurn`, lines
/// 373–407); carried alongside slice 7's `ActivePiTurn`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TurnRoutingState {
    pub saw_agent_activity: bool,
    pub native_aborted: bool,
    pub settle_probe_generation: i64,
    pub settle_when_idle: bool,
    pub compaction_cancelled: bool,
    pub manual_compact_in_flight: bool,
    pub unread_steers: Vec<String>,
    pub failure: Option<Value>,
    pub rejected_prompt_failure: Option<Value>,
    pub prompt_may_be_command_only: bool,
    pub adopted_wake: bool,
    pub latest_compaction_after_tokens: Option<i64>,
    pub interrupted: bool,
    pub reported_model: Option<String>,
}

/// Emit slice (`emit`).
pub type EmitFn = Arc<dyn Fn(Value) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// Clock slice.
pub type NowIsoFn = Arc<dyn Fn() -> String + Send + Sync>;

/// Unit-returning async fn slice.
pub type UnitFutureFn<A> = Arc<dyn Fn(A) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;
/// No-argument async fn slice.
pub type UnitNoArgsFn = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// Live-usage reporting slice (`reportLiveUsage`).
pub type ReportLiveUsageFn = Arc<
    dyn Fn(
            &mut ActivePiTurn,
            &mut TurnRoutingState,
            &Value,
        ) -> Pin<Box<dyn Future<Output = ()> + Send>>
        + Send
        + Sync,
>;

/// Tool-item emission slice (`emitToolItem`).
pub type EmitToolItemFn = Arc<
    dyn Fn(
            &mut ActivePiTurn,
            &mut TurnRoutingState,
            &Value,
            &str,
        ) -> Pin<Box<dyn Future<Output = ()> + Send>>
        + Send
        + Sync,
>;

/// Dependencies the routing switch needs from the (later) driver slice.
/// Reference arguments are owned (`String`/`Value`) because tuple type
/// aliases cannot elide lifetimes.
pub struct SessionRoutingDeps {
    pub settle_probe: UnitFutureFn<(String, bool)>,
    pub finalize_turn: UnitNoArgsFn,
    pub report_live_usage: ReportLiveUsageFn,
    pub emit_tool_item: EmitToolItemFn,
    pub handle_extension_ui: UnitFutureFn<Value>,
    pub cancel_prompt: UnitFutureFn<(Value, String)>,
    pub update_provider_session: UnitFutureFn<(String, Option<String>)>,
    pub terminate: UnitNoArgsFn,
    pub emit_steer_status: UnitFutureFn<(String, String, String)>,
}

/// Apply `message_start` (lines 2372–2383).
pub async fn apply_message_start(
    deps: &SessionRoutingDeps,
    turn: &mut ActivePiTurn,
    routing: &mut TurnRoutingState,
    event: &Value,
) {
    let effect = classify_message_start(event, true, &routing.unread_steers);
    if effect.bump_message_ordinal {
        routing.saw_agent_activity = true;
        turn.message_ordinal += 1;
    }
    if let Some(steer) = effect.completed_steer {
        routing.unread_steers.retain(|queued| queued != &steer);
        (deps.emit_steer_status)((
            turn.provider_turn_id.clone(),
            steer.clone(),
            "completed".to_string(),
        ))
        .await;
    }
}

/// Apply `auto_retry_start` (lines 2527–2552).
pub async fn apply_auto_retry_start(
    deps_emit: &EmitFn,
    turn: &mut ActivePiTurn,
    routing: &mut TurnRoutingState,
    event: &Value,
    now_iso: &NowIsoFn,
) {
    let emitted_at = now_iso();
    let fallback = item_ordinal(turn, &format!("terminal-failure:{}", turn.provider_turn_id));
    let current = turn.active_provider_retry.clone();
    let state = retry_start_state(event, current.as_ref(), &emitted_at, fallback);
    turn.active_provider_retry = Some(state.clone());
    emit_provider_retry(
        deps_emit,
        turn,
        &state,
        PiProviderRetryStatus::Running,
        &emitted_at,
    )
    .await;
    let _ = routing;
}

/// Apply `auto_retry_end` (lines 2554–2599).
pub async fn apply_auto_retry_end(
    deps_emit: &EmitFn,
    turn: &mut ActivePiTurn,
    routing: &mut TurnRoutingState,
    event: &Value,
    now_iso: &NowIsoFn,
) {
    let emitted_at = now_iso();
    if pi_record_field(event, "success") == Some(&Value::Bool(true)) {
        if let Some(current) = turn.active_provider_retry.clone() {
            let recovered = retry_recovered_state(event, &current);
            emit_provider_retry(
                deps_emit,
                turn,
                &recovered,
                PiProviderRetryStatus::Completed,
                &emitted_at,
            )
            .await;
            turn.active_provider_retry = None;
        }
        routing.failure = None;
        return;
    }
    let fallback = item_ordinal(turn, &format!("terminal-failure:{}", turn.provider_turn_id));
    let current = turn.active_provider_retry.clone();
    let (state, failure) = retry_failure_state(event, current.as_ref(), &emitted_at, fallback);
    turn.active_provider_retry = Some(state.clone());
    routing.failure = Some(failure);
    emit_provider_retry(
        deps_emit,
        turn,
        &state,
        PiProviderRetryStatus::Failed,
        &emitted_at,
    )
    .await;
}

/// Apply `compaction_start` (lines 2458–2472); returns the new state.
pub async fn apply_compaction_start(
    emit: &EmitFn,
    ids: &crate::server_adapter_stream::PiIdDeriver,
    turn: &mut ActivePiTurn,
    routing: &mut TurnRoutingState,
    now_iso: &NowIsoFn,
) {
    routing.settle_probe_generation += 1;
    if let Some(active) = turn.active_compaction.clone() {
        emit_compaction(
            emit,
            ids,
            turn,
            &active,
            PiCompactionStatus::Cancelled,
            None,
            None,
            None,
            now_iso,
        )
        .await;
    }
    let compaction = PiCompactionState {
        native_item_id: compaction_native_item_id(turn),
        started_at: now_iso(),
    };
    turn.active_compaction = Some(compaction.clone());
    emit_compaction(
        emit,
        ids,
        turn,
        &compaction,
        PiCompactionStatus::Running,
        None,
        None,
        None,
        now_iso,
    )
    .await;
}

/// Apply `compaction_end` (lines 2473–2526) minus the settle-probe scheduling
/// (returned as `schedule_settle` for the driver slice to act on).
pub async fn apply_compaction_end(
    emit: &EmitFn,
    ids: &crate::server_adapter_stream::PiIdDeriver,
    turn: &mut ActivePiTurn,
    routing: &mut TurnRoutingState,
    event: &Value,
    now_iso: &NowIsoFn,
) -> bool {
    let compaction = turn
        .active_compaction
        .take()
        .unwrap_or_else(|| PiCompactionState {
            native_item_id: compaction_native_item_id(turn),
            started_at: now_iso(),
        });
    routing.compaction_cancelled = pi_record_field(event, "aborted") == Some(&Value::Bool(true));
    match classify_compaction_end(event) {
        CompactionEndAction::Cancelled => {
            emit_compaction(
                emit,
                ids,
                turn,
                &compaction,
                PiCompactionStatus::Cancelled,
                None,
                None,
                None,
                now_iso,
            )
            .await;
        }
        CompactionEndAction::Failed { summary } => {
            emit_compaction(
                emit,
                ids,
                turn,
                &compaction,
                PiCompactionStatus::Failed,
                Some(&summary),
                None,
                None,
                now_iso,
            )
            .await;
        }
        CompactionEndAction::Completed {
            summary,
            before_token_count,
            after_token_count,
            will_retry,
        } => {
            // Clear overflow failures only when compaction will retry; ordinary compaction must retain exhausted retries.
            if will_retry {
                routing.failure = None;
            }
            routing.latest_compaction_after_tokens = after_token_count;
            emit_compaction(
                emit,
                ids,
                turn,
                &compaction,
                PiCompactionStatus::Completed,
                summary.as_deref(),
                before_token_count,
                after_token_count,
                now_iso,
            )
            .await;
        }
    }
    // Settle probe follows when idle-settling or no agent activity was seen.
    routing.settle_when_idle || !routing.saw_agent_activity
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::server_adapter_stream::{PiIdDeriver, provider_ref};
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    // TS: classify pre-switch routing (lines 2289-2322).
    #[test]
    fn session_route_classification() {
        let reset = json!({"type": "t3.extension_status_reset"});
        assert_eq!(
            classify_session_event(&reset, false, false, false, false, false),
            SessionRoute::ExtensionStatusReset
        );
        let status = json!({"type": "extension_ui_request", "method": "setStatus"});
        assert_eq!(
            classify_session_event(&status, false, true, false, false, false),
            SessionRoute::ExtensionStatus
        );
        // Interactive UI requests are session-scoped even while a wake buffers.
        let select = json!({"type": "extension_ui_request", "method": "select"});
        assert_eq!(
            classify_session_event(&select, false, true, false, false, false),
            SessionRoute::Dispatch
        );
        // Ordinary events buffer while a wake waits for a turn owner.
        let message = json!({"type": "message_update"});
        assert_eq!(
            classify_session_event(&message, false, true, false, false, false),
            SessionRoute::BufferWake
        );
        assert_eq!(
            classify_session_event(&message, true, true, false, false, false),
            SessionRoute::Dispatch
        );
        // agent_start without a turn: wake offer vs unsolicited activity.
        let start = json!({"type": "agent_start"});
        assert_eq!(
            classify_session_event(&start, false, false, true, true, false),
            SessionRoute::OfferWake
        );
        assert_eq!(
            classify_session_event(&start, false, false, false, true, false),
            SessionRoute::UnsolicitedActivity
        );
        assert_eq!(
            classify_session_event(&start, true, false, false, false, false),
            SessionRoute::Dispatch
        );
        // t3.* and responses always dispatch.
        let response = json!({"type": "response", "command": "prompt"});
        assert_eq!(
            classify_session_event(&response, false, true, false, false, false),
            SessionRoute::Dispatch
        );
    }

    // TS: message_update delta classification (lines 2394-2426).
    #[test]
    fn message_update_classification() {
        let delta = |event: Value| classify_message_update(&event);
        assert_eq!(
            delta(json!({"assistantMessageEvent": {"type": "text_start", "contentIndex": 2}})),
            MessageUpdateAction::RestartBlock { content_index: 2 }
        );
        assert_eq!(
            delta(
                json!({"assistantMessageEvent": {"type": "thinking_delta", "contentIndex": 1, "delta": "hm"}})
            ),
            MessageUpdateAction::AppendDelta {
                content_index: 1,
                reasoning: true,
                delta: "hm".to_string(),
            }
        );
        assert_eq!(
            delta(json!({"assistantMessageEvent": {"type": "text_end", "content": "final"}})),
            MessageUpdateAction::CompleteBlock {
                content_index: 0,
                reasoning: false,
                replacement: Some("final".to_string()),
            }
        );
        assert_eq!(
            delta(
                json!({"assistantMessageEvent": {"type": "thinking_end", "thinking": "thought"}})
            ),
            MessageUpdateAction::CompleteBlock {
                content_index: 0,
                reasoning: true,
                replacement: Some("thought".to_string()),
            }
        );
        assert_eq!(
            delta(json!({"assistantMessageEvent": {"type": "other"}})),
            MessageUpdateAction::Ignore
        );
    }

    // TS: message_start ordinal + steer completion (lines 2372-2383).
    #[test]
    fn message_start_effects() {
        let steers = vec!["steer-1".to_string(), "steer-2".to_string()];
        let assistant = json!({"message": {"role": "assistant"}});
        let effect = classify_message_start(&assistant, true, &steers);
        assert!(effect.bump_message_ordinal);
        assert_eq!(effect.completed_steer, None);
        let user = json!({"message": {"role": "user"}});
        let effect = classify_message_start(&user, true, &steers);
        assert!(!effect.bump_message_ordinal);
        assert_eq!(effect.completed_steer.as_deref(), Some("steer-1"));
        // Without a turn nothing completes.
        let effect = classify_message_start(&user, false, &steers);
        assert_eq!(effect.completed_steer, None);
    }

    // TS: piMessageTokenUsage combines cached tokens into input (lines 957-973).
    #[test]
    fn token_usage_combines_cached_input() {
        let usage = json!({"input": 100, "cacheRead": 40, "cacheWrite": 10, "output": 25});
        assert_eq!(
            pi_message_token_usage(&usage),
            json!({"inputTokens": 150, "cachedInputTokens": 40, "outputTokens": 25})
        );
        assert_eq!(pi_message_token_usage(&json!({})), json!({}));
        assert_eq!(non_negative_integer(&json!({"n": -3.7}), "n"), Some(0));
        assert_eq!(non_negative_integer(&json!({"n": "x"}), "n"), None);
    }

    // TS: auto_retry_start/end state construction (lines 2527-2598).
    #[test]
    fn retry_state_construction() {
        let start = json!({"attempt": 0, "maxAttempts": 3, "delayMs": -5, "errorMessage": "down"});
        let state = retry_start_state(&start, None, "2026-01-01T00:00:00Z", 7);
        assert_eq!(state.retry["attempt"], json!(1));
        assert_eq!(state.retry["maxAttempts"], json!(3));
        assert_eq!(state.retry["retryDelayMs"], json!(0));
        assert_eq!(state.failure["retryable"], json!(true));
        assert_eq!(state.item_ordinal, 7);

        let recovered = retry_recovered_state(&json!({"attempt": 2}), &state);
        assert_eq!(recovered.retry["attempt"], json!(2));
        assert_eq!(recovered.item_ordinal, 7);

        let (failed, failure) = retry_failure_state(
            &json!({"finalError": "dead"}),
            Some(&state),
            "2026-01-01T00:00:01Z",
            9,
        );
        assert_eq!(failed.retry["maxAttempts"], json!(3));
        assert_eq!(failed.retry["attempt"], json!(1));
        assert_eq!(failure["message"], json!("dead"));
        assert_eq!(failure["retryable"], json!(false));
    }

    // TS: compaction_end classification (lines 2482-2525).
    #[test]
    fn compaction_end_classification() {
        assert_eq!(
            classify_compaction_end(&json!({"aborted": true, "result": null})),
            CompactionEndAction::Cancelled
        );
        assert_eq!(
            classify_compaction_end(&json!({"errorMessage": "nope"})),
            CompactionEndAction::Failed {
                summary: "nope".to_string()
            }
        );
        assert_eq!(
            classify_compaction_end(&json!({})),
            CompactionEndAction::Failed {
                summary: "Pi context compaction failed.".to_string()
            }
        );
        let completed = classify_compaction_end(&json!({
            "result": {"summary": "s", "tokensBefore": 100, "estimatedTokensAfter": 20},
            "willRetry": true,
        }));
        assert_eq!(
            completed,
            CompactionEndAction::Completed {
                summary: Some("s".to_string()),
                before_token_count: Some(100),
                after_token_count: Some(20),
                will_retry: true,
            }
        );
        // Long error summaries truncate to 1000 chars.
        let long = "x".repeat(2_000);
        let failed = classify_compaction_end(&json!({"errorMessage": long}));
        let CompactionEndAction::Failed { summary } = failed else {
            assert!(matches!(failed, CompactionEndAction::Failed { .. }));
            return;
        };
        assert_eq!(summary.chars().count(), 1_000);
    }

    fn recorder() -> (EmitFn, Arc<Mutex<Vec<Value>>>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&events);
        let emit: EmitFn = Arc::new(move |event| {
            let captured = Arc::clone(&captured);
            Box::pin(async move {
                captured.lock().expect("lock").push(event);
            })
        });
        (emit, events)
    }

    fn ids() -> PiIdDeriver {
        PiIdDeriver {
            turn_item_from_provider_item: Arc::new(|d, n| format!("turn-item:{d}:{n}")),
            node_from_provider_item: Arc::new(|d, n| format!("node:{d}:{n}")),
            message_from_provider_item: Arc::new(|d, n| format!("message:{d}:{n}")),
        }
    }

    fn clock() -> NowIsoFn {
        Arc::new(|| "2026-01-01T00:00:00Z".to_string())
    }

    fn deps() -> SessionRoutingDeps {
        SessionRoutingDeps {
            settle_probe: Arc::new(|(_turn_id, _when_idle)| Box::pin(async {})),
            finalize_turn: Arc::new(|| Box::pin(async {})),
            report_live_usage: Arc::new(|_turn, _routing, _usage| Box::pin(async {})),
            emit_tool_item: Arc::new(|_turn, _routing, _event, _phase| Box::pin(async {})),
            handle_extension_ui: Arc::new(|_event| Box::pin(async {})),
            cancel_prompt: Arc::new(|(_pending, _now)| Box::pin(async {})),
            update_provider_session: Arc::new(|(_status, _error)| Box::pin(async {})),
            terminate: Arc::new(|| Box::pin(async {})),
            emit_steer_status: Arc::new(|(_turn, _id, _status)| Box::pin(async {})),
        }
    }

    // TS: apply_message_start bumps ordinal and completes the oldest steer.
    #[tokio::test]
    async fn apply_message_start_consumes_steer() {
        let deps = deps();
        let mut turn = ActivePiTurn::new("th", "run", "root", "pth", "turn-1");
        let mut routing = TurnRoutingState {
            unread_steers: vec!["steer-1".to_string()],
            ..TurnRoutingState::default()
        };
        let assistant = json!({"message": {"role": "assistant"}});
        apply_message_start(&deps, &mut turn, &mut routing, &assistant).await;
        assert_eq!(turn.message_ordinal, 1);
        assert!(routing.saw_agent_activity);
        let user = json!({"message": {"role": "user"}});
        apply_message_start(&deps, &mut turn, &mut routing, &user).await;
        assert!(routing.unread_steers.is_empty());
    }

    // TS: auto_retry_start/end emission + failure clearing (lines 2527-2599).
    #[tokio::test]
    async fn retry_apply_emits_and_clears() {
        let (emit, events) = recorder();
        let mut turn = ActivePiTurn::new("th", "run", "root", "pth", "turn-1");
        let mut routing = TurnRoutingState {
            failure: Some(json!({"message": "old"})),
            ..TurnRoutingState::default()
        };
        let start = json!({"attempt": 1, "maxAttempts": 3, "delayMs": 250, "errorMessage": "down"});
        apply_auto_retry_start(&emit, &mut turn, &mut routing, &start, &clock()).await;
        assert!(turn.active_provider_retry.is_some());
        apply_auto_retry_end(
            &emit,
            &mut turn,
            &mut routing,
            &json!({"success": true, "attempt": 2}),
            &clock(),
        )
        .await;
        assert!(turn.active_provider_retry.is_none());
        assert_eq!(routing.failure, None);
        let captured = events.lock().expect("lock").clone();
        assert_eq!(captured.len(), 2, "{captured:?}");
        assert_eq!(captured[0]["turnItem"]["status"], json!("running"));
        assert_eq!(captured[1]["turnItem"]["status"], json!("completed"));
        assert_eq!(captured[1]["turnItem"]["retry"]["attempt"], json!(2));
    }

    // TS: compaction_start cancels a previous compaction first (lines 2458-2472).
    #[tokio::test]
    async fn compaction_start_cancels_previous() {
        let (emit, events) = recorder();
        let ids = ids();
        let mut turn = ActivePiTurn::new("th", "run", "root", "pth", "turn-1");
        let mut routing = TurnRoutingState::default();
        apply_compaction_start(&emit, &ids, &mut turn, &mut routing, &clock()).await;
        apply_compaction_start(&emit, &ids, &mut turn, &mut routing, &clock()).await;
        let captured = events.lock().expect("lock").clone();
        // node+item for running, node+item for cancelled, node+item for running.
        assert_eq!(captured.len(), 6, "{captured:?}");
        assert_eq!(
            captured[3]["turnItem"]["title"],
            json!("Context compaction stopped")
        );
        assert_eq!(
            captured[5]["turnItem"]["title"],
            json!("Compacting context...")
        );
        assert_eq!(routing.settle_probe_generation, 2);
    }

    // TS: compaction_end willRetry clears overflow failure (lines 2507-2525).
    #[tokio::test]
    async fn compaction_end_will_retry_clears_failure() {
        let (emit, events) = recorder();
        let ids = ids();
        let mut turn = ActivePiTurn::new("th", "run", "root", "pth", "turn-1");
        let mut routing = TurnRoutingState {
            failure: Some(json!({"message": "overflow"})),
            ..TurnRoutingState::default()
        };
        turn.active_compaction = Some(PiCompactionState {
            native_item_id: "compaction:turn-1:0".to_string(),
            started_at: "2026-01-01T00:00:00Z".to_string(),
        });
        let event = json!({
            "result": {"summary": "s", "tokensBefore": 100, "estimatedTokensAfter": 20},
            "willRetry": true,
        });
        let schedule_settle =
            apply_compaction_end(&emit, &ids, &mut turn, &mut routing, &event, &clock()).await;
        assert!(schedule_settle, "no agent activity yet");
        assert_eq!(routing.failure, None);
        assert_eq!(routing.latest_compaction_after_tokens, Some(20));
        assert!(turn.active_compaction.is_none());
        let captured = events.lock().expect("lock").clone();
        assert_eq!(captured[1]["turnItem"]["summary"], json!("s"));
        assert_eq!(captured[1]["turnItem"]["beforeTokenCount"], json!(100));
        let _ = provider_ref("x", "strong");
    }
}
