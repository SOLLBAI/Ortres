//! Port of `packages/provider-pi/src/server/adapter.ts` lines 3427–4212 (#2608): the session
//! runtime.

use std::sync::Arc;

use futures::FutureExt;
use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::decode_session_line::{
    PiForkBoundary, boundary_file, fork_turn, pi_fork_boundary, pi_fork_entry, pi_thread_snapshot,
    rollback_boundary, turn_session_file,
};
use super::{
    ActivePiTurn, ActivePiTurnFields, PI_INHERIT_MODEL_SLUG, PendingCompactResponse, PiFailure,
    PiGate, PiPromptMethod, PiSession, PiThreadState, PumpEvent, TerminateOnDrop, epoch_ms, lock,
    native_thread_id, now_iso, patched, text_at,
};
use crate::adapter_event::{
    NodeUpdated, ProviderAdapterV2Event, ProviderTurnUpdated, RuntimeRequestUpdated,
    TurnItemUpdated,
};
use crate::claude_result_failure::iso_from_epoch_ms;
use crate::provider_acp::server_adapter::can_report_background_work::LiveValue;
use crate::provider_adapter_error::{ProviderAdapterFailureReason, ProviderAdapterV2Error};
use crate::provider_adapter_input::{
    OrchestrationV2Actor, OrchestrationV2CreationSource, ProviderAdapterV2EnsureThreadInput,
    ProviderAdapterV2InterruptInput, ProviderAdapterV2RuntimeRequestResponseInput,
    ProviderAdapterV2SteerInput, ProviderAdapterV2TurnInput, ProviderApprovalDecision,
};
use crate::provider_core::server_app_context::{AppContextEntry, trusted_app_context_instructions};
use crate::provider_core::server_id_allocator::derive;
use crate::provider_core::server_provider_adapter::{
    ProviderAdapterV2EventStream, ProviderAdapterV2ForkThreadInput,
    ProviderAdapterV2HasPendingBackgroundWorkForThreadOptions,
    ProviderAdapterV2ReadThreadSnapshotInput, ProviderAdapterV2ResumeThreadInput,
    ProviderAdapterV2RollbackTarget, ProviderAdapterV2RollbackThreadInput,
    ProviderAdapterV2SessionRuntime, ProviderAdapterV2ThreadSnapshot,
};
use crate::provider_options::ModelSelection;
use crate::server_adapter_extension_ui::pi_ui_response;
use crate::server_adapter_prompt_resolution::{
    PiCompactCommand, PiPromptPayload, PiPromptSend, PiPromptSendKind, compact_rpc_record,
    parse_pi_compact_command, prompt_may_be_command_only, prompt_rpc_record,
    synthetic_native_turn_id,
};
use crate::server_adapter_tool_output::content_text;
use crate::server_rpc::{pi_record_field, pi_record_number, pi_record_string};

/// The largest time value a JavaScript `Date` holds.
const MAX_DATE_MS: f64 = 8.64e15;

/// What a turn sends to Pi first.
enum FirstRecord {
    Compact(PiCompactCommand),
    Prompt(PiPromptPayload),
    /// A provider continuation takes over work Pi already does.
    Nothing,
}

/// Takes `rollbackBarrier` away again, however the rollback ends.
struct RollbackBarrier {
    session: Arc<PiSession>,
    barrier: Arc<PiGate>,
}

impl Drop for RollbackBarrier {
    fn drop(&mut self) {
        let mut state = self.session.state();
        let is_current = state
            .rollback_barrier
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &self.barrier));
        if is_current {
            state.rollback_barrier = None;
        }
    }
}

/// `runtime`.
pub struct PiRuntime {
    session: Arc<PiSession>,
    provider_session: LiveValue<Value>,
}

/// Builds the runtime of an opened session and starts its event pump.
pub fn start_pi_runtime(session: Arc<PiSession>) -> Arc<dyn ProviderAdapterV2SessionRuntime> {
    session.start_event_pump();
    #[cfg(test)]
    super::fake_pi::remember_session(&session);
    Arc::new(PiRuntime {
        session,
        provider_session: LiveValue::new(),
    })
}

impl Drop for PiRuntime {
    fn drop(&mut self) {
        let session = Arc::clone(&self.session);
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move { session.release().await });
        }
    }
}

impl PiSession {
    async fn start_turn(
        self: Arc<Self>,
        input: ProviderAdapterV2TurnInput,
    ) -> Result<(), PiFailure> {
        let state = self.thread_for_new_turn(&input).await?;
        let (turn, first) = self.prepare_turn(&state, input).boxed().await?;
        // Lock only install/send/start events; correlated setup must leave the pump free for
        // dialogs.
        loop {
            let installed = {
                let _permit = self.session_event_permit.lock().await;
                let installed = self.install_turn(&state, &turn, &first).boxed().await;
                if installed.is_err() && state.is_active(&turn) {
                    state.fields().active_turn = None;
                }
                installed?
            };
            let Some(pending_ack) = installed else {
                // Pi acks `prompt` only after slash-command expansion completes, and extension
                // commands may block on user dialogs indefinitely. Correlated responses therefore
                // return later through the event pump.
                return Ok(());
            };
            // The native event pump needs the permit to consume the actual ACK.
            pending_ack.wait().await?;
        }
    }

