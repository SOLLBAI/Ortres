#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `packages/provider-acp/src/server/adapter.ts` lines 5845–6614: agent terminals, the
//! settling of agent-reported idle, waiting requests, and the session update projection.

use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::{Map, Value, json};

use super::acp_completed_turn_should_terminalize_tool::{
    AcpLoadingRole, ActiveAcpSubagent, acp_subagent_status_blocks_turn_settlement,
    acp_subagent_status_is_terminal, session_scoped_id,
};
use super::acp_mcp_call_launcher::{
    acp_unfinished_stop_message, append_tool_content_text, text_from_unknown,
};
use super::acp_negotiated_flag::{AcpAdapterV2SubagentUpdate, AcpSubagentUpdateStatus};
use super::acp_session::AcpSession;
use super::acp_session_parts::{
    AcpAdapterParts, AcpFinalizeTurnOptions, AcpLateBackgroundMutation, AcpNotice,
    AcpPostSettleWake, AcpSessionRef, AcpSessionUpdatePart,
};
use super::acp_session_scope::lock;
use super::close_agent_request::AcpTextKind;
use super::native_child::{append_tool_output_text, set_tool_output_text};
use super::node_status::{
    AcpBackgroundCommandStatus, AcpDeferred, AcpTurnEndStatus, AcpTurnRef,
    acp_carryover_terminal_should_clear_continuation, acp_is_monitor_chatter,
    acp_is_provider_continuation_message, acp_root_session_update_ingests_output,
};
use super::publish_text_segment::{AcpSubagentToolUpdate, subagent_native_task_id};
use super::{AcpBackgroundTaskStatus, AcpSubagentStatus};
use crate::acp_content::acp_content_block_display_text;
use crate::acp_session_update::{AcpParsedSessionEvent, parse_session_update_event};
use crate::acp_terminal::{MAX_AGENT_TERMINAL_OUTPUT_CHARS, apply_acp_agent_terminal_update};
use crate::acp_tool_call::{AcpToolCallState, AcpToolCallStatus};
use crate::adapter_event::{
    OrchestrationV2ProviderFailure, OrchestrationV2ProviderFailureClass, ProviderAdapterV2Event,
    ProviderThreadUpdated,
};
use crate::provider_failure::RetryTurnItemStatus;
use crate::provider_failure_text::{ProviderFailureInput, make_provider_failure};
use crate::server_acp_session_router::AcpError;

/// `AcpRequestError`.
pub(super) fn acp_request_error(code: i64, message: &str, data: Option<Value>) -> AcpError {
    AcpError {
        code,
        data,
        ..AcpError::invalid_params(message)
    }
}

/// JavaScript's `text.slice(-max)`, cut forward to a character boundary.
fn utf16_suffix(text: &str, max: usize) -> &str {
    let mut units = 0;
    let mut start = text.len();
    for (index, character) in text.char_indices().rev() {
        units += character.len_utf16();
        if units > max {
            break;
        }
        start = index;
    }
    &text[start..]
}

/// The joined display text of a message's content blocks.
fn blocks_text(content: &Value) -> String {
    content
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(acp_content_block_display_text)
        .collect::<Vec<_>>()
        .join("\n")
}

/// The text of a `text` content block.
pub(super) fn text_content(update: &Value) -> Option<&str> {
    let content = &update["content"];
    (content["type"] == "text").then(|| content["text"].as_str().unwrap_or_default())
}

fn tool_state(tool_call_id: &str, status: AcpToolCallStatus, data: Value) -> AcpToolCallState {
    AcpToolCallState {
        tool_call_id: tool_call_id.to_owned(),
        kind: None,
        title: None,
        status: Some(status),
        command: None,
        detail: None,
        data: match data {
            Value::Object(data) => data,
            _ => Map::new(),
        },
    }
}

fn turn_tool(context: &AcpTurnRef, tool_call_id: &str) -> Option<AcpToolCallState> {
    lock(context)
        .tool_state
        .tools
        .get(tool_call_id)
        .map(|tool| tool.call.clone())
}

impl From<AcpSubagentStatus> for AcpSubagentUpdateStatus {
    fn from(status: AcpSubagentStatus) -> Self {
        match status {
            AcpSubagentStatus::Completed => Self::Completed,
            AcpSubagentStatus::Failed => Self::Failed,
            AcpSubagentStatus::Cancelled => Self::Cancelled,
        }
    }
}

/// The update an end notice stands for, with what the subagent already told.
pub(super) fn end_notice_update(
    subagent: &ActiveAcpSubagent,
    native_task_id: String,
    child_session_id: &str,
    status: AcpSubagentStatus,
    result: Option<String>,
) -> AcpAdapterV2SubagentUpdate {
    let field = |key: &str| subagent.task[key].as_str().map(str::to_owned);
    AcpAdapterV2SubagentUpdate {
        native_task_id,
        prompt: field("prompt").unwrap_or_default(),
        title: field("title"),
        model: field("model"),
        status: status.into(),
        child_session_id: Some(child_session_id.to_owned()),
        result,
        suppress_normal_tool: true,
    }
}

/// `subagent.task.nativeTaskRef?.nativeId`.
pub(super) fn native_task_ref_id(subagent: &ActiveAcpSubagent) -> Option<&str> {
    subagent
        .task
        .pointer("/nativeTaskRef/nativeId")
        .and_then(Value::as_str)
}

/// `holdingAgentRequest`'s release, also when the request is cancelled.
struct HeldAgentRequest {
    session: AcpSessionRef,
    generation: u64,
    token: Option<u64>,
    armed: bool,
}

impl Drop for HeldAgentRequest {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let session = Arc::clone(&self.session);
            let (generation, token) = (self.generation, self.token);
            handle.spawn(async move { session.release_agent_request(generation, token).await });
        }
    }
}

enum RequestTurn {
    Attached,
    Quarantined,
    Waiting(AcpDeferred<bool>),
}

impl AcpSession {
    /// `projectAgentTerminalUpdate`.
    pub async fn project_agent_terminal_update(
        self: &Arc<Self>,
        notification: &Value,
        context: Option<&AcpTurnRef>,
    ) -> bool {
        let update = &notification["update"];
        if !matches!(
            update["sessionUpdate"].as_str(),
            Some("terminal_update" | "terminal_output_chunk")
        ) {
            return false;
        }
        let session_id = notification["sessionId"].as_str().unwrap_or_default();
        let terminal_id = update["terminalId"].as_str().unwrap_or_default();
        let terminal_key = session_scoped_id(session_id, terminal_id);
        let next = self.with_state(|state| {
            let next = apply_acp_agent_terminal_update(
                state.agent_terminals_by_id.get(&terminal_key),
                update,
            );
            state
                .agent_terminals_by_id
                .insert(terminal_key.clone(), next.clone());
            next
        });
        let Some(context) = context.filter(|context| lock(context).native_thread_id == session_id)
        else {
            return true;
        };
        let status = match &next.exit_status {
            None => AcpToolCallStatus::InProgress,
            Some(exit) if exit["exitCode"].as_f64() == Some(0.0) => AcpToolCallStatus::Completed,
            Some(_) => AcpToolCallStatus::Failed,
        };
        let embedded: Vec<String> = self.with_state(|state| {
            state
                .embedded_terminals
                .tool_call_ids_by_agent_terminal_id
                .get(&terminal_key)
                .map(|ids| ids.keys().map(str::to_owned).collect())
                .unwrap_or_default()
        });
        let linked = !embedded.is_empty();
        let projected = if linked {
            embedded
        } else {
            vec![format!("acp-agent-terminal:{terminal_id}")]
        };
        let output = utf16_suffix(&next.output, MAX_AGENT_TERMINAL_OUTPUT_CHARS);
        for tool_call_id in projected {
            let existing = turn_tool(context, &tool_call_id);
            // An agent-reported tool owns its status; terminal state only drives the synthetic one.
            let own_status = existing
                .as_ref()
                .filter(|_| linked)
                .and_then(|tool| tool.status);
            let mut tool = existing.unwrap_or_else(|| AcpToolCallState {
                kind: Some("execute".to_owned()),
                title: Some(
                    next.command
                        .clone()
                        .unwrap_or_else(|| "Terminal".to_owned()),
                ),
                ..tool_state(&tool_call_id, status, json!({ "toolCallId": tool_call_id }))
            });
            tool.status = Some(own_status.unwrap_or(status));
            if next.command.is_some() {
                tool.command.clone_from(&next.command);
            }
            self.parts
                .emit_tool(
                    self,
                    context,
                    set_tool_output_text(&tool, output),
                    None,
                    None,
                )
                .await;
        }
        true
    }

