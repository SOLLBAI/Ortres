#![allow(dead_code, clippy::result_large_err)]

//! Port of `packages/provider-opencode/src/server/adapter.ts` lines 2380–2850 (part 7, #2570):
//! which session a request belongs to, ending a turn, reconciling prompt admission, child turns
//! and the compaction row.

use std::sync::Arc;

use serde_json::{Value, json};

use super::TerminalTurnStatus;
use super::abort_descendants::{
    NewOpenCodeTurn, OnDrop, OpenCodeSession, id_allocator, id_of, item_ordinal, lock,
    provider_thread_id, set_by_id, settle, str_field, turn_item_row, turn_node,
};
use super::active_open_code_turn::{
    ActiveOpenCodeTurn, OpenCodeAdmissionStatus, OpenCodePromptAdmission, OpenCodeThreadState,
    date_time_from_epoch, now_iso, reconcile_open_code_prompt_admission_status,
    top_level_request_owner,
};
use super::open_code_retry::{ActiveOpenCodeRetry, with_retry_reset_at};
use super::settle_launched_subagents::OpenCodeNativeRequest;
use super::task_session_id::unwrap_data;
use crate::adapter_event::{
    FailedTurnStatus, OrchestrationV2ProviderFailure, OrchestrationV2ProviderFailureClass,
    SettledTurnStatus, ThreadDisposition, TurnTerminal, TurnTerminalFailed, TurnTerminalSettled,
};
use crate::provider_failure::RetryTurnItemStatus;
use crate::provider_failure_text::{ProviderFailureInput, make_provider_failure};
use crate::provider_opencode::server_open_code_runtime::{
    OpenCodeRuntimeError, parse_open_code_model_slug,
};
use crate::provider_options::ModelSelection;

/// The `terminal` argument of `finalizeTurn`.
#[derive(Debug, Clone)]
pub struct OpenCodeTurnTerminal {
    pub failure: OrchestrationV2ProviderFailure,
    pub thread_disposition: ThreadDisposition,
}

impl OpenCodeTurnTerminal {
    pub fn reusable(failure: OrchestrationV2ProviderFailure) -> Self {
        Self {
            failure,
            thread_disposition: ThreadDisposition::Reusable,
        }
    }

    pub fn broken(failure: OrchestrationV2ProviderFailure) -> Self {
        Self {
            failure,
            thread_disposition: ThreadDisposition::Broken,
        }
    }
}

/// How `finalizeTurn` ends a turn, once decided.
struct FinalizedTurn {
    status: TerminalTurnStatus,
    terminal: Option<OpenCodeTurnTerminal>,
    last_error: Option<String>,
    completed_at: String,
    retry: Option<ActiveOpenCodeRetry>,
}

pub fn is_active_turn(state: &OpenCodeThreadState, turn: &Arc<ActiveOpenCodeTurn>) -> bool {
    lock(&state.state)
        .active_turn
        .as_ref()
        .is_some_and(|active| Arc::ptr_eq(active, turn))
}

/// `turnIsLive`.
pub fn turn_is_live(state: &OpenCodeThreadState, turn: &Arc<ActiveOpenCodeTurn>) -> bool {
    let is_active = is_active_turn(state, turn);
    let turn = lock(&turn.state);
    is_active && !turn.finalized && !turn.interrupted
}

/// `promptAdmissionIsCurrent`.
pub fn prompt_admission_is_current(
    state: &OpenCodeThreadState,
    turn: &Arc<ActiveOpenCodeTurn>,
    generation: u64,
) -> bool {
    let is_live = turn_is_live(state, turn);
    let admission = lock(&turn.admission);
    is_live && admission.pending && admission.generation == generation
}

/// Whether the session has only answered messages older than the turn's newest prompt. Kilo queues a
/// prompt that arrives while it works, and goes idle before it starts on it.
fn has_queued_prompt(state: &OpenCodeThreadState, turn: &ActiveOpenCodeTurn) -> bool {
    let fields = lock(&state.state);
    let active = lock(&turn.state);
    if active.interrupted || active.context_overflow.is_some() {
        return false;
    }
    let place = |id: &str| fields.user_message_ids.iter().position(|known| known == id);
    let Some(prompt) = active.admission_message_id.as_deref().and_then(place) else {
        return false;
    };
    !active.answered_prompt_ids.is_empty()
        && active
            .answered_prompt_ids
            .iter()
            .all(|id| place(id).is_none_or(|answered| answered < prompt))
}