    async fn thread_for_new_turn(
        &self,
        input: &ProviderAdapterV2TurnInput,
    ) -> Result<Arc<PiThreadState>, PiFailure> {
        let (is_registering, is_rolling_back, thread) = {
            let state = self.state();
            (
                state.registration_in_progress,
                state.rollback_barrier.is_some(),
                state.thread_state.clone(),
            )
        };
        if is_registering {
            let detail = "Cannot start a Pi turn during registration";
            return Err(self.protocol_error(detail).into());
        }
        if is_rolling_back {
            let detail = "Cannot start a Pi turn during rollback";
            return Err(self.protocol_error(detail).into());
        }
        let Some(thread) = thread else {
            let detail = "Pi session has no registered thread";
            return Err(self.protocol_error(detail).into());
        };
        loop {
            if thread.active_turn().is_some() {
                let id = text_at(&input.provider_thread, "id");
                return Err(PiFailure::Adapter(ProviderAdapterV2Error::Protocol {
                    driver: self.driver.clone(),
                    detail: format!("Pi provider thread {id} already has an active turn"),
                    reason: Some(ProviderAdapterFailureReason::PreviousTurnActive),
                    payload: None,
                    cause: None,
                }));
            }
            let (is_over, drained) = {
                let state = self.state();
                (
                    state.closed || state.stop_requested,
                    state.pending_prompt_responses_drained.clone(),
                )
            };
            if is_over {
                let detail = "Cannot start a Pi turn after session closure";
                return Err(self.protocol_error(detail).into());
            }
            let Some(drained) = drained else {
                break;
            };
            drained.wait().await?;
        }
        if !thread.is_live_session_of(native_thread_id(&input.provider_thread)) {
            let detail = "Pi turn requested for a different native session";
            return Err(self.protocol_error(detail).into());
        }
        Ok(thread)
    }

    async fn prepare_turn(
        self: &Arc<Self>,
        state: &PiThreadState,
        input: ProviderAdapterV2TurnInput,
    ) -> Result<(Arc<ActivePiTurn>, FirstRecord), PiFailure> {
        // Fork adoption uses the orchestrator-allocated row; preserve that identity in later
        // updates.
        let is_continuation = is_continuation(&input);
        if !is_continuation {
            self.apply_selection(&input.model_selection).await?;
            let context: Option<Vec<AppContextEntry>> = input.app_context.as_ref().map(|entries| {
                let entries = entries.iter().cloned();
                entries
                    .map(|entry| AppContextEntry {
                        key: entry.key,
                        text: entry.text,
                        trusted: entry.trusted,
                    })
                    .collect()
            });
            let instructions = trusted_app_context_instructions(context.as_deref());
            self.apply_agent_instructions(&instructions).await?;
        }
        let title = text_at(&input.app_thread, "title");
        let is_named = self.state().applied_session_name.as_deref() == Some(title.as_str());
        if !is_named {
            let request = json!({ "type": "set_session_name", "name": title });
            if self.request(request).await.is_ok() {
                self.state().applied_session_name = Some(title);
            }
        }
        // Resolve attachments before turn installation so failures cannot strand activeTurn.
        // Inject instructions through before_agent_start; wrapping user text breaks slash-command
        // expansion.
        let first = if is_continuation {
            FirstRecord::Nothing
        } else if let Some(command) = parse_pi_compact_command(&input.message.text) {
            FirstRecord::Compact(command)
        } else {
            let message = &input.message;
            let payload = self.resolve_prompt_payload(&message.text, &message.attachments);
            FirstRecord::Prompt(payload.await?)
        };
        let turn = self.new_turn(&state.provider_thread(), input, &first);
        Ok((turn, first))
    }

    fn new_turn(
        &self,
        live_thread: &Value,
        input: ProviderAdapterV2TurnInput,
        first: &FirstRecord,
    ) -> Arc<ActivePiTurn> {
        let started_at = now_iso();
        let native_turn_id =
            synthetic_native_turn_id(&text_at(live_thread, "id"), &input.attempt_id);
        let mut provider_turn = json!({
            "id": derive::provider_turn(&self.driver, &native_turn_id),
            "providerThreadId": input.provider_thread["id"],
            "nodeId": input.root_node_id,
            "runAttemptId": input.attempt_id,
            "nativeTurnRef": self.weak_provider_ref(&native_turn_id),
            "ordinal": input.provider_turn_ordinal,
            "status": "running",
            "startedAt": started_at,
            "completedAt": null,
        });
        let native_thread_ref = &live_thread["nativeThreadRef"];
        if !native_thread_ref.is_null() {
            let native_thread_ref = json!({ "nativeThreadRef": native_thread_ref });
            provider_turn = patched(provider_turn, native_thread_ref);
        }
        let (compact, message) = match first {
            FirstRecord::Compact(command) => (Some(command), None),
            FirstRecord::Prompt(payload) => (None, Some(payload.message.as_str())),
            FirstRecord::Nothing => (None, None),
        };
        let fields = ActivePiTurnFields {
            next_item_ordinal: input.provider_turn_ordinal * 100 + 1,
            prompt_may_be_command_only: prompt_may_be_command_only(compact, message),
            manual_compact_in_flight: compact.is_some(),
            ..ActivePiTurnFields::default()
        };
        Arc::new(ActivePiTurn {
            turn_input: input,
            provider_turn,
            started_at,
            fields: std::sync::Mutex::new(fields),
        })
    }