    /// `idleErrorFailure`; `error` is `PromptResponse["error"]`.
    pub fn idle_error_failure(&self, error: Option<&Value>) -> OrchestrationV2ProviderFailure {
        let error = error.filter(|error| !error.is_null());
        let code = error.and_then(|error| error["code"].as_i64());
        let message = error.and_then(|error| error["message"].as_str());
        if let Some(prompt_failure) = &self.flavor().prompt_failure {
            return prompt_failure(&acp_request_error(
                code.unwrap_or(-32603),
                message.unwrap_or("Provider turn failed."),
                error.and_then(|error| error.get("data")).cloned(),
            ));
        }
        let code = code.map(|code| code.to_string());
        make_provider_failure(&ProviderFailureInput {
            cause: None,
            message,
            code: code.as_deref(),
            class: Some(OrchestrationV2ProviderFailureClass::ProviderError),
            retryable: None,
            reset_at: None,
        })
    }

    /// `stopReasonFailure`.
    pub fn stop_reason_failure(
        &self,
        stop_reason: Option<&str>,
        error: Option<&Value>,
    ) -> Option<OrchestrationV2ProviderFailure> {
        if stop_reason == Some("error") {
            return Some(self.idle_error_failure(error));
        }
        let message = acp_unfinished_stop_message(stop_reason)?;
        Some(make_provider_failure(&ProviderFailureInput {
            cause: None,
            message: Some(message),
            code: stop_reason,
            class: Some(OrchestrationV2ProviderFailureClass::ProviderError),
            retryable: None,
            reset_at: None,
        }))
    }

    /// `settleIdleWork`.
    pub async fn settle_idle_work(self: &Arc<Self>, context: &AcpTurnRef) {
        let settled = self.with_state(|state| {
            if !state.follows_agent_work_state || !state.agent_requests.is_empty() {
                return None;
            }
            let work = state.agent_work.as_ref()?;
            let mut turn = lock(context);
            if turn.finalized
                || (!turn.work_accepted && !turn.interrupted)
                || work["state"] != "idle"
            {
                return None;
            }
            // Native close sends cancelled idle before acknowledging the user's Stop.
            if work["stopReason"] == "cancelled"
                && state
                    .pending_stop_close_turn
                    .as_ref()
                    .is_some_and(|closing| Arc::ptr_eq(closing, context))
            {
                turn.interrupted = true;
            }
            Some((work.clone(), turn.interrupted))
        });
        let Some((work, interrupted)) = settled else {
            return;
        };
        let stop_reason = work["stopReason"].as_str();
        let failure = if interrupted {
            None
        } else {
            self.stop_reason_failure(stop_reason, work.get("error"))
        };
        if failure.is_some() {
            self.parts
                .terminalize_open_foreground_tools(
                    self,
                    context,
                    AcpBackgroundCommandStatus::Failed,
                    false,
                )
                .await;
        }
        let status = if failure.is_some() {
            AcpTurnEndStatus::Failed
        } else if stop_reason == Some("cancelled") {
            AcpTurnEndStatus::Cancelled
        } else {
            AcpTurnEndStatus::Completed
        };
        self.parts
            .finalize_turn(
                self,
                context,
                status,
                failure,
                AcpFinalizeTurnOptions::default(),
            )
            .await;
    }

    /// Whether requests can arrive while no turn runs.
    fn holds_detached_requests(&self) -> bool {
        let wakes = self.flavor().wake_on_detached_request;
        self.with_state(|state| {
            state.follows_agent_work_state || (state.post_settle_continuation_enabled && wakes)
        })
    }

    /// `awaitRequestTurn`. Never resolves once the runtime of `generation` is gone.
    pub async fn await_request_turn(self: &Arc<Self>, generation: u64) -> bool {
        if !self.holds_detached_requests() {
            return true;
        }
        loop {
            let waiting = self
                .run_runtime_callback_at_generation(generation, async {
                    let (quarantined, attached, session_id) = self.with_state(|state| {
                        (
                            state.stopped_run_quarantine,
                            state.active_turn.is_some(),
                            state.active_session_id.clone(),
                        )
                    });
                    if quarantined {
                        return RequestTurn::Quarantined;
                    }
                    if attached {
                        return RequestTurn::Attached;
                    }
                    if let Some(session_id) = session_id {
                        self.parts.offer_continuation_run(self, &session_id).await;
                    }
                    RequestTurn::Waiting(self.with_state(|state| state.turn_attached.clone()))
                })
                .await;
            match waiting {
                None => return std::future::pending().await,
                Some(RequestTurn::Quarantined) => return false,
                Some(RequestTurn::Attached) => return true,
                Some(RequestTurn::Waiting(attached)) => {
                    if !attached.wait().await {
                        return false;
                    }
                }
            }
        }
    }

    /// `holdingAgentRequest`: the agent is not idle while it waits for `effect`'s answer.
    pub async fn holding_agent_request(
        self: &Arc<Self>,
        generation: u64,
        effect: BoxFuture<'_, Result<Value, AcpError>>,
    ) -> Result<Value, AcpError> {
        if !self.holds_detached_requests() {
            return effect.await;
        }
        let token = self
            .run_runtime_callback_at_generation(generation, async {
                let token = self.next_token();
                self.with_state(|state| state.agent_requests.insert(token));
                token
            })
            .await;
        let mut held = HeldAgentRequest {
            session: Arc::clone(self),
            generation,
            token,
            armed: true,
        };
        if token.is_none() {
            return std::future::pending().await;
        }
        let result = effect.await;
        self.release_agent_request(generation, token).await;
        held.armed = false;
        result
    }

    async fn release_agent_request(self: &Arc<Self>, generation: u64, token: Option<u64>) {
        self.run_runtime_callback_at_generation(generation, async {
            if let Some(token) = token {
                self.with_state(|state| state.agent_requests.remove(&token));
            }
            let Some(context) = self.active_turn() else {
                return;
            };
            self.settle_idle_work(&context).await;
            if self.flavor().wake_on_detached_request {
                // The agent goes on with its reply once the request is answered.
                if self.flavor().reply_ends_with_usage_update {
                    lock(&context).reply_open = true;
                }
                self.parts.rearm_deferred_finalize(self, &context).await;
            }
        })
        .await;
    }

    async fn apply_late_mutations(self: &Arc<Self>, session_id: &str, text: &str) -> usize {
        let mutations = self
            .flavor()
            .extract_background_tool_mutation
            .as_ref()
            .map(|extract| extract(text))
            .unwrap_or_default();
        let count = mutations.len();
        for mutation in mutations {
            self.parts
                .apply_late_background_mutation(
                    self,
                    session_id,
                    AcpLateBackgroundMutation {
                        task_id: mutation.task_id,
                        status: mutation.status,
                    },
                )
                .await;
        }
        count
    }

    /// `recordLoadedHistory`.
    pub async fn record_loaded_history(self: &Arc<Self>, notification: &Value, live: bool) {
        let update = &notification["update"];
        let session_id = notification["sessionId"].as_str();
        let current = self.with_state(|state| {
            state
                .loading_session_id
                .as_ref()
                .or(state.active_session_id.as_ref())
                .cloned()
        });
        if session_id != current.as_deref() {
            return;
        }
        let session_id = session_id.unwrap_or_default();
        let kind = update["sessionUpdate"].as_str().unwrap_or_default();
        let role = match kind {
            "user_message_chunk" | "user_message" => AcpLoadingRole::User,
            "agent_thought_chunk" | "agent_thought" => AcpLoadingRole::Thought,
            _ => AcpLoadingRole::Assistant,
        };
        match kind {
            "user_message_chunk" | "agent_message_chunk" | "agent_thought_chunk" => {
                let Some(text) = acp_content_block_display_text(&update["content"]) else {
                    return;
                };
                let mutations = if text_content(update).is_none() {
                    0
                } else if live {
                    self.apply_late_mutations(session_id, &text).await
                } else {
                    self.flavor()
                        .extract_background_tool_mutation
                        .as_ref()
                        .map_or(0, |extract| extract(&text).len())
                };
                if mutations == 0 && !acp_is_monitor_chatter(&text) {
                    self.parts
                        .append_loaded_history(self, notification, role, &text, false)
                        .await;
                }
            }
            "user_message" | "agent_message" | "agent_thought" => {
                let Some(content) = update.get("content") else {
                    return;
                };
                self.parts
                    .append_loaded_history(self, notification, role, &blocks_text(content), true)
                    .await;
            }
            "tool_call" | "tool_call_update" | "plan" | "plan_update" | "plan_removed" => {
                self.with_state(|state| {
                    state.snapshot.loading_role = None;
                    state.snapshot.loading_message_id = None;
                });
            }
            _ => {}
        }
    }

    fn stopped_run_quarantine(&self) -> bool {
        self.with_state(|state| state.stopped_run_quarantine)
    }

