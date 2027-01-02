#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `packages/provider-acp/src/server/adapter.ts` `promptInactivityPaused` to
//! `followPrompt`: the silence watchdog, the parts of a prompt, and how a prompt settles its turn.

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::acp_completed_turn_should_terminalize_tool::{
    acp_subagent_status_blocks_turn_settlement, empty_snapshot_state,
};
use super::acp_model_selection_error::{AcpAttachmentPromptInput, AcpCause, add_acp_usage};
use super::acp_session::{AcpSession, T3AcpInstructionState};
use super::acp_session_parts::{
    AcpAdapterParts, AcpAppContextCommit, AcpFinalizeTurnOptions, AcpFinishedBackgroundTool,
    AcpPromptAppContext, AcpPromptEffect, AcpPromptPart, AcpPromptParts, AcpPromptSettle,
    AcpSessionRef,
};
use super::acp_session_scope::lock;
use super::node_status::{
    AcpBackgroundCommandStatus, AcpProjectedToolStatus, AcpTurnEndStatus, AcpTurnRef,
    PROMPT_OUTCOME_CHECK_TIMEOUT, PromptOutcomeCheck, tool_status,
};
use super::{
    ACP_HOST_SLEEP_TOLERANCE_MILLIS, ACP_PROMPT_INACTIVITY_SLICE_MILLIS, merge_acp_app_context,
};
use crate::adapter_event::{OrchestrationV2ProviderFailure, OrchestrationV2ProviderFailureClass};
use crate::provider_adapter_error::{ProviderAdapterFailureReason, ProviderAdapterV2Error};
use crate::provider_adapter_input::{
    ProviderAdapterV2AppContextEntry, ProviderAdapterV2SteerInput, ProviderAdapterV2TurnInput,
    ProviderAdapterV2TurnMessage,
};
use crate::provider_core::server_app_context::{
    AppContextEntry, format_app_context_entry, unsent_app_context,
};
use crate::provider_core::server_runtime_instructions::build_runtime_instructions;
use crate::provider_failure_text::{ProviderFailureInput, make_provider_failure};
use crate::provider_muse::server_adapter::launch_host::encode_base64;
use crate::server_acp_session_router::AcpError;
use crate::server_attachment_prompt::{
    is_provider_native_image_attachment, provider_message_text_with_attachment_paths,
};
use ortres_shared::js_text::{js_trim, js_trim_start};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RetireOutcome {
    Done,
    Rearm,
    Retired,
}

/// An [`AcpError`] as the `cause` value of `makeProviderFailure` and of an error `payload`.
pub fn acp_error_value(error: &AcpError) -> Value {
    let mut value = json!({
        "_tag": error.tag(),
        "message": error.error_message,
        "errorMessage": error.error_message,
    });
    let details = &error.details;
    if error.tag() == "AcpRequestError" {
        value["code"] = json!(error.code);
    } else if let Some(code) = details.exit_code {
        value["code"] = json!(code);
    }
    if let Some(pid) = details.pid {
        value["pid"] = json!(pid);
    }
    for (key, member) in [
        ("method", error.method.as_deref()),
        ("operation", error.operation.as_deref()),
        ("cause", error.cause.as_deref()),
        ("signal", details.signal.as_deref()),
        ("stderr", details.stderr.as_deref()),
    ] {
        if let Some(member) = member {
            value[key] = json!(member);
        }
    }
    if let Some(data) = &error.data {
        value["data"] = json!(data);
    }
    if let Some(source) = &details.source {
        value["cause"] = acp_error_value(source);
    }
    value
}

pub fn app_context_entries(
    entries: Option<&[ProviderAdapterV2AppContextEntry]>,
) -> Option<Vec<AppContextEntry>> {
    entries.map(|entries| {
        entries
            .iter()
            .map(|entry| AppContextEntry {
                key: entry.key.clone(),
                text: entry.text.clone(),
                trusted: entry.trusted,
            })
            .collect()
    })
}

/// A native command is one first word: `/name` then a space or the end. A path like `/src/app.ts`
/// has a slash inside that word, so it is ordinary prompt text.
pub fn is_native_slash_command(text: &str) -> bool {
    let Some(rest) = js_trim_start(text).strip_prefix('/') else {
        return false;
    };
    let token = rest
        .split(|character: char| character.is_whitespace())
        .next()
        .unwrap_or_default();
    !token.is_empty() && !token.contains('/')
}

/// `rollbackOfferedAppContext`; `Arc::ptr_eq` is the TypeScript `===`.
fn rollback_offered_app_context(context: &AcpTurnRef, app_context: Option<&AcpPromptAppContext>) {
    let Some(app_context) = app_context else {
        return;
    };
    let Some(offered) = &app_context.offered else {
        return;
    };
    let mut turn = lock(context);
    if turn
        .app_context_offered
        .as_ref()
        .is_some_and(|current| Arc::ptr_eq(current, offered))
    {
        turn.app_context_offered = app_context.before.clone();
    }
}

impl AcpSession {
    pub fn protocol_error(
        &self,
        detail: String,
        reason: Option<ProviderAdapterFailureReason>,
        payload: Option<Value>,
    ) -> ProviderAdapterV2Error {
        ProviderAdapterV2Error::Protocol {
            driver: self.driver().to_owned(),
            detail,
            reason,
            payload: payload.map(Box::new),
            cause: None,
        }
    }

    pub fn prompt_inactivity_paused(&self, context: &AcpTurnRef) -> bool {
        let (requests, pending) = self.with_state(|state| {
            (
                Arc::clone(&state.open_agent_requests),
                !state.pending_runtime_requests.is_empty(),
            )
        });
        if pending || !lock(&requests).is_empty() {
            return true;
        }
        let turn = lock(context);
        turn.tool_state.tools.values().any(|tool| {
            matches!(
                tool_status(tool.call.status),
                AcpProjectedToolStatus::Pending
                    | AcpProjectedToolStatus::Running
                    | AcpProjectedToolStatus::Waiting
            )
        }) || turn.subagents.values().any(|subagent| {
            acp_subagent_status_blocks_turn_settlement(
                lock(subagent).task["status"].as_str().unwrap_or_default(),
            )
        })
    }

    /// The caller holds the transition permit from the deadline check through process teardown,
    /// so Stop and the next turn see either a running prompt or a replaced runtime.
    pub async fn retire_inactive_prompt(
        self: &Arc<Self>,
        context: &AcpTurnRef,
        generation: u64,
        timeout_millis: i64,
        check_prompt_outcome: Option<&PromptOutcomeCheck>,
    ) -> bool {
        let retired = self
            .run_runtime_callback_at_generation(
                generation,
                self.retire_at_generation(
                    context,
                    generation,
                    timeout_millis,
                    check_prompt_outcome,
                ),
            )
            .await
            .unwrap_or(RetireOutcome::Done);
        if retired != RetireOutcome::Retired {
            return retired == RetireOutcome::Rearm;
        }
        let provider_turn_id = lock(context).provider_turn_id.clone();
        self.host.log_warning(
            "orchestration-v2.acp-prompt-inactive",
            json!({
                "driver": self.driver(),
                "providerSessionId": self.input.provider_session_id,
                "providerTurnId": provider_turn_id,
                "timeoutMillis": timeout_millis,
            }),
        );
        let scope = self.with_state(|state| state.runtime_scope.clone());
        if let Some(scope) = scope {
            scope.close().await;
        }
        false
    }

    async fn retire_at_generation(
        self: &Arc<Self>,
        context: &AcpTurnRef,
        generation: u64,
        timeout_millis: i64,
        check_prompt_outcome: Option<&PromptOutcomeCheck>,
    ) -> RetireOutcome {
        let is_active = self
            .active_turn()
            .is_some_and(|active| Arc::ptr_eq(&active, context));
        {
            let turn = lock(context);
            if turn.finalized
                || turn.interrupted
                || !is_active
                || turn.prompt_wire_settled.is_done()
            {
                return RetireOutcome::Done;
            }
        }
        let now = self.host.now_ms();
        if lock(context).last_progress_at + timeout_millis > now {
            return RetireOutcome::Rearm;
        }
        if self.prompt_inactivity_paused(context) {
            lock(context).last_progress_at = now;
            return RetireOutcome::Rearm;
        }
        // Cleared so that finalizing the turn does not stop this very fiber.
        lock(context).inactivity_watchdog = None;
        let requests = self.with_state(|state| Arc::clone(&state.open_agent_requests));
        lock(&requests).clear();
        self.quarantine_native_transport_at_generation(generation);
        self.advance_runtime_callback_generation();
        self.with_state(|state| state.runtime_restart_required = true);
        self.parts.cancel_pending_runtime_requests(self, true).await;
        self.parts
            .terminalize_open_foreground_tools(
                self,
                context,
                AcpBackgroundCommandStatus::Failed,
                false,
            )
            .await;
        // Bounded: it runs under the transition permit that Stop and the next turn wait on.
        let recorded = match check_prompt_outcome {
            None => None,
            Some(check) => {
                tokio::select! {
                    biased;
                    recorded = check(json!({ "stopReason": "end_turn" }), true) => recorded,
                    () = self.host.sleep(PROMPT_OUTCOME_CHECK_TIMEOUT) => {
                        self.host.log_error(
                            "failed to check a silent ACP prompt's outcome",
                            json!({ "driver": self.driver(), "cause": "TimeoutError" }),
                        );
                        None
                    }
                }
            }
        };
        let thread_disposition = recorded
            .as_ref()
            .map(|recorded| recorded.thread_disposition);
        let failure = recorded.map_or_else(
            || {
                let minutes = ((timeout_millis + 30_000) / 60_000).max(1);
                let harness = self
                    .flavor()
                    .runtime_harness
                    .as_deref()
                    .unwrap_or(self.driver());
                let unit = if minutes == 1 { "minute" } else { "minutes" };
                make_provider_failure(&ProviderFailureInput {
                    class: Some(OrchestrationV2ProviderFailureClass::ProviderError),
                    message: Some(&format!(
                        "{harness} sent nothing for {minutes} {unit}, so Ortres stopped the turn and restarted the agent. Send a message to continue."
                    )),
                    ..ProviderFailureInput::default()
                })
            },
            |recorded| recorded.failure,
        );
        self.parts
            .finalize_turn(
                self,
                context,
                AcpTurnEndStatus::Failed,
                Some(failure),
                AcpFinalizeTurnOptions {
                    child_turns_continue: false,
                    thread_disposition,
                },
            )
            .await;
        RetireOutcome::Retired
    }

