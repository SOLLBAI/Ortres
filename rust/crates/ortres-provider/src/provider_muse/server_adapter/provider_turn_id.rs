#![allow(dead_code)]

//! Port of `packages/provider-muse/src/server/adapter.ts` lines 1241–1811 (part 4): registering
//! runtime requests, routing Muse notifications, and draining the inbox.

use std::sync::{Arc, Weak};
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::sync::mpsc;

use super::muse_schema::{
    MUSE_APPROVAL, MUSE_CONTEXT_USAGE, MUSE_DELTA, MUSE_ITEM_EVENT, MUSE_RETRY_SCHEDULED,
    MUSE_SUBSCRIPTION_USAGE, MUSE_TODO_LIST, MUSE_TOKEN_USAGE_EVENT, MUSE_TURN_COMPLETED,
    MUSE_USER_INPUT,
};
use super::sync_background::{MuseTurnStatus, available_choices, owns};
use super::tools_with_native_rows::{
    MuseFailure, MuseInbox, MuseSession, MuseSessionState, MuseWake, TurnKey, decode, id_allocator,
    id_of, native_id_of, non_empty_field, now_iso, protocol_error, spread, str_field,
};
use super::{
    INFORMATIONAL_NOTIFICATIONS, MODEL_OUTPUT_KINDS, MUSE_PROVIDER, MuseNativeRequest,
    MuseRequestResponse, MuseRetryRow, PendingRequest, native_ref, record_schema,
};
use crate::adapter_event::{
    OrchestrationV2ProviderRetry, PlanUpdated, ProviderAdapterV2Event, ThreadDisposition,
};
use crate::muse::{muse_approval_decision, muse_approval_options};
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_adapter_input::RuntimeMode;
use crate::provider_core::server_provider_continuation_requests::ProviderContinuationRequest;
use crate::provider_failure::RetryTurnItemStatus;
use crate::provider_muse::server_usage_limits::{
    MuseSubscriptionUsage, MuseUsageLimitQuota, muse_usage_to_limits,
};
use crate::server_notification::background_work_notification;

/// How long streamed deltas gather before their items are published.
const FLUSH_DELAY: Duration = Duration::from_millis(50);

/// What `handleNotification` does after its synchronous first half.
enum Routed {
    Done,
    /// The item of an item event, and a continuation to offer before going on.
    Continue(Option<Value>, Option<Box<ProviderContinuationRequest>>),
}

fn u64_field(value: &Value, key: &str) -> u64 {
    value.get(key).and_then(Value::as_u64).unwrap_or(0)
}

/// `usage.cacheReadTokens ?? usage.cachedTokens`.
fn cached_tokens(usage: &Value) -> u64 {
    usage
        .get("cacheReadTokens")
        .and_then(Value::as_u64)
        .unwrap_or_else(|| u64_field(usage, "cachedTokens"))
}

fn revision(item: &Value) -> i64 {
    item.get("revision").and_then(Value::as_i64).unwrap_or(0)
}

/// The index of a `summary.<n>` delta field.
fn summary_index(field: &str) -> Option<usize> {
    let digits = field.strip_prefix("summary.")?.trim();
    // JavaScript's `Number("")` is 0.
    if digits.is_empty() {
        return Some(0);
    }
    let index = digits.parse::<f64>().ok()?;
    (index.fract() == 0.0 && (0.0..100.0).contains(&index)).then_some(index as usize)
}

/// `item` with a delta added, or `None` when the field is not one Muse streams.
fn with_delta(item: &Value, field: &str, delta: &str) -> Option<Value> {
    let append = |key: &str| {
        let text = str_field(item, key).unwrap_or_default();
        spread(item, json!({ key: format!("{text}{delta}") }))
    };
    match field {
        "text" => Some(append("text")),
        "output" | "visibleOutput" => Some(append("visibleOutput")),
        _ => {
            let index = summary_index(field)?;
            let mut summary: Vec<String> = item
                .get("summary")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|text| text.as_str().unwrap_or_default().to_owned())
                .collect();
            if summary.len() <= index {
                summary.resize(index + 1, String::new());
            }
            summary[index].push_str(delta);
            Some(spread(item, json!({ "summary": summary })))
        }
    }
}