    fn active_session_is(&self, session_id: &str) -> bool {
        self.with_state(|state| state.active_session_id.as_deref() == Some(session_id))
    }

    fn buffer_wake(&self, notification: &Value) {
        self.with_state(|state| state.wake_buffer.push(notification.clone()));
    }

    /// The tool calls of an update, as the flavor normalizes them.
    pub(super) fn normalized_tool_calls(&self, notification: &Value) -> Vec<AcpToolCallState> {
        let normalize = self.flavor().normalize_tool_call.as_ref();
        parse_session_update_event(notification)
            .events
            .into_iter()
            .filter_map(|event| match event {
                AcpParsedSessionEvent::ToolCallUpdated { tool_call, .. } => Some(
                    normalize.map_or_else(|| tool_call.clone(), |normalize| normalize(&tool_call)),
                ),
                _ => None,
            })
            .collect()
    }

    /// The `usage_update` and `session_info_update` branch.
    fn project_session_state(
        &self,
        notification: &Value,
        session_id: &str,
        context: Option<&AcpTurnRef>,
    ) {
        let state_event = parse_session_update_event(notification)
            .events
            .into_iter()
            .find(|event| {
                matches!(
                    event,
                    AcpParsedSessionEvent::UsageUpdated { .. }
                        | AcpParsedSessionEvent::SessionInfoUpdated { .. }
                )
            });
        let own_turn = context.filter(|context| lock(context).native_thread_id == session_id);
        match state_event {
            Some(AcpParsedSessionEvent::UsageUpdated { usage, .. }) => {
                self.with_state(|state| {
                    state
                        .context_usage_by_session_id
                        .insert(session_id.to_owned(), usage.clone());
                });
                if let Some(turn) = own_turn {
                    lock(turn).context_usage = Some(usage);
                }
            }
            Some(AcpParsedSessionEvent::SessionInfoUpdated { metadata, .. }) => {
                let merged = self.with_state(|state| {
                    let merged = state
                        .native_metadata_by_session_id
                        .entry(session_id.to_owned())
                        .or_insert_with(|| json!({}));
                    if let (Some(merged), Value::Object(metadata)) =
                        (merged.as_object_mut(), metadata)
                    {
                        merged.extend(metadata);
                    }
                    merged.clone()
                });
                if let Some(turn) = own_turn {
                    lock(turn).native_metadata = Some(merged);
                }
            }
            _ => return,
        }
        let now = self.now();
        let provider_thread = self.with_state(|state| {
            let mut thread = state
                .provider_thread_by_native_session_id
                .get(session_id)?
                .clone();
            // The settled turn's snapshot is still cached as active; no turn runs now.
            if context.is_none() && thread["status"] == "active" {
                thread["status"] = Value::from("idle");
            }
            if let Some(usage) = state.context_usage_by_session_id.get(session_id) {
                thread["contextUsage"] = usage.clone();
            } else if thread.get("contextUsage").is_none() {
                thread["contextUsage"] = Value::Null;
            }
            if let Some(metadata) = state.native_metadata_by_session_id.get(session_id) {
                thread["nativeMetadata"] = metadata.clone();
            } else if thread.get("nativeMetadata").is_none() {
                thread["nativeMetadata"] = Value::Null;
            }
            thread["updatedAt"] = Value::String(now);
            state
                .provider_thread_by_native_session_id
                .insert(session_id.to_owned(), thread.clone());
            Some(thread)
        });
        if let Some(provider_thread) = provider_thread {
            self.emit_provider_event(ProviderAdapterV2Event::ProviderThreadUpdated(
                ProviderThreadUpdated {
                    driver: self.driver().to_owned(),
                    provider_thread,
                    pending_background_work: None,
                    // Agents like Kimi report usage after the prompt settles, when no run
                    // receives it.
                    session_scoped: context.is_none().then_some(true),
                    retained_native_turn_ids: None,
                },
            ));
        }
    }

    /// The branch without an active turn.
    async fn handle_detached_update(self: &Arc<Self>, notification: &Value, session_id: &str) {
        if self.stopped_run_quarantine() {
            return;
        }
        let update = &notification["update"];
        let kind = update["sessionUpdate"].as_str().unwrap_or_default();
        let AcpPostSettleWake {
            buffered,
            offer_continuation,
            stop_processing,
        } = self.parts.buffer_post_settle_wake(self, notification).await;
        // Completed roots retain subscribers and can project terminals now; interrupted roots may
        // lack runId ownership.
        let project = self.carryover_projects_late_terminals();
        let mut terminalized = false;
        if self.flavor().extract_subagent_update.is_some()
            && matches!(kind, "tool_call" | "tool_call_update")
        {
            for tool_call in self.normalized_tool_calls(notification) {
                let Some(subagent) = self
                    .extract_subagent_update(&tool_call)
                    .filter(|update| acp_subagent_status_is_terminal(update.status.as_str()))
                else {
                    continue;
                };
                for id in
                    std::iter::once(&subagent.native_task_id).chain(&subagent.child_session_id)
                {
                    terminalized |= self
                        .update_carryover_subagent_status(
                            id,
                            subagent.status,
                            Some(subagent.result.clone()),
                            project,
                        )
                        .await;
                }
            }
        }
        if kind == "user_message_chunk"
            && let Some(text) = text_content(update)
            && let Some(extract) = &self.flavor().extract_subagent_end_notice
            && let Some(notice) = extract(text)
        {
            terminalized |= self
                .update_carryover_subagent_status(
                    &notice.child_session_id,
                    notice.status.into(),
                    None,
                    project,
                )
                .await;
        }
        let continuation_offered =
            offer_continuation && self.parts.offer_continuation_run(self, session_id).await;
        if terminalized && !buffered {
            self.with_state(|state| {
                if acp_carryover_terminal_should_clear_continuation(
                    continuation_offered,
                    state.wake_buffer.len(),
                ) {
                    state.continuation_requested = false;
                }
            });
            return;
        }
        if !stop_processing {
            self.record_loaded_history(notification, true).await;
        }
    }

    /// The branch of a live turn's child session.
    async fn handle_child_update(
        self: &Arc<Self>,
        context: &AcpTurnRef,
        notification: &Value,
        session_id: &str,
    ) {
        if self.flavor().extract_subagent_update.is_none() {
            return;
        }
        let update = &notification["update"];
        let kind = update["sessionUpdate"].as_str().unwrap_or_default();
        let subagent = lock(context)
            .subagents_by_session_id
            .get(session_id)
            .cloned();
        match kind {
            "tool_call" | "tool_call_update" => {
                let Some(subagent) = subagent else {
                    return;
                };
                let native_task_id = subagent_native_task_id(&lock(&subagent));
                for tool_call in self.normalized_tool_calls(notification) {
                    let Some(reported) = self.extract_subagent_update(&tool_call) else {
                        self.project_subagent_tool(
                            &subagent,
                            session_id,
                            AcpSubagentToolUpdate::Call(tool_call),
                            None,
                            Some(context),
                        );
                        continue;
                    };
                    if reported.native_task_id == native_task_id
                        || reported.child_session_id.as_deref() == Some(session_id)
                    {
                        self.emit_subagent(context, &reported).await;
                    }
                }
            }
            "tool_call_content_chunk" => {
                if let Some(subagent) = subagent {
                    self.project_subagent_tool(
                        &subagent,
                        session_id,
                        AcpSubagentToolUpdate::ContentChunk(update.clone()),
                        None,
                        Some(context),
                    );
                }
            }
            _ => {
                let displayable = match kind {
                    "agent_message_chunk" => {
                        acp_content_block_display_text(&update["content"]).is_some()
                    }
                    "agent_message" => update.get("content").is_some(),
                    _ => false,
                };
                if !displayable {
                    return;
                }
                if let Some(subagent) = subagent {
                    self.project_subagent_notification(&subagent, notification, context)
                        .await;
                    return;
                }
                let mut turn = lock(context);
                let pending = &mut turn.pending_subagent_notifications;
                match pending.get_mut(session_id) {
                    Some(buffered) => buffered.push(notification.clone()),
                    None => pending.insert(session_id.to_owned(), vec![notification.clone()]),
                }
            }
        }
    }