    pub async fn watch_prompt_inactivity(
        self: &Arc<Self>,
        context: &AcpTurnRef,
        generation: u64,
        timeout_millis: i64,
        check_prompt_outcome: Option<PromptOutcomeCheck>,
    ) {
        let dispatched = lock(context).prompt_dispatched.clone();
        dispatched.wait().await;
        lock(context).last_progress_at = self.host.now_ms();
        loop {
            let slice_started_at = self.host.now_ms();
            let remaining = lock(context).last_progress_at + timeout_millis - slice_started_at;
            if remaining > 0 {
                let slice = remaining.min(ACP_PROMPT_INACTIVITY_SLICE_MILLIS);
                self.host
                    .sleep(Duration::from_millis(slice.unsigned_abs()))
                    .await;
                // Host sleep is not agent silence. Timers either fire late on wake (macOS,
                // Windows) or pause while the wall clock jumps (Linux); both overrun a short slice.
                let now = self.host.now_ms();
                if now - slice_started_at > slice + ACP_HOST_SLEEP_TOLERANCE_MILLIS {
                    lock(context).last_progress_at = now;
                }
                continue;
            }
            let rearm = self
                .runtime_transition_permit
                .with_permit(self.retire_inactive_prompt(
                    context,
                    generation,
                    timeout_millis,
                    check_prompt_outcome.as_ref(),
                ))
                .await;
            if !rearm {
                return;
            }
        }
    }

    pub async fn image_attachment_blocks(
        &self,
        attachments: &[Value],
    ) -> Result<Vec<Value>, ProviderAdapterV2Error> {
        let mut blocks = Vec::new();
        for attachment in attachments
            .iter()
            .filter(|attachment| is_provider_native_image_attachment(attachment))
        {
            let id = attachment["id"].as_str().unwrap_or_default();
            let Some(path) = self.host.resolve_attachment_path(attachment) else {
                return Err(self.protocol_error(
                    format!("Invalid attachment id '{id}'"),
                    None,
                    None,
                ));
            };
            let bytes = tokio::fs::read(&path).await.map_err(|cause| {
                self.protocol_error(
                    format!("Failed to read attachment '{id}'"),
                    Some(ProviderAdapterFailureReason::AttachmentUnreadable),
                    Some(json!({ "message": cause.to_string() })),
                )
            })?;
            blocks.push(json!({
                "type": "image",
                "data": encode_base64(&bytes),
                "mimeType": attachment["mimeType"],
            }));
        }
        Ok(blocks)
    }

    pub async fn prompt_attachment_blocks(
        &self,
        message_text: &str,
        attachments: &[Value],
    ) -> Result<Vec<Value>, ProviderAdapterV2Error> {
        // Without image prompts the saved path already in the message text is how the agent
        // reaches the image; a flavor's own builder checks the capabilities it is handed.
        let Some(build) = &self.flavor().build_attachment_prompt else {
            let supports_images = self
                .started
                .get()
                .is_some_and(|started| started.supports_image_prompts);
            return if supports_images {
                self.image_attachment_blocks(attachments).await
            } else {
                Ok(Vec::new())
            };
        };
        let prompt_capabilities = self.with_state(|state| {
            state
                .active_session_setup
                .as_ref()?
                .initialize_result
                .pointer("/agentCapabilities/promptCapabilities")
                .cloned()
        });
        let host = Arc::clone(&self.host);
        build(AcpAttachmentPromptInput {
            text: message_text.to_owned(),
            attachments: attachments.to_vec(),
            resolve_attachment_path: Arc::new(move |attachment| {
                host.resolve_attachment_path(attachment)
            }),
            prompt_capabilities,
        })
        .await
        .map_err(|cause| {
            self.protocol_error(
                "Failed to build ACP attachment prompt".to_owned(),
                None,
                Some(acp_error_value(&cause)),
            )
        })
    }

    /// `providerMessageTextWithAttachmentPaths` with the host's resolvers.
    pub fn message_text_with_attachment_paths(&self, text: &str, attachments: &[Value]) -> String {
        provider_message_text_with_attachment_paths(
            text,
            attachments,
            &|attachment| self.host.resolve_attachment_path(attachment),
            Some(&|path| self.host.resolve_extracted_text_path(path)),
        )
    }

    pub async fn resolve_prompt_parts(
        &self,
        turn_input: &ProviderAdapterV2TurnInput,
        session_id: &str,
    ) -> Result<AcpPromptParts, ProviderAdapterV2Error> {
        let flavor = self.flavor();
        let mcp_session = self.mcp_sessions.read(&turn_input.thread_id);
        let has_capability = |name: &str| {
            mcp_session
                .as_ref()
                .and_then(|session| session.capabilities.as_ref())
                .is_some_and(|capabilities| capabilities.contains(name))
        };
        let instruction_state = T3AcpInstructionState {
            interaction_mode: turn_input.runtime_policy.interaction_mode,
            has_t3_mcp: mcp_session.is_some(),
            has_device_tools: has_capability("device"),
            tools_instructed_by_mcp: Some(has_capability("server-instructions")),
        };
        let user_text = match &flavor.rewrite_user_text {
            None => turn_input.message.text.clone(),
            Some(rewrite) => rewrite(turn_input.message.text.clone(), turn_input.clone()).await,
        };
        let attachments = &turn_input.message.attachments;
        let message_text = self.message_text_with_attachment_paths(&user_text, attachments);
        let is_native_slash_command = is_native_slash_command(&user_text);
        let attachment_blocks = self
            .prompt_attachment_blocks(&message_text, attachments)
            .await?;
        // Read delivery state after the awaits above, so a compaction that lands while the prompt
        // is prepared still resends the notes in this prompt.
        let app_context = app_context_entries(turn_input.app_context.as_deref());
        let current_tag = super::acp_session::instruction_state_tag(instruction_state);
        let recorded = turn_input
            .provider_thread
            .pointer("/nativeMetadata/deliveredInstructions")
            .filter(|recorded| recorded["nativeThreadId"].as_str() == Some(session_id))
            .cloned();
        let (previous_state, compaction_marker, entries, sent_instructions, links_pull_requests) =
            self.with_state(|state| {
                if !state.restored_instruction_sessions.contains(session_id) {
                    if let Some(recorded) = &recorded {
                        state
                            .restored_instruction_sessions
                            .insert(session_id.to_owned());
                        if recorded["instructions"].as_str() == Some(current_tag.as_str()) {
                            state
                                .prompt_instruction_states
                                .insert(session_id.to_owned(), instruction_state);
                        }
                        if let Some(runtime) = recorded["runtimeInstructions"].as_str() {
                            state
                                .prompt_runtime_instructions
                                .insert(session_id.to_owned(), runtime.to_owned());
                        }
                    }
                }
                (
                    state.prompt_instruction_states.get(session_id).copied(),
                    state.compaction_markers.get(session_id).copied(),
                    unsent_app_context(
                        app_context.as_deref(),
                        state.delivered_app_context.get(session_id),
                        is_native_slash_command,
                    ),
                    state.prompt_runtime_instructions.get(session_id).cloned(),
                    state.active_session_setup.as_ref().is_none_or(|setup| {
                        !flavor
                            .session_carries_pull_request_linking
                            .as_ref()
                            .is_some_and(|carries| carries(&setup.initialize_result))
                    }),
                )
            });
        let text = if is_native_slash_command {
            message_text.clone()
        } else {
            self.host.t3_acp_prompt_with_instructions(
                &message_text,
                instruction_state,
                previous_state.filter(|_| compaction_marker.is_none()),
                flavor.user_request_before_instructions,
            )
        };
        let runtime_policy = json!(turn_input.runtime_policy);
        let runtime_instructions = build_runtime_instructions(
            flavor.runtime_harness.as_deref().unwrap_or(self.driver()),
            Some(&turn_input.model_selection.model),
            None,
            None,
            Some(links_pull_requests),
            Some(&runtime_policy),
        );
        // The agent keeps its own history, so resend only after compaction or when the text changes.
        let send_runtime_instructions = !is_native_slash_command
            && (compaction_marker.is_some()
                || sent_instructions.as_deref() != Some(runtime_instructions.as_str()));
        let prompt_text = if flavor.build_attachment_prompt.is_some() {
            js_trim(&text)
        } else {
            &text
        };
        let mut prompt = Vec::new();
        if !prompt_text.is_empty() {
            prompt.push(json!({ "type": "text", "text": prompt_text }));
        }
        prompt.extend(attachment_blocks);
        if prompt.is_empty() {
            return Err(self.protocol_error(
                "ACP turn requires non-empty text or attachments".to_owned(),
                None,
                None,
            ));
        }
        prompt.splice(
            0..0,
            entries
                .iter()
                .map(|entry| json!({ "type": "text", "text": format_app_context_entry(entry) })),
        );
        if send_runtime_instructions {
            prompt.push(json!({ "type": "text", "text": runtime_instructions }));
        }
        Ok(AcpPromptParts {
            prompt,
            instruction_state: (text != message_text).then_some(instruction_state),
            runtime_instructions: send_runtime_instructions.then_some(runtime_instructions),
            app_context_entries: entries,
            compaction_marker,
        })
    }