impl OpenCodeSession {
    /// `resolveSessionOwner`.
    async fn resolve_session_owner(&self, session_id: &str) -> Option<Arc<OpenCodeThreadState>> {
        if let Some(known) = self.state().session_owner(session_id) {
            return Some(Arc::clone(known));
        }
        let mut cursor = session_id.to_owned();
        let mut hops: Vec<String> = Vec::new();
        for _ in 0..5 {
            let response = self
                .sdk_call("session.get", json!({ "sessionID": cursor }))
                .await
                .ok()?;
            let parent_id = str_field(&response["data"], "parentID")?.to_owned();
            hops.push(cursor);
            let mut session = self.state();
            if let Some(owner) = session.session_owner(&parent_id).cloned() {
                for hop in hops {
                    session
                        .related_session_owners
                        .insert(hop, Arc::clone(&owner));
                }
                return Some(owner);
            }
            drop(session);
            cursor = parent_id;
        }
        None
    }

    /// One attempt of `routeRuntimeRequest`; true once nothing is left to do.
    async fn try_route_request(
        &self,
        native_request_id: &str,
        session_id: &str,
        request: &OpenCodeNativeRequest,
    ) -> bool {
        let is_settled = |session: &Self| {
            let session = session.state();
            session
                .settled_native_request_ids
                .contains(native_request_id)
                || session
                    .pending_requests
                    .iter()
                    .any(|pending| pending.native_request_id == native_request_id)
        };
        if is_settled(self) {
            return true;
        }
        let state = self.resolve_session_owner(session_id).await;
        let Some(owner) = state.as_ref().and_then(top_level_request_owner) else {
            return false;
        };
        // Its reply can arrive while the owner is looked up.
        if !is_settled(self) {
            self.emit_runtime_request(owner, native_request_id, request.clone());
        }
        true
    }

    /// `routeRuntimeRequest`.
    pub async fn route_runtime_request(
        self: &Arc<Self>,
        native_request_id: &str,
        session_id: &str,
        request: OpenCodeNativeRequest,
    ) {
        let is_routing = self
            .state()
            .pending_child_request_routes
            .contains(native_request_id);
        if is_routing
            || self
                .try_route_request(native_request_id, session_id, &request)
                .await
        {
            return;
        }
        self.state()
            .pending_child_request_routes
            .insert(native_request_id.to_owned());
        let session = Arc::clone(self);
        let (native_request_id, session_id) = (native_request_id.to_owned(), session_id.to_owned());
        self.spawn(async move {
            let _route = OnDrop::new(|| {
                session
                    .state()
                    .pending_child_request_routes
                    .remove(&native_request_id);
            });
            let first = session.timeouts.route_retry;
            for retry in 0..5 {
                tokio::time::sleep((first * (1 << retry)).min(first * 10)).await;
                if session
                    .try_route_request(&native_request_id, &session_id, &request)
                    .await
                {
                    return;
                }
            }
        });
    }