    /// `handleSessionUpdate`.
    pub async fn handle_session_update(self: &Arc<Self>, notification: &Value) {
        let active = self.active_turn();
        let context = active.as_ref();
        let flavor = self.flavor();
        let update = &notification["update"];
        let kind = update["sessionUpdate"].as_str().unwrap_or_default();
        let session_id = notification["sessionId"].as_str().unwrap_or_default();
        let is_finalized = || context.is_some_and(|context| lock(context).finalized);
        if flavor.extract_subagent_session_event.is_some()
            && self.with_state(|state| {
                state.follows_agent_work_state
                    && state.active_session_id.as_deref() != Some(session_id)
                    && state.stopped_run_quarantine
            })
        {
            return;
        }
        if self
            .project_agent_terminal_update(notification, context)
            .await
        {
            return;
        }
        if self
            .parts
            .project_detached_background_command(self, notification, context)
            .await
        {
            return;
        }
        if flavor.reply_ends_with_usage_update {
            match context {
                // A reply can end before its continuation run starts; replay its end with its
                // output.
                None => {
                    if kind == "usage_update" {
                        self.with_state(|state| {
                            if !state.wake_buffer.is_empty() {
                                state.wake_buffer.push(notification.clone());
                            }
                        });
                    }
                }
                Some(context) if lock(context).native_thread_id == session_id => {
                    if kind == "usage_update" {
                        let prompt_settled = {
                            let mut turn = lock(context);
                            turn.reply_open = false;
                            turn.prompt_settled
                        };
                        if prompt_settled {
                            self.parts.idle_reported_subagents(self, context).await;
                        }
                        self.parts.rearm_deferred_finalize(self, context).await;
                    } else if acp_root_session_update_ingests_output(notification) {
                        lock(context).reply_open = true;
                    }
                }
                Some(_) => {}
            }
        }
        if matches!(kind, "usage_update" | "session_info_update") {
            self.project_session_state(notification, session_id, context);
            return;
        }
        if self
            .parts
            .follow_native_child(self, notification, context)
            .await
        {
            return;
        }
        let user_message = matches!(kind, "user_message" | "user_message_chunk");
        if self.with_state(|state| {
            state.follows_agent_work_state
                && !state.stopped_run_quarantine
                && state.active_session_id.as_deref() == Some(session_id)
        }) {
            if kind == "state_update" {
                self.with_state(|state| state.agent_work = Some(update.clone()));
            }
            if user_message {
                self.with_state(|state| {
                    state.agent_work =
                        Some(json!({ "sessionUpdate": "state_update", "state": "running" }));
                });
                if let Some(context) = context {
                    let mut turn = lock(context);
                    turn.work_accepted = true;
                    if !turn.finalized {
                        return;
                    }
                }
            }
            match context {
                Some(context) => {
                    if kind == "state_update" && update["state"] == "idle" {
                        self.settle_idle_work(context).await;
                    }
                }
                None => {
                    if acp_root_session_update_ingests_output(notification)
                        || user_message
                        || (kind == "state_update" && update["state"] == "running")
                    {
                        self.buffer_wake(notification);
                        self.parts.offer_continuation_run(self, session_id).await;
                        return;
                    }
                }
            }
        }
        if let Some(context) = context
            && lock(context).finalized
            && self
                .apply_finalized_active_turn_subagent_terminal(context, notification)
                .await
        {
            return;
        }
        let agent_chunk = matches!(kind, "agent_message_chunk" | "agent_thought_chunk");
        if agent_chunk && context.is_some() {
            let finalized = is_finalized();
            let suppressed = self.with_state(|state| {
                if finalized
                    && !state.handled_background_task_ids_in_active_turn.is_empty()
                    && state.mid_turn_unreported_completed_task_ids.is_empty()
                {
                    state.suppress_post_settle_monitor_prompt = true;
                }
                state.suppress_post_settle_monitor_prompt
            });
            if suppressed {
                return;
            }
        }
        if is_finalized()
            && kind == "user_message_chunk"
            && let Some(text) = text_content(update)
        {
            self.apply_late_mutations(session_id, text).await;
            return;
        }
        let Some(context) = context else {
            self.handle_detached_update(notification, session_id).await;
            return;
        };
        if is_finalized() {
            return;
        }
        if !self.active_session_is(session_id) {
            self.handle_child_update(context, notification, session_id)
                .await;
            return;
        }
        let ended_early = {
            let turn = lock(context);
            (turn.prompt_settled && !acp_is_provider_continuation_message(&turn.input.message))
                .then_some(turn.prompt_settled_status)
        };
        if let Some(settled_status) = ended_early
            && flavor
                .is_provider_wake_notification
                .as_ref()
                .is_some_and(|is_wake| is_wake(notification))
        {
            if self.parts.has_deferred_background_work(self, context, None) {
                self.buffer_wake(notification);
                return;
            }
            self.parts
                .finalize_turn(
                    self,
                    context,
                    settled_status.unwrap_or(AcpTurnEndStatus::Completed),
                    None,
                    AcpFinalizeTurnOptions::default(),
                )
                .await;
            let wake = self.parts.buffer_post_settle_wake(self, notification).await;
            if wake.offer_continuation {
                self.parts.offer_continuation_run(self, session_id).await;
            }
            return;
        }
        if !matches!(
            kind,
            "tool_call_update" | "plan" | "plan_update" | "plan_removed"
        ) && acp_root_session_update_ingests_output(notification)
        {
            self.emit_provider_retry(context, RetryTurnItemStatus::Completed);
        }
        if user_message && self.echoes_prompt(context, update, kind) {
            return;
        }
        self.project_root_update(context, notification, kind).await;
        self.parts.rearm_deferred_finalize(self, context).await;
    }

    /// ACP v2 prompt acknowledgments lack a messageId; correlate one full echo by content.
    fn echoes_prompt(&self, context: &AcpTurnRef, update: &Value, kind: &str) -> bool {
        let mut turn = lock(context);
        let Some(outgoing_prompt) = &turn.outgoing_prompt else {
            return false;
        };
        let message_id = update["messageId"].as_str();
        if turn.consumed_prompt_message_id.is_none()
            && kind == "user_message"
            && update["content"].as_array() == Some(outgoing_prompt)
        {
            turn.consumed_prompt_message_id = message_id.map(str::to_owned);
        }
        turn.consumed_prompt_message_id.is_some()
            && turn.consumed_prompt_message_id.as_deref() == message_id
    }

    async fn emit_plain_tool(self: &Arc<Self>, context: &AcpTurnRef, tool: AcpToolCallState) {
        self.parts.emit_tool(self, context, tool, None, None).await;
    }

