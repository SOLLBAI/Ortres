#![allow(dead_code, clippy::result_large_err)]

//! Port of `packages/provider-opencode/src/server/adapter.ts` lines 2851–3410 (part 8, #2571): the
//! native events, and the wakes that hold root work no T3 turn has claimed.

use std::collections::HashSet;
use std::sync::Arc;

use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::watch;

use super::abort_descendants::{
    OnDrop, OpenCodeFailure, OpenCodeSession, assistant_ownership, id_of, item_ordinal, lock,
    provider_thread_id, set_by_id, settle, str_field,
};
use super::active_open_code_turn::{
    ActiveOpenCodeTurn, OpenCodeAdmissionAction, OpenCodeAdmissionSignal, OpenCodeProtocolLogEvent,
    OpenCodeThreadState, OpenCodeWake, OpenCodeWakeState, advance_open_code_prompt_admission,
    is_compaction_summary, now_iso,
};
use super::open_code_retry::{
    ActiveOpenCodeRetry, explicit_reset_at, is_usage_limit_message, now_epoch_millis,
    open_code_retry_failure, retry_attempt, with_retry_reset_at,
};
use super::resolve_session_owner::OpenCodeTurnTerminal;
use super::settle_launched_subagents::OpenCodeNativeRequest;
use super::task_session_id::{
    is_message_aborted_error, open_code_error_message, session_work_event_session_id,
    terminal_status_for_error,
};
use super::{
    OpenCodeAssistantOwnership, OpenCodeStepUsage, TerminalTurnStatus,
    accumulate_open_code_step_usage,
};
use crate::adapter_event::{
    OrchestrationV2ProviderFailure, OrchestrationV2ProviderFailureClass,
    OrchestrationV2ProviderRetry, ThreadDisposition,
};
use crate::provider_core::server_provider_continuation_requests::{
    ContinuationDelivery, ProviderContinuationRequest,
};
use crate::provider_failure::{
    ProviderRetryTurnItemInput, RetryTurnItemStatus, make_provider_retry_turn_item,
};
use crate::provider_failure_text::{ProviderFailureInput, make_provider_failure};
use crate::provider_opencode::server_open_code_runtime::OpenCodeRuntimeError;

type EventResult = Result<(), OpenCodeRuntimeError>;

/// The abort of a root session that `cleanupSessionWork` runs first.
pub type RootAbort<'a> = BoxFuture<'a, Result<(), OpenCodeFailure>>;

fn event_type(event: &Value) -> &str {
    str_field(event, "type").unwrap_or_default()
}

fn is_same_wake(held: Option<&Arc<OpenCodeWake>>, wake: &Arc<OpenCodeWake>) -> bool {
    held.is_some_and(|held| Arc::ptr_eq(held, wake))
}

/// Whether `event` is a message of the user, and which.
fn user_message_id(event: &Value) -> Option<&str> {
    let info = &event["properties"]["info"];
    (event_type(event) == "message.updated" && info["role"] == "user").then(|| id_of(info))
}

impl OpenCodeSession {
    /// `handleMessageUpdated`.
    async fn handle_message_updated(self: &Arc<Self>, event: &Value) -> EventResult {
        let properties = &event["properties"];
        let session_id = str_field(properties, "sessionID").unwrap_or_default();
        let Some(state) = self.thread(session_id) else {
            return Ok(());
        };
        let message = &properties["info"];
        let message_id = id_of(message);
        let role = if is_compaction_summary(message) {
            "summary"
        } else {
            str_field(message, "role").unwrap_or_default()
        };
        lock(&state.state)
            .message_roles
            .insert(message_id.to_owned(), role.to_owned());
        if message["role"] == "assistant" {
            let turn = lock(&state.state).active_turn.clone();
            let Some(turn) = turn else {
                return Ok(());
            };
            let mut active = lock(&turn.state);
            let ownership = assistant_ownership(&active, message);
            if let Some(parent) = str_field(message, "parentID").filter(|id| !id.is_empty()) {
                active.answered_prompt_ids.insert(parent.to_owned());
            }
            let usage = &mut active.usage;
            usage
                .assistant_ownership_by_message_id
                .insert(message_id.to_owned(), ownership);
            if ownership != OpenCodeAssistantOwnership::Unknown {
                let steps = usage.unresolved_steps_by_message_id.remove(message_id);
                if ownership == OpenCodeAssistantOwnership::Owned {
                    for step in steps.iter().flatten() {
                        accumulate_open_code_step_usage(usage, step);
                    }
                }
            }
            return Ok(());
        }
        if let Some(receipt) = self.state().command_receipts.get(message_id) {
            settle(receipt);
        }
        let (is_new_user_message, mut turn) = {
            let mut fields = lock(&state.state);
            let is_new = !fields.user_message_ids.iter().any(|id| id == message_id);
            if is_new {
                fields.user_message_ids.push(message_id.to_owned());
            }
            (is_new, fields.active_turn.clone())
        };
        if turn.is_none() && state.parent_subagent.is_some() && is_new_user_message {
            turn = self.create_child_turn(&state, message).await?;
        }
        let Some(turn) = turn else {
            return Ok(());
        };
        let is_first_message = {
            let mut active = lock(&turn.state);
            let matches_admission = active
                .admission_message_id
                .as_ref()
                .is_none_or(|id| id == message_id);
            if !matches_admission {
                return Ok(());
            }
            active
                .usage
                .prompt_message_ids
                .insert(message_id.to_owned());
            let is_first = active.native_user_message_id.is_none();
            if is_first {
                active.native_user_message_id = Some(message_id.to_owned());
            }
            is_first
        };
        if is_first_message {
            self.emit_provider_turn(&state, &turn, "running", None);
        }
        let action = {
            let mut admission = lock(&turn.admission);
            admission.pending.then(|| {
                advance_open_code_prompt_admission(
                    &mut admission,
                    OpenCodeAdmissionSignal::UserMessage,
                )
            })
        };
        if action == Some(OpenCodeAdmissionAction::ReconcileIdle) {
            self.reconcile_prompt_admission(&state, &turn);
        }
        Ok(())
    }