    pub async fn restart_runtime_after_teardown_if_required(
        self: &Arc<Self>,
        thread_id: Option<&str>,
    ) -> Result<bool, AcpError> {
        if !self.with_state(|state| state.runtime_restart_required) {
            return Ok(false);
        }
        self.parts.restart_acp_runtime(self, thread_id).await?;
        self.with_state(|state| {
            state.runtime_restart_required = false;
            state.active_session_id = None;
            state.active_session_setup = None;
            state.active_selection = None;
            state.active_interaction_mode = None;
            // A failed prompt may have been dropped, so the fresh runtime sends T3's notes again.
            state.prompt_instruction_states.clear();
            state.prompt_runtime_instructions.clear();
            state.restored_instruction_sessions.clear();
            state.delivered_app_context.clear();
            state.compaction_markers.clear();
            state.completed_compaction_ids.clear();
            state.snapshot = empty_snapshot_state();
        });
        Ok(true)
    }

    pub fn commit_acp_app_context(&self, input: &AcpAppContextCommit) {
        self.with_state(|state| {
            let mut turn = lock(&input.context);
            if state
                .compaction_markers
                .get(&turn.native_thread_id)
                .copied()
                != input.compaction_marker
            {
                return;
            }
            let fresh: Vec<AppContextEntry> = input
                .entries
                .iter()
                .filter(|entry| {
                    turn.app_context_committed_sequence
                        .get(&entry.key)
                        .copied()
                        .unwrap_or(0)
                        < input.sequence
                })
                .cloned()
                .collect();
            if fresh.is_empty() {
                return;
            }
            for entry in &fresh {
                turn.app_context_committed_sequence
                    .insert(entry.key.clone(), input.sequence);
            }
            let merged = merge_acp_app_context(
                state.delivered_app_context.get(&turn.native_thread_id),
                &fresh,
            );
            state
                .delivered_app_context
                .insert(turn.native_thread_id.clone(), merged);
        });
    }