    /// `finalizeTurn`.
    pub async fn finalize_turn(
        &self,
        state: &Arc<OpenCodeThreadState>,
        turn: &Arc<ActiveOpenCodeTurn>,
        mut status: TerminalTurnStatus,
        mut terminal: Option<OpenCodeTurnTerminal>,
    ) {
        let (stream_failure, mut last_error) = {
            let session = self.state();
            (
                session.native_stream_failure.clone(),
                str_field(&session.session_entity, "lastError").map(str::to_owned),
            )
        };
        let (parts, retry) = {
            let mut active = lock(&turn.state);
            if active.finalized {
                return;
            }
            if let Some(failure) = stream_failure {
                status = TerminalTurnStatus::Failed;
                terminal = Some(OpenCodeTurnTerminal::broken(failure));
            }
            if status == TerminalTurnStatus::Completed
                && let Some(overflow) = &active.context_overflow
            {
                let failure = serde_json::from_value(overflow.clone()).unwrap_or_else(|_| {
                    make_provider_failure(&ProviderFailureInput {
                        code: Some("ContextOverflowError"),
                        class: Some(OrchestrationV2ProviderFailureClass::ProviderError),
                        ..ProviderFailureInput::default()
                    })
                });
                status = TerminalTurnStatus::Failed;
                last_error = Some(failure.message.clone());
                terminal = Some(OpenCodeTurnTerminal::reusable(failure));
            }
            if status == TerminalTurnStatus::Failed
                && let Some(terminal) = &mut terminal
            {
                terminal.failure = with_retry_reset_at(
                    &terminal.failure,
                    active.retry.as_ref().map(|retry| &retry.failure),
                );
            }
            let retry = active.retry.clone();
            active.finalized = true;
            if let Some(prior) = &active.prior_wake_settled {
                settle(prior);
            }
            (active.parts.clone(), retry)
        };
        let completed_at = now_iso();
        for part in &parts {
            if part["type"] == "text" || part["type"] == "reasoning" {
                self.emit_text_part(state, turn, part, true);
            }
        }
        let cancelled: Vec<String> = self
            .state()
            .pending_requests
            .iter()
            .filter(|pending| {
                pending.turn.provider_turn_id == turn.provider_turn_id
                    || pending.native_session_id == state.native_session_id
            })
            .map(|pending| pending.native_request_id.clone())
            .collect();
        for native_request_id in cancelled {
            self.resolve_runtime_request(&native_request_id, "cancelled");
        }
        // Once claimed, terminal publication must finish even if the routing budget expires, so
        // the rest runs on drop.
        let _publish = OnDrop::new(|| {
            self.publish_finalized_turn(
                state,
                turn,
                FinalizedTurn {
                    status,
                    terminal,
                    last_error,
                    completed_at,
                    retry,
                },
            );
        });
        // Prompts read the catalog only for variants; a completed turn needs its context window.
        let has_usage = lock(&turn.state).usage.last_step.is_some();
        if status == TerminalTurnStatus::Completed
            && has_usage
            && let Some(model) = parse_open_code_model_slug(Some(&turn.model_selection.model))
        {
            self.read_catalog_model(&model).await;
        }
    }

    fn publish_finalized_turn(
        &self,
        state: &Arc<OpenCodeThreadState>,
        turn: &Arc<ActiveOpenCodeTurn>,
        finalized: FinalizedTurn,
    ) {
        let FinalizedTurn {
            status,
            terminal,
            last_error,
            completed_at,
            retry,
        } = finalized;
        let retry_status = match status {
            TerminalTurnStatus::Completed => RetryTurnItemStatus::Completed,
            TerminalTurnStatus::Interrupted => RetryTurnItemStatus::Interrupted,
            TerminalTurnStatus::Cancelled => RetryTurnItemStatus::Cancelled,
            TerminalTurnStatus::Failed => RetryTurnItemStatus::Failed,
        };
        let retry_failure = (status == TerminalTurnStatus::Failed)
            .then(|| terminal.as_ref().map(|terminal| &terminal.failure))
            .flatten();
        self.emit_retry(state, turn, retry_status, retry_failure);
        self.emit_provider_turn(state, turn, status.as_str(), Some(&completed_at));
        let thread_disposition = terminal
            .as_ref()
            .map_or(ThreadDisposition::Reusable, |terminal| {
                terminal.thread_disposition
            });
        let is_broken = thread_disposition == ThreadDisposition::Broken;
        let mut patch = json!({
            "status": match (turn.is_root, is_broken) {
                (true, _) => "active",
                (false, true) => "error",
                (false, false) => "idle",
            },
        });
        if let Some(message_id) = &lock(&turn.state).native_user_message_id {
            patch["nativeConversationHeadRef"] = self.provider_ref(message_id, "weak");
        }
        self.update_provider_thread(state, patch);
        lock(&state.state).active_turn = None;
        if !turn.is_root {
            self.events.node(turn_node(
                turn,
                &provider_thread_id(state),
                json!({
                    "id": turn.root_node_id,
                    "parentNodeId": null,
                    "kind": "root_turn",
                    "status": status.as_str(),
                    "nativeItemRef": self.provider_ref(&state.native_session_id, "strong"),
                    "startedAt": turn.started_at,
                    "completedAt": completed_at,
                }),
            ));
            return;
        }
        let another_turn_is_active = self.threads().iter().any(|candidate| {
            lock(&candidate.state)
                .active_turn
                .as_ref()
                .is_some_and(|turn| turn.is_root)
        });
        let has_failed = status == TerminalTurnStatus::Failed;
        let session_status = match (another_turn_is_active, has_failed) {
            (true, _) => "running",
            (false, true) => "error",
            (false, false) => "ready",
        };
        let last_error = last_error.filter(|_| has_failed);
        self.update_provider_session(session_status, last_error.as_deref());
        let run_ordinal = u64::try_from(turn.run_ordinal).unwrap_or_default();
        let settled = |status| {
            TurnTerminal::Settled(TurnTerminalSettled {
                driver: self.driver.clone(),
                provider_thread_id: turn.provider_thread_id.clone(),
                provider_turn_id: turn.provider_turn_id.clone(),
                run_ordinal,
                status,
                failure: None,
                reason: None,
                thread_disposition,
                prompt_dropped: None,
                retained_runtime_request_ids: None,
            })
        };
        self.events.terminal(match status {
            TerminalTurnStatus::Completed => settled(SettledTurnStatus::Completed),
            TerminalTurnStatus::Interrupted => settled(SettledTurnStatus::Interrupted),
            TerminalTurnStatus::Cancelled => settled(SettledTurnStatus::Cancelled),
            TerminalTurnStatus::Failed => {
                let failure = terminal.map_or_else(
                    || {
                        make_provider_failure(&ProviderFailureInput {
                            message: last_error.as_deref(),
                            class: Some(OrchestrationV2ProviderFailureClass::ProviderError),
                            ..ProviderFailureInput::default()
                        })
                    },
                    |terminal| terminal.failure,
                );
                let failure =
                    with_retry_reset_at(&failure, retry.as_ref().map(|retry| &retry.failure));
                TurnTerminal::Failed(TurnTerminalFailed {
                    driver: self.driver.clone(),
                    provider_thread_id: turn.provider_thread_id.clone(),
                    provider_turn_id: turn.provider_turn_id.clone(),
                    run_ordinal,
                    failure_item_ordinal: u64::try_from(item_ordinal(
                        turn,
                        &format!("terminal-failure:{}", turn.provider_turn_id),
                    ))
                    .unwrap_or_default(),
                    failure_item_id: None,
                    status: FailedTurnStatus::Failed,
                    failure,
                    retry: retry.as_ref().map(|retry| retry.retry),
                    retry_started_at: retry.as_ref().map(|retry| retry.started_at.clone()),
                    thread_disposition,
                    prompt_dropped: None,
                    child_turns_continue: None,
                    retained_runtime_request_ids: None,
                })
            }
        });
    }