    /// Installs the turn and sends its first record; the caller holds the event permit. Returns the
    /// gate of earlier prompts instead when Pi has not answered them yet.
    async fn install_turn(
        self: &Arc<Self>,
        state: &Arc<PiThreadState>,
        turn: &Arc<ActivePiTurn>,
        first: &FirstRecord,
    ) -> Result<Option<Arc<PiGate>>, PiFailure> {
        let input = &turn.turn_input;
        let (is_available, drained, wake) = {
            let session = self.state();
            (
                !session.registration_in_progress
                    && !session.closed
                    && !session.stop_requested
                    && session.rollback_barrier.is_none(),
                session.pending_prompt_responses_drained.clone(),
                session.pending_wake.clone(),
            )
        };
        if !is_available
            || !self.is_thread_state(state)
            || state.active_turn().is_some()
            || !state.is_live_session_of(native_thread_id(&input.provider_thread))
        {
            let detail = "Pi turn ownership changed before it could start";
            return Err(self.protocol_error(detail).into());
        }
        if drained.is_some() {
            return Ok(drained);
        }
        let wake = wake.filter(|wake| Arc::ptr_eq(&wake.state, state));
        if wake.is_some() && state.app_thread_id().as_deref() != Some(input.thread_id.as_str()) {
            let detail = "Pi native wake belongs to a different app thread";
            return Err(self.protocol_error(detail).into());
        }
        let is_continuation = is_continuation(input);
        self.state().pending_wake = None;
        {
            let mut fields = state.fields();
            let live = json!({ "nativeThreadRef": fields.provider_thread["nativeThreadRef"] });
            fields.provider_thread = patched(input.provider_thread.clone(), live);
            fields.active_turn = Some(Arc::clone(turn));
        }
        turn.fields().adopted_wake = wake.is_some() && !is_continuation;
        self.send_first_record(turn, first).await?;
        self.emit(ProviderAdapterV2Event::ProviderTurnUpdated(
            ProviderTurnUpdated {
                driver: self.driver.clone(),
                thread_id: Some(input.thread_id.clone()),
                provider_turn: turn.provider_turn.clone(),
                retained_runtime_request_ids: None,
            },
        ));
        let first_run_ordinal = match &state.fields().provider_thread["firstRunOrdinal"] {
            Value::Null => json!(input.run_ordinal),
            ordinal => ordinal.clone(),
        };
        let active = json!({
            "status": "active",
            "firstRunOrdinal": first_run_ordinal,
            "lastRunOrdinal": input.run_ordinal,
        });
        self.update_provider_thread(state, active, None);
        self.update_provider_session("running", None);
        if let Some(wake) = wake {
            let events = std::mem::take(&mut *lock(&wake.events));
            for event in events {
                if !is_continuation && event["type"] == "agent_settled" {
                    let mut fields = turn.fields();
                    fields.native_aborted = event["aborted"] == true;
                    fields.settle_when_idle = true;
                    continue;
                }
                self.handle_session_event(PumpEvent::Native(event)).await?;
            }
        } else if is_continuation {
            self.finalize_turn(state, true).await;
        }
        let has_errors = !self.state().out_of_turn_extension_errors.is_empty();
        if has_errors {
            self.offer_to_pump(PumpEvent::FlushExtensionErrors);
        }
        Ok(None)
    }

    async fn send_first_record(
        &self,
        turn: &ActivePiTurn,
        first: &FirstRecord,
    ) -> Result<(), PiFailure> {
        let provider_turn_id = turn.provider_turn_id().to_owned();
        let kind = PiPromptSendKind::TurnStart;
        match first {
            FirstRecord::Compact(command) => {
                self.send_compact(provider_turn_id, kind, command).await
            }
            FirstRecord::Prompt(payload) => {
                self.send_prompt(PiPromptSend {
                    provider_turn_id,
                    kind,
                    record: prompt_rpc_record(payload),
                    message_id: None,
                })
                .await
            }
            FirstRecord::Nothing => Ok(()),
        }
    }

    async fn send_compact(
        &self,
        provider_turn_id: String,
        kind: PiPromptSendKind,
        command: &PiCompactCommand,
    ) -> Result<(), PiFailure> {
        self.connection().send(&compact_rpc_record(command)).await?;
        self.state()
            .pending_compact_responses
            .push_back(PendingCompactResponse {
                provider_turn_id,
                kind,
            });
        Ok(())
    }

    fn turn_is_not_active(&self, provider_turn_id: &str) -> PiFailure {
        self.protocol_error(format!("Pi turn {provider_turn_id} is not active"))
            .into()
    }

    async fn steer_turn(
        self: Arc<Self>,
        input: ProviderAdapterV2SteerInput,
    ) -> Result<(), PiFailure> {
        let turn = self
            .active_turn()
            .filter(|turn| turn.provider_turn_id() == input.provider_turn_id)
            .ok_or_else(|| self.turn_is_not_active(&input.provider_turn_id))?;
        let message = &input.message;
        let steer = match parse_pi_compact_command(&message.text) {
            Some(command) => FirstRecord::Compact(command),
            None => {
                let payload = self.resolve_prompt_payload(&message.text, &message.attachments);
                FirstRecord::Prompt(payload.await?)
            }
        };
        // prompt with steer atomically queues or starts; fire-and-forget under the permit avoids
        // dialog deadlocks. /compact uses its RPC, which aborts the agent first.
        let _permit = self.session_event_permit.lock().await;
        let is_active = self
            .active_turn()
            .is_some_and(|active| Arc::ptr_eq(&active, &turn));
        if !is_active {
            return Err(self.turn_is_not_active(&input.provider_turn_id));
        }
        let provider_turn_id = turn.provider_turn_id().to_owned();
        let kind = PiPromptSendKind::Steer;
        match &steer {
            FirstRecord::Compact(command) => {
                turn.fields().manual_compact_in_flight = true;
                self.send_compact(provider_turn_id, kind, command).await?;
            }
            FirstRecord::Prompt(payload) => {
                self.send_prompt(PiPromptSend {
                    provider_turn_id,
                    kind,
                    record: prompt_rpc_record(payload),
                    message_id: Some(message.message_id.clone()),
                })
                .await?;
            }
            FirstRecord::Nothing => {}
        }
        turn.fields().settle_probe_generation += 1;
        Ok(())
    }