    /// `handlePartUpdated`.
    async fn handle_part_updated(&self, event: &Value) -> EventResult {
        let part = &event["properties"]["part"];
        let part_type = str_field(part, "type").unwrap_or_default();
        let message_id = str_field(part, "messageID").unwrap_or_default();
        let session_id = str_field(part, "sessionID").unwrap_or_default();
        let Some(state) = self.thread(session_id) else {
            return Ok(());
        };
        let (turn, role) = {
            let fields = lock(&state.state);
            (
                fields.active_turn.clone(),
                fields.message_roles.get(message_id).cloned(),
            )
        };
        let Some(turn) = turn.filter(|turn| !lock(&turn.state).finalized) else {
            return Ok(());
        };
        match (part_type, role.as_deref()) {
            ("text", Some("user")) => {
                if !turn.is_root {
                    self.project_child_user_part(&state, &turn, part);
                }
                return Ok(());
            }
            ("text" | "reasoning", Some("summary")) => return Ok(()),
            _ => {}
        }
        if part_type == "step-finish" {
            let Ok(step) = OpenCodeStepUsage::deserialize(part) else {
                return Ok(());
            };
            let usage = &mut lock(&turn.state).usage;
            let ownership = usage
                .assistant_ownership_by_message_id
                .get(message_id)
                .copied();
            match ownership {
                Some(OpenCodeAssistantOwnership::Owned) => {
                    accumulate_open_code_step_usage(usage, &step);
                }
                Some(OpenCodeAssistantOwnership::Other) => {}
                None if role.is_some() => {}
                Some(OpenCodeAssistantOwnership::Unknown) | None => {
                    let steps = usage
                        .unresolved_steps_by_message_id
                        .entry(message_id.to_owned())
                        .or_default();
                    match steps.iter_mut().find(|known| known.id == step.id) {
                        Some(known) => *known = step,
                        None => steps.push(step),
                    }
                }
            }
            return Ok(());
        }
        if part_type == "tool" {
            // Pruning marks calls of earlier turns as it makes room. They ended in their own turn,
            // and reported again here they would move to this one.
            if part["state"]["time"]["compacted"].is_number() {
                return Ok(());
            }
            if let (Some(call_id), Some(tool)) =
                (str_field(part, "callID"), str_field(part, "tool"))
            {
                lock(&turn.state)
                    .tool_names_by_call_id
                    .insert(call_id.to_owned(), tool.to_owned());
            }
            self.settle_retry(&state, &turn);
            return self.emit_tool_part(&state, &turn, part).await;
        }
        {
            let mut active = lock(&turn.state);
            set_by_id(&mut active.parts, part.clone());
            let ids = active
                .part_ids_by_message
                .entry(message_id.to_owned())
                .or_default();
            if !ids.iter().any(|id| id == id_of(part)) {
                ids.push(id_of(part).to_owned());
            }
        }
        if matches!(part_type, "text" | "reasoning") {
            self.emit_text_part(&state, &turn, part, false);
        }
        Ok(())
    }