    /// Follows a turn's `session/prompt`; a prompt-steer's prompt supersedes the one before. The
    /// sequence is taken now, not when the future first runs.
    pub fn follow_prompt(
        self: &Arc<Self>,
        context: &AcpTurnRef,
        prompt: AcpPromptEffect,
        settle: AcpPromptSettle,
    ) -> BoxFuture<'static, ()> {
        let sequence = {
            let mut turn = lock(context);
            turn.prompt_sequence += 1;
            turn.prompt_sequence
        };
        let (session, context) = (Arc::clone(self), Arc::clone(context));
        let superseded: Arc<dyn Fn() -> bool + Send + Sync> = {
            let context = Arc::clone(&context);
            Arc::new(move || lock(&context).prompt_sequence != sequence)
        };
        let prompt = prompt(Arc::clone(&superseded));
        Box::pin(async move {
            match prompt.await {
                Ok(result) => {
                    session
                        .prompt_answered(&context, &result, &settle, &*superseded)
                        .await;
                }
                Err(error) => {
                    session
                        .run_runtime_callback_at_generation(
                            settle.generation,
                            session.prompt_failed(&context, &error, &settle, &*superseded),
                        )
                        .await;
                }
            }
        })
    }

    async fn prompt_answered(
        self: &Arc<Self>,
        context: &AcpTurnRef,
        result: &Value,
        settle: &AcpPromptSettle,
        superseded: &(dyn Fn() -> bool + Send + Sync),
    ) {
        // Settle the wire before the completion callback's permit so a settled-soft Stop sees the
        // native return. Capture usage only before finalize: a late response must not flip a
        // settled turn.
        let is_superseded = superseded();
        {
            let mut turn = lock(context);
            if self.flavor().reports_per_turn_prompt_usage && !turn.finalized {
                turn.prompt_usage = add_acp_usage(turn.prompt_usage.as_ref(), result.get("usage"));
            }
            if !is_superseded {
                turn.prompt_wire_settled.succeed(());
            }
        }
        let hooks = self.options.test_hooks.as_ref();
        if let Some(hook) = hooks.and_then(|hooks| hooks.after_prompt_wire_settled.as_ref()) {
            hook().await;
        }
        self.run_runtime_callback_at_generation(
            settle.generation,
            self.settle_answered_prompt(context, result, settle, superseded),
        )
        .await;
        if let Some(hook) = hooks.and_then(|hooks| hooks.after_prompt_callback.as_ref()) {
            hook().await;
        }
    }

    /// Records delivery only for this runtime: a replacement can reuse the session id. Grok
    /// cancels locally, refusals discard the prompt, and errors need a retry. Native compaction
    /// sends no prompt, and the compacted session needs the notes.
    fn record_prompt_delivery(
        &self,
        context: &AcpTurnRef,
        stop_reason: Option<&str>,
        settle: &AcpPromptSettle,
    ) {
        let native_thread_id = lock(context).native_thread_id.clone();
        let app_context = settle.app_context.as_ref();
        if settle.compact_session {
            self.mark_session_compacted(&native_thread_id, None);
            return;
        }
        if matches!(stop_reason, Some("cancelled" | "refusal" | "error")) {
            rollback_offered_app_context(context, app_context);
            return;
        }
        let parts = settle.prompt_parts.as_ref();
        let recorded = self.with_state(|state| {
            if let Some(sent) = parts.and_then(|parts| parts.instruction_state) {
                state
                    .prompt_instruction_states
                    .insert(native_thread_id.clone(), sent);
            }
            if let Some(sent) = parts.and_then(|parts| parts.runtime_instructions.clone()) {
                state
                    .prompt_runtime_instructions
                    .insert(native_thread_id.clone(), sent);
            }
            let instructions = state
                .prompt_instruction_states
                .get(&native_thread_id)
                .map(|state| super::acp_session::instruction_state_tag(*state));
            let runtime = state
                .prompt_runtime_instructions
                .get(&native_thread_id)
                .cloned();
            if instructions.is_none() && runtime.is_none() {
                return None;
            }
            let mut record = serde_json::Map::new();
            record.insert(
                "nativeThreadId".to_owned(),
                Value::String(native_thread_id.clone()),
            );
            if let Some(instructions) = instructions {
                record.insert("instructions".to_owned(), Value::String(instructions));
            }
            if let Some(runtime) = runtime {
                record.insert("runtimeInstructions".to_owned(), Value::String(runtime));
            }
            let record = Value::Object(record);
            let metadata = state
                .native_metadata_by_session_id
                .entry(native_thread_id.clone())
                .or_insert_with(|| json!({}));
            if !metadata.is_object() {
                *metadata = json!({});
            }
            metadata["deliveredInstructions"] = record.clone();
            Some(record)
        });
        if let Some(record) = recorded {
            let mut turn = lock(context);
            if turn.native_thread_id == native_thread_id {
                if !turn.native_metadata.as_ref().is_some_and(Value::is_object) {
                    turn.native_metadata = Some(json!({}));
                }
                if let Some(metadata) = turn.native_metadata.as_mut() {
                    metadata["deliveredInstructions"] = record;
                }
            }
        }
        let kept = {
            let turn = lock(context);
            !turn.interrupted
                && !(turn.finalized && turn.finalized_status != Some(AcpTurnEndStatus::Completed))
        };
        if kept {
            if let Some(app_context) = app_context {
                self.commit_acp_app_context(&AcpAppContextCommit {
                    context: Arc::clone(context),
                    entries: app_context.entries.clone(),
                    compaction_marker: app_context.compaction_marker,
                    sequence: app_context.sequence,
                });
            }
        } else {
            rollback_offered_app_context(context, app_context);
        }
        let observed = parts
            .filter(|parts| parts.instruction_state.is_some())
            .and_then(|parts| parts.compaction_marker);
        if let Some(observed) = observed {
            self.with_state(|state| {
                if state.compaction_markers.get(&native_thread_id) == Some(&observed) {
                    state.compaction_markers.remove(&native_thread_id);
                }
            });
        }
    }

    async fn settle_answered_prompt(
        self: &Arc<Self>,
        context: &AcpTurnRef,
        result: &Value,
        settle: &AcpPromptSettle,
        superseded: &(dyn Fn() -> bool + Send + Sync),
    ) {
        let stop_reason = result.get("stopReason").and_then(Value::as_str);
        self.record_prompt_delivery(context, stop_reason, settle);
        let (follows, defers) = self.with_state(|state| {
            (
                state.follows_agent_work_state,
                state.defers_finalize_for_background_work,
            )
        });
        if lock(context).finalized || follows || superseded() {
            return;
        }
        let interrupted = || lock(context).interrupted;
        // ACP v2 reports a failed prompt through its idle stop reason, not an RPC error.
        let hidden_failure = match &settle.check_prompt_outcome {
            Some(check)
                if !interrupted() && !matches!(stop_reason, Some("error" | "cancelled")) =>
            {
                check(result.clone(), false).await
            }
            _ => None,
        };
        if let Some(hidden) = &hidden_failure {
            let steers = self
                .started
                .get()
                .is_some_and(|started| started.steers_with_prompt);
            if let Some(resume_with) = &hidden.resume_with
                && steers
                && !lock(context).outcome_resumed
            {
                lock(context).outcome_resumed = true;
                self.resume_prompt(
                    context,
                    settle.generation,
                    resume_with,
                    hidden.failure.clone(),
                    {
                        AcpFinalizeTurnOptions {
                            child_turns_continue: false,
                            thread_disposition: Some(hidden.thread_disposition),
                        }
                    },
                );
                return;
            }
            self.with_state(|state| state.runtime_restart_required = true);
        }
        let thread_disposition = hidden_failure
            .as_ref()
            .map(|hidden| hidden.thread_disposition);
        let failure = match hidden_failure {
            Some(hidden) => Some(hidden.failure),
            None if interrupted() => None,
            None => self
                .parts
                .stop_reason_failure(self, stop_reason, result.get("error")),
        };
        let status = if failure.is_some() {
            AcpTurnEndStatus::Failed
        } else if stop_reason == Some("cancelled") {
            if interrupted() {
                AcpTurnEndStatus::Interrupted
            } else {
                AcpTurnEndStatus::Cancelled
            }
        } else {
            AcpTurnEndStatus::Completed
        };
        if defers && !interrupted() {
            self.settle_with_background_commands(context, status).await;
        }
        if let Some(failure) = failure {
            self.parts
                .terminalize_open_foreground_tools(
                    self,
                    context,
                    AcpBackgroundCommandStatus::Failed,
                    false,
                )
                .await;
            // Unlike an RPC failure, the agent survives an idle error, so its background tools and
            // subagents keep reporting to this run.
            let child_turns_continue = self.parts.has_surviving_background_work(self, context);
            self.parts
                .finalize_turn(
                    self,
                    context,
                    AcpTurnEndStatus::Failed,
                    Some(failure),
                    AcpFinalizeTurnOptions {
                        child_turns_continue,
                        thread_disposition,
                    },
                )
                .await;
            return;
        }
        self.parts.idle_reported_subagents(self, context).await;
        if lock(context).finalized {
            return;
        }
        let deferred = defers
            && !interrupted()
            && self.parts.has_deferred_background_work(self, context, None);
        let native_thread_id = lock(context).native_thread_id.clone();
        let pending_reply = match &self.flavor().has_pending_reply {
            Some(has_pending_reply)
                if !deferred
                    && defers
                    && status == AcpTurnEndStatus::Completed
                    && !interrupted() =>
            {
                has_pending_reply(native_thread_id).await
            }
            _ => false,
        };
        if lock(context).finalized {
            return;
        }
        if deferred || pending_reply {
            self.close_text_streams(context).await;
            self.parts
                .schedule_post_settle_hold_expiry(self, context)
                .await;
            if pending_reply {
                lock(context).reply_open = true;
                self.parts.schedule_deferred_finalize(self, context).await;
            }
            let hook = self
                .options
                .test_hooks
                .as_ref()
                .and_then(|hooks| hooks.after_prompt_settled_with_background_work.as_ref());
            if let Some(hook) = hook {
                hook().await;
            }
            return;
        }
        self.parts
            .finalize_turn(
                self,
                context,
                status,
                None,
                AcpFinalizeTurnOptions::default(),
            )
            .await;
    }

    async fn settle_with_background_commands(
        self: &Arc<Self>,
        context: &AcpTurnRef,
        status: AcpTurnEndStatus,
    ) {
        let task_ids: Vec<String> = {
            let mut turn = lock(context);
            turn.prompt_settled = true;
            turn.prompt_settled_status = Some(status);
            turn.background_commands.keys().map(str::to_owned).collect()
        };
        for task_id in task_ids {
            let completion = lock(context)
                .background_commands
                .get(&task_id)
                .cloned()
                .flatten();
            if let Some(completion) = completion {
                self.parts
                    .finish_registered_background_tool(
                        self,
                        AcpFinishedBackgroundTool {
                            task_id,
                            status: completion.status,
                            output: completion.output,
                        },
                    )
                    .await;
            }
        }
    }

    /// Resends a prompt whose native session can carry on; the turn fails when that fails.
    fn resume_prompt(
        self: &Arc<Self>,
        context: &AcpTurnRef,
        generation: u64,
        resume_with: &str,
        failure: OrchestrationV2ProviderFailure,
        options: AcpFinalizeTurnOptions,
    ) {
        let (native_thread_id, steer) = {
            let turn = lock(context);
            (
                turn.native_thread_id.clone(),
                ProviderAdapterV2SteerInput {
                    thread_id: turn.input.thread_id.clone(),
                    run_id: turn.input.run_id.clone(),
                    provider_thread: turn.input.provider_thread.clone(),
                    provider_turn_id: turn.provider_turn_id.clone(),
                    message: ProviderAdapterV2TurnMessage {
                        text: resume_with.to_owned(),
                        attachments: Vec::new(),
                        ..turn.input.message.clone()
                    },
                    model_selection: None,
                    app_context: None,
                },
            )
        };
        self.report_provider_retry(&native_thread_id, failure.clone());
        let (session, context) = (Arc::clone(self), Arc::clone(context));
        let _fiber = self.session_scope.fork_in(async move {
            if session
                .parts
                .steer_with_prompt(&session, steer)
                .await
                .is_ok()
            {
                return;
            }
            session
                .run_runtime_callback_at_generation(generation, async {
                    {
                        let turn = lock(&context);
                        if turn.finalized || turn.interrupted {
                            return;
                        }
                    }
                    session.with_state(|state| state.runtime_restart_required = true);
                    session
                        .parts
                        .terminalize_open_foreground_tools(
                            &session,
                            &context,
                            AcpBackgroundCommandStatus::Failed,
                            false,
                        )
                        .await;
                    let child_turns_continue = session
                        .parts
                        .has_surviving_background_work(&session, &context);
                    session
                        .parts
                        .finalize_turn(
                            &session,
                            &context,
                            AcpTurnEndStatus::Failed,
                            Some(failure),
                            AcpFinalizeTurnOptions {
                                child_turns_continue,
                                ..options
                            },
                        )
                        .await;
                })
                .await;
        });
    }

    async fn prompt_failed(
        self: &Arc<Self>,
        context: &AcpTurnRef,
        error: &AcpError,
        settle: &AcpPromptSettle,
        superseded: &(dyn Fn() -> bool + Send + Sync),
    ) {
        rollback_offered_app_context(context, settle.app_context.as_ref());
        if lock(context).finalized || superseded() {
            return;
        }
        let agent_answered = error.tag() == "AcpRequestError";
        // Native close rejects prompts cancelled before insertion with -32800.
        let closed_by_stop = agent_answered
            && error.code == -32800
            && self.with_state(|state| {
                state
                    .pending_stop_close_turn
                    .as_ref()
                    .is_some_and(|turn| Arc::ptr_eq(turn, context))
            });
        let (interrupted, outcome_resumed) = {
            let turn = lock(context);
            (turn.interrupted || closed_by_stop, turn.outcome_resumed)
        };
        let flavor = self.flavor();
        if !interrupted {
            let cause: &AcpCause = error;
            if let Some(observe) = &flavor.observe_prompt_error {
                let selection = self.with_state(|state| state.active_selection.clone());
                observe(cause, selection.as_ref());
            }
            // A resumed prompt stands in for an outcome failure, which always restarts.
            if outcome_resumed
                || flavor
                    .restart_runtime_after_prompt_error
                    .as_ref()
                    .is_some_and(|restart| restart(cause))
            {
                self.with_state(|state| state.runtime_restart_required = true);
            }
        }
        // An agent that answered with an error may still finish tools it started, never pending
        // ones; any other failure means its process or pipe is gone.
        if !interrupted {
            self.parts
                .terminalize_open_foreground_tools(
                    self,
                    context,
                    AcpBackgroundCommandStatus::Failed,
                    agent_answered,
                )
                .await;
        }
        let cause = acp_error_value(error);
        let failure = match &flavor.prompt_failure {
            Some(prompt_failure) => prompt_failure(error),
            None => make_provider_failure(&ProviderFailureInput {
                cause: Some(&cause),
                class: Some(OrchestrationV2ProviderFailureClass::ProviderError),
                ..ProviderFailureInput::default()
            }),
        };
        self.parts
            .finalize_turn(
                self,
                context,
                if interrupted {
                    AcpTurnEndStatus::Interrupted
                } else {
                    AcpTurnEndStatus::Failed
                },
                Some(failure),
                AcpFinalizeTurnOptions::default(),
            )
            .await;
        let annotations = {
            let turn = lock(context);
            json!({
                "driver": self.driver(),
                "providerSessionId": self.input.provider_session_id,
                "providerThreadId": turn.input.provider_thread["id"],
                "providerTurnId": turn.provider_turn_id,
                "cause": cause,
            })
        };
        self.host
            .log_warning("orchestration-v2.acp-prompt-failed", annotations);
    }
}