    async fn interrupt_turn(
        self: Arc<Self>,
        input: ProviderAdapterV2InterruptInput,
    ) -> Result<(), PiFailure> {
        let restart = input.request_runtime_restart == Some(true);
        let turn = self.active_turn();
        if turn.is_none() && restart {
            let wake = self.state().pending_wake.clone();
            if let Some(wake) = wake {
                let _permit = self.session_event_permit.lock().await;
                self.stop_pending_wake(&wake).await;
            }
            return Ok(());
        }
        let turn = turn
            .filter(|turn| turn.provider_turn_id() == input.provider_turn_id)
            .ok_or_else(|| self.turn_is_not_active(&input.provider_turn_id))?;
        let (settle_when_idle, is_compacting) = {
            let mut fields = turn.fields();
            fields.interrupted = true;
            (
                fields.settle_when_idle,
                fields.active_compaction.is_some() || fields.manual_compact_in_flight,
            )
        };
        let abort = json!({ "type": "abort" });
        let native_compacting = self.state().native_compacting;
        if restart || settle_when_idle || is_compacting || native_compacting {
            // Generic abort misses manual compaction; terminate so Stop covers /compact and
            // recovery.
            self.state().stop_requested = true;
            if restart && !settle_when_idle {
                self.clear_native_queue(&turn).await;
                let timeout = self.services.timeouts.short_request;
                let _ = self.request_within(abort, timeout).await;
            }
            self.stop_with_turn(&turn).boxed().await;
            return Ok(());
        }
        self.clear_native_queue(&turn).await;
        if let Err(error) = self.request(abort).await {
            turn.fields().interrupted = false;
            return Err(error);
        }
        Ok(())
    }

    /// Captures session identity and rollback refs while Pi can still answer; serialized with
    /// settlement.
    async fn stop_with_turn(self: &Arc<Self>, turn: &Arc<ActivePiTurn>) {
        let _permit = self.session_event_permit.lock().await;
        let owner = self.thread_state().filter(|state| state.is_active(turn));
        if let Some(state) = owner {
            // Probes answered before Stop may carry a session file the extension already left.
            turn.fields().settle_probe_generation += 1;
            let timeout = self.services.timeouts.short_request;
            let live_state = self
                .request_within(json!({ "type": "get_state" }), timeout)
                .await
                .unwrap_or_default();
            self.adopt_live_session_file(&state, &live_state);
            let is_captured = turn.fields().stop_tree_refs.is_some();
            if !is_captured {
                let refs = self.capture_turn_tree_refs(timeout).await;
                turn.fields().stop_tree_refs = Some(refs);
            }
        }
        self.connection().terminate().await;
    }

    async fn respond_to_runtime_request(
        self: Arc<Self>,
        input: ProviderAdapterV2RuntimeRequestResponseInput,
    ) -> Result<(), PiFailure> {
        let _permit = self.session_event_permit.lock().await;
        let request_id = &input.request_id;
        let forget = || {
            let mut state = self.state();
            state.pending_prompts.retain(|(id, _)| id != request_id);
        };
        let pending = {
            let state = self.state();
            let mut prompts = state.pending_prompts.iter();
            prompts
                .find(|(id, _)| id == request_id)
                .map(|(_, pending)| Arc::clone(pending))
        };
        let Some(pending) = pending else {
            let detail = format!("No pending Pi extension request {request_id}");
            return Err(self.protocol_error(detail).into());
        };
        if pending
            .expires_at
            .is_some_and(|expires_at| epoch_ms() >= expires_at)
        {
            forget();
            self.cancel_prompt(&pending, &now_iso()).await;
            let detail = format!("Pi extension request {request_id} has expired");
            return Err(self.protocol_error(detail).into());
        }
        let decision = input.decision.map(|decision| match decision {
            ProviderApprovalDecision::Accept => "accept",
            ProviderApprovalDecision::AcceptForSession => "acceptForSession",
            ProviderApprovalDecision::AcceptAlways => "acceptAlways",
            ProviderApprovalDecision::Decline => "decline",
            ProviderApprovalDecision::Cancel => "cancel",
        });
        let method = pending.method.as_str();
        let answers = input.answers.as_ref();
        let mut response = pi_ui_response(method, &pending.question_id, decision, answers);
        if let Some(route) = &pending.custom_answer_route
            && let Some(answer) = response["value"].as_str()
            && !answer.trim().is_empty()
            && !route.lines.iter().any(|line| line == answer)
        {
            {
                let mut state = self.state();
                let follow_ups = &mut state.custom_answer_follow_ups;
                let prefix = &route.follow_up_title_prefix;
                match follow_ups.iter_mut().find(|(known, _)| known == prefix) {
                    Some((_, answers)) => answers.push_back(answer.to_owned()),
                    None => follow_ups.push((prefix.clone(), [answer.to_owned()].into())),
                }
            }
            response = json!({ "value": route.sentinel });
        }
        let record = json!({ "type": "extension_ui_response", "id": pending.native_request_id });
        self.connection().send(&patched(record, response)).await?;
        forget();
        pending.stop_expiration();
        if pending.method == PiPromptMethod::Confirm && decision == Some("acceptForSession") {
            let approval_key = pending.approval_key.clone();
            self.state().session_approvals.insert(approval_key);
        }
        let resolved_at = now_iso();
        let runtime_request = {
            let mut request = lock(&pending.runtime_request);
            let resolved = json!({ "status": "resolved", "resolvedAt": resolved_at });
            *request = patched(request.clone(), resolved);
            request.clone()
        };
        self.emit(ProviderAdapterV2Event::RuntimeRequestUpdated(
            RuntimeRequestUpdated {
                driver: self.driver.clone(),
                thread_id: pending.node["threadId"].as_str().map(str::to_owned),
                runtime_request,
            },
        ));
        let completed = json!({ "status": "completed", "completedAt": resolved_at });
        self.emit(ProviderAdapterV2Event::NodeUpdated(NodeUpdated {
            driver: self.driver.clone(),
            node: patched(pending.node.clone(), completed.clone()),
        }));
        let turn_item = patched(pending.turn_item.clone(), completed);
        self.emit(ProviderAdapterV2Event::TurnItemUpdated(TurnItemUpdated {
            driver: self.driver.clone(),
            turn_item: patched(turn_item, json!({ "updatedAt": resolved_at })),
            session_scoped: None,
        }));
        Ok(())
    }