    /// `handlePartDelta`.
    fn handle_part_delta(&self, event: &Value) {
        let properties = &event["properties"];
        if properties["field"] != "text" {
            return;
        }
        let session_id = str_field(properties, "sessionID").unwrap_or_default();
        let part_id = str_field(properties, "partID").unwrap_or_default();
        let Some(state) = self.thread(session_id) else {
            return;
        };
        let turn = lock(&state.state).active_turn.clone();
        let Some(turn) = turn else {
            return;
        };
        let updated = {
            let mut active = lock(&turn.state);
            let current = active
                .parts
                .iter_mut()
                .find(|part| id_of(part) == part_id)
                .filter(|part| part["type"] == "text" || part["type"] == "reasoning");
            let Some(current) = current else {
                return;
            };
            let delta = str_field(properties, "delta").unwrap_or_default();
            match current.get_mut("text") {
                Some(Value::String(text)) => text.push_str(delta),
                _ => current["text"] = json!(delta),
            }
            current.clone()
        };
        self.emit_text_part(&state, &turn, &updated, false);
    }

    /// `handleAssistantCompleted`.
    fn handle_assistant_completed(&self, event: &Value, admits_prompt: bool) {
        let message = &event["properties"]["info"];
        if message["role"] != "assistant" || message["time"].get("completed").is_none() {
            return;
        }
        let session_id = str_field(message, "sessionID").unwrap_or_default();
        let Some(state) = self.thread(session_id) else {
            return;
        };
        let turn = lock(&state.state).active_turn.clone();
        let Some(turn) = turn else {
            return;
        };
        let (answers_prior_wake, parts) = {
            let active = lock(&turn.state);
            let parent_id = str_field(message, "parentID").unwrap_or_default();
            let ids = active.part_ids_by_message.get(id_of(message));
            let parts: Vec<Value> = ids
                .into_iter()
                .flatten()
                .filter_map(|id| active.parts.iter().find(|part| id_of(part) == id))
                .filter(|part| part["type"] == "text" || part["type"] == "reasoning")
                .cloned()
                .collect();
            (active.prior_wake_prompt_ids.contains(parent_id), parts)
        };
        // Versions may ignore supplied message IDs; completed assistant output admits settlement on
        // idle.
        if admits_prompt && !answers_prior_wake {
            advance_open_code_prompt_admission(
                &mut lock(&turn.admission),
                OpenCodeAdmissionSignal::AssistantCompleted,
            );
        }
        for part in &parts {
            self.emit_text_part(&state, &turn, part, true);
        }
    }

    /// `abortRootSession`.
    pub fn abort_root_session<'a>(&'a self, state: &'a OpenCodeThreadState) -> RootAbort<'a> {
        Box::pin(async move {
            let abort = self.sdk_call(
                "session.abort",
                json!({ "sessionID": state.native_session_id }),
            );
            tokio::time::timeout(self.timeouts.native_call, abort).await??;
            Ok(())
        })
    }

    /// `cleanupSessionWork`. Native aborts target the whole session, so replacement admission waits
    /// for all cleanup.
    pub async fn cleanup_session_work(
        &self,
        state: &OpenCodeThreadState,
        root_abort: RootAbort<'_>,
    ) -> Result<(), OpenCodeFailure> {
        let root = root_abort.await;
        let descendants = self.abort_descendants(&state.native_session_id).await;
        self.interrupt_launched_subagents(&state.native_session_id)
            .await?;
        root?;
        descendants
    }