    /// `session.status` of one session, as admission reconciliation reads it.
    async fn read_admission_status(
        &self,
        session_id: &str,
        generation: u64,
    ) -> OpenCodeAdmissionStatus {
        let payload = json!({ "sessionID": session_id, "generation": generation });
        let statuses = match self.sdk_call_logged("session.status", payload, None).await {
            Ok(response) => unwrap_data("session.status", response),
            Err(error) => Err(error),
        };
        match statuses {
            Err(_) => OpenCodeAdmissionStatus::Unknown,
            Ok(statuses) => match str_field(&statuses[session_id], "type") {
                None | Some("idle") => OpenCodeAdmissionStatus::Idle,
                Some(_) => OpenCodeAdmissionStatus::Busy,
            },
        }
    }

    /// `runPromptAdmissionReconciliation`.
    async fn run_prompt_admission_reconciliation(
        self: &Arc<Self>,
        state: &Arc<OpenCodeThreadState>,
        turn: &Arc<ActiveOpenCodeTurn>,
        generation: u64,
    ) {
        while prompt_admission_is_current(state, turn, generation) {
            let status_sequence = lock(&turn.state).admission_status_sequence;
            let status = reconcile_open_code_prompt_admission_status(
                &turn.admission,
                generation,
                self.read_admission_status(&state.native_session_id, generation),
            )
            .await;
            if status == OpenCodeAdmissionStatus::Stale || !turn_is_live(state, turn) {
                return;
            }
            let sequence = lock(&turn.state).admission_status_sequence;
            {
                let mut admission = lock(&turn.admission);
                if admission.generation != generation {
                    return;
                }
                if sequence != status_sequence {
                    admission.pending = true;
                    continue;
                }
            }
            match status {
                OpenCodeAdmissionStatus::Idle => {
                    if !self.hold_for_queued_prompt(state, turn) {
                        self.finalize_turn(state, turn, TerminalTurnStatus::Completed, None)
                            .await;
                    }
                    return;
                }
                OpenCodeAdmissionStatus::Busy | OpenCodeAdmissionStatus::Stale => return,
                OpenCodeAdmissionStatus::Unknown => {
                    tokio::time::sleep(self.timeouts.admission_retry).await;
                }
            }
        }
    }