    async fn read_thread_snapshot(
        self: Arc<Self>,
        input: ProviderAdapterV2ReadThreadSnapshotInput,
    ) -> Result<ProviderAdapterV2ThreadSnapshot, PiFailure> {
        let wanted = native_thread_id(&input.provider_thread);
        let hosted = self.thread_state().zip(wanted).filter(|(state, wanted)| {
            native_thread_id(&state.fields().provider_thread) == Some(*wanted)
        });
        let Some((state, native_id)) = hosted else {
            let detail = "Pi snapshot requested for a thread this session does not host";
            return Err(self.protocol_error(detail).into());
        };
        // get_messages contains only the active branch; get_entries would leak abandoned branches
        // into handoffs.
        let data = self.request(json!({ "type": "get_messages" })).await?;
        let provider_thread = state.provider_thread();
        let thread_id = state
            .app_thread_id()
            .unwrap_or_else(|| self.input.thread_id.clone());
        let active = pi_record_field(&data, "messages").and_then(Value::as_array);
        let messages = active
            .into_iter()
            .flatten()
            .enumerate()
            .filter_map(|(index, message)| {
                let native_item_id = format!("{native_id}:snapshot-message:{index}");
                self.snapshot_message(message, &native_item_id, &thread_id, &provider_thread)
            })
            .collect();
        Ok(ProviderAdapterV2ThreadSnapshot {
            messages,
            ..pi_thread_snapshot(provider_thread)
        })
    }

    /// `None` for what is neither the user's nor the assistant's, and for a message without text.
    fn snapshot_message(
        &self,
        message: &Value,
        native_item_id: &str,
        thread_id: &str,
        provider_thread: &Value,
    ) -> Option<Value> {
        let role = pi_record_string(message, "role")?;
        let created_by = match role {
            "user" => "user",
            "assistant" => "agent",
            _ => return None,
        };
        let text = content_text(pi_record_field(message, "content").unwrap_or(&Value::Null));
        if text.is_empty() {
            return None;
        }
        let at = pi_record_number(message, "timestamp")
            .filter(|timestamp| timestamp.abs() <= MAX_DATE_MS)
            .map_or_else(
                || provider_thread["createdAt"].clone(),
                |timestamp| json!(iso_from_epoch_ms(timestamp as i64)),
            );
        Some(json!({
            "id": derive::message_from_provider_item(&self.driver, native_item_id),
            "threadId": thread_id,
            "runId": null,
            "nodeId": null,
            "role": role,
            "text": text,
            "attachments": [],
            "streaming": false,
            "createdBy": created_by,
            "creationSource": "provider",
            "createdAt": at,
            "updatedAt": at,
        }))
    }

    async fn rollback_thread(
        self: Arc<Self>,
        input: ProviderAdapterV2RollbackThreadInput,
    ) -> Result<ProviderAdapterV2ThreadSnapshot, PiFailure> {
        let state = self.thread_to_roll_back(&input.provider_thread).await?;
        let boundary = rollback_boundary(&input.target, &input.provider_thread_turns);
        let created_at = text_at(&input.provider_thread, "createdAt");
        let entries = self.request(json!({ "type": "get_entries" }));
        let Some(fork_entry_id) = pi_fork_entry(&boundary, &created_at, entries).await? else {
            return Ok(pi_thread_snapshot(state.provider_thread()));
        };
        let barrier = {
            let _permit = self.session_event_permit.lock().await;
            let has_turn = state.active_turn().is_some();
            let is_bound = self.is_thread_state(&state);
            let mut session = self.state();
            let is_available = session.rollback_barrier.is_none()
                && !session.registration_in_progress
                && session.pending_wake.is_none()
                && !session.closed
                && !session.stop_requested;
            (is_available && is_bound && !has_turn).then(|| {
                let barrier = PiGate::new();
                session.rollback_barrier = Some(Arc::clone(&barrier));
                barrier
            })
        };
        let Some(barrier) = barrier else {
            let detail = "Pi rollback ownership changed before its fork could start";
            return Err(self.protocol_error(detail).into());
        };
        let _in_progress = RollbackBarrier {
            session: Arc::clone(&self),
            barrier: Arc::clone(&barrier),
        };
        let interruption = TerminateOnDrop::new(self.connection());
        let rolled_back = self
            .fork_for_rollback(&state, &fork_entry_id, &barrier)
            .boxed()
            .await;
        interruption.finished();
        rolled_back
    }

    async fn thread_to_roll_back(
        self: &Arc<Self>,
        provider_thread: &Value,
    ) -> Result<Arc<PiThreadState>, PiFailure> {
        let (is_registering, is_unbound) = {
            let state = self.state();
            (state.registration_in_progress, state.thread_state.is_none())
        };
        if is_registering {
            let detail = "Cannot roll back a Pi thread during registration";
            return Err(self.protocol_error(detail).into());
        }
        // A fresh runtime (restart or idle release) must load the persisted session before forking.
        // Unpublished: the rollback service persists the returned snapshot.
        if is_unbound && native_thread_id(provider_thread).is_some() {
            let thread_id = provider_thread["appThreadId"].as_str();
            let input = self.thread_input(thread_id, provider_thread.clone());
            self.register_thread(input, false).await?;
        }
        let Some(state) = self.thread_state() else {
            let detail = "Pi session has no registered thread";
            return Err(self.protocol_error(detail).into());
        };
        if state.provider_thread_id() != text_at(provider_thread, "id") {
            let detail = "Pi rollback requested for a thread this session does not host";
            return Err(self.protocol_error(detail).into());
        }
        if state.active_turn().is_some() {
            let detail = "Cannot roll back while a Pi turn is active";
            return Err(self.protocol_error(detail).into());
        }
        let is_woken = self.state().pending_wake.is_some();
        if is_woken {
            let detail = "Cannot roll back while native Pi work awaits a turn";
            return Err(self.protocol_error(detail).into());
        }
        Ok(state)
    }