    /// `cancelWake`.
    pub async fn cancel_wake(
        &self,
        state: &Arc<OpenCodeThreadState>,
        wake: &Arc<OpenCodeWake>,
    ) -> Result<(), OpenCodeFailure> {
        let _forget = OnDrop::new(|| {
            let mut fields = lock(&state.state);
            if is_same_wake(fields.wake.as_ref(), wake) {
                fields.wake = None;
            }
        });
        let has_ended = self.state().has_ended();
        if has_ended || !is_same_wake(lock(&state.state).wake.as_ref(), wake) {
            return Ok(());
        }
        let is_offered = {
            let mut held = lock(&wake.state);
            held.cancelling = true;
            held.offered
        };
        // prompt.ts publishes its user message before run-state.ts registers a cancellable runner.
        // A noReply prompt saves one and never runs, so an undecided wake is aborted anyway.
        let is_running = is_offered || self.wake_admission(wake).await.unwrap_or(true);
        let root_abort: RootAbort<'_> = if is_running {
            self.abort_root_session(state)
        } else {
            Box::pin(async { Ok(()) })
        };
        let cleanup = self.cleanup_session_work(state, root_abort).await;
        if cleanup.is_err() && !*lock(&wake.state).settled.borrow() {
            self.fail_native_stream(&format!(
                "{} cancellation failed before native idle; reconnect the provider session.",
                self.context.flavor.text.name
            ));
        }
        cleanup
    }

    /// `Deferred.await(wake.admission)`; `None` when it stays undecided.
    pub async fn wake_admission(&self, wake: &OpenCodeWake) -> Option<bool> {
        let mut admission = wake.admission.subscribe();
        let decided = admission.wait_for(Option::is_some);
        let decision = tokio::time::timeout(self.timeouts.native_call, decided).await;
        decision.ok()?.ok().and_then(|decision| *decision)
    }

    /// Sets `nativeStreamFailure`, and shows it on the provider session.
    pub fn fail_native_stream(&self, message: &str) -> OpenCodeTurnTerminal {
        let failure = make_provider_failure(&ProviderFailureInput {
            message: Some(message),
            class: Some(OrchestrationV2ProviderFailureClass::TransportError),
            ..ProviderFailureInput::default()
        });
        self.state().native_stream_failure = Some(failure.clone());
        self.update_provider_session("error", Some(&failure.message));
        OpenCodeTurnTerminal::broken(failure)
    }

    /// `stopWake`.
    pub async fn stop_wake(&self, state: &Arc<OpenCodeThreadState>, wake: &Arc<OpenCodeWake>) {
        let _lifecycle = state.lifecycle_permit.lock().await;
        let result = self.cancel_wake(state, wake).await;
        self.log_ignored("OpenCode wake cancellation failed.", result);
    }

    /// `offerWake`.
    fn offer_wake(
        self: &Arc<Self>,
        state: &Arc<OpenCodeThreadState>,
        wake: &Arc<OpenCodeWake>,
        thread_id: &str,
        provider_thread_id: &str,
    ) {
        let held = (Arc::clone(self), Arc::clone(state), Arc::clone(wake));
        let stop = {
            let held = held.clone();
            move || -> BoxFuture<'static, ()> {
                let (session, state, wake) = held.clone();
                Box::pin(async move { session.stop_wake(&state, &wake).await })
            }
        };
        let mut request = ProviderContinuationRequest::new(
            thread_id,
            provider_thread_id,
            self.driver.clone(),
            None,
        );
        request.delivery = Some(ContinuationDelivery::AdapterBuffered);
        request.dispatch_if_current = Some(Arc::new(move |dispatch| {
            let (session, state, wake) = held.clone();
            Box::pin(async move {
                let _events = session.event_permit.lock().await;
                let is_current = !session.state().has_ended()
                    && is_same_wake(lock(&state.state).wake.as_ref(), &wake)
                    && !lock(&wake.state).cancelling;
                if is_current {
                    Some(dispatch.await)
                } else {
                    None
                }
            })
        }));
        request.clear_if_current = Some(Arc::new(stop.clone()));
        request.on_run_ended_without_starting = Some(Arc::new(stop));
        self.context.continuation_requests.offer(request);
    }

    /// Holds `event` in a wake that is being cancelled.
    fn hold_while_cancelling(wake: &OpenCodeWake, event: &Value, root_status: Option<&str>) {
        let mut held = lock(&wake.state);
        held.events.push(event.clone());
        if matches!(root_status, Some("busy" | "retry")) {
            held.offered = true;
            decide(wake, true);
            return;
        }
        let ends_work = match event_type(event) {
            "session.idle" => true,
            // OpenCode stays busy and auto-compacts after an overflow.
            "session.error" => event["properties"]["error"]["name"] != "ContextOverflowError",
            _ => root_status == Some("idle"),
        };
        if ends_work {
            decide(wake, false);
            settle(&held.settled);
        }
    }

    /// `acceptEvent`. Callers hold `event_permit`. A root user message with no T3 turn starts a
    /// wake; its work stays held, with that of children no turn has claimed yet, until `startTurn`
    /// takes it.
    pub async fn accept_event(self: &Arc<Self>, event: &Value) -> EventResult {
        let owner = session_work_event_session_id(event).and_then(|session_id| {
            let owner = self.state().session_owner(&session_id).cloned()?;
            Some((owner, session_id))
        });
        let Some((owner, session_id)) = owner else {
            return self.route_event(event, None).await;
        };
        let is_root = session_id == owner.native_session_id;
        let kind = event_type(event);
        let root_status = (is_root && kind == "session.status")
            .then(|| str_field(&event["properties"]["status"], "type"))
            .flatten();
        let is_busy = matches!(root_status, Some("busy" | "retry"));
        let is_idle = root_status == Some("idle") || (is_root && kind == "session.idle");
        let user_message = user_message_id(event).filter(|_| is_root);
        let wake = lock(&owner.state).wake.clone();
        if let Some(wake) = &wake {
            let is_cancelling = {
                let mut held = lock(&wake.state);
                // A later execution buffered into the same wake is unsettled until its own idle.
                // Its new user message comes before busy, while prompt.ts may still be registering
                // it.
                let is_new_message = user_message.is_some_and(|id| {
                    !held
                        .events
                        .iter()
                        .any(|event| user_or_assistant_message_id(event) == Some(id))
                });
                if (is_busy || is_new_message) && *held.settled.borrow() {
                    held.settled = watch::Sender::new(false);
                }
                held.cancelling
            };
            if is_cancelling {
                if !is_root {
                    return self.route_event(event, None).await;
                }
                Self::hold_while_cancelling(wake, event, root_status);
                return Ok(());
            }
            let mut held = lock(&wake.state);
            if is_idle {
                settle(&held.settled);
            }
            // Idle before busy: nothing ran, so the held user message was only an update.
            if !held.offered && is_root && (is_idle || kind == "session.error") {
                drop(held);
                decide(wake, false);
                lock(&owner.state).wake = None;
            } else if held.offered || is_root {
                held.events.push(event.clone());
                let is_first_work = !held.offered && is_busy;
                held.offered |= is_first_work;
                drop(held);
                if is_first_work {
                    decide(wake, true);
                    let thread = lock(&owner.state).provider_thread.clone();
                    if let Some(thread_id) = str_field(&thread, "appThreadId") {
                        self.offer_wake(&owner, wake, thread_id, id_of(&thread));
                    }
                }
                return Ok(());
            }
        }
        if let Some(message_id) = user_message
            && owner.parent_subagent.is_none()
            && !self.state().has_ended()
        {
            let mut fields = lock(&owner.state);
            if fields.active_turn.is_none()
                && fields.provider_thread["appThreadId"].is_string()
                && !fields.user_message_ids.iter().any(|id| id == message_id)
            {
                fields.user_message_ids.push(message_id.to_owned());
                fields.wake = Some(Arc::new(OpenCodeWake {
                    admission: watch::Sender::new(None),
                    state: std::sync::Mutex::new(OpenCodeWakeState {
                        events: vec![event.clone()],
                        offered: false,
                        cancelling: false,
                        settled: watch::Sender::new(false),
                    }),
                }));
                return Ok(());
            }
        }
        self.route_event(event, None).await
    }

    /// `handleEvent`.
    pub async fn handle_event(self: &Arc<Self>, event: Value) -> EventResult {
        (self.context.log_protocol_event)(OpenCodeProtocolLogEvent {
            direction: "incoming",
            message_kind: "notification",
            method: event_type(&event).to_owned(),
            payload: event.clone(),
        })
        .await;
        // A slow native call only delays events, as on main; Stop goes through lifecycle_permit.
        let _events = self.event_permit.lock().await;
        self.accept_event(&event).await
    }

    /// The session has nothing left to do: `session.status` idle and `session.idle`.
    async fn handle_idle(self: &Arc<Self>, session_id: &str) -> EventResult {
        let state = self.thread(session_id);
        let turn = state
            .as_ref()
            .and_then(|state| lock(&state.state).active_turn.clone());
        if let (Some(state), Some(turn)) = (state, turn) {
            let (prior_wake_settled, has_overflow, is_interrupted) = {
                let active = lock(&turn.state);
                (
                    active.prior_wake_settled.clone(),
                    active.context_overflow.is_some(),
                    active.interrupted,
                )
            };
            if let Some(prior) = prior_wake_settled {
                if has_overflow {
                    self.finalize_turn(&state, &turn, TerminalTurnStatus::Completed, None)
                        .await;
                } else {
                    settle(&prior);
                }
                return Ok(());
            }
            {
                let mut admission = lock(&turn.admission);
                if admission.pending {
                    advance_open_code_prompt_admission(
                        &mut admission,
                        OpenCodeAdmissionSignal::Idle,
                    );
                    return Ok(());
                }
            }
            if self.hold_for_queued_prompt(&state, &turn) {
                return Ok(());
            }
            let status = if is_interrupted {
                TerminalTurnStatus::Interrupted
            } else {
                TerminalTurnStatus::Completed
            };
            self.finalize_turn(&state, &turn, status, None).await;
        }
        self.settle_launched_subagents(session_id, None).await
    }

    /// A status change makes a status read that was under way stale.
    fn count_admission_status(&self, session_id: &str) {
        let turn = self
            .thread(session_id)
            .and_then(|state| lock(&state.state).active_turn.clone());
        if let Some(turn) = turn {
            let mut active = lock(&turn.state);
            if lock(&turn.admission).pending {
                active.admission_status_sequence += 1;
            }
        }
    }

    async fn handle_session_status(self: &Arc<Self>, event: &Value) -> EventResult {
        let properties = &event["properties"];
        let session_id = str_field(properties, "sessionID").unwrap_or_default();
        let status = str_field(&properties["status"], "type").unwrap_or_default();
        let is_registered = {
            let mut session = self.state();
            session.unstarted_session_ids.remove(session_id);
            match status {
                "busy" | "retry" if session.session_owner(session_id).is_some() => {
                    session.busy_session_ids.insert(session_id.to_owned());
                }
                "idle" => {
                    session.busy_session_ids.remove(session_id);
                }
                _ => {}
            }
            session.thread(session_id).cloned()
        };
        let Some(state) = is_registered else {
            return Ok(());
        };
        self.count_admission_status(session_id);
        match status {
            "busy" => {
                self.update_provider_thread(&state, json!({ "status": "active" }));
                Ok(())
            }
            "retry" => {
                // On its own line: in the `if let` the lock lasts for the whole block, which
                // takes it again.
                let turn = lock(&state.state).active_turn.clone();
                if let Some(turn) = turn {
                    self.update_provider_thread(&state, json!({ "status": "active" }));
                    self.update_retry(&state, &turn, &properties["status"]);
                }
                Ok(())
            }
            "idle" => self.handle_idle(session_id).await,
            _ => Ok(()),
        }
    }

    async fn handle_session_error(&self, event: &Value) {
        let properties = &event["properties"];
        let session_id = str_field(properties, "sessionID");
        let error = &properties["error"];
        let message = open_code_error_message(self.context.flavor.text.name, event);
        let state = session_id.and_then(|session_id| self.thread(session_id));
        let failed_turn = state
            .as_ref()
            .and_then(|state| lock(&state.state).active_turn.clone());
        if let Some(turn) = &failed_turn {
            if let Some(on_session_error) = &self.context.flavor.on_session_error {
                on_session_error(&message, &turn.model_selection.model);
            }
            if error["name"] == "ContextOverflowError" {
                // OpenCode stays busy and auto-compacts; the turn fails only if it idles
                // uncompacted.
                let failure = make_provider_failure(&ProviderFailureInput {
                    message: Some(&message),
                    code: Some("ContextOverflowError"),
                    class: Some(OrchestrationV2ProviderFailureClass::ProviderError),
                    ..ProviderFailureInput::default()
                });
                lock(&turn.state).context_overflow = serde_json::to_value(failure).ok();
                return;
            }
        }
        let is_aborted = is_message_aborted_error(event);
        if let Some(session_id) = session_id {
            let outcome = if is_aborted {
                TerminalTurnStatus::Interrupted
            } else {
                TerminalTurnStatus::Failed
            };
            self.state()
                .session_error_outcomes
                .insert(session_id.to_owned(), outcome);
        }
        let states = match session_id {
            None => self.threads(),
            Some(_) => state.into_iter().collect(),
        };
        let error_name = str_field(error, "name").unwrap_or_default();
        let status_code = error["data"]["statusCode"].as_f64();
        let is_usage_limit = if error_name == "APIError" {
            (status_code == Some(429.0) && !is_busy_service(error))
                || (status_code != Some(402.0) && is_usage_limit_message(&message))
        } else {
            error_name == "UnknownError" && is_usage_limit_message(&message)
        };
        let reset_at = is_usage_limit
            .then(|| explicit_reset_at(&message))
            .flatten();
        let failure = make_provider_failure(&ProviderFailureInput {
            message: Some(&message),
            code: str_field(error, "name"),
            class: Some(if is_usage_limit {
                OrchestrationV2ProviderFailureClass::UsageLimit
            } else {
                OrchestrationV2ProviderFailureClass::ProviderError
            }),
            reset_at: reset_at.as_deref(),
            ..ProviderFailureInput::default()
        });
        let concerns_root =
            session_id.is_none() || states.iter().any(|state| state.parent_subagent.is_none());
        if !is_aborted && concerns_root {
            self.update_provider_session("error", Some(&failure.message));
        }
        for state in states {
            let turn = lock(&state.state).active_turn.clone();
            let Some(turn) = turn else {
                continue;
            };
            let is_interrupted = lock(&turn.state).interrupted;
            let terminal = OpenCodeTurnTerminal {
                failure: failure.clone(),
                thread_disposition: if session_id.is_none() {
                    ThreadDisposition::Broken
                } else {
                    ThreadDisposition::Reusable
                },
            };
            self.finalize_turn(
                &state,
                &turn,
                terminal_status_for_error(event, is_interrupted),
                Some(terminal),
            )
            .await;
        }
    }

    pub(super) fn emit_retry(
        &self,
        state: &OpenCodeThreadState,
        turn: &ActiveOpenCodeTurn,
        status: RetryTurnItemStatus,
        failure: Option<&OrchestrationV2ProviderFailure>,
    ) {
        let retry = lock(&turn.state).retry.clone();
        let Some(retry) = retry else {
            return;
        };
        let updated_at = now_iso();
        let provider_turn_id = turn.provider_turn_id.clone();
        let provider_thread_id = provider_thread_id(state);
        let item = make_provider_retry_turn_item(&ProviderRetryTurnItemInput {
            id: None,
            driver: &self.driver,
            thread_id: &turn.thread_id,
            run_id: turn.run_id.as_deref(),
            node_id: Some(&turn.root_node_id),
            provider_thread_id: &provider_thread_id,
            provider_turn_id: &provider_turn_id,
            item_ordinal: u64::try_from(item_ordinal(
                turn,
                &format!("terminal-failure:{provider_turn_id}"),
            ))
            .unwrap_or_default(),
            failure: failure.unwrap_or(&retry.failure),
            retry: &retry.retry,
            status,
            started_at: &retry.started_at,
            updated_at: &updated_at,
        });
        self.events.turn_item(item);
    }

    pub(super) fn update_retry(
        &self,
        state: &OpenCodeThreadState,
        turn: &ActiveOpenCodeTurn,
        status: &Value,
    ) {
        let now = now_iso();
        let (failure, retry_delay_ms) = open_code_retry_failure(status, now_epoch_millis());
        let retry = OrchestrationV2ProviderRetry {
            attempt: retry_attempt(status),
            max_attempts: None,
            retry_delay_ms: Some(retry_delay_ms),
        };
        {
            let mut active = lock(&turn.state);
            let previous = active.retry.take();
            let started_at = previous
                .as_ref()
                .map(|retry| retry.started_at.clone())
                .unwrap_or(now);
            let failure =
                with_retry_reset_at(&failure, previous.as_ref().map(|retry| &retry.failure));
            active.retry = Some(ActiveOpenCodeRetry {
                retry,
                failure,
                started_at,
            });
        }
        self.emit_retry(state, turn, RetryTurnItemStatus::Running, None);
    }

    pub(super) fn settle_retry(&self, state: &OpenCodeThreadState, turn: &ActiveOpenCodeTurn) {
        if lock(&turn.state).retry.is_none() {
            return;
        }
        self.emit_retry(state, turn, RetryTurnItemStatus::Completed, None);
        lock(&turn.state).retry = None;
    }

    fn settle_replied_request(&self, event: &Value, status: &str) {
        let request_id = str_field(&event["properties"], "requestID").unwrap_or_default();
        self.state().remember_settled_request(request_id);
        self.resolve_runtime_request(request_id, status);
    }

    fn handle_session_info(&self, event: &Value) {
        let info = &event["properties"]["info"];
        let Some(parent_id) = str_field(info, "parentID") else {
            return;
        };
        let session_id = id_of(info);
        let mut session = self.state();
        if event_type(event) == "session.created" {
            session.unstarted_session_ids.insert(session_id.to_owned());
        }
        if session.thread(session_id).is_none()
            && let Some(owner) = session.session_owner(parent_id).cloned()
        {
            session
                .related_session_owners
                .insert(session_id.to_owned(), owner);
        }
    }

    /// `routeEvent`.
    pub async fn route_event(
        self: &Arc<Self>,
        event: &Value,
        historical_root_session_id: Option<&str>,
    ) -> EventResult {
        let kind = event_type(event);
        let is_historical_root = historical_root_session_id.is_some()
            && session_work_event_session_id(event).as_deref() == historical_root_session_id;
        // A foreground prompt inherits held output, but has not submitted its own native work yet.
        if is_historical_root && matches!(kind, "session.status" | "session.idle" | "session.error")
        {
            return Ok(());
        }
        let properties = &event["properties"];
        let session_id = str_field(properties, "sessionID").unwrap_or_default();
        let active = || {
            let state = self.thread(session_id)?;
            let turn = lock(&state.state).active_turn.clone()?;
            Some((state, turn))
        };
        match kind {
            "server.connected" => {
                let has_connected = std::mem::replace(&mut self.state().has_connected, true);
                if has_connected {
                    for state in self.threads() {
                        if let Some(turn) = &lock(&state.state).active_turn {
                            lock(&turn.state).usage.complete = false;
                        }
                    }
                }
            }
            "message.updated" => {
                self.handle_message_updated(event).await?;
                self.handle_assistant_completed(event, !is_historical_root);
            }
            "session.compacted" => {
                if let Some((state, turn)) = active() {
                    lock(&turn.state).context_overflow = None;
                    self.emit_compaction_item(&state, &turn);
                }
            }
            "message.part.updated" => self.handle_part_updated(event).await?,
            "message.part.delta" => self.handle_part_delta(event),
            "todo.updated" => {
                if let Some((state, turn)) = active() {
                    self.emit_todo(&state, &turn, &properties["todos"]);
                }
            }
            "permission.asked" => {
                let request = OpenCodeNativeRequest::Permission(properties.clone());
                self.route_runtime_request(id_of(properties), session_id, request)
                    .await;
            }
            "question.asked" => {
                let request = OpenCodeNativeRequest::Question(properties.clone());
                self.route_runtime_request(id_of(properties), session_id, request)
                    .await;
            }
            "permission.replied" | "question.replied" => {
                self.settle_replied_request(event, "resolved");
            }
            "question.rejected" => self.settle_replied_request(event, "cancelled"),
            "session.created" | "session.updated" => self.handle_session_info(event),
            "session.deleted" => {
                let deleted = id_of(&properties["info"]);
                {
                    let mut session = self.state();
                    session.related_session_owners.remove(deleted);
                    session.busy_session_ids.remove(deleted);
                    session.unstarted_session_ids.remove(deleted);
                }
                self.settle_launched_subagents(deleted, Some(TerminalTurnStatus::Interrupted))
                    .await?;
            }
            "session.status" => self.handle_session_status(event).await?,
            "session.idle" => {
                {
                    let mut session = self.state();
                    session.busy_session_ids.remove(session_id);
                    session.unstarted_session_ids.remove(session_id);
                }
                self.count_admission_status(session_id);
                self.handle_idle(session_id).await?;
            }
            "session.error" => self.handle_session_error(event).await,
            _ => {}
        }
        Ok(())
    }
}