    /// Keeps an idle session's turn open for a prompt it has yet to read. Ended here, the prompt's
    /// answer and its tool calls would belong to no turn, and every later answer to the turn after
    /// its own. The turn still ends when the session does not start on the prompt.
    pub fn hold_for_queued_prompt(
        self: &Arc<Self>,
        state: &Arc<OpenCodeThreadState>,
        turn: &Arc<ActiveOpenCodeTurn>,
    ) -> bool {
        if !has_queued_prompt(state, turn) {
            return false;
        }
        let hold = {
            let mut active = lock(&turn.state);
            active.prompt_holds += 1;
            active.prompt_holds
        };
        let (session, state, turn) = (Arc::clone(self), Arc::clone(state), Arc::clone(turn));
        self.spawn(async move {
            let is_waiting = || {
                turn_is_live(&state, &turn)
                    && lock(&turn.state).prompt_holds == hold
                    && has_queued_prompt(&state, &turn)
            };
            loop {
                tokio::time::sleep(session.timeouts.queued_prompt).await;
                if !is_waiting() {
                    return;
                }
                let generation = lock(&turn.admission).generation;
                let status = session
                    .read_admission_status(&state.native_session_id, generation)
                    .await;
                match status {
                    OpenCodeAdmissionStatus::Unknown => {}
                    OpenCodeAdmissionStatus::Idle if is_waiting() => {
                        session
                            .finalize_turn(&state, &turn, TerminalTurnStatus::Completed, None)
                            .await;
                        return;
                    }
                    // Its next idle decides.
                    _ => return,
                }
            }
        });
        true
    }

    /// `reconcilePromptAdmission`.
    pub fn reconcile_prompt_admission(
        self: &Arc<Self>,
        state: &Arc<OpenCodeThreadState>,
        turn: &Arc<ActiveOpenCodeTurn>,
    ) {
        let generation = lock(&turn.admission).generation;
        if !prompt_admission_is_current(state, turn, generation) {
            return;
        }
        {
            let mut active = lock(&turn.state);
            if active.admission_reconciliation_generation == Some(generation) {
                return;
            }
            active.admission_reconciliation_generation = Some(generation);
        }
        let (session, state, turn) = (Arc::clone(self), Arc::clone(state), Arc::clone(turn));
        self.spawn(async move {
            let _reconciliation = OnDrop::new(|| {
                let mut active = lock(&turn.state);
                if active.admission_reconciliation_generation == Some(generation) {
                    active.admission_reconciliation_generation = None;
                }
            });
            session
                .run_prompt_admission_reconciliation(&state, &turn, generation)
                .await;
        });
    }

    /// `createChildTurn`.
    pub async fn create_child_turn(
        &self,
        state: &Arc<OpenCodeThreadState>,
        message: &Value,
    ) -> Result<Option<Arc<ActiveOpenCodeTurn>>, OpenCodeRuntimeError> {
        let Some(parent) = &state.parent_subagent else {
            return Ok(None);
        };
        let (app_thread, known_ordinal) = {
            let fields = lock(&state.state);
            (fields.app_thread.clone(), fields.next_child_turn_ordinal)
        };
        let Some(app_thread) = app_thread else {
            return Ok(None);
        };
        let message_id = id_of(message);
        let ordinal = match known_ordinal {
            Some(ordinal) => ordinal,
            None => {
                self.stored_user_message_position(&state.native_session_id, message_id)
                    .await?
            }
        };
        let started_at = date_time_from_epoch(message["time"].get("created"), &now_iso());
        let root_node_id = id_allocator::node(
            &self.driver,
            &format!("{}:root:{message_id}", state.native_session_id),
        );
        let thread_id = provider_thread_id(state);
        let message_ref = self.provider_ref(message_id, "weak");
        let provider_turn = json!({
            "id": id_allocator::provider_turn(&self.driver, message_id),
            "providerThreadId": thread_id,
            "nodeId": root_node_id,
            "runAttemptId": null,
            "nativeTurnRef": message_ref,
            "ordinal": ordinal,
            "status": "running",
            "startedAt": started_at,
            "completedAt": null,
        });
        let model_selection =
            serde_json::from_value::<ModelSelection>(app_thread["modelSelection"].clone())
                .unwrap_or_else(|_| parent.parent_turn.model_selection.clone());
        let turn = NewOpenCodeTurn {
            is_root: false,
            thread_id: id_of(&app_thread).to_owned(),
            run_id: None,
            root_node_id,
            app_thread,
            model_selection,
            runtime_policy: parent.parent_turn.runtime_policy.clone(),
            agent_instructions: String::new(),
            provider_thread_id: thread_id.clone(),
            run_ordinal: parent.parent_turn.run_ordinal,
            started_at,
            provider_turn: provider_turn.clone(),
            next_item_ordinal: 1,
            native_user_message_id: Some(message_id.to_owned()),
            admission_message_id: None,
            admission: OpenCodePromptAdmission {
                accepted: true,
                message_observed: true,
                ..OpenCodePromptAdmission::default()
            },
            admission_abort_controller: None,
        }
        .build();
        {
            let mut fields = lock(&state.state);
            fields.next_child_turn_ordinal = Some(ordinal + 1);
            fields.active_turn = Some(Arc::clone(&turn));
            set_by_id(&mut fields.provider_turns, provider_turn);
        }
        self.events.node(turn_node(
            &turn,
            &thread_id,
            json!({
                "id": turn.root_node_id,
                "parentNodeId": null,
                "kind": "root_turn",
                "status": "running",
                "nativeItemRef": message_ref,
                "startedAt": turn.started_at,
                "completedAt": null,
            }),
        ));
        self.emit_provider_turn(state, &turn, "running", None);
        Ok(Some(turn))
    }