impl AcpPromptPart for AcpAdapterParts {
    fn watch_prompt_inactivity<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
        generation: u64,
        timeout_millis: i64,
        check_prompt_outcome: Option<PromptOutcomeCheck>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(session.watch_prompt_inactivity(
            context,
            generation,
            timeout_millis,
            check_prompt_outcome,
        ))
    }
    fn image_attachment_blocks<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        attachments: &'a [Value],
    ) -> BoxFuture<'a, Result<Vec<Value>, ProviderAdapterV2Error>> {
        Box::pin(session.image_attachment_blocks(attachments))
    }
    fn prompt_attachment_blocks<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        message_text: &'a str,
        attachments: &'a [Value],
    ) -> BoxFuture<'a, Result<Vec<Value>, ProviderAdapterV2Error>> {
        Box::pin(session.prompt_attachment_blocks(message_text, attachments))
    }
    fn resolve_prompt_parts<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        turn_input: &'a ProviderAdapterV2TurnInput,
        session_id: &'a str,
    ) -> BoxFuture<'a, Result<AcpPromptParts, ProviderAdapterV2Error>> {
        Box::pin(session.resolve_prompt_parts(turn_input, session_id))
    }
    fn restart_runtime_after_teardown_if_required<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        thread_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<bool, AcpError>> {
        Box::pin(session.restart_runtime_after_teardown_if_required(thread_id))
    }
    fn commit_acp_app_context<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        input: AcpAppContextCommit,
    ) -> BoxFuture<'a, ()> {
        session.commit_acp_app_context(&input);
        Box::pin(std::future::ready(()))
    }
    fn follow_prompt(
        &self,
        session: &AcpSessionRef,
        context: &AcpTurnRef,
        prompt: AcpPromptEffect,
        settle: AcpPromptSettle,
    ) -> BoxFuture<'static, ()> {
        session.follow_prompt(context, prompt, settle)
    }
    fn steer_with_prompt<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        turn_input: ProviderAdapterV2SteerInput,
    ) -> BoxFuture<'a, Result<(), ProviderAdapterV2Error>> {
        Box::pin(async move { session.steer_with_prompt(&turn_input).await })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use pretty_assertions::assert_eq;

    use super::super::acp_model_selection_error::AcpPromptOutcomeFailure;
    use super::super::acp_negotiated_flag::AcpAdapterV2TestHooks;
    use super::super::acp_session::{AcpSessionFlavor, AcpStartedSession};
    use super::super::acp_session_test_support::{TestSession, subagent, turn, turn_input};
    use super::super::node_status::{AcpBackgroundCommandResult, AcpTurnTool};
    use super::*;
    use crate::acp_tool_call::{AcpToolCallState, AcpToolCallStatus};
    use crate::adapter_event::ThreadDisposition;
    use crate::provider_acp_registry::server_probe::acp_registry_probe_result::AcpSessionRuntimeStartResult;

    const MINUTE: Duration = Duration::from_secs(60);

    fn setup(initialize_result: Value) -> AcpSessionRuntimeStartResult {
        AcpSessionRuntimeStartResult {
            session_id: "root".to_owned(),
            initialize_result,
            session_setup_result: json!({}),
        }
    }

    fn start(test: &TestSession, steers_with_prompt: bool, supports_image_prompts: bool) {
        let started = AcpStartedSession {
            started: setup(json!({})),
            steers_with_prompt,
            capabilities: json!({}),
            can_load_session: false,
            can_resume_session: false,
            supports_image_prompts,
        };
        assert!(test.session.started.set(started).is_ok());
    }

    async fn active(configure: impl FnOnce(&mut AcpSessionFlavor)) -> (TestSession, AcpTurnRef) {
        let test = TestSession::open(configure).await;
        let context = turn();
        test.session
            .with_state(|state| state.active_turn = Some(Arc::clone(&context)));
        (test, context)
    }

    fn tool(context: &AcpTurnRef, status: AcpToolCallStatus) {
        lock(context).tool_state.tools.insert(
            "tool".to_owned(),
            AcpTurnTool {
                call: AcpToolCallState {
                    tool_call_id: "tool".to_owned(),
                    kind: None,
                    title: None,
                    status: Some(status),
                    command: None,
                    detail: None,
                    data: serde_json::Map::new(),
                },
                background_command_task_id: None,
            },
        );
    }

    fn outcome(resume_with: Option<&str>) -> AcpPromptOutcomeFailure {
        AcpPromptOutcomeFailure {
            failure: make_provider_failure(&ProviderFailureInput {
                message: Some("Hidden"),
                class: Some(OrchestrationV2ProviderFailureClass::ProviderError),
                ..ProviderFailureInput::default()
            }),
            thread_disposition: ThreadDisposition::Broken,
            resume_with: resume_with.map(str::to_owned),
        }
    }

    fn check(answer: Option<AcpPromptOutcomeFailure>) -> PromptOutcomeCheck {
        Arc::new(move |_, _| Box::pin(std::future::ready(answer.clone())))
    }

    fn settle() -> AcpPromptSettle {
        AcpPromptSettle {
            generation: 0,
            check_prompt_outcome: None,
            prompt_parts: None,
            app_context: None,
            compact_session: false,
        }
    }

    fn answering(answer: Result<Value, AcpError>) -> AcpPromptEffect {
        Box::new(move |_| Box::pin(std::future::ready(answer)))
    }

    async fn follow(
        test: &TestSession,
        context: &AcpTurnRef,
        answer: Result<Value, AcpError>,
        settle: AcpPromptSettle,
    ) {
        test.session
            .follow_prompt(context, answering(answer), settle)
            .await;
    }

    fn stop(reason: &str) -> Result<Value, AcpError> {
        Ok(json!({ "stopReason": reason }))
    }

    fn finalized(test: &TestSession) -> Vec<Value> {
        test.parts
            .arguments("finalize_turn")
            .iter()
            .map(|arguments| {
                json!([
                    arguments["status"],
                    arguments["failure"]["message"],
                    arguments["childTurnsContinue"],
                    arguments["threadDisposition"],
                ])
            })
            .collect()
    }

    fn restarts(test: &TestSession) -> bool {
        test.session
            .with_state(|state| state.runtime_restart_required)
    }

    #[tokio::test]
    async fn waiting_work_pauses_the_silence_clock() {
        let (test, context) = active(|_| {}).await;
        let paused = || test.session.prompt_inactivity_paused(&context);
        assert!(!paused());
        for (status, expected) in [
            (AcpToolCallStatus::Pending, true),
            (AcpToolCallStatus::InProgress, true),
            (AcpToolCallStatus::RequiresAction, true),
            (AcpToolCallStatus::Completed, false),
        ] {
            tool(&context, status);
            assert_eq!(paused(), expected);
        }
        let child = subagent();
        lock(&context)
            .subagents
            .insert("task".to_owned(), Arc::clone(&child));
        assert!(paused());
        lock(&child).task["status"] = json!("completed");
        assert!(!paused());
        let requests = test
            .session
            .with_state(|state| Arc::clone(&state.open_agent_requests));
        lock(&requests).insert("a".to_owned());
        assert!(paused());
    }

    fn watch(
        test: &TestSession,
        context: &AcpTurnRef,
        timeout: Duration,
        check: Option<PromptOutcomeCheck>,
    ) -> tokio::task::JoinHandle<()> {
        let (session, context) = (Arc::clone(&test.session), Arc::clone(context));
        tokio::spawn(async move {
            let timeout = i64::try_from(timeout.as_millis()).unwrap();
            session
                .watch_prompt_inactivity(&context, 0, timeout, check)
                .await;
        })
    }

    #[tokio::test]
    async fn a_silent_prompt_is_retired_after_the_timeout() {
        let (test, context) = active(|_| {}).await;
        let watching = watch(&test, &context, 2 * MINUTE, None);
        test.settle().await;
        assert!(lock(&test.host.sleeps).is_empty());
        lock(&context).prompt_dispatched.succeed(());
        test.settle().await;
        test.host.advance(MINUTE);
        test.settle().await;
        assert_eq!(*lock(&test.host.sleeps), [MINUTE, MINUTE]);
        assert!(test.parts.calls().is_empty());
        test.host.advance(MINUTE);
        watching.await.unwrap();
        assert_eq!(
            test.parts.calls(),
            [
                "cancel_pending_runtime_requests",
                "terminalize_open_foreground_tools",
                "finalize_turn"
            ]
        );
        assert_eq!(
            finalized(&test),
            [json!([
                "failed",
                "test sent nothing for 2 minutes, so Ortres stopped the turn and restarted the agent. Send a message to continue.",
                false,
                null
            ])]
        );
        assert!(restarts(&test));
        assert_eq!(
            test.session
                .with_state(|state| state.runtime_callback_generation),
            1
        );
        assert_eq!(
            *lock(&test.host.logs),
            ["orchestration-v2.acp-prompt-inactive"]
        );
    }

    #[tokio::test]
    async fn host_sleep_and_paused_work_restart_the_silence_clock() {
        let (test, context) = active(|_| {}).await;
        lock(&context).prompt_dispatched.succeed(());
        let watching = watch(&test, &context, MINUTE, None);
        test.settle().await;
        test.host.advance(MINUTE + Duration::from_secs(11));
        test.settle().await;
        assert_eq!(lock(&context).last_progress_at, 71_000);
        tool(&context, AcpToolCallStatus::InProgress);
        test.host.advance(MINUTE);
        test.settle().await;
        assert_eq!(lock(&context).last_progress_at, 131_000);
        assert!(test.parts.calls().is_empty());
        lock(&context).interrupted = true;
        test.host.advance(MINUTE);
        watching.await.unwrap();
        assert!(test.parts.calls().is_empty());
    }

    #[tokio::test]
    async fn a_retired_prompt_reports_its_recorded_outcome() {
        let (test, context) =
            active(|flavor| flavor.runtime_harness = Some("Agent".to_owned())).await;
        lock(&context).prompt_dispatched.succeed(());
        test.host.advance(MINUTE);
        let retire = async |check: Option<PromptOutcomeCheck>, generation| {
            test.session
                .retire_inactive_prompt(&context, generation, 60_000, check.as_ref())
                .await
        };
        assert!(!retire(Some(check(Some(outcome(None)))), 0).await);
        assert_eq!(
            finalized(&test),
            [json!(["failed", "Hidden", false, "broken"])]
        );
        // The runtime of generation 0 is gone.
        assert!(!retire(None, 0).await);
        assert_eq!(finalized(&test).len(), 1);

        let retiring = tokio::spawn({
            let (session, context) = (Arc::clone(&test.session), Arc::clone(&context));
            async move {
                let never: PromptOutcomeCheck = Arc::new(|_, _| Box::pin(std::future::pending()));
                session
                    .retire_inactive_prompt(&context, 1, 60_000, Some(&never))
                    .await
            }
        });
        test.settle().await;
        test.host.advance(PROMPT_OUTCOME_CHECK_TIMEOUT);
        assert!(!retiring.await.unwrap());
        assert_eq!(
            finalized(&test)[1],
            json!([
                "failed",
                "Agent sent nothing for 1 minute, so Ortres stopped the turn and restarted the agent. Send a message to continue.",
                false,
                null
            ])
        );
        assert!(
            lock(&test.host.logs)
                .contains(&"failed to check a silent ACP prompt's outcome".to_owned())
        );
    }

    #[tokio::test]
    async fn reads_image_attachments() {
        let test = TestSession::open(|_| {}).await;
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.png");
        std::fs::write(&path, b"abcd").unwrap();
        let image = |path: Option<&str>| json!({ "id": "a", "type": "image", "mimeType": "image/png", "name": "a", "path": path });
        let good = image(path.to_str());
        let file = json!({ "id": "b", "type": "file", "mimeType": "text/plain" });
        let blocks = [json!({ "type": "image", "data": "YWJjZA==", "mimeType": "image/png" })];
        let attachments = [file, good];
        assert_eq!(
            test.session
                .image_attachment_blocks(&attachments)
                .await
                .unwrap(),
            blocks
        );
        assert_eq!(
            test.session.image_attachment_blocks(&[image(None)]).await,
            Err(test
                .session
                .protocol_error("Invalid attachment id 'a'".to_owned(), None, None))
        );
        let missing = folder.path().join("missing.png");
        let Err(ProviderAdapterV2Error::Protocol { detail, reason, .. }) = test
            .session
            .image_attachment_blocks(&[image(missing.to_str())])
            .await
        else {
            panic!("the file does not exist");
        };
        assert_eq!(
            (detail.as_str(), reason),
            (
                "Failed to read attachment 'a'",
                Some(ProviderAdapterFailureReason::AttachmentUnreadable)
            )
        );

        let without = test
            .session
            .prompt_attachment_blocks("", &attachments)
            .await;
        assert_eq!(without.unwrap(), Vec::<Value>::new());
        start(&test, false, true);
        let with = test
            .session
            .prompt_attachment_blocks("", &attachments)
            .await;
        assert_eq!(with.unwrap(), blocks);
    }

    #[tokio::test]
    async fn a_flavor_builds_its_own_attachment_blocks() {
        let test = TestSession::open(|flavor| {
            flavor.build_attachment_prompt = Some(Arc::new(|input| {
                Box::pin(std::future::ready(if input.text == "bad" {
                    Err(AcpError::invalid_params("no"))
                } else {
                    Ok(vec![json!({ "caps": input.prompt_capabilities })])
                }))
            }));
        })
        .await;
        test.session.with_state(|state| {
            state.active_session_setup = Some(setup(
                json!({ "agentCapabilities": { "promptCapabilities": { "image": true } } }),
            ));
        });
        let blocks = test.session.prompt_attachment_blocks("ok", &[]).await;
        assert_eq!(blocks.unwrap(), [json!({ "caps": { "image": true } })]);
        let error = test.session.prompt_attachment_blocks("bad", &[]).await;
        let Err(ProviderAdapterV2Error::Protocol {
            detail, payload, ..
        }) = error
        else {
            panic!("the builder failed");
        };
        assert_eq!(detail, "Failed to build ACP attachment prompt");
        assert_eq!(
            payload.map(|payload| *payload),
            Some(
                json!({ "_tag": "AcpRequestError", "message": "no", "errorMessage": "no", "code": -32602 })
            )
        );
    }

    fn input(text: &str) -> ProviderAdapterV2TurnInput {
        let mut input = turn_input();
        input.message.text = text.to_owned();
        input.app_context = Some(vec![ProviderAdapterV2AppContextEntry {
            key: "note".to_owned(),
            text: "N".to_owned(),
            trusted: Some(true),
        }]);
        input
    }

    fn texts(parts: &AcpPromptParts) -> Vec<&str> {
        parts
            .prompt
            .iter()
            .map(|block| block["text"].as_str().unwrap())
            .collect()
    }

    #[tokio::test]
    async fn a_path_prompt_carries_instructions_while_a_slash_command_does_not() {
        let test = TestSession::open(|_| {}).await;
        let resolve = async |text: &str| {
            test.session
                .resolve_prompt_parts(&input(text), "root")
                .await
                .unwrap()
        };
        let path = resolve("/src/app.ts crashes on startup.").await;
        let instructions = path.runtime_instructions.clone().unwrap();
        assert_eq!(
            texts(&path),
            [
                "<note>N</note>",
                "[instructions]/src/app.ts crashes on startup.",
                instructions.as_str()
            ]
        );
        let command = resolve("/review").await;
        assert_eq!(texts(&command), ["/review"]);
        assert_eq!(command.runtime_instructions, None);
    }

    #[tokio::test]
    async fn sends_instructions_once_and_again_after_a_compaction() {
        let test = TestSession::open(|_| {}).await;
        let resolve = async |text: &str| {
            test.session
                .resolve_prompt_parts(&input(text), "root")
                .await
                .unwrap()
        };
        let first = resolve("Go").await;
        let instructions = first.runtime_instructions.clone().unwrap();
        assert_eq!(
            texts(&first),
            ["<note>N</note>", "[instructions]Go", instructions.as_str()]
        );
        let state = first.instruction_state.unwrap();
        assert_eq!(
            (
                state.has_t3_mcp,
                state.has_device_tools,
                state.tools_instructed_by_mcp
            ),
            (false, false, Some(false))
        );
        test.session.with_state(|session| {
            let id = || "root".to_owned();
            session.prompt_instruction_states.insert(id(), state);
            session
                .prompt_runtime_instructions
                .insert(id(), instructions.clone());
            session
                .delivered_app_context
                .insert(id(), HashMap::from([("note".to_owned(), "N".to_owned())]));
        });
        let second = resolve("Go").await;
        assert_eq!(texts(&second), ["Go"]);
        assert_eq!(
            (second.instruction_state, second.runtime_instructions),
            (None, None)
        );
        test.session.mark_session_compacted("root", None);
        let third = resolve("Go").await;
        assert_eq!(texts(&third), texts(&first));
        assert!(third.compaction_marker.is_some());
        assert_eq!(texts(&resolve(" /help").await), [" /help"]);
    }

    #[tokio::test]
    async fn a_resumed_session_does_not_resend_unchanged_instructions() {
        let original = TestSession::open(|_| {}).await;
        let first = original
            .session
            .resolve_prompt_parts(&input("Go"), "root")
            .await
            .unwrap();
        let state = first.instruction_state.unwrap();
        let instructions = first.runtime_instructions.clone().unwrap();

        let resumed = TestSession::open(|_| {}).await;
        let mut resumed_input = input("Go");
        resumed_input.provider_thread["nativeMetadata"] = json!({
            "deliveredInstructions": {
                "nativeThreadId": "root",
                "instructions": crate::provider_acp::server_adapter::acp_session::instruction_state_tag(state),
                "runtimeInstructions": instructions,
            }
        });
        let parts = resumed
            .session
            .resolve_prompt_parts(&resumed_input, "root")
            .await
            .unwrap();
        assert_eq!(texts(&parts), ["<note>N</note>", "Go"]);
        assert_eq!(
            (parts.instruction_state, parts.runtime_instructions),
            (None, None)
        );
    }

    #[tokio::test]
    async fn an_empty_prompt_is_refused_and_a_flavor_rewrites_and_trims() {
        let test = TestSession::open(|flavor| {
            flavor.user_request_before_instructions = true;
            flavor.rewrite_user_text = Some(Arc::new(|text, _| {
                Box::pin(std::future::ready(format!("{text}!")))
            }));
            flavor.build_attachment_prompt =
                Some(Arc::new(|_| Box::pin(std::future::ready(Ok(vec![])))));
        })
        .await;
        let parts = test
            .session
            .resolve_prompt_parts(&input(" Go"), "root")
            .await
            .unwrap();
        assert_eq!(texts(&parts)[1], "Go![instructions]");

        let empty = TestSession::open(|_| {}).await;
        let parts = empty
            .session
            .resolve_prompt_parts(&input(""), "root")
            .await
            .unwrap();
        empty.session.with_state(|state| {
            state
                .prompt_instruction_states
                .insert("root".to_owned(), parts.instruction_state.unwrap());
        });
        assert_eq!(
            empty.session.resolve_prompt_parts(&input(""), "root").await,
            Err(empty.session.protocol_error(
                "ACP turn requires non-empty text or attachments".to_owned(),
                None,
                None
            ))
        );
    }

    #[tokio::test]
    async fn restarts_the_runtime_only_when_required() {
        let test = TestSession::open(|_| {}).await;
        let restart = || {
            test.session
                .restart_runtime_after_teardown_if_required(Some("thread"))
        };
        assert_eq!(restart().await, Ok(false));
        test.session.with_state(|state| {
            state.runtime_restart_required = true;
            state.active_session_id = Some("root".to_owned());
            state
                .prompt_runtime_instructions
                .insert("root".to_owned(), "sent".to_owned());
        });
        let error = AcpError::invalid_params("no");
        test.parts
            .queue::<Result<(), AcpError>>("restart_acp_runtime", Err(error.clone()));
        assert_eq!(restart().await, Err(error));
        assert!(restarts(&test));
        test.parts
            .queue::<Result<(), AcpError>>("restart_acp_runtime", Ok(()));
        assert_eq!(restart().await, Ok(true));
        test.session.with_state(|state| {
            assert!(!state.runtime_restart_required && state.active_session_id.is_none());
            assert!(state.prompt_runtime_instructions.is_empty());
        });
    }

    fn entry(key: &str, text: &str) -> AppContextEntry {
        AppContextEntry {
            key: key.to_owned(),
            text: text.to_owned(),
            trusted: None,
        }
    }

    #[tokio::test]
    async fn commits_only_newer_app_context_of_the_same_compaction() {
        let (test, context) = active(|_| {}).await;
        let commit = |entries: Vec<AppContextEntry>, compaction_marker, sequence| {
            test.session.commit_acp_app_context(&AcpAppContextCommit {
                context: Arc::clone(&context),
                entries,
                compaction_marker,
                sequence,
            });
            test.session.with_state(|state| {
                let delivered = state.delivered_app_context.get("root").cloned();
                delivered.unwrap_or_default().get("a").cloned()
            })
        };
        assert_eq!(commit(vec![entry("a", "1")], Some(9), 1), None);
        assert_eq!(commit(vec![], None, 1), None);
        assert_eq!(commit(vec![entry("a", "2")], None, 2).as_deref(), Some("2"));
        assert_eq!(commit(vec![entry("a", "1")], None, 1).as_deref(), Some("2"));
    }

    fn offer(context: &AcpTurnRef, sequence: u64) -> AcpPromptAppContext {
        let offered = Arc::new(HashMap::from([("a".to_owned(), "1".to_owned())]));
        lock(context).app_context_offered = Some(Arc::clone(&offered));
        AcpPromptAppContext {
            entries: vec![entry("a", "1")],
            offered: Some(offered),
            before: None,
            compaction_marker: None,
            sequence,
        }
    }

    #[tokio::test]
    async fn a_completed_prompt_records_delivery_and_finalizes() {
        let (test, context) = active(|flavor| flavor.reports_per_turn_prompt_usage = true).await;
        let instruction_state = T3AcpInstructionState {
            interaction_mode: turn_input().runtime_policy.interaction_mode,
            has_t3_mcp: false,
            has_device_tools: false,
            tools_instructed_by_mcp: None,
        };
        test.session.with_state(|state| {
            state.compaction_markers.insert("root".to_owned(), 7);
        });
        let mut app_context = offer(&context, 1);
        app_context.compaction_marker = Some(7);
        test.parts
            .queue::<Option<OrchestrationV2ProviderFailure>>("stop_reason_failure", None);
        follow(
            &test,
            &context,
            Ok(json!({ "stopReason": "end_turn", "usage": { "totalTokens": 3 } })),
            AcpPromptSettle {
                prompt_parts: Some(AcpPromptParts {
                    prompt: vec![],
                    instruction_state: Some(instruction_state),
                    runtime_instructions: Some("sent".to_owned()),
                    app_context_entries: vec![],
                    compaction_marker: Some(7),
                }),
                app_context: Some(app_context),
                ..settle()
            },
        )
        .await;
        test.session.with_state(|state| {
            assert_eq!(state.prompt_instruction_states["root"], instruction_state);
            assert_eq!(state.prompt_runtime_instructions["root"], "sent");
            assert_eq!(state.delivered_app_context["root"]["a"], "1");
            assert!(state.compaction_markers.is_empty());
        });
        let turn = lock(&context);
        assert!(turn.prompt_wire_settled.is_done() && turn.app_context_offered.is_some());
        assert_eq!(turn.prompt_usage.as_ref().unwrap()["totalTokens"], 3);
        assert_eq!(finalized(&test), [json!(["completed", null, false, null])]);
        assert_eq!(
            test.parts.calls(),
            [
                "stop_reason_failure",
                "idle_reported_subagents",
                "finalize_turn"
            ]
        );
    }

    #[tokio::test]
    async fn a_dropped_prompt_takes_its_own_offer_back() {
        for reason in ["cancelled", "refusal", "error"] {
            let (test, context) = active(|_| {}).await;
            let app_context = offer(&context, 1);
            test.parts
                .queue::<Option<OrchestrationV2ProviderFailure>>("stop_reason_failure", None);
            let settle = AcpPromptSettle {
                app_context: Some(app_context),
                ..settle()
            };
            follow(&test, &context, stop(reason), settle).await;
            assert!(lock(&context).app_context_offered.is_none());
            assert!(
                test.session
                    .with_state(|state| state.delivered_app_context.is_empty())
            );
        }
        // An equal offer of a later steer is not this prompt's.
        let (test, context) = active(|_| {}).await;
        let first = offer(&context, 1);
        offer(&context, 2);
        rollback_offered_app_context(&context, Some(&first));
        assert!(lock(&context).app_context_offered.is_some());
        drop(test);
    }

    #[tokio::test]
    async fn native_compaction_marks_the_session() {
        let (test, context) = active(|_| {}).await;
        test.parts
            .queue::<Option<OrchestrationV2ProviderFailure>>("stop_reason_failure", None);
        let settle = AcpPromptSettle {
            compact_session: true,
            ..settle()
        };
        follow(&test, &context, stop("end_turn"), settle).await;
        assert!(
            test.session
                .with_state(|state| state.compaction_markers.contains_key("root"))
        );
    }

    #[tokio::test]
    async fn a_superseded_finalized_or_followed_prompt_does_not_finalize() {
        let (test, context) = active(|_| {}).await;
        let old = test
            .session
            .follow_prompt(&context, answering(stop("end_turn")), settle());
        let newer = test
            .session
            .follow_prompt(&context, answering(stop("end_turn")), settle());
        old.await;
        assert!(!lock(&context).prompt_wire_settled.is_done());
        test.session
            .with_state(|state| state.follows_agent_work_state = true);
        newer.await;
        assert!(lock(&context).prompt_wire_settled.is_done());
        test.session
            .with_state(|state| state.follows_agent_work_state = false);
        lock(&context).finalized = true;
        follow(&test, &context, stop("end_turn"), settle()).await;
        follow(
            &test,
            &context,
            Err(AcpError::invalid_params("no")),
            settle(),
        )
        .await;
        assert!(test.parts.calls().is_empty());
    }

    #[tokio::test]
    async fn cancelled_is_interrupted_only_after_a_stop() {
        for (interrupted, status) in [(true, "interrupted"), (false, "cancelled")] {
            let (test, context) = active(|_| {}).await;
            lock(&context).interrupted = interrupted;
            if !interrupted {
                test.parts
                    .queue::<Option<OrchestrationV2ProviderFailure>>("stop_reason_failure", None);
            }
            follow(&test, &context, stop("cancelled"), settle()).await;
            assert_eq!(finalized(&test), [json!([status, null, false, null])]);
        }
    }

    #[tokio::test]
    async fn a_failing_stop_reason_fails_the_turn() {
        let (test, context) = active(|_| {}).await;
        test.parts
            .queue("stop_reason_failure", Some(outcome(None).failure));
        test.parts.queue("has_surviving_background_work", true);
        follow(&test, &context, stop("error"), settle()).await;
        assert_eq!(finalized(&test), [json!(["failed", "Hidden", true, null])]);
        assert!(!restarts(&test));
    }

    #[tokio::test]
    async fn a_hidden_failure_restarts_the_runtime() {
        let (test, context) = active(|_| {}).await;
        test.parts.queue("has_surviving_background_work", false);
        let settle = AcpPromptSettle {
            check_prompt_outcome: Some(check(Some(outcome(Some("Continue"))))),
            ..settle()
        };
        // The agent cannot take a second prompt, so nothing is resent.
        follow(&test, &context, stop("end_turn"), settle).await;
        assert_eq!(
            finalized(&test),
            [json!(["failed", "Hidden", false, "broken"])]
        );
        assert!(restarts(&test));
    }

    #[tokio::test]
    async fn a_resumable_failure_resends_the_prompt_once() {
        let (mut test, context) = active(|_| {}).await;
        start(&test, true, false);
        let settle = || AcpPromptSettle {
            check_prompt_outcome: Some(check(Some(outcome(Some("Continue"))))),
            ..settle()
        };
        test.parts
            .queue::<Result<(), ProviderAdapterV2Error>>("steer_with_prompt", Ok(()));
        follow(&test, &context, stop("end_turn"), settle()).await;
        test.settle().await;
        assert_eq!(test.parts.take_calls(), ["steer_with_prompt"]);
        let steer = &test.parts.arguments("steer_with_prompt")[0];
        assert_eq!(steer["message"]["text"], "Continue");
        assert_eq!(steer["providerTurnId"], "provider-turn");
        assert_eq!(test.drain()[0]["turnItem"]["status"], "running");
        assert!(lock(&context).outcome_resumed && !restarts(&test));
        test.parts.queue("has_surviving_background_work", false);
        follow(&test, &context, stop("end_turn"), settle()).await;
        assert_eq!(finalized(&test).len(), 1);
    }

    #[tokio::test]
    async fn a_failed_resend_fails_the_turn() {
        let (test, context) = active(|_| {}).await;
        start(&test, true, false);
        let error = test.session.protocol_error("no".to_owned(), None, None);
        test.parts
            .queue::<Result<(), ProviderAdapterV2Error>>("steer_with_prompt", Err(error));
        test.parts.queue("has_surviving_background_work", true);
        let settle = AcpPromptSettle {
            check_prompt_outcome: Some(check(Some(outcome(Some("Continue"))))),
            ..settle()
        };
        follow(&test, &context, stop("end_turn"), settle).await;
        test.settle().await;
        assert_eq!(
            finalized(&test),
            [json!(["failed", "Hidden", true, "broken"])]
        );
        assert!(restarts(&test));
    }

    #[tokio::test]
    async fn background_work_holds_the_turn_open() {
        let (test, context) = active(|_| {}).await;
        test.session
            .with_state(|state| state.defers_finalize_for_background_work = true);
        {
            let mut turn = lock(&context);
            turn.background_commands.insert("running".to_owned(), None);
            turn.background_commands.insert(
                "done".to_owned(),
                Some(AcpBackgroundCommandResult {
                    status: AcpBackgroundCommandStatus::Completed,
                    output: Some("out".to_owned()),
                }),
            );
        }
        test.parts
            .queue::<Option<OrchestrationV2ProviderFailure>>("stop_reason_failure", None);
        test.parts.queue("has_deferred_background_work", true);
        follow(&test, &context, stop("end_turn"), settle()).await;
        assert_eq!(
            test.parts.arguments("finish_registered_background_tool"),
            [json!({ "taskId": "done", "status": "completed", "output": "out" })]
        );
        assert_eq!(
            test.parts.calls()[2..],
            [
                "idle_reported_subagents",
                "has_deferred_background_work",
                "schedule_post_settle_hold_expiry"
            ]
        );
        let turn = lock(&context);
        assert!(turn.prompt_settled && !turn.reply_open);
        assert_eq!(
            turn.prompt_settled_status,
            Some(AcpTurnEndStatus::Completed)
        );
    }

    #[tokio::test]
    async fn a_pending_reply_keeps_the_turn_open() {
        let (test, context) = active(|flavor| {
            flavor.has_pending_reply = Some(Arc::new(|session_id| {
                Box::pin(std::future::ready(session_id == "root"))
            }));
        })
        .await;
        test.session
            .with_state(|state| state.defers_finalize_for_background_work = true);
        test.parts
            .queue::<Option<OrchestrationV2ProviderFailure>>("stop_reason_failure", None);
        test.parts.queue("has_deferred_background_work", false);
        follow(&test, &context, stop("end_turn"), settle()).await;
        assert!(lock(&context).reply_open);
        assert_eq!(
            test.parts.calls()[3..],
            [
                "schedule_post_settle_hold_expiry",
                "schedule_deferred_finalize"
            ]
        );
    }

    #[tokio::test]
    async fn hooks_run_around_the_completion_callback() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let hook = |name: &'static str| {
            let log = Arc::clone(&log);
            Some(Arc::new(move || -> BoxFuture<'static, ()> {
                lock(&log).push(name);
                Box::pin(std::future::ready(()))
            })
                as Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>)
        };
        let hooks = AcpAdapterV2TestHooks {
            after_prompt_wire_settled: hook("wire"),
            after_prompt_callback: hook("callback"),
            ..AcpAdapterV2TestHooks::default()
        };
        let test =
            TestSession::open_with(|_| {}, |input| input.options.test_hooks = Some(hooks)).await;
        let settle = AcpPromptSettle {
            generation: 5,
            ..settle()
        };
        follow(&test, &turn(), stop("end_turn"), settle).await;
        assert_eq!(*lock(&log), ["wire", "callback"]);
        assert!(test.parts.calls().is_empty());
    }

    #[tokio::test]
    async fn a_prompt_error_fails_the_turn() {
        for (error, unstarted_only) in [
            (AcpError::invalid_params("no"), true),
            (AcpError::transport("gone", "closed"), false),
        ] {
            let (test, context) = active(|_| {}).await;
            follow(&test, &context, Err(error), settle()).await;
            assert_eq!(
                test.parts.arguments("terminalize_open_foreground_tools"),
                [json!({ "status": "failed", "unstartedOnly": unstarted_only })]
            );
            assert_eq!(finalized(&test)[0][0], "failed");
            assert!(!restarts(&test));
            assert_eq!(
                *lock(&test.host.logs),
                ["orchestration-v2.acp-prompt-failed"]
            );
        }
    }

    #[tokio::test]
    async fn a_flavor_reads_the_prompt_error() {
        let observed = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&observed);
        let (test, context) = active(|flavor| {
            flavor.observe_prompt_error = Some(Arc::new(move |error, selection| {
                lock(&log).push((error.to_string(), selection.is_some()));
            }));
            flavor.restart_runtime_after_prompt_error =
                Some(Arc::new(|error| error.to_string() == "no"));
            flavor.prompt_failure = Some(Arc::new(|_| outcome(None).failure));
        })
        .await;
        follow(
            &test,
            &context,
            Err(AcpError::invalid_params("no")),
            settle(),
        )
        .await;
        assert_eq!(*lock(&observed), [("no".to_owned(), false)]);
        assert!(restarts(&test));
        assert_eq!(finalized(&test), [json!(["failed", "Hidden", false, null])]);
    }

    #[tokio::test]
    async fn an_error_after_a_stop_is_an_interruption() {
        let cancelled = AcpError {
            code: -32800,
            ..AcpError::invalid_params("cancelled")
        };
        for by_close in [true, false] {
            let (test, context) = active(|_| {}).await;
            if by_close {
                test.session.with_state(|state| {
                    state.pending_stop_close_turn = Some(Arc::clone(&context));
                });
            } else {
                lock(&context).interrupted = true;
            }
            follow(&test, &context, Err(cancelled.clone()), settle()).await;
            assert_eq!(test.parts.calls(), ["finalize_turn"]);
            assert_eq!(finalized(&test)[0][0], "interrupted");
        }
    }
}