/// `Deferred.succeed(wake.admission, running)`; the first decision stays.
fn decide(wake: &OpenCodeWake, is_running: bool) {
    wake.admission.send_if_modified(|decision| {
        let is_first = decision.is_none();
        decision.get_or_insert(is_running);
        is_first
    });
}

/// The message a held `message.updated` event is about.
fn user_or_assistant_message_id(event: &Value) -> Option<&str> {
    (event_type(event) == "message.updated").then(|| id_of(&event["properties"]["info"]))
}

/// The user messages of `session_id` among the events a wake held.
pub fn held_prompt_ids(events: &[Value], session_id: &str) -> HashSet<String> {
    events
        .iter()
        .filter(|event| event["properties"]["sessionID"] == session_id)
        .filter_map(user_message_id)
        .map(str::to_owned)
        .collect()
}

const BUSY_SERVICE_ERRORS: [&str; 4] = [
    "server_error",
    "overloaded_error",
    "server_is_overloaded",
    "resource_exhausted",
];

/// Gateways can answer an overload or capacity refusal with HTTP 429, which OpenCode reports as an
/// `APIError`. Its response body or message tells that apart from a spent quota.
fn is_busy_service(error: &Value) -> bool {
    let data = &error["data"];
    let body = data
        .get("responseBody")
        .and_then(Value::as_str)
        .or_else(|| data["response"]["body"].as_str())
        .or_else(|| data["body"].as_str());
    let reasons: Vec<String> = body
        .and_then(|body| serde_json::from_str::<Value>(body).ok())
        .map(|body| {
            let error = &body["error"];
            ["type", "code"]
                .into_iter()
                .filter_map(|key| error.get(key).and_then(Value::as_str))
                .map(str::to_lowercase)
                .collect()
        })
        .unwrap_or_default();
    if reasons
        .iter()
        .any(|reason| BUSY_SERVICE_ERRORS.contains(&reason.as_str()))
        && !reasons
            .iter()
            .any(|reason| reason.contains("limit") || reason.contains("quota"))
    {
        return true;
    }
    let message = data
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_lowercase();
    (message.contains("overloaded")
        || message.contains("resource exhausted")
        || message.contains("resource_exhausted"))
        && !message.contains("limit")
        && !message.contains("quota")
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn message_updated(session_id: &str, message_id: &str, role: &str) -> Value {
        json!({
            "type": "message.updated",
            "properties": { "sessionID": session_id, "info": { "id": message_id, "role": role } },
        })
    }

    #[test]
    fn keeps_the_first_decision_about_a_wake() {
        let wake = OpenCodeWake {
            admission: watch::Sender::new(None),
            state: std::sync::Mutex::new(OpenCodeWakeState {
                events: Vec::new(),
                offered: false,
                cancelling: false,
                settled: watch::Sender::new(false),
            }),
        };
        decide(&wake, true);
        decide(&wake, false);
        assert_eq!(*wake.admission.borrow(), Some(true));
    }

    #[test]
    fn finds_the_prompts_a_wake_held() {
        let events = [
            message_updated("ses_1", "msg_1", "user"),
            message_updated("ses_1", "msg_2", "assistant"),
            message_updated("ses_2", "msg_3", "user"),
        ];
        assert_eq!(
            held_prompt_ids(&events, "ses_1"),
            HashSet::from(["msg_1".to_owned()])
        );
    }
}