    /// The `switch` over a live root update.
    async fn project_root_update(
        self: &Arc<Self>,
        context: &AcpTurnRef,
        notification: &Value,
        kind: &str,
    ) {
        let update = &notification["update"];
        let content = &update["content"];
        let message_id = update["messageId"].as_str();
        let native_turn_id = lock(context).native_turn_id.clone();
        match kind {
            "state_update" => {
                let tool_call_id = format!("{native_turn_id}:requires-action");
                if update["state"] == "requires_action" {
                    let tool = AcpToolCallState {
                        kind: Some("other".to_owned()),
                        title: Some("Action required".to_owned()),
                        ..tool_state(
                            &tool_call_id,
                            AcpToolCallStatus::RequiresAction,
                            json!({ "state": "requires_action" }),
                        )
                    };
                    self.emit_plain_tool(context, tool).await;
                } else if let Some(mut tool) = turn_tool(context, &tool_call_id)
                    .filter(|tool| tool.status == Some(AcpToolCallStatus::RequiresAction))
                {
                    tool.status = Some(AcpToolCallStatus::Completed);
                    tool.data
                        .insert("state".to_owned(), update["state"].clone());
                    self.emit_plain_tool(context, tool).await;
                }
            }
            "agent_message_chunk" => {
                let Some(text) = acp_content_block_display_text(content) else {
                    return;
                };
                let unreported = self
                    .with_state(|state| !state.mid_turn_unreported_completed_task_ids.is_empty());
                let reported: Vec<String> = {
                    let mut turn = lock(context);
                    if turn.pending_injected_report.is_empty() {
                        if turn.assistant.current.is_none() && turn.prompt_settled && unreported {
                            turn.early_injected_report_observed = true;
                        }
                        Vec::new()
                    } else {
                        turn.pending_injected_report.drain().collect()
                    }
                };
                if !reported.is_empty() {
                    self.parts
                        .clear_mid_turn_unreported_task_ids(self, &reported);
                }
                self.append_text(context, AcpTextKind::Assistant, &text, message_id)
                    .await;
            }
            "agent_thought_chunk" => {
                if let Some(text) = acp_content_block_display_text(content) {
                    self.append_text(context, AcpTextKind::Reasoning, &text, message_id)
                        .await;
                }
            }
            "user_message" | "agent_message" | "agent_thought" => {
                let Some(content) = update.get("content") else {
                    return;
                };
                let text_kind = match kind {
                    "user_message" => AcpTextKind::User,
                    "agent_message" => AcpTextKind::Assistant,
                    _ => AcpTextKind::Reasoning,
                };
                self.replace_text(
                    context,
                    text_kind,
                    &blocks_text(content),
                    message_id.unwrap_or_default(),
                )
                .await;
            }
            "tool_call_content_chunk" => {
                self.project_tool_content_chunk(context, update).await;
            }
            "compaction_summary_chunk" => {
                if let Some(text) = acp_content_block_display_text(content) {
                    let compaction_id = update["compactionId"].as_str().unwrap_or_default();
                    let tool_call_id = format!("acp-compaction:{compaction_id}");
                    let previous =
                        turn_tool(context, &tool_call_id).unwrap_or_else(|| AcpToolCallState {
                            kind: Some("think".to_owned()),
                            title: Some("Compact context".to_owned()),
                            ..tool_state(
                                &tool_call_id,
                                AcpToolCallStatus::InProgress,
                                json!({ "toolCallId": tool_call_id }),
                            )
                        });
                    self.emit_plain_tool(context, append_tool_output_text(&previous, &text))
                        .await;
                }
            }
            "user_message_chunk" => {
                if let Some(text) = text_content(update) {
                    self.project_injected_notice(context, text).await;
                }
            }
            _ => {
                for event in parse_session_update_event(notification).events {
                    match event {
                        AcpParsedSessionEvent::ToolCallUpdated {
                            tool_call,
                            raw_payload,
                        } => {
                            self.parts
                                .emit_tool(self, context, tool_call, None, Some(raw_payload))
                                .await;
                        }
                        AcpParsedSessionEvent::PlanUpdated { payload, .. } => {
                            self.parts
                                .emit_plan(self, context, payload, kind != "plan")
                                .await;
                        }
                        AcpParsedSessionEvent::NoticeReceived {
                            title, description, ..
                        } => {
                            self.parts
                                .emit_notice(self, context, AcpNotice { title, description })
                                .await;
                        }
                        AcpParsedSessionEvent::UnknownUpdate { update_type, .. } => {
                            let tool = AcpToolCallState {
                                kind: Some("other".to_owned()),
                                title: Some(format!("Unsupported ACP update: {update_type}")),
                                ..tool_state(
                                    &format!("{native_turn_id}:unsupported:{update_type}"),
                                    AcpToolCallStatus::Completed,
                                    json!({ "updateType": update_type }),
                                )
                            };
                            self.emit_plain_tool(context, tool).await;
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    async fn project_tool_content_chunk(self: &Arc<Self>, context: &AcpTurnRef, update: &Value) {
        let content = &update["content"];
        let text = match content["type"].as_str() {
            Some("content") => acp_content_block_display_text(&content["content"]),
            Some("diff") if content.get("changes").is_some() => {
                content["patch"]["text"].as_str().map(str::to_owned)
            }
            Some("diff") => content["newText"].as_str().map(str::to_owned),
            _ => None,
        };
        let Some(text) = text else {
            return;
        };
        let tool_call_id = update["toolCallId"].as_str().unwrap_or_default();
        let mut previous = turn_tool(context, tool_call_id).unwrap_or_else(|| {
            tool_state(
                tool_call_id,
                AcpToolCallStatus::InProgress,
                json!({ "toolCallId": tool_call_id }),
            )
        });
        // Text chunks extend the content list so a later content replacement still shows.
        let next = if previous.data.contains_key("rawOutput") {
            append_tool_output_text(&previous, &text)
        } else if content["type"] == "content" {
            let content = append_tool_content_text(previous.data.get("content"), &text);
            previous
                .data
                .insert("content".to_owned(), Value::Array(content));
            previous
        } else {
            let before = previous
                .data
                .get("content")
                .and_then(text_from_unknown)
                .unwrap_or_default();
            set_tool_output_text(&previous, &format!("{before}{text}"))
        };
        self.emit_plain_tool(context, next).await;
    }

    /// The `user_message_chunk` branch: background task and subagent notices.
    async fn project_injected_notice(self: &Arc<Self>, context: &AcpTurnRef, text: &str) {
        if let Some(extract) = &self.flavor().extract_background_tool_mutation {
            let mutations = extract(text);
            let terminal: Vec<String> = mutations
                .iter()
                .filter(|mutation| mutation.status != AcpBackgroundTaskStatus::Running)
                .map(|mutation| mutation.task_id.clone())
                .collect();
            let report_arrived_first = {
                let mut turn = lock(context);
                let arrived = turn.early_injected_report_observed && !terminal.is_empty();
                if arrived {
                    turn.early_injected_report_observed = false;
                }
                arrived
            };
            if report_arrived_first {
                self.parts
                    .clear_mid_turn_unreported_task_ids(self, &terminal);
            }
            for mutation in mutations {
                let ended = mutation.status != AcpBackgroundTaskStatus::Running;
                let previous = {
                    let turn = lock(context);
                    turn.tool_call_ids_by_background_task_id
                        .get(&mutation.task_id)
                        .and_then(|tool_call_id| turn.tool_state.tools.get(tool_call_id))
                        .map(|tool| tool.call.clone())
                };
                if let Some(mut previous) = previous {
                    if ended {
                        self.parts
                            .mark_awaiting_background_hydration(self, context, &mutation.task_id)
                            .await;
                    }
                    // A finished task's tool stays open until its output is hydrated.
                    previous.status = Some(AcpToolCallStatus::InProgress);
                    self.emit_plain_tool(
                        context,
                        append_tool_output_text(&previous, &mutation.append_output),
                    )
                    .await;
                }
                self.apply_background_task_mutation_running(&mutation.task_id, mutation.status);
                if ended && !report_arrived_first {
                    self.parts
                        .mark_pending_injected_report(self, context, &mutation.task_id)
                        .await;
                }
            }
        }
        if let Some(extract) = &self.flavor().extract_subagent_end_notice
            && let Some(notice) = extract(text)
        {
            let subagent = lock(context)
                .subagents_by_session_id
                .get(&notice.child_session_id)
                .cloned();
            // Agents may answer without hydrating output; finish the subagent so deferred finalize
            // can close.
            let reported = subagent.and_then(|subagent| {
                let subagent = lock(&subagent);
                acp_subagent_status_blocks_turn_settlement(
                    subagent.task["status"].as_str().unwrap_or_default(),
                )
                .then(|| {
                    end_notice_update(
                        &subagent,
                        native_task_ref_id(&subagent)
                            .unwrap_or(&notice.child_session_id)
                            .to_owned(),
                        &notice.child_session_id,
                        notice.status,
                        None,
                    )
                })
            });
            if let Some(reported) = reported {
                self.emit_subagent(context, &reported).await;
            }
        }
    }
}

impl AcpSessionUpdatePart for AcpAdapterParts {
    fn stop_reason_failure(
        &self,
        session: &AcpSessionRef,
        stop_reason: Option<&str>,
        error: Option<&Value>,
    ) -> Option<OrchestrationV2ProviderFailure> {
        session.stop_reason_failure(stop_reason, error)
    }
    fn settle_idle_work<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
    ) -> BoxFuture<'a, ()> {
        Box::pin(session.settle_idle_work(context))
    }
    fn await_request_turn<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        generation: u64,
    ) -> BoxFuture<'a, bool> {
        Box::pin(session.await_request_turn(generation))
    }
    fn holding_agent_request<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        generation: u64,
        effect: BoxFuture<'a, Result<Value, AcpError>>,
    ) -> BoxFuture<'a, Result<Value, AcpError>> {
        Box::pin(session.holding_agent_request(generation, effect))
    }
    fn record_loaded_history<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        notification: &'a Value,
        live: bool,
    ) -> BoxFuture<'a, ()> {
        Box::pin(session.record_loaded_history(notification, live))
    }
    fn handle_session_update<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        notification: &'a Value,
    ) -> BoxFuture<'a, ()> {
        Box::pin(session.handle_session_update(notification))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::time::Duration;

    use pretty_assertions::assert_eq;

    use super::super::acp_completed_turn_should_terminalize_tool::acp_subagent_has_pending_background_work;
    use super::super::acp_model_selection_error::{
        AcpBackgroundToolMutation, AcpSubagentEndNotice,
    };
    use super::super::acp_session::AcpSessionFlavor;
    use super::super::acp_session_test_support::{TestSession, subagent, turn};
    use super::super::node_status::AcpTurnTool;
    use super::*;

    async fn running_with(
        configure: impl FnOnce(&mut AcpSessionFlavor),
    ) -> (TestSession, AcpTurnRef) {
        let test = TestSession::open(configure).await;
        let context = turn();
        test.session.with_state(|state| {
            state.active_turn = Some(Arc::clone(&context));
            state.active_session_id = Some("root".to_owned());
        });
        (test, context)
    }

    async fn running() -> (TestSession, AcpTurnRef) {
        running_with(|_| {}).await
    }

    async fn send(test: &TestSession, session_id: &str, update: Value) {
        for name in ["project_detached_background_command", "follow_native_child"] {
            test.parts.queue(name, false);
        }
        test.session
            .handle_session_update(&json!({ "sessionId": session_id, "update": update }))
            .await;
    }

    /// The parts called for one root update, without the two that see every update.
    async fn calls(test: &TestSession, update: Value) -> Vec<&'static str> {
        test.parts.take_calls();
        send(test, "root", update).await;
        test.parts
            .take_calls()
            .into_iter()
            .filter(|call| {
                !["project_detached_background_command", "follow_native_child"].contains(call)
            })
            .collect()
    }

    fn chunk(kind: &str, id: &str, text: &str) -> Value {
        json!({
            "sessionUpdate": kind,
            "messageId": id,
            "content": { "type": "text", "text": text },
        })
    }

    fn tools(test: &TestSession) -> Vec<Value> {
        test.parts
            .arguments("emit_tool")
            .into_iter()
            .map(|arguments| arguments["tool"].clone())
            .collect()
    }

    fn track(context: &AcpTurnRef, tool: AcpToolCallState) {
        lock(context).tool_state.tools.insert(
            tool.tool_call_id.clone(),
            AcpTurnTool {
                call: tool,
                background_command_task_id: None,
            },
        );
    }

    fn base64(text: &str) -> String {
        const DIGITS: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut encoded = String::new();
        for bytes in text.as_bytes().chunks(3) {
            let bits = bytes.iter().enumerate().fold(0_u32, |bits, (index, byte)| {
                bits | u32::from(*byte) << (16 - 8 * index)
            });
            for digit in 0..4 {
                if digit > bytes.len() {
                    encoded.push('=');
                } else {
                    encoded.push(char::from(DIGITS[(bits >> (18 - 6 * digit)) as usize & 63]));
                }
            }
        }
        encoded
    }

    fn output_chunk(text: &str) -> Value {
        json!({
            "sessionUpdate": "terminal_output_chunk",
            "terminalId": "term",
            "data": base64(text),
        })
    }

    /// The five "resumes ACP text segments when $label" cases.
    #[tokio::test]
    async fn text_segments_resume() {
        let answer = |id: &str, text: &str| Some(chunk("agent_message_chunk", id, text));
        let thought = |id: &str, text: &str| Some(chunk("agent_thought_chunk", id, text));
        let message = |id: &str, text: &str| {
            Some(json!({
                "sessionUpdate": "agent_message",
                "messageId": id,
                "content": [{ "type": "text", "text": text }],
            }))
        };
        let assistant = "assistant_message";
        for (steps, expected) in [
            (
                vec![
                    answer("answer", "First. "),
                    None,
                    thought("thought", "Thinking"),
                    answer("answer", "Second."),
                ],
                vec![(assistant, "First. Second."), ("reasoning", "Thinking")],
            ),
            (
                vec![answer("a", "A1 "), answer("b", "B1"), answer("a", "A2")],
                vec![(assistant, "A1 A2"), (assistant, "B1")],
            ),
            (
                vec![
                    answer("answer", "stale"),
                    thought("thought", "Thinking"),
                    message("answer", "fresh "),
                    thought("thought", " more"),
                    answer("answer", "tail"),
                ],
                vec![(assistant, "fresh tail"), ("reasoning", "Thinking more")],
            ),
            (
                vec![answer("answer", "A"), answer(" answer ", "B")],
                vec![(assistant, "A"), (assistant, "B")],
            ),
            (
                vec![message(" answer ", "A"), answer(" answer ", "B")],
                vec![(assistant, "AB")],
            ),
        ] {
            let (mut test, context) = running().await;
            for step in steps {
                match step {
                    Some(update) => send(&test, "root", update).await,
                    None => {
                        test.settle().await;
                        test.host.advance(Duration::from_secs(1));
                        test.settle().await;
                    }
                }
            }
            test.session.close_text_streams(&context).await;
            let mut history: Vec<Vec<Value>> = Vec::new();
            for event in test.drain() {
                let Some(item) = event.get("turnItem") else {
                    continue;
                };
                match history
                    .iter_mut()
                    .find(|snapshots| snapshots[0]["id"] == item["id"])
                {
                    Some(snapshots) => snapshots.push(item.clone()),
                    None => history.push(vec![item.clone()]),
                }
            }
            let texts: Vec<_> = history
                .iter()
                .map(|snapshots| {
                    let last = snapshots.last().unwrap();
                    assert_eq!(last["status"], "completed");
                    for snapshot in snapshots {
                        assert_eq!(snapshot["ordinal"], last["ordinal"]);
                        assert_eq!(snapshot["startedAt"], last["startedAt"]);
                    }
                    (
                        last["type"].as_str().unwrap(),
                        last["text"].as_str().unwrap(),
                    )
                })
                .collect();
            assert_eq!(texts, expected);
        }
    }

    /// "keeps a completed tool's status when its linked ACP terminal streams output".
    #[tokio::test]
    async fn a_linked_terminal_does_not_reopen_its_tool() {
        let (test, context) = running().await;
        test.session.with_state(|state| {
            state.embedded_terminals.remember(
                super::super::acp_completed_turn_should_terminalize_tool::AcpEmbeddedTerminals {
                    session_id: "root".to_owned(),
                    terminal_ids: vec!["term".to_owned()],
                    tool_call_id: "linked".to_owned(),
                },
            );
        });
        track(
            &context,
            tool_state("linked", AcpToolCallStatus::Completed, json!({})),
        );
        send(
            &test,
            "root",
            json!({
                "sessionUpdate": "terminal_update",
                "terminalId": "term",
                "command": "npm run dev",
            }),
        )
        .await;
        send(&test, "root", output_chunk("still running")).await;
        let tools = tools(&test);
        assert_eq!(tools.len(), 2);
        assert_eq!(tools[1]["toolCallId"], "linked");
        assert_eq!(tools[1]["command"], "npm run dev");
        assert_eq!(tools[1]["data"]["rawOutput"]["text"], "still running");
        assert!(tools.iter().all(|tool| tool["status"] == "completed"));
    }

    /// "projects only the tail of long ACP terminal output", the projection's part.
    #[tokio::test]
    async fn a_terminal_of_its_own_shows_the_tail_and_its_exit() {
        let (test, _) = running().await;
        let full: String = (1..=(1024 * 1024) / 64)
            .map(|line| format!("{line:08} {}\n", "x".repeat(54)))
            .collect();
        send(&test, "root", output_chunk(&full)).await;
        let tool = tools(&test).remove(0);
        assert_eq!(tool["toolCallId"], "acp-agent-terminal:term");
        assert_eq!(tool["status"], "inProgress");
        assert_eq!(tool["title"], "Terminal");
        let shown = tool["data"]["rawOutput"]["text"].as_str().unwrap();
        assert!(shown == &full[full.len() - 320 * 1024..]);
        for (code, status) in [(0, "completed"), (1, "failed")] {
            send(
                &test,
                "root",
                json!({
                    "sessionUpdate": "terminal_update",
                    "terminalId": "term",
                    "exitStatus": { "exitCode": code },
                }),
            )
            .await;
            assert_eq!(tools(&test).last().unwrap()["status"], status);
        }
    }

    #[test]
    fn suffixes_keep_whole_characters() {
        assert_eq!(utf16_suffix("abc", 2), "bc");
        assert_eq!(utf16_suffix("abc", 9), "abc");
        assert_eq!(utf16_suffix("a😀b", 2), "b");
        assert_eq!(utf16_suffix("a😀b", 3), "😀b");
    }

    /// "persists context usage the agent reports after its prompt settles", the update's part.
    #[tokio::test]
    async fn late_usage_is_session_scoped_and_leaves_the_thread_idle() {
        let (mut test, _) = running().await;
        test.session.with_state(|state| {
            state.active_turn = None;
            state.provider_thread_by_native_session_id.insert(
                "root".to_owned(),
                json!({ "id": "provider-thread", "status": "active" }),
            );
        });
        send(
            &test,
            "root",
            json!({ "sessionUpdate": "usage_update", "used": 13101, "size": 1048576 }),
        )
        .await;
        let events = test.drain();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["type"], "provider_thread.updated");
        assert_eq!(events[0]["sessionScoped"], true);
        assert_eq!(
            events[0]["providerThread"]["contextUsage"]["usedTokens"],
            13101
        );
        assert_eq!(events[0]["providerThread"]["status"], "idle");
    }

    #[tokio::test]
    async fn a_running_turn_keeps_its_usage_and_status() {
        let (mut test, context) = running().await;
        test.session.with_state(|state| {
            state.provider_thread_by_native_session_id.insert(
                "root".to_owned(),
                json!({ "id": "provider-thread", "status": "active" }),
            );
        });
        send(
            &test,
            "root",
            json!({ "sessionUpdate": "usage_update", "used": 5, "size": 10 }),
        )
        .await;
        assert_eq!(
            lock(&context).context_usage.as_ref().unwrap()["usedTokens"],
            5
        );
        let events = test.drain();
        assert_eq!(events[0]["providerThread"]["status"], "active");
        assert_eq!(events[0].get("sessionScoped"), None);
    }

    fn follow_work(test: &TestSession) {
        test.session
            .with_state(|state| state.follows_agent_work_state = true);
    }

    #[tokio::test]
    async fn idle_settles_only_accepted_work() {
        let (test, context) = running().await;
        follow_work(&test);
        let idle = |reason: &str| json!({ "sessionUpdate": "state_update", "state": "idle", "stopReason": reason });
        assert!(
            !calls(&test, idle("end_turn"))
                .await
                .contains(&"finalize_turn")
        );
        lock(&context).work_accepted = true;
        for (reason, status) in [
            ("end_turn", "completed"),
            ("cancelled", "cancelled"),
            ("error", "failed"),
        ] {
            let called = calls(&test, idle(reason)).await;
            assert_eq!(
                called.contains(&"terminalize_open_foreground_tools"),
                status == "failed"
            );
            let ended = test.parts.arguments("finalize_turn").pop().unwrap();
            assert_eq!(ended["status"], status);
            assert_eq!(ended["failure"].is_null(), status != "failed");
        }
        test.session
            .with_state(|state| state.agent_requests.insert(1));
        assert!(
            !calls(&test, idle("end_turn"))
                .await
                .contains(&"finalize_turn")
        );
    }

    #[tokio::test]
    async fn a_cancelled_idle_during_stop_marks_the_turn_interrupted() {
        let (test, context) = running().await;
        follow_work(&test);
        lock(&context).work_accepted = true;
        test.session.with_state(|state| {
            state.pending_stop_close_turn = Some(Arc::clone(&context));
            state.agent_work = Some(json!({ "state": "idle", "stopReason": "cancelled" }));
        });
        test.session.settle_idle_work(&context).await;
        assert!(lock(&context).interrupted);
        assert_eq!(
            test.parts.arguments("finalize_turn")[0]["status"],
            "cancelled"
        );
    }

    #[tokio::test]
    async fn detached_output_is_buffered_and_offers_a_run() {
        let (test, _) = running().await;
        follow_work(&test);
        test.session.with_state(|state| state.active_turn = None);
        test.parts.queue("offer_continuation_run", true);
        assert_eq!(
            calls(&test, chunk("agent_message_chunk", "m", "hello")).await,
            ["offer_continuation_run"]
        );
        assert_eq!(test.session.with_state(|state| state.wake_buffer.len()), 1);
    }

    #[tokio::test]
    async fn a_request_waits_for_a_turn_or_a_stop() {
        for (attached, expected) in [(true, true), (false, false)] {
            let (test, context) = running().await;
            follow_work(&test);
            test.session.with_state(|state| state.active_turn = None);
            test.parts.queue("offer_continuation_run", true);
            let session = Arc::clone(&test.session);
            let waiting = tokio::spawn(async move { session.await_request_turn(0).await });
            test.settle().await;
            assert!(!waiting.is_finished());
            let signal = test.session.with_state(|state| {
                state.active_turn = attached.then_some(context);
                state.turn_attached.clone()
            });
            signal.succeed(attached);
            assert_eq!(waiting.await.unwrap(), expected);
        }
    }

    #[tokio::test]
    async fn a_held_request_keeps_the_agent_busy_until_it_ends() {
        let (test, context) = running().await;
        follow_work(&test);
        lock(&context).work_accepted = true;
        test.session.with_state(|state| {
            state.agent_work = Some(json!({ "state": "idle", "stopReason": "end_turn" }));
        });
        for cancelled in [false, true] {
            test.parts.take_calls();
            let done: AcpDeferred = AcpDeferred::new();
            let (session, gate) = (Arc::clone(&test.session), done.clone());
            let held = tokio::spawn(async move {
                let effect = Box::pin(async move {
                    gate.wait().await;
                    Ok(json!({}))
                });
                session.holding_agent_request(0, effect).await
            });
            test.settle().await;
            assert_eq!(
                test.session.with_state(|state| state.agent_requests.len()),
                1
            );
            test.session.settle_idle_work(&context).await;
            assert_eq!(test.parts.calls(), Vec::<&str>::new());
            if cancelled {
                held.abort();
            } else {
                done.succeed(());
                held.await.unwrap().unwrap();
            }
            test.settle().await;
            assert_eq!(test.parts.calls(), ["finalize_turn"]);
            assert!(
                test.session
                    .with_state(|state| state.agent_requests.is_empty())
            );
        }
    }

    #[tokio::test]
    async fn a_prompt_echo_is_not_shown_again() {
        let (mut test, context) = running().await;
        let content = json!([{ "type": "text", "text": "Go" }]);
        lock(&context).outgoing_prompt = content.as_array().cloned();
        let message = |id: &str, content: &Value| json!({ "sessionUpdate": "user_message", "messageId": id, "content": content });
        send(&test, "root", message("echo", &content)).await;
        send(&test, "root", chunk("user_message_chunk", "echo", "Go")).await;
        assert_eq!(test.drain(), Vec::<Value>::new());
        send(
            &test,
            "root",
            message("other", &json!([{ "type": "text", "text": "More" }])),
        )
        .await;
        assert!(!test.drain().is_empty());
    }

    #[tokio::test]
    async fn action_required_opens_and_closes_a_tool() {
        let (test, context) = running().await;
        let state = |state: &str| json!({ "sessionUpdate": "state_update", "state": state });
        send(&test, "root", state("running")).await;
        assert_eq!(tools(&test).len(), 0);
        send(&test, "root", state("requires_action")).await;
        let opened = tools(&test).remove(0);
        assert_eq!(opened["toolCallId"], "native-turn:requires-action");
        assert_eq!(opened["title"], "Action required");
        track(
            &context,
            tool_state(
                "native-turn:requires-action",
                AcpToolCallStatus::RequiresAction,
                json!({}),
            ),
        );
        send(&test, "root", state("running")).await;
        let closed = tools(&test).remove(1);
        assert_eq!(closed["status"], "completed");
        assert_eq!(closed["data"]["state"], "running");
    }

    #[tokio::test]
    async fn chunks_extend_the_tool_they_name() {
        let (test, context) = running().await;
        let text_chunk = json!({
            "sessionUpdate": "tool_call_content_chunk",
            "toolCallId": "tool",
            "content": { "type": "content", "content": { "type": "text", "text": "more" } },
        });
        send(&test, "root", text_chunk.clone()).await;
        assert!(tools(&test)[0]["data"]["content"].is_array());
        track(
            &context,
            tool_state(
                "tool",
                AcpToolCallStatus::InProgress,
                json!({ "rawOutput": "some " }),
            ),
        );
        send(&test, "root", text_chunk).await;
        assert_eq!(tools(&test)[1]["data"]["rawOutput"]["text"], "some more");
        send(
            &test,
            "root",
            json!({
                "sessionUpdate": "compaction_summary_chunk",
                "compactionId": "c",
                "content": { "type": "text", "text": "short" },
            }),
        )
        .await;
        let compaction = tools(&test).remove(2);
        assert_eq!(compaction["toolCallId"], "acp-compaction:c");
        assert_eq!(compaction["title"], "Compact context");
        assert_eq!(compaction["data"]["rawOutput"]["text"], "short");
    }

    #[tokio::test]
    async fn an_unknown_update_is_shown_as_unsupported() {
        let (test, _) = running().await;
        send(
            &test,
            "root",
            json!({
                "sessionUpdate": "_t3_unknown",
                "originalSessionUpdate": "timeline_update",
            }),
        )
        .await;
        let tool = tools(&test).remove(0);
        assert_eq!(
            tool["toolCallId"],
            "native-turn:unsupported:timeline_update"
        );
        assert_eq!(tool["title"], "Unsupported ACP update: timeline_update");
    }

    /// "advertises ACP session notices and shows them as system notices", the projection's part.
    #[tokio::test]
    async fn a_notice_neither_joins_nor_splits_the_reply() {
        let (mut test, context) = running().await;
        send(&test, "root", chunk("agent_message_chunk", "m", "before, ")).await;
        send(
            &test,
            "root",
            json!({ "sessionUpdate": "notice", "severity": "warning", "title": "skipped" }),
        )
        .await;
        send(&test, "root", chunk("agent_message_chunk", "m", "after")).await;
        test.session.close_text_streams(&context).await;
        assert_eq!(
            test.parts.arguments("emit_notice"),
            [json!({ "title": "skipped", "description": null })]
        );
        let last = test.drain().pop().unwrap();
        assert_eq!(last["turnItem"]["text"], "before, after");
    }

    fn mutates(flavor: &mut AcpSessionFlavor) {
        flavor.extract_background_tool_mutation = Some(Arc::new(|text| {
            text.strip_prefix("done:")
                .map(|task_id| AcpBackgroundToolMutation {
                    task_id: task_id.to_owned(),
                    status: AcpBackgroundTaskStatus::Completed,
                    append_output: "!".to_owned(),
                })
                .into_iter()
                .collect()
        }));
    }

    #[tokio::test]
    async fn a_finished_background_task_awaits_its_output() {
        let (test, context) = running_with(mutates).await;
        track(
            &context,
            tool_state(
                "tool",
                AcpToolCallStatus::Completed,
                json!({ "rawOutput": "out" }),
            ),
        );
        lock(&context)
            .tool_call_ids_by_background_task_id
            .insert("task".to_owned(), "tool".to_owned());
        assert_eq!(
            calls(&test, chunk("user_message_chunk", "u", "done:task")).await,
            [
                "mark_awaiting_background_hydration",
                "emit_tool",
                "mark_pending_injected_report",
                "rearm_deferred_finalize",
            ]
        );
        let tool = tools(&test).remove(0);
        assert_eq!(tool["status"], "inProgress");
        assert_eq!(tool["data"]["rawOutput"]["text"], "out!");
        lock(&context).finalized = true;
        assert_eq!(
            calls(&test, chunk("user_message_chunk", "u", "done:task")).await,
            ["apply_late_background_mutation"]
        );
    }

    #[tokio::test]
    async fn a_finalized_turn_ignores_later_output() {
        let (mut test, context) = running().await;
        lock(&context).finalized = true;
        send(&test, "root", chunk("agent_message_chunk", "m", "late")).await;
        assert_eq!(test.drain(), Vec::<Value>::new());
    }

    #[tokio::test]
    async fn child_messages_wait_for_their_subagent() {
        let (test, context) = running().await;
        send(&test, "child", chunk("agent_message_chunk", "m", "hi")).await;
        assert!(lock(&context).pending_subagent_notifications.is_empty());
        let (mut test, context) =
            running_with(|flavor| flavor.extract_subagent_update = Some(Arc::new(|_| None))).await;
        send(&test, "child", chunk("agent_message_chunk", "m", "hi")).await;
        assert_eq!(
            lock(&context)
                .pending_subagent_notifications
                .get("child")
                .unwrap()
                .len(),
            1
        );
        assert_eq!(test.drain(), Vec::<Value>::new());
        lock(&context)
            .subagents_by_session_id
            .insert("child".to_owned(), subagent());
        send(&test, "child", chunk("agent_message_chunk", "m", "hi")).await;
        assert!(!test.drain().is_empty());
    }

    fn reports_subagents(flavor: &mut AcpSessionFlavor) {
        flavor.extract_subagent_update = Some(Arc::new(|tool| {
            Some(AcpAdapterV2SubagentUpdate {
                native_task_id: tool.tool_call_id.clone(),
                prompt: String::new(),
                title: None,
                model: None,
                status: AcpSubagentUpdateStatus::Completed,
                child_session_id: None,
                result: Some("SUB_DONE".to_owned()),
                suppress_normal_tool: true,
            })
        }));
        flavor.extract_subagent_end_notice = Some(Arc::new(|text| {
            text.strip_prefix("ended:")
                .map(|child_session_id| AcpSubagentEndNotice {
                    child_session_id: child_session_id.to_owned(),
                    status: AcpSubagentStatus::Completed,
                })
        }));
    }

    /// "projects completed-root carryover eagerly and drain cannot resurrect it", the eager part.
    #[tokio::test]
    async fn a_detached_child_terminal_is_projected_once() {
        let (mut test, _) = running_with(reports_subagents).await;
        let carried = subagent();
        test.session.with_state(|state| {
            state.active_turn = None;
            state.carryover_subagents = Some(
                super::super::acp_completed_turn_should_terminalize_tool::AcpCarryoverSubagents {
                    session_id: "root".to_owned(),
                    projects_late_terminals: true,
                    subagents: vec![Arc::clone(&carried)],
                },
            );
        });
        for expected in [1, 0] {
            test.parts.queue(
                "buffer_post_settle_wake",
                AcpPostSettleWake {
                    buffered: false,
                    offer_continuation: false,
                    stop_processing: false,
                },
            );
            send(
                &test,
                "child",
                json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "task",
                    "status": "completed",
                }),
            )
            .await;
            let completed = test
                .drain()
                .iter()
                .filter(|event| event["turnItem"]["status"] == "completed")
                .count();
            assert_eq!(completed, expected);
        }
        assert_eq!(lock(&carried).task["result"], "SUB_DONE");
    }

    // AcpAdapterV2.test.ts:9483 "projects a child terminal in the completed-root finalization
    // window exactly once". It stops the clock between the end of the turn and its terminal; our
    // clock cannot wait, so the turn is put into that window here.
    #[tokio::test]
    async fn a_child_terminal_in_the_finalization_window_is_projected_once() {
        let (mut test, context) = running_with(reports_subagents).await;
        let child = subagent();
        {
            let mut turn = lock(&context);
            turn.finalized = true;
            turn.finalized_status = Some(AcpTurnEndStatus::Completed);
            turn.subagents.insert("task".to_owned(), Arc::clone(&child));
            turn.subagents_by_session_id
                .insert("child".to_owned(), Arc::clone(&child));
        }
        let completed = |events: Vec<Value>| {
            events
                .iter()
                .filter(|event| {
                    event["turnItem"]["type"] == "subagent"
                        && event["turnItem"]["status"] == "completed"
                })
                .count()
        };
        for expected in [1, 0] {
            let update = json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "task",
                "status": "completed",
            });
            send(&test, "child", update).await;
            assert_eq!(completed(test.drain()), expected);
        }
        assert!(!acp_subagent_has_pending_background_work(&lock(&child)));
    }

    #[tokio::test]
    async fn an_end_notice_closes_a_subagent_of_the_running_or_finished_turn() {
        for finalized in [
            None,
            Some(AcpTurnEndStatus::Completed),
            Some(AcpTurnEndStatus::Failed),
        ] {
            let (mut test, context) = running_with(reports_subagents).await;
            let child = subagent();
            {
                let mut turn = lock(&context);
                turn.finalized = finalized.is_some();
                turn.finalized_status = finalized;
                turn.subagents.insert("task".to_owned(), Arc::clone(&child));
                turn.subagents_by_session_id
                    .insert("child".to_owned(), Arc::clone(&child));
            }
            send(
                &test,
                "root",
                chunk("user_message_chunk", "u", "ended:child"),
            )
            .await;
            assert_eq!(lock(&child).task["status"], "completed");
            assert_eq!(
                test.drain().is_empty(),
                finalized == Some(AcpTurnEndStatus::Failed)
            );
        }
    }

    #[tokio::test]
    async fn loaded_history_belongs_to_the_loading_session() {
        let test = TestSession::open(mutates).await;
        test.session.with_state(|state| {
            state.active_session_id = Some("root".to_owned());
            state.loading_session_id = Some("loading".to_owned());
        });
        let record =
            |session_id: &str, update: Value| json!({ "sessionId": session_id, "update": update });
        let said = chunk("agent_thought_chunk", "m", "hm");
        test.session
            .record_loaded_history(&record("root", said.clone()), false)
            .await;
        assert_eq!(test.parts.calls(), Vec::<&str>::new());
        test.session
            .record_loaded_history(&record("loading", said), false)
            .await;
        test.session
            .record_loaded_history(
                &record("loading", chunk("user_message_chunk", "m", "done:task")),
                false,
            )
            .await;
        assert_eq!(
            test.parts.arguments("append_loaded_history"),
            [json!({ "role": "thought", "text": "hm", "replace": false })]
        );
        test.session
            .record_loaded_history(
                &record("loading", chunk("user_message_chunk", "m", "done:task")),
                true,
            )
            .await;
        assert_eq!(
            test.parts.arguments("apply_late_background_mutation"),
            [json!({ "taskId": "task", "status": "completed" })]
        );
    }

    #[tokio::test]
    async fn stop_reasons_without_an_end_are_failures() {
        let test = TestSession::open(|_| {}).await;
        assert!(
            test.session
                .stop_reason_failure(Some("end_turn"), None)
                .is_none()
        );
        assert!(test.session.stop_reason_failure(None, None).is_none());
        assert!(
            test.session
                .stop_reason_failure(Some("max_tokens"), None)
                .is_some()
        );
        let failure = test
            .session
            .stop_reason_failure(Some("error"), Some(&json!({ "code": 7, "message": "no" })))
            .unwrap();
        assert_eq!(serde_json::to_value(failure).unwrap()["message"], "no");
    }
}