    /// `ensureThread`'s input for a stored thread, with the session's own selection and policy.
    fn thread_input(
        &self,
        thread_id: Option<&str>,
        existing_provider_thread: Value,
    ) -> ProviderAdapterV2EnsureThreadInput {
        ProviderAdapterV2EnsureThreadInput {
            thread_id: thread_id.unwrap_or(&self.input.thread_id).to_owned(),
            title: None,
            model_selection: self.input.model_selection.clone(),
            runtime_policy: self.input.runtime_policy.clone(),
            provider_session_id: None,
            existing_provider_thread: Some(existing_provider_thread),
            force_new_native_thread: None,
        }
    }

    async fn fork_for_rollback(
        self: &Arc<Self>,
        state: &Arc<PiThreadState>,
        entry_id: &str,
        barrier: &Arc<PiGate>,
    ) -> Result<ProviderAdapterV2ThreadSnapshot, PiFailure> {
        let fork = json!({ "type": "fork", "entryId": entry_id });
        let forked = self.lifecycle_request(fork).await?;
        if pi_record_field(&forked, "cancelled") == Some(&Value::Bool(true)) {
            let detail = "A Pi extension cancelled the session fork";
            return Err(self.protocol_error(detail).into());
        }
        let fork_state = match self.request(json!({ "type": "get_state" })).await {
            Ok(fork_state) => fork_state,
            Err(error) => {
                self.state().thread_state = None;
                return Err(error);
            }
        };
        let Some(session_file) = pi_record_string(&fork_state, "sessionFile") else {
            self.state().thread_state = None;
            let detail = "Pi fork did not return a persisted session file";
            return Err(self.protocol_error(detail).into());
        };
        let entries = self.request(json!({ "type": "get_entries" })).await.ok();
        let leaf_id = entries
            .as_ref()
            .and_then(|entries| pi_record_string(entries, "leafId"))
            .map(str::to_owned);
        // RPC responses bypass the pump; drain prior native events before replacing their binding.
        if !self.offer_to_pump(PumpEvent::RollbackBarrier(Arc::clone(barrier))) {
            let detail = "Pi transport closed during rollback";
            return Err(self.protocol_error(detail).into());
        }
        barrier.wait().await?;
        let _permit = self.session_event_permit.lock().await;
        let wake = self.state().pending_wake.clone();
        if let Some(wake) = wake {
            self.stop_pending_wake(&wake).await;
            let detail = "Native Pi work started while rollback was changing the session";
            return Err(self.protocol_error(detail).into());
        }
        let is_over = {
            let session = self.state();
            session.closed || session.stop_requested
        };
        if is_over || !self.is_thread_state(state) || state.active_turn().is_some() {
            let detail = "Pi rollback ownership changed during its fork";
            return Err(self.protocol_error(detail).into());
        }
        {
            let mut session = self.state();
            session.last_native_thread_id = Some(session_file.to_owned());
            session.applied_model = None;
            session.applied_thinking = None;
            session.applied_session_name = None;
            session.last_known_leaf.clone_from(&leaf_id);
            session.leaf_cursor_stale = entries.is_none();
        }
        let head = leaf_id.map(|leaf_id| self.provider_ref(&leaf_id));
        let moved = json!({
            "nativeThreadRef": self.provider_ref(session_file),
            "nativeConversationHeadRef": head,
        });
        self.update_provider_thread(state, moved, None);
        self.state().rollback_barrier = None;
        Ok(pi_thread_snapshot(state.provider_thread()))
    }

    async fn fork_thread(
        self: Arc<Self>,
        input: ProviderAdapterV2ForkThreadInput,
    ) -> Result<Value, PiFailure> {
        if self.active_turn().is_some() {
            let detail = "Cannot fork while a Pi turn is active";
            return Err(self.protocol_error(detail).into());
        }
        let source = &input.source_provider_thread;
        let Some(current_file) = native_thread_id(source) else {
            let detail = "Pi fork source has no session file";
            return Err(self.protocol_error(detail).into());
        };
        let source_turns: Vec<&Value> = input
            .source_provider_turns
            .iter()
            .flatten()
            .filter(|turn| turn["providerThreadId"] == source["id"])
            .collect();
        let target = input.provider_turn_id.as_ref().map(|target_id| {
            let mut turns = source_turns.iter();
            turns.find(|turn| turn["id"] == **target_id).copied()
        });
        if target == Some(None) {
            let detail = "Pi fork target turn is missing";
            return Err(self.protocol_error(detail).into());
        }
        let target = target.flatten();
        let target_file = turn_session_file(target);
        let boundary = match target {
            None => PiForkBoundary::Nothing,
            Some(target) => {
                let turns: Vec<_> = source_turns.iter().map(|turn| fork_turn(turn)).collect();
                pi_fork_boundary(Some(&fork_turn(target)), &turns, target_file.as_deref())
            }
        };
        let native_id = self
            .fork_from(source, current_file, target_file, &boundary)
            .await?;
        let now = now_iso();
        let mut forked_from = json!({ "providerThreadId": source["id"] });
        if let Some(target_id) = &input.provider_turn_id {
            forked_from = patched(forked_from, json!({ "providerTurnId": target_id }));
        }
        let forked = json!({
            "id": derive::provider_thread(&self.driver, None, &native_id),
            "appThreadId": input.target_thread_id,
            "providerSessionId": self.input.provider_session_id,
            "providerInstanceId": self.options.instance_id,
            "ownerNodeId": input.owner_node_id,
            "nativeThreadRef": self.provider_ref(&native_id),
            "nativeConversationHeadRef": null,
            "firstRunOrdinal": null,
            "lastRunOrdinal": null,
            "handoffIds": [],
            "pendingBackgroundTasks": [],
            "forkedFrom": forked_from,
            "createdAt": now,
            "updatedAt": now,
        });
        let forked = patched(source.clone(), forked);
        let mut thread = self.thread_input(Some(&input.target_thread_id), forked);
        if let Some(model_selection) = input.model_selection {
            thread.model_selection = model_selection;
        }
        if let Some(runtime_policy) = input.runtime_policy {
            thread.runtime_policy = runtime_policy;
        }
        self.register_thread(thread, false).await
    }