impl MuseSession {
    /// The rest of `publishRequest`, once the request is known to belong here. `key` is the turn
    /// it blocks, or `None` for a workflow child's runless approval.
    pub fn register_request(
        self: &Arc<Self>,
        state: &mut MuseSessionState,
        native: MuseNativeRequest,
        key: Option<TurnKey>,
        native_id: &str,
    ) {
        let previous = state
            .pending
            .iter()
            .position(|entry| {
                std::mem::discriminant(&entry.native) == std::mem::discriminant(&native)
                    && native_id_of(&entry.request, "nativeRequestRef") == Some(native_id)
            })
            .map(|index| state.pending[index].clone());
        let revision = state.next_id();
        let thread = state.thread.clone().unwrap_or(Value::Null);
        let thread_app_id = str_field(&thread, "appThreadId");
        let latest_ordinal = state
            .active_turn()
            .map(|turn| &turn.provider_turn)
            .or(state.last_provider_turn.as_ref())
            .map_or(0, |turn| u64_field(turn, "ordinal"));
        let mut turn = key.and_then(|key| state.turns.get_mut(&key));
        let provider_turn_id = turn
            .as_ref()
            .map(|turn| id_of(&turn.provider_turn).to_owned());
        let thread_id = turn
            .as_ref()
            .map(|turn| turn.input.thread_id.as_str())
            .or(thread_app_id)
            .unwrap_or(&self.input.thread_id)
            .to_owned();
        let request_id = match &previous {
            Some(previous) => id_of(&previous.request).to_owned(),
            None => id_allocator::allocate_runtime_request(provider_turn_id.as_deref(), native_id),
        };
        let time = now_iso();
        let node_id = id_allocator::approval_node(&request_id);
        let child = key.is_none();
        let kind = match &native {
            MuseNativeRequest::Question(_) => "user_input",
            MuseNativeRequest::Approval(value) => {
                let subject = value.get("subject").unwrap_or(&Value::Null);
                match str_field(subject, "kind") {
                    Some("shell") => "command",
                    Some("fileAccess") => {
                        if str_field(subject, "access") == Some("read") {
                            "file-read"
                        } else {
                            "file-change"
                        }
                    }
                    _ => "permission",
                }
            }
        };
        let created_at = previous
            .as_ref()
            .and_then(|previous| str_field(&previous.request, "createdAt"))
            .unwrap_or(&time)
            .to_owned();
        let request = json!({
            "id": request_id,
            "nodeId": node_id,
            "providerTurnId": provider_turn_id,
            "nativeRequestRef": native_ref(native_id),
            "kind": kind,
            "status": "pending",
            "responseCapability": {
                "type": "live",
                "providerSessionId": self.input.provider_session_id,
            },
            "createdAt": created_at,
            "resolvedAt": null,
        });
        let root_node_id = turn.as_ref().map(|turn| turn.input.root_node_id.clone());
        let node = json!({
            "id": node_id,
            "threadId": thread_id,
            "runId": turn.as_ref().map(|turn| turn.input.run_id.as_str()),
            "parentNodeId": root_node_id,
            "rootNodeId": root_node_id.as_deref().unwrap_or(&node_id),
            "kind": match native {
                MuseNativeRequest::Approval(_) => "approval_request",
                MuseNativeRequest::Question(_) => "user_input_request",
            },
            "status": "waiting",
            "countsForRun": false,
            "providerThreadId": id_of(&thread),
            "providerTurnId": provider_turn_id,
            "nativeItemRef": native_ref(native_id),
            "runtimeRequestId": request_id,
            "checkpointScopeId": null,
            "startedAt": created_at,
            "completedAt": null,
        });
        let base = match turn.as_mut() {
            Some(turn) => self
                .base_item(turn, &format!("request:{native_id}"), &time)
                .turn_item(json!({})),
            None => json!({
                "threadId": thread_id,
                "runId": null,
                "providerThreadId": id_of(&thread),
                "providerTurnId": null,
                "nativeItemRef": native_ref(native_id),
                "parentItemId": null,
                "ordinal": previous
                    .as_ref()
                    .and_then(|previous| previous.item.get("ordinal"))
                    .and_then(Value::as_u64)
                    .unwrap_or((latest_ordinal + 1) * 100),
                "startedAt": created_at,
                "updatedAt": time,
            }),
        };
        let base = spread(
            &base,
            json!({
                "id": id_allocator::approval_turn_item(&request_id),
                "nodeId": node_id,
                "status": "waiting",
                "title": null,
                "completedAt": null,
            }),
        );
        let fields = match &native {
            MuseNativeRequest::Approval(value) => {
                let subject = value.get("subject").unwrap_or(&Value::Null);
                let prompt = ["command", "path", "host", "target"]
                    .into_iter()
                    .find_map(|key| str_field(subject, key))
                    .or_else(|| str_field(value, "toolName"))
                    .unwrap_or("Muse requests permission");
                json!({
                    "type": "approval_request",
                    "requestId": request_id,
                    "requestKind": kind,
                    "prompt": prompt,
                    "options": muse_approval_options(&available_choices(value)),
                })
            }
            MuseNativeRequest::Question(value) => json!({
                "type": "user_input_request",
                "requestId": request_id,
                "questions": array_field(value, "questions")
                    .iter()
                    .map(question_fields)
                    .collect::<Vec<_>>(),
            }),
        };
        // Muse does not propagate allowAll to workflow children; T3 answers for them.
        let auto_approve =
            child && self.input.runtime_policy.runtime_mode == RuntimeMode::FullAccess;
        let entry = PendingRequest {
            revision,
            native,
            request,
            node,
            item: spread(&base, fields),
            response: None,
            shown: !auto_approve || previous.is_some_and(|previous| previous.shown),
        };
        match state
            .pending
            .iter_mut()
            .find(|entry| id_of(&entry.request) == request_id)
        {
            Some(slot) => *slot = entry.clone(),
            None => state.pending.push(entry.clone()),
        }
        if entry.shown {
            self.show_request(state, &request_id);
        }
        if auto_approve {
            let session = Arc::clone(self);
            self.spawn(async move {
                if session
                    .decide_approval(&entry, Some("accept"))
                    .await
                    .is_ok()
                {
                    return;
                }
                let _permit = session.event_permit.lock().await;
                let mut state = session.state();
                // Native updates may settle or replace this entry while the RPC is in flight.
                let current = state.pending.iter().any(|candidate| {
                    id_of(&candidate.request) == request_id && candidate.revision == revision
                });
                if !state.closed && !state.broken && current {
                    session.show_request(&mut state, &request_id);
                }
            });
        }
    }