    /// `projectChildUserPart`.
    pub fn project_child_user_part(
        &self,
        state: &OpenCodeThreadState,
        turn: &ActiveOpenCodeTurn,
        part: &Value,
    ) {
        let now = now_iso();
        let native_message_id = str_field(part, "messageID").unwrap_or_default();
        let message_id = id_allocator::message(&self.driver, native_message_id);
        let text = str_field(part, "text").unwrap_or_default();
        self.events.message(json!({
            "createdBy": "agent",
            "creationSource": "provider",
            "id": message_id,
            "threadId": turn.thread_id,
            "runId": null,
            "nodeId": turn.root_node_id,
            "role": "user",
            "text": text,
            "attachments": [],
            "streaming": false,
            "createdAt": turn.started_at,
            "updatedAt": now,
        }));
        self.events.turn_item(turn_item_row(
            turn,
            &provider_thread_id(state),
            json!({
                "createdBy": "agent",
                "creationSource": "provider",
                "id": id_allocator::turn_item(&self.driver, native_message_id),
                "nodeId": turn.root_node_id,
                "nativeItemRef": self.provider_ref(native_message_id, "strong"),
                "ordinal": item_ordinal(turn, native_message_id),
                "status": "completed",
                "title": null,
                "startedAt": turn.started_at,
                "completedAt": now,
                "updatedAt": now,
                "type": "user_message",
                "messageId": message_id,
                "inputIntent": "turn_start",
                "text": text,
                "attachments": [],
            }),
        ));
    }

    /// `emitCompactionItem`.
    pub fn emit_compaction_item(&self, state: &OpenCodeThreadState, turn: &ActiveOpenCodeTurn) {
        let native_item_id = format!("{}:compaction", turn.provider_turn_id);
        {
            let mut active = lock(&turn.state);
            if active.item_ordinals.contains_key(&native_item_id) {
                return;
            }
            // The pre-compaction step would otherwise settle the turn as its newest usage.
            active.usage.last_step = None;
        }
        let now = now_iso();
        self.events.turn_item(turn_item_row(
            turn,
            &provider_thread_id(state),
            json!({
                "id": id_allocator::turn_item(&self.driver, &native_item_id),
                "nodeId": turn.root_node_id,
                "nativeItemRef": self.provider_ref(&native_item_id, "weak"),
                "ordinal": item_ordinal(turn, &native_item_id),
                "type": "compaction",
                "driver": self.driver,
                "status": "completed",
                "title": "Context compacted",
                "startedAt": turn.started_at,
                "completedAt": now,
                "updatedAt": now,
            }),
        ));
        let context_usage = lock(&state.state)
            .provider_thread
            .get("contextUsage")
            .cloned();
        // `undefined !== null` in TypeScript, so a thread without the field is patched as well.
        if context_usage != Some(Value::Null) {
            self.update_provider_thread(state, json!({ "contextUsage": null }));
        }
    }
}