    async fn fork_from(
        &self,
        source: &Value,
        current_file: &str,
        target_file: Option<String>,
        boundary: &PiForkBoundary,
    ) -> Result<String, PiFailure> {
        let created_at = text_at(source, "createdAt");
        let boundary_file = boundary_file(boundary);
        let is_historical =
            matches!(boundary, PiForkBoundary::Entry { .. }) && boundary_file.is_none();
        let source_file = target_file
            .or(boundary_file)
            .unwrap_or_else(|| current_file.to_owned());
        let forked = self
            .fork_session_into_cwd(&source_file, boundary, &created_at)
            .await;
        let error = match forked {
            Err(PiFailure::Rpc(error)) => error,
            forked => return forked,
        };
        if is_historical
            && error.operation == "fork"
            && error.detail.as_deref() == Some("Invalid entry ID for forking")
            && let Some(file) = self
                .find_historical_fork_session(current_file, boundary)
                .await
        {
            return self
                .fork_session_into_cwd(&file, boundary, &created_at)
                .await;
        }
        Err(PiFailure::Rpc(error))
    }
}

/// The provider itself asked for this turn.
fn is_continuation(input: &ProviderAdapterV2TurnInput) -> bool {
    input.message.created_by == OrchestrationV2Actor::Agent
        && input.message.creation_source == OrchestrationV2CreationSource::Provider
}

impl ProviderAdapterV2SessionRuntime for PiRuntime {
    fn instance_id(&self) -> &str {
        &self.session.options.instance_id
    }

    fn driver(&self) -> &str {
        &self.session.driver
    }

    fn provider_session_id(&self) -> &str {
        &self.session.input.provider_session_id
    }

    fn provider_session(&self) -> Value {
        self.session.state().provider_session()
    }

    fn events(&self) -> ProviderAdapterV2EventStream {
        self.session.events.stream()
    }

    fn background_tasks_end_with_process(&self) -> Option<bool> {
        Some(true)
    }