    /// `handleRequestEvent`.
    fn handle_request_event(
        self: &Arc<Self>,
        state: &mut MuseSessionState,
        method: &str,
        params: &Value,
        turn: Option<TurnKey>,
    ) -> Result<(), ProviderAdapterV2Error> {
        match method {
            "approval/requested" | "approval/updated" => {
                let known = state.pending.iter().any(|entry| {
                    matches!(&entry.native, MuseNativeRequest::Approval(value)
                        if value.get("approvalId") == params.get("approvalId"))
                });
                if method == "approval/updated" && !known {
                    return Ok(());
                }
                let value = decode(&MUSE_APPROVAL, params)?;
                self.publish_request(state, MuseNativeRequest::Approval(value));
            }
            "userInput/requested" => {
                let value = decode(&MUSE_USER_INPUT, params)?;
                self.publish_request(state, MuseNativeRequest::Question(value));
            }
            "approval/resolved" | "userInput/settled" => {
                let approval = method == "approval/resolved";
                let id = str_field(
                    params,
                    if approval {
                        "approvalId"
                    } else {
                        "userInputId"
                    },
                );
                if let Some(id) = id
                    && let Some(turn) = turn.and_then(|key| state.turns.get_mut(&key))
                {
                    let kind = if approval { "approval" } else { "question" };
                    turn.settled_requests.insert(format!("{kind}:{id}"));
                }
                let entry = state.pending.iter_mut().find(|entry| {
                    id.is_some() && native_id_of(&entry.request, "nativeRequestRef") == id
                });
                if let Some(entry) = entry {
                    let native = str_field(params, "decision")
                        .filter(|_| approval)
                        .and_then(|decision| muse_approval_decision(decision, "once"));
                    if entry.response.is_none()
                        && let Some(decision) = native
                    {
                        entry.response = Some(MuseRequestResponse {
                            decision: Some(json!(decision)),
                            answers: None,
                        });
                    }
                    let request_id = id_of(&entry.request).to_owned();
                    self.resolve_pending(state, &request_id, "resolved");
                }
                if !state.pending.iter().any(|entry| entry.shown) {
                    let status = if state.active.is_some() {
                        "running"
                    } else {
                        "ready"
                    };
                    self.update_session(state, status, None);
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// `handleNotification`. The caller holds `event_permit`.
    pub async fn handle_notification(
        self: &Arc<Self>,
        method: &str,
        params: &Value,
    ) -> Result<(), ProviderAdapterV2Error> {
        let Some(record) = record_schema(params) else {
            return Err(protocol_error(
                "Invalid Muse protocol response",
                Some(params.clone()),
            ));
        };
        // usage/changed is account-wide and carries no session ID.
        if method == "usage/changed" {
            let usage = decode(&MUSE_SUBSCRIPTION_USAGE, params)?;
            let usage: MuseSubscriptionUsage = serde_json::from_value(usage).map_err(|error| {
                protocol_error(
                    "Invalid Muse protocol response",
                    Some(json!(error.to_string())),
                )
            })?;
            let limits = muse_usage_to_limits(&usage);
            self.state().latest_subscription_usage = Some(usage);
            if let Some(on_usage_limits) = &self.options.on_usage_limits {
                on_usage_limits(limits).await;
            }
            return Ok(());
        }
        let routed = self.route_notification(&mut self.state(), method, params, record)?;
        let Routed::Continue(item, offer) = routed else {
            return Ok(());
        };
        if let Some(request) = offer
            && let Some(offer) = &self.options.continuation_requests
        {
            offer(*request).await;
        }
        self.apply_notification(&mut self.state(), method, params, item)
    }

    /// `handleNotification` up to where it offers a continuation.
    fn route_notification(
        self: &Arc<Self>,
        state: &mut MuseSessionState,
        method: &str,
        params: &Value,
        record: &Map<String, Value>,
    ) -> Result<Routed, ProviderAdapterV2Error> {
        if record.get("sessionId").and_then(Value::as_str) != state.native_session_id.as_deref() {
            return Ok(Routed::Done);
        }
        if method == "view/gap" {
            return Err(protocol_error(
                "Muse delivery gap requires session recovery",
                None,
            ));
        }
        if method == "session/contextUsage" {
            let usage = decode(&MUSE_CONTEXT_USAGE, params)?;
            self.apply_context_usage(state, &usage);
            return Ok(Routed::Done);
        }
        let item = if matches!(method, "item/started" | "item/updated" | "item/completed") {
            let mut event = decode(&MUSE_ITEM_EVENT, params)?;
            event.get_mut("item").map(Value::take)
        } else {
            None
        };
        if let Some(item) = &item {
            let item_id = str_field(item, "itemId").unwrap_or_default();
            if let Some(owner) = state.observed_owner(item_id)
                && state.active != Some(owner)
                && let Some(turn) = state.turns.get_mut(&owner)
                && str_field(item, "turnId") == Some(turn.native_id.as_str())
            {
                if turn
                    .items
                    .get(item_id)
                    .is_none_or(|previous| revision(item) > revision(previous))
                {
                    turn.items.insert(item_id.to_owned(), item.clone());
                    self.publish_item(state, owner, item, None);
                }
                return Ok(Routed::Done);
            }
        }
        // Child approvals use their own run IDs and can outlive turns; bypass turn routing.
        if record.contains_key("subagentOrigin") && method.starts_with("approval/") {
            self.handle_request_event(state, method, params, None)?;
            return Ok(Routed::Done);
        }
        let mut offer = None;
        if method == "turn/started"
            && let Some(turn_id) = str_field(params, "turnId")
            && state
                .active_turn()
                .is_none_or(|turn| turn.native_id != turn_id)
            && state
                .wake
                .as_ref()
                .is_none_or(|wake| wake.native_id != turn_id)
        {
            if let Some(turn) = state.active_turn_mut() {
                if !turn.compact && !turn.joined.iter().any(|joined| joined == turn_id) {
                    turn.joined.push(turn_id.to_owned());
                }
            } else if state.wake.is_none() {
                offer = self.hold_wake(state, turn_id).map(Box::new);
            }
        }
        Ok(Routed::Continue(item, offer))
    }

    /// Holds a turn Muse started by itself; the request asks for the run that will take it.
    fn hold_wake(
        self: &Arc<Self>,
        state: &mut MuseSessionState,
        turn_id: &str,
    ) -> Option<ProviderContinuationRequest> {
        let id = state.next_id();
        state.wake = Some(MuseWake {
            id,
            native_id: turn_id.to_owned(),
            events: Vec::new(),
        });
        let notification =
            background_work_notification(&std::mem::take(&mut state.finished_background));
        let thread = state.thread.as_ref()?;
        let app_thread_id = non_empty_field(thread, "appThreadId")?;
        self.options.continuation_requests.as_ref()?;
        let mut request =
            ProviderContinuationRequest::new(app_thread_id, id_of(thread), MUSE_PROVIDER, None);
        request.notification = notification;
        let session = Arc::downgrade(self);
        request.dispatch_if_current = Some(Arc::new(move |effect| {
            let session = Weak::clone(&session);
            Box::pin(async move {
                let held = session
                    .upgrade()?
                    .state()
                    .wake
                    .as_ref()
                    .is_some_and(|wake| wake.id == id);
                if held { Some(effect.await) } else { None }
            })
        }));
        let session = Arc::downgrade(self);
        request.clear_if_current = Some(Arc::new(move || {
            let session = Weak::clone(&session);
            Box::pin(async move {
                if let Some(session) = session.upgrade() {
                    session.state().wake.take_if(|wake| wake.id == id);
                }
            })
        }));
        Some(request)
    }

    /// `session/contextUsage`.
    fn apply_context_usage(&self, state: &mut MuseSessionState, usage: &Value) {
        let current_turn = state
            .active_turn()
            .map(|turn| &turn.provider_turn)
            .or(state.last_provider_turn.as_ref())
            .cloned();
        let previous = current_turn
            .as_ref()
            .and_then(|turn| turn.get("tokenUsage"))
            .cloned()
            .unwrap_or(Value::Null);
        let max_tokens = usage
            .get("windowTokens")
            .or_else(|| previous.get("maxTokens"))
            .filter(|tokens| !tokens.is_null())
            .cloned();
        let mut token_usage = spread(
            &previous,
            json!({
                "usedTokens": usage.get("usedTokens"),
                "maxTokens": max_tokens,
                "updatedAt": now_iso(),
            }),
        );
        if max_tokens.is_none()
            && let Some(fields) = token_usage.as_object_mut()
        {
            fields.shift_remove("maxTokens");
        }
        self.update_thread(state, json!({ "contextUsage": token_usage }));
        if let Some(current_turn) = current_turn {
            let updated = spread(&current_turn, json!({ "tokenUsage": token_usage }));
            match state.active_turn_mut() {
                Some(turn) => turn.provider_turn = updated.clone(),
                None => state.last_provider_turn = Some(updated.clone()),
            }
            self.events.turn(None, updated);
        }
    }

    /// `handleNotification` from the held wake on.
    fn apply_notification(
        self: &Arc<Self>,
        state: &mut MuseSessionState,
        method: &str,
        params: &Value,
        item: Option<Value>,
    ) -> Result<(), ProviderAdapterV2Error> {
        let turn_id = str_field(params, "turnId");
        let item_kind = item.as_ref().and_then(|item| str_field(item, "kind"));
        let active_id = state.active_turn().map(|turn| turn.native_id.as_str());
        let compacting = state.active_turn().is_some_and(|turn| turn.compact);
        // Muse compacts the latest run, which can be the held wake; its compaction item ends this turn.
        let holds = state
            .wake
            .as_ref()
            .is_some_and(|wake| active_id != Some(wake.native_id.as_str()))
            && !(compacting && item_kind == Some("compaction"));
        if holds && let Some(wake) = &mut state.wake {
            let event_turn =
                turn_id.or_else(|| item.as_ref().and_then(|item| str_field(item, "turnId")));
            if event_turn == Some(wake.native_id.as_str()) {
                wake.events.push((method.to_owned(), params.clone()));
                return Ok(());
            }
        }
        let Some(key) = state.active else {
            return Ok(());
        };
        let Some(turn) = state.turns.get_mut(&key) else {
            return Ok(());
        };
        if turn_id.is_some_and(|turn_id| !owns(turn, turn_id)) && !turn.compact {
            return Ok(());
        }
        match method {
            "item/started" | "item/updated" | "item/completed" => {
                if let Some(item) = item {
                    self.apply_item(state, key, method, item);
                }
            }
            "item/delta" => {
                let delta = decode(&MUSE_DELTA, params)?;
                let item_id = str_field(&delta, "itemId").unwrap_or_default();
                let Some(previous) = turn
                    .items
                    .get(item_id)
                    .filter(|item| str_field(item, "status") == Some("inProgress"))
                else {
                    return Ok(());
                };
                let field = str_field(&delta, "field").unwrap_or("text");
                let added = str_field(&delta, "delta").unwrap_or_default();
                let Some(item) = with_delta(previous, field, added) else {
                    return Ok(());
                };
                turn.items.insert(item_id.to_owned(), item);
                if !turn.dirty.iter().any(|dirty| dirty == item_id) {
                    turn.dirty.push(item_id.to_owned());
                }
                if !turn.flush_scheduled {
                    turn.flush_scheduled = true;
                    let inbox = self.inbox.clone();
                    self.spawn(async move {
                        tokio::time::sleep(FLUSH_DELAY).await;
                        let _ = inbox.send(MuseInbox::Flush { turn: key });
                    });
                }
            }
            "turn/completed" => {
                if turn.compact {
                    return Ok(());
                }
                let result = decode(&MUSE_TURN_COMPLETED, params)?;
                // A joined Muse turn ending does not end this run; its own turn does.
                if str_field(&result, "turnId") != Some(turn.native_id.as_str()) {
                    return Ok(());
                }
                if let Some(usage) = result.get("usage") {
                    let input_tokens = turn
                        .provider_turn
                        .get("turnTokenUsage")
                        .and_then(|usage| usage.get("inputTokens"))
                        .and_then(Value::as_u64)
                        .unwrap_or_else(|| u64_field(usage, "inputTokens"));
                    let mut token_usage = json!({
                        "usageScope": "main_agent",
                        "usageStatus": "complete",
                        "hasSubagents": has_subagents(&turn.items),
                        "inputTokens": input_tokens,
                        "outputTokens": usage.get("outputTokens"),
                        "cachedInputTokens": cached_tokens(usage),
                        "reasoningTokens": usage.get("reasoningTokens"),
                    });
                    if let Some(tokens) = usage.get("cacheWriteTokens") {
                        token_usage["cacheCreationTokens"] = tokens.clone();
                    }
                    turn.provider_turn = spread(
                        &turn.provider_turn,
                        json!({ "turnTokenUsage": token_usage }),
                    );
                }
                let status = match str_field(&result, "terminal") {
                    Some("completed") => MuseTurnStatus::Completed,
                    Some("cancelled") if turn.interrupt_requested => MuseTurnStatus::Interrupted,
                    Some("cancelled") => MuseTurnStatus::Cancelled,
                    _ => MuseTurnStatus::Failed,
                };
                let error = result.get("error");
                let detail = error
                    .and_then(|error| str_field(error, "message"))
                    .or_else(|| str_field(&result, "reason"));
                let quota = error
                    .and_then(|error| error.get("quota"))
                    .and_then(|quota| quota.get("resetsAtMs"))
                    .and_then(Value::as_f64)
                    .map(|resets_at_ms| MuseUsageLimitQuota { resets_at_ms });
                self.finish(
                    state,
                    key,
                    status,
                    detail,
                    ThreadDisposition::Reusable,
                    quota,
                );
            }
            "approval/requested"
            | "approval/updated"
            | "approval/resolved"
            | "userInput/requested"
            | "userInput/settled" => {
                self.handle_request_event(state, method, params, Some(key))?;
            }
            "session/tokenUsage" => {
                let usage = decode(&MUSE_TOKEN_USAGE_EVENT, params)?;
                self.apply_token_usage(state, key, &usage);
            }
            "session/todoListChanged" => {
                let todo = decode(&MUSE_TODO_LIST, params)?;
                self.apply_todo_list(state, key, &todo);
            }
            "turn/retryScheduled" | "turn/modelRetryScheduled" => {
                let retry = decode(&MUSE_RETRY_SCHEDULED, params)?;
                self.apply_retry(state, key, method, &retry);
            }
            _ => {}
        }
        Ok(())
    }

    /// `item/started`, `item/updated` and `item/completed` for the active turn.
    fn apply_item(&self, state: &mut MuseSessionState, key: TurnKey, method: &str, item: Value) {
        let Some(turn) = state.turns.get_mut(&key) else {
            return;
        };
        let item_id = str_field(&item, "itemId").unwrap_or_default();
        let kind = str_field(&item, "kind").unwrap_or_default();
        let compacts = turn.compact && kind == "compaction";
        if non_empty_field(&item, "turnId").is_some_and(|turn_id| !owns(turn, turn_id)) && !compacts
        {
            return;
        }
        if turn
            .items
            .get(item_id)
            .is_some_and(|previous| revision(previous) >= revision(&item))
        {
            return;
        }
        if method == "item/started" && MODEL_OUTPUT_KINDS.contains(&kind) {
            self.settle_retries(turn, RetryTurnItemStatus::Completed);
        }
        turn.items.insert(item_id.to_owned(), item.clone());
        turn.dirty.retain(|dirty| dirty != item_id);
        self.publish_item(state, key, &item, None);
        let item_status = str_field(&item, "status");
        if compacts && item_status != Some("inProgress") {
            let compacted =
                non_empty_field(&item, "outcome").is_none_or(|outcome| outcome == "compacted");
            let status = match item_status {
                Some("completed") if compacted => MuseTurnStatus::Completed,
                Some("cancelled") => MuseTurnStatus::Cancelled,
                _ => MuseTurnStatus::Failed,
            };
            let detail = str_field(&item, "failureReason").or_else(|| str_field(&item, "reason"));
            self.finish(
                state,
                key,
                status,
                detail,
                ThreadDisposition::Reusable,
                None,
            );
        }
    }

    /// `session/tokenUsage`.
    fn apply_token_usage(&self, state: &mut MuseSessionState, key: TurnKey, event: &Value) {
        let used_tokens = state
            .thread
            .as_ref()
            .and_then(|thread| thread.get("contextUsage"))
            .filter(|usage| !usage.is_null())
            .map(|usage| usage.get("usedTokens").cloned().unwrap_or(Value::Null));
        let Some(turn) = state.turns.get_mut(&key) else {
            return;
        };
        self.settle_retries(turn, RetryTurnItemStatus::Completed);
        let usage = event.get("usage").unwrap_or(&Value::Null);
        let previous = turn
            .provider_turn
            .get("turnTokenUsage")
            .cloned()
            .unwrap_or(Value::Null);
        let mut patch = Map::new();
        if let Some(used_tokens) = used_tokens {
            let token_usage = spread(
                turn.provider_turn.get("tokenUsage").unwrap_or(&Value::Null),
                json!({
                    "usedTokens": used_tokens,
                    "inputTokens": usage.get("inputTokens"),
                    "outputTokens": usage.get("outputTokens"),
                    "cachedInputTokens": cached_tokens(usage),
                    "reasoningOutputTokens": usage.get("reasoningTokens"),
                    "updatedAt": now_iso(),
                }),
            );
            patch.insert("tokenUsage".to_owned(), token_usage);
        }
        let mut turn_usage = json!({
            "usageScope": "main_agent",
            "usageStatus": "partial",
            "hasSubagents": has_subagents(&turn.items),
            "inputTokens": u64_field(&previous, "inputTokens") + u64_field(event, "promptTokens"),
            "outputTokens": u64_field(&previous, "outputTokens") + u64_field(usage, "outputTokens"),
            "cachedInputTokens":
                u64_field(&previous, "cachedInputTokens") + cached_tokens(usage),
        });
        if usage.get("cacheWriteTokens").is_some() || previous.get("cacheCreationTokens").is_some()
        {
            turn_usage["cacheCreationTokens"] = json!(
                u64_field(&previous, "cacheCreationTokens") + u64_field(usage, "cacheWriteTokens")
            );
        }
        turn_usage["reasoningTokens"] =
            json!(u64_field(&previous, "reasoningTokens") + u64_field(usage, "reasoningTokens"));
        patch.insert("turnTokenUsage".to_owned(), turn_usage);
        turn.provider_turn = spread(&turn.provider_turn, Value::Object(patch));
        self.events.turn(None, turn.provider_turn.clone());
    }

    /// `session/todoListChanged`.
    fn apply_todo_list(&self, state: &mut MuseSessionState, key: TurnKey, todo: &Value) {
        let Some(turn) = state.turns.get_mut(&key) else {
            return;
        };
        let steps: Vec<Value> = array_field(todo, "items")
            .iter()
            .map(|item| {
                let text = str_field(item, "text").unwrap_or_default().trim();
                (text, str_field(item, "status").unwrap_or_default())
            })
            .filter(|(text, status)| !text.is_empty() && *status != "cancelled")
            .enumerate()
            .map(|(index, (text, status))| {
                json!({
                    "id": format!("{}:todo:{index}", turn.native_id),
                    "text": text,
                    "status": match status {
                        "completed" => "completed",
                        "inProgress" => "running",
                        _ => "pending",
                    },
                })
            })
            .collect();
        let time = now_iso();
        let base = self.base_item(turn, "todo", &time);
        let plan_id = turn
            .todo_plan_id
            .get_or_insert_with(|| {
                id_allocator::allocate_plan(&turn.input.thread_id, &turn.input.run_id)
            })
            .clone();
        let done = steps
            .iter()
            .all(|step| str_field(step, "status") == Some("completed"));
        self.events
            .emit(ProviderAdapterV2Event::PlanUpdated(PlanUpdated {
                driver: MUSE_PROVIDER.to_owned(),
                plan: json!({
                    "id": plan_id,
                    "threadId": turn.input.thread_id,
                    "runId": turn.input.run_id,
                    "nodeId": base.node_id,
                    "kind": "todo_list",
                    "status": if done { "completed" } else { "active" },
                    "steps": steps,
                }),
            }));
        self.events.node(base.node(
            &turn.input.root_node_id,
            &turn.input.root_node_id,
            "todo_list",
            "completed",
            &Value::Null,
            Some(&time),
        ));
        self.events.turn_item(base.turn_item(json!({
            "nativeItemRef": null,
            "type": "todo_list",
            "status": "completed",
            "title": null,
            "completedAt": time,
            "planId": plan_id,
            "steps": steps,
        })));
    }

    /// `turn/retryScheduled` and `turn/modelRetryScheduled`.
    fn apply_retry(&self, state: &mut MuseSessionState, key: TurnKey, method: &str, retry: &Value) {
        let Some(turn) = state.turns.get_mut(&key) else {
            return;
        };
        let error_kind = str_field(retry, "errorKind");
        let cause = match retry.get("httpStatus").and_then(Value::as_i64) {
            Some(status) => Some(format!("HTTP {status}")),
            None => error_kind
                .filter(|kind| !kind.is_empty())
                .map(str::to_owned),
        };
        // A chain's first retry opens a row; its later attempts update that row.
        let attempt = u64_field(retry, "attempt");
        let index = if attempt > 1 {
            turn.retries.iter().rposition(|row| row.method == method)
        } else {
            None
        };
        let native_id = match index {
            Some(index) => turn.retries[index].native_id.clone(),
            None => format!(
                "retry:{}",
                retry
                    .pointer("/sourceRange/first/id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
            ),
        };
        let row = MuseRetryRow {
            method: method.to_owned(),
            native_id,
            // Muse counts the first request as attempt 1; T3 counts retries.
            retry: OrchestrationV2ProviderRetry {
                attempt,
                max_attempts: Some(u64_field(retry, "maxAttempts").saturating_sub(1).max(1)),
                retry_delay_ms: Some(
                    retry
                        .get("retryDelayMs")
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0) as u64,
                ),
            },
            cause: str_field(retry, "reason")
                .map(str::to_owned)
                .unwrap_or_else(|| match cause {
                    Some(cause) => format!("Model request failed ({cause})"),
                    None => "Model request failed".to_owned(),
                }),
            code: error_kind.map(str::to_owned),
            running: true,
        };
        match index {
            Some(index) => turn.retries[index] = row.clone(),
            None => turn.retries.push(row.clone()),
        }
        self.emit_retry(turn, &row, RetryTurnItemStatus::Running);
    }

    /// The fiber that drains `inbox`.
    pub async fn run_inbox(self: Arc<Self>, mut inbox: mpsc::UnboundedReceiver<MuseInbox>) {
        while let Some(entry) = inbox.recv().await {
            let _permit = self.event_permit.lock().await;
            match entry {
                MuseInbox::Flush { turn } => self.flush(turn),
                MuseInbox::Failure { cause, epoch } => {
                    let mut state = self.state();
                    if epoch == state.host_epoch {
                        self.fail_host(&mut state, &MuseFailure::Message(cause));
                    }
                }
                MuseInbox::Notification {
                    method,
                    params,
                    epoch,
                } => {
                    if epoch != self.state().host_epoch {
                        continue;
                    }
                    if let Some(log) = &self.options.native_event_logger
                        && method != "item/delta"
                    {
                        let event = json!({
                            "provider": "muse",
                            "method": method,
                            "params": params,
                        });
                        log(event, self.input.thread_id.clone()).await;
                    }
                    if let Err(cause) = self.handle_notification(&method, &params).await {
                        if INFORMATIONAL_NOTIFICATIONS.contains(&method.as_str()) {
                            eprintln!("Skipped an unreadable Muse {method}: {cause}");
                        } else {
                            self.fail_host(&mut self.state(), &MuseFailure::Adapter(cause));
                        }
                    }
                }
            }
        }
    }

    fn flush(&self, key: TurnKey) {
        let mut state = self.state();
        let active = state.active == Some(key);
        let Some(turn) = state.turns.get_mut(&key) else {
            return;
        };
        turn.flush_scheduled = false;
        if !active {
            return;
        }
        let items: Vec<Value> = std::mem::take(&mut turn.dirty)
            .iter()
            .filter_map(|id| turn.items.get(id).cloned())
            .collect();
        for item in items {
            self.publish_item(&mut state, key, &item, None);
        }
    }
}

fn has_subagents(items: &Map<String, Value>) -> bool {
    items
        .values()
        .any(|item| str_field(item, "kind") == Some("subagent"))
}

pub fn array_field<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn question_fields(question: &Value) -> Value {
    let options: Vec<Value> = array_field(question, "options")
        .iter()
        .map(|option| {
            let label = str_field(option, "label").unwrap_or_default();
            json!({
                "label": label,
                "description": non_empty_field(option, "description").unwrap_or(label),
            })
        })
        .collect();
    json!({
        "id": question.get("id"),
        "header": non_empty_field(question, "header").unwrap_or("Question"),
        "question": question.get("question"),
        "options": options,
        "multiSelect": question.pointer("/selection/mode").and_then(Value::as_str)
            == Some("multiple"),
        "allowCustomAnswer": true,
        "required": true,
    })
}