    /// An async pi-subagents run dies with the Pi process, so the session stays loaded for it.
    fn has_pending_background_work(&self) -> Option<BoxFuture<'static, bool>> {
        let session = Arc::clone(&self.session);
        Some(Box::pin(async move {
            let state = session.state();
            state.pending_wake.is_some() || !state.pi_async_runs.is_empty()
        }))
    }

    fn has_pending_background_work_for_thread(
        &self,
        provider_thread: Value,
        options: Option<ProviderAdapterV2HasPendingBackgroundWorkForThreadOptions>,
    ) -> Option<BoxFuture<'static, bool>> {
        let session = Arc::clone(&self.session);
        let include_subagents =
            options.is_some_and(|options| options.include_subagents == Some(true));
        Some(Box::pin(async move {
            let id = text_at(&provider_thread, "id");
            let state = session.state();
            let is_woken = state
                .pending_wake
                .as_ref()
                .is_some_and(|wake| wake.state.provider_thread_id() == id);
            is_woken
                || (include_subagents
                    && state
                        .pi_async_runs
                        .values()
                        .any(|run| run.turn.provider_thread_id() == id))
        }))
    }

    fn get_model_context_window(
        &self,
        model_selection: &ModelSelection,
        _cwd: Option<&str>,
    ) -> Option<u64> {
        if model_selection.instance_id != self.session.options.instance_id {
            return None;
        }
        let state = self.session.state();
        let slug = if model_selection.model == PI_INHERIT_MODEL_SLUG {
            let baseline = state.baseline_model.as_ref()?;
            format!("{}/{}", baseline.provider, baseline.model_id)
        } else {
            model_selection.model.clone()
        };
        let window = state.model_context_windows.get(&slug)?;
        u64::try_from(*window).ok()
    }

    fn ensure_thread(
        &self,
        input: ProviderAdapterV2EnsureThreadInput,
    ) -> BoxFuture<'static, Result<Value, ProviderAdapterV2Error>> {
        let session = Arc::clone(&self.session);
        Box::pin(async move {
            let thread_id = input.thread_id.clone();
            let registered = session.register_thread(input, true).await;
            registered.map_err(|failure| ProviderAdapterV2Error::EnsureThread {
                driver: session.driver.clone(),
                thread_id,
                cause: Some(Box::new(failure.to_cause())),
            })
        })
    }

    fn resume_thread(
        &self,
        input: ProviderAdapterV2ResumeThreadInput,
    ) -> BoxFuture<'static, Result<Value, ProviderAdapterV2Error>> {
        let session = Arc::clone(&self.session);
        Box::pin(async move {
            let provider_thread_id = text_at(&input.provider_thread, "id");
            let app_thread_id = input.provider_thread["appThreadId"].as_str();
            let thread_id = input.thread_id.as_deref().or(app_thread_id);
            let mut thread = session.thread_input(thread_id, input.provider_thread.clone());
            if let Some(model_selection) = input.model_selection {
                thread.model_selection = model_selection;
            }
            if let Some(runtime_policy) = input.runtime_policy {
                thread.runtime_policy = runtime_policy;
            }
            let registered = session.register_thread(thread, true).await;
            registered.map_err(|failure| ProviderAdapterV2Error::ResumeThread {
                driver: session.driver.clone(),
                provider_session_id: session.input.provider_session_id.clone(),
                provider_thread_id,
                cause: Some(Box::new(failure.to_cause())),
            })
        })
    }

    fn compact_thread(
        &self,
        mut input: ProviderAdapterV2TurnInput,
    ) -> Option<BoxFuture<'static, Result<(), ProviderAdapterV2Error>>> {
        input.message.text = "/compact".to_owned();
        Some(self.start_turn(input))
    }

    fn start_turn(
        &self,
        input: ProviderAdapterV2TurnInput,
    ) -> BoxFuture<'static, Result<(), ProviderAdapterV2Error>> {
        let driver = self.session.driver.clone();
        let thread_id = input.thread_id.clone();
        let provider_thread_id = text_at(&input.provider_thread, "id");
        let run_id = input.run_id.clone();
        let started = Arc::clone(&self.session).start_turn(input);
        Box::pin(async move {
            started
                .await
                .map_err(|error| ProviderAdapterV2Error::TurnStart {
                    driver,
                    thread_id,
                    provider_thread_id,
                    run_id,
                    cause: Some(Box::new(error.to_cause())),
                    refused_before_prompt: None,
                })
        })
    }

    fn steer_turn(
        &self,
        input: ProviderAdapterV2SteerInput,
    ) -> BoxFuture<'static, Result<(), ProviderAdapterV2Error>> {
        let driver = self.session.driver.clone();
        let provider_thread_id = text_at(&input.provider_thread, "id");
        let provider_turn_id = input.provider_turn_id.clone();
        let steered = Arc::clone(&self.session).steer_turn(input);
        Box::pin(async move {
            steered
                .await
                .map_err(|failure| ProviderAdapterV2Error::SteerRun {
                    driver,
                    provider_thread_id,
                    provider_turn_id,
                    cause: Some(Box::new(failure.to_cause())),
                })
        })
    }

    fn interrupt_turn(
        &self,
        input: ProviderAdapterV2InterruptInput,
    ) -> BoxFuture<'static, Result<(), ProviderAdapterV2Error>> {
        let driver = self.session.driver.clone();
        let provider_thread_id = text_at(&input.provider_thread, "id");
        let provider_turn_id = input.provider_turn_id.clone();
        let interrupted = Arc::clone(&self.session).interrupt_turn(input);
        Box::pin(async move {
            interrupted
                .await
                .map_err(|failure| ProviderAdapterV2Error::Interrupt {
                    driver,
                    provider_thread_id,
                    provider_turn_id,
                    cause: Some(Box::new(failure.to_cause())),
                })
        })
    }

    fn respond_to_runtime_request(
        &self,
        input: ProviderAdapterV2RuntimeRequestResponseInput,
    ) -> BoxFuture<'static, Result<(), ProviderAdapterV2Error>> {
        let driver = self.session.driver.clone();
        let request_id = input.request_id.clone();
        let responded = Arc::clone(&self.session).respond_to_runtime_request(input);
        Box::pin(async move {
            responded
                .await
                .map_err(|failure| ProviderAdapterV2Error::RuntimeRequestResponse {
                    driver,
                    request_id,
                    cause: Some(Box::new(failure.to_cause())),
                })
        })
    }

    fn read_thread_snapshot(
        &self,
        input: ProviderAdapterV2ReadThreadSnapshotInput,
    ) -> BoxFuture<'static, Result<ProviderAdapterV2ThreadSnapshot, ProviderAdapterV2Error>> {
        let driver = self.session.driver.clone();
        let provider_thread_id = text_at(&input.provider_thread, "id");
        let read = Arc::clone(&self.session).read_thread_snapshot(input);
        Box::pin(async move {
            read.await
                .map_err(|failure| ProviderAdapterV2Error::ReadThreadSnapshot {
                    driver,
                    provider_thread_id,
                    cause: Some(Box::new(failure.to_cause())),
                })
        })
    }

    fn rollback_thread(
        &self,
        input: ProviderAdapterV2RollbackThreadInput,
    ) -> BoxFuture<'static, Result<ProviderAdapterV2ThreadSnapshot, ProviderAdapterV2Error>> {
        let driver = self.session.driver.clone();
        let provider_thread_id = text_at(&input.provider_thread, "id");
        let (ProviderAdapterV2RollbackTarget::ThreadStart { checkpoint_id, .. }
        | ProviderAdapterV2RollbackTarget::ProviderTurn { checkpoint_id, .. }) = &input.target;
        let checkpoint_id = Some(checkpoint_id.clone());
        let rolled_back = Arc::clone(&self.session).rollback_thread(input);
        Box::pin(async move {
            rolled_back
                .await
                .map_err(|failure| ProviderAdapterV2Error::RollbackThread {
                    driver,
                    provider_thread_id,
                    checkpoint_id,
                    cause: Some(Box::new(failure.to_cause())),
                })
        })
    }

    fn fork_thread(
        &self,
        input: ProviderAdapterV2ForkThreadInput,
    ) -> BoxFuture<'static, Result<Value, ProviderAdapterV2Error>> {
        let driver = self.session.driver.clone();
        let provider_thread_id = text_at(&input.source_provider_thread, "id");
        let forked = Arc::clone(&self.session).fork_thread(input);
        Box::pin(async move {
            forked
                .await
                .map_err(|failure| ProviderAdapterV2Error::ForkThread {
                    driver,
                    provider_thread_id,
                    cause: Some(Box::new(failure.to_cause())),
                })
        })
    }
}
