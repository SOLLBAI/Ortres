#![allow(dead_code, clippy::result_large_err)]

//! Port of `packages/provider-cursor/src/server/adapter.ts` lines 2435–2901 (#2422): the updates
//! of a run, how a turn ends, opening the Cursor agent, and skills in a prompt.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};

use super::cursor_projection_target::{
    ActiveCursorTurn, ActiveCursorTurnState, CURSOR_POST_TURN_RETRY_ERRORS, CursorDelivered,
    CursorFailure, CursorInterruptedPrompt, CursorLiveAgent, CursorSession, CursorTold,
    CursorTurnUsage, MAX_CURSOR_STREAMED_OUTPUT_CHARS, add_cursor_turn_usage, id_allocator, id_of,
    native_ref, now_iso, parent_target, resolve_item_ordinal, runner_error_cause, spread,
    str_field,
};
use super::emit_reasoning::{CursorTextKind, append_text_segment, tool_type, utf16_tail};
use super::emit_subagent::is_subagent_active;
use super::native_thread_id::{
    MakeCursorAgentOptionsInput, classify_cursor_model_rejection, cursor_loads_project_config,
    make_cursor_agent_options,
};
use crate::adapter_event::{
    FailedTurnStatus, OrchestrationV2ProviderFailure, OrchestrationV2ProviderFailureClass,
    ProviderAdapterV2Event, SettledTurnStatus, ThreadDisposition, TurnTerminal, TurnTerminalFailed,
    TurnTerminalSettled,
};
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_adapter_input::{ProviderAdapterV2RuntimePolicy, RuntimeMode};
use crate::provider_cursor::server_cursor_agent_sdk::{
    CURSOR_PROVIDER, CursorAgentSdkOpenInput, CursorContextUsage,
};
use crate::provider_cursor::server_skills::{
    append_cursor_invoked_skills, cursor_slash_skill_names, discover_cursor_skills,
    has_cursor_skill_mention, rewrite_cursor_skill_mentions,
};
use crate::provider_cursor::server_transport_failure::CursorTransportFailure;
use crate::provider_failure_text::{ProviderFailureInput, make_provider_failure};
use crate::provider_options::ModelSelection;

/// How a turn can end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorTurnEnd {
    Completed,
    Interrupted,
    Failed,
    Cancelled,
}

impl CursorTurnEnd {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Interrupted => "interrupted",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

/// `"create" | "resume"`, with the agent a resume names.
#[derive(Debug, Clone, Copy)]
pub enum OpenAgentOperation<'a> {
    Create,
    Resume { agent_id: &'a str },
}

/// The input of `openAgent`.
pub struct OpenAgentInput<'a> {
    pub operation: OpenAgentOperation<'a>,
    pub thread_id: &'a str,
    pub model_selection: &'a ModelSelection,
    pub runtime_policy: &'a ProviderAdapterV2RuntimePolicy,
    pub store_cwd: Option<&'a str>,
}

/// `shellOutputText`.
pub fn shell_output_text(event: &Value) -> &str {
    if !matches!(str_field(event, "case"), Some("stdout" | "stderr")) {
        return "";
    }
    event
        .pointer("/value/data")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// What `providerTurnPayload` adds once a turn ended.
#[derive(Default)]
pub struct ProviderTurnEnd<'a> {
    pub completed_at: Option<&'a str>,
    pub token_usage: Option<Value>,
    pub prompt_dropped: bool,
}

/// `providerTurnPayload`.
pub fn provider_turn_payload(
    turn: &ActiveCursorTurn,
    state: &ActiveCursorTurnState,
    status: &str,
    end: ProviderTurnEnd<'_>,
) -> Value {
    let mut payload = json!({
        "id": turn.provider_turn_id,
        "providerThreadId": turn.provider_thread_id(),
        "nodeId": turn.input.root_node_id,
        "runAttemptId": turn.input.attempt_id,
        "nativeTurnRef": native_ref(&turn.run_id, "strong"),
        "ordinal": turn.input.provider_turn_ordinal,
        "status": status,
        "startedAt": turn.started_at,
        "completedAt": end.completed_at,
    });
    if let Some(token_usage) = end.token_usage {
        payload["tokenUsage"] = token_usage;
    }
    if end.prompt_dropped {
        payload["promptDropped"] = json!(true);
    }
    if let (Some(_), Some(usage)) = (end.completed_at, state.usage) {
        let mut turn_usage = json!({
            "usageScope": "main_agent",
            "usageStatus": if status == "completed" { "complete" } else { "partial" },
            // Cursor's inputTokens already include cache reads and writes.
            "inputTokens": usage.input_tokens,
            "cachedInputTokens": usage.cache_read_tokens,
            "cacheCreationTokens": usage.cache_write_tokens,
            "outputTokens": usage.output_tokens,
        });
        if let Some(reasoning_tokens) = usage.reasoning_tokens {
            turn_usage["reasoningTokens"] = json!(reasoning_tokens);
        }
        turn_usage["hasSubagents"] = json!(!state.subagents.is_empty());
        payload["turnTokenUsage"] = turn_usage;
    }
    payload
}

/// `isResumeFailureAfterTurnEnded`.
pub fn is_resume_failure_after_turn_ended(turn: &ActiveCursorTurn, result: &Value) -> bool {
    turn.has_turn_ended()
        && str_field(result, "status") == Some("error")
        && result
            .pointer("/error/message")
            .and_then(Value::as_str)
            .is_some_and(|message| CURSOR_POST_TURN_RETRY_ERRORS.contains(&message))
}

/// `terminalStatus`.
pub fn terminal_status(turn: &ActiveCursorTurn, result: &Value) -> CursorTurnEnd {
    if turn.is_interrupted() {
        return CursorTurnEnd::Interrupted;
    }
    match str_field(result, "status") {
        Some("finished") => CursorTurnEnd::Completed,
        Some("cancelled") => CursorTurnEnd::Cancelled,
        _ if is_resume_failure_after_turn_ended(turn, result) => CursorTurnEnd::Completed,
        _ => CursorTurnEnd::Failed,
    }
}

/// Where `name` first stands in `text` as a slash skill.
fn slash_position(text: &str, name: &str) -> Option<usize> {
    let token = format!("/{name}");
    text.match_indices(&token)
        .map(|(index, _)| index)
        .find(|index| {
            let before = text[..*index].chars().next_back();
            let after = text[index + token.len()..].chars().next();
            before.is_none_or(is_space) && after.is_none_or(is_space)
        })
}

fn is_space(character: char) -> bool {
    js_trim(character.encode_utf8(&mut [0; 4])).is_empty()
}

impl CursorSession {
    /// `handleInteractionUpdate`.
    pub fn handle_interaction_update(&self, turn: &ActiveCursorTurn, update: &Value) {
        self.apply_interaction_update(turn, &mut turn.lock(), update);
    }

    /// `handleInteractionUpdate`, for a caller that already holds the turn's state.
    pub fn apply_interaction_update(
        &self,
        turn: &ActiveCursorTurn,
        state: &mut ActiveCursorTurnState,
        update: &Value,
    ) {
        if turn.is_finalized() {
            return;
        }
        let kind = tool_type(update);
        match kind {
            "turn-ended" => {
                turn.turn_ended.store(true, Ordering::SeqCst);
                if let Some(usage) = update.get("usage").filter(|usage| usage.is_object()) {
                    state.usage = Some(add_cursor_turn_usage(
                        state.usage,
                        CursorTurnUsage::from_update(usage),
                    ));
                }
            }
            "step-started"
            | "user-message-appended"
            | "text-delta"
            | "thinking-delta"
            | "partial-tool-call"
            | "tool-call-started"
            | "tool-call-delta" => turn.turn_ended.store(false, Ordering::SeqCst),
            _ => {}
        }
        let text = str_field(update, "text").unwrap_or_default();
        match kind {
            "text-delta" => {
                // Classify each assistant message on its own, so earlier commentary does not
                // hide a later standalone transport dump.
                if state.assistant.current.is_none() {
                    state.assistant_reply = CursorTransportFailure::new();
                }
                state.assistant_reply.push(text);
                self.complete_reasoning(turn, state);
                append_text_segment(turn, state, CursorTextKind::Assistant, text);
                self.emit_assistant(
                    &parent_target(turn),
                    state.assistant.current.as_ref(),
                    false,
                );
            }
            "thinking-delta" => {
                self.complete_assistant(turn, state);
                append_text_segment(turn, state, CursorTextKind::Reasoning, text);
                self.emit_reasoning(
                    &parent_target(turn),
                    state.reasoning.current.as_ref(),
                    false,
                );
            }
            "thinking-completed" => self.complete_reasoning(turn, state),
            "tool-call-started" | "partial-tool-call" | "tool-call-completed" => {
                self.complete_assistant(turn, state);
                self.complete_reasoning(turn, state);
                self.handle_tool_update(turn, state, update);
            }
            "tool-call-delta" => self.handle_task_update(state, update),
            "step-completed" | "turn-ended" => {
                self.complete_assistant(turn, state);
                self.complete_reasoning(turn, state);
            }
            "summary-completed" => {
                if update.get("failed").and_then(Value::as_bool) != Some(true) {
                    turn.compacted.store(true, Ordering::SeqCst);
                    let mut session = self.state();
                    session.told = Some(CursorTold {
                        agent: turn.agent_id.clone(),
                        delivered: CursorDelivered::default(),
                    });
                    if let Some(interrupted) = &mut session.interrupted_prompt
                        && interrupted.agent == turn.agent_id
                    {
                        interrupted.runtime_instructions = None;
                    }
                }
            }
            "shell-tool-call-delta" => {
                let chunk = str_field(update, "content").unwrap_or_default();
                self.append_shell_output(state, str_field(update, "callId"), chunk);
            }
            "shell-output-delta" => {
                if let Some(event) = update.get("event") {
                    let chunk = shell_output_text(event);
                    self.append_shell_output(state, str_field(event, "toolCallId"), chunk);
                }
            }
            _ => {}
        }
    }

    /// The shell part of `handleInteractionUpdate`: a chunk without a call id belongs to the
    /// newest shell.
    fn append_shell_output(
        &self,
        state: &mut ActiveCursorTurnState,
        call_id: Option<&str>,
        chunk: &str,
    ) {
        let shell = match call_id {
            Some(call_id) => state.tools.get_mut(call_id),
            None => state
                .tools
                .values_mut()
                .rev()
                .find(|tool| tool_type(&tool.tool_call) == "shell"),
        };
        let Some(shell) =
            shell.filter(|shell| tool_type(&shell.tool_call) == "shell" && !chunk.is_empty())
        else {
            return;
        };
        // Persist output once; live hub deltas avoid quadratic event-store growth.
        shell.streamed_output.push_str(chunk);
        shell.streamed_output_length += chunk.encode_utf16().count();
        // Trimming on every chunk would copy the whole tail each time.
        if shell.streamed_output_length > 2 * MAX_CURSOR_STREAMED_OUTPUT_CHARS {
            shell.streamed_output =
                utf16_tail(&shell.streamed_output, MAX_CURSOR_STREAMED_OUTPUT_CHARS).to_owned();
            shell.streamed_output_length = shell.streamed_output.encode_utf16().count();
        }
        self.events.command_output(
            &shell.target.thread_id,
            id_allocator::turn_item(&shell.call_id),
            chunk,
        );
    }

    /// `finalizeTurn`.
    pub async fn finalize_turn(
        &self,
        turn: &ActiveCursorTurn,
        status: CursorTurnEnd,
        failure: Option<OrchestrationV2ProviderFailure>,
    ) {
        let completed_at = {
            let mut state = turn.lock();
            if turn.finalized.swap(true, Ordering::SeqCst) {
                return;
            }
            let completed_at = now_iso();
            self.settle_open_rows(turn, &mut state, status);
            completed_at
        };
        // The turn's billed totals count every step; only the checkpoint knows the context fill.
        let context_usage = self.read_context_usage(turn).await;
        // Cursor only keeps a run in conversation history once it saves its first checkpoint.
        let prompt_dropped = matches!(status, CursorTurnEnd::Failed | CursorTurnEnd::Cancelled)
            && !turn.is_compacted()
            && turn.prompt.is_some()
            && !match turn.session.run_checkpointed(Some(turn.run_id.clone())) {
                Some(checkpointed) => checkpointed.await.unwrap_or(false),
                None => false,
            };

        let mut turn_state = turn.lock();
        self.events.turn(provider_turn_payload(
            turn,
            &turn_state,
            status.as_str(),
            ProviderTurnEnd {
                completed_at: Some(&completed_at),
                token_usage: context_usage.map(|usage| {
                    json!({
                        "usedTokens": usage.used_tokens,
                        "maxTokens": usage.max_tokens,
                        "updatedAt": completed_at,
                    })
                }),
                prompt_dropped,
            },
        ));
        let terminal = self.turn_terminal(turn, &mut turn_state, status, failure, prompt_dropped);
        let provider_thread = &turn.input.provider_thread;
        let first_run_ordinal = provider_thread
            .get("firstRunOrdinal")
            .filter(|ordinal| !ordinal.is_null())
            .cloned()
            .unwrap_or_else(|| json!(turn.input.run_ordinal));
        let mut session = self.state();
        self.emit_provider_thread(
            &mut session,
            &spread(
                provider_thread,
                json!({
                    "providerSessionId": id_of(&self.provider_session),
                    "status": "active",
                    "firstRunOrdinal": first_run_ordinal,
                    "lastRunOrdinal": turn.input.run_ordinal,
                    "updatedAt": completed_at,
                }),
            ),
            false,
        );
        self.events
            .emit(ProviderAdapterV2Event::TurnTerminal(terminal));
        if turn.runtime_instructions.is_some()
            && let Some(told) = &mut session.told
            && told.agent == turn.agent_id
        {
            told.delivered.runtime = turn
                .runtime_instructions
                .clone()
                .filter(|_| status == CursorTurnEnd::Completed && !turn.is_compacted());
        }
        if status == CursorTurnEnd::Interrupted
            && let Some(prompt) = &turn.prompt
        {
            session.interrupted_prompt = Some(CursorInterruptedPrompt {
                agent: turn.agent_id.clone(),
                run_id: turn.run_id.clone(),
                text: prompt.clone(),
                message: turn.message.clone(),
                runtime_instructions: turn
                    .runtime_instructions
                    .clone()
                    .filter(|_| !turn.is_compacted()),
            });
        }
        if session
            .active_turn
            .as_ref()
            .is_some_and(|active| active.provider_turn_id == turn.provider_turn_id)
        {
            session.active_turn = None;
        }
        drop(session);
        drop(turn_state);
        turn.completed.send_replace(true);
    }

    /// Ends every row the run left open.
    fn settle_open_rows(
        &self,
        turn: &ActiveCursorTurn,
        state: &mut ActiveCursorTurnState,
        status: CursorTurnEnd,
    ) {
        // No completion event means the tool outcome is unknown.
        let unfinished_status = match status {
            CursorTurnEnd::Completed => "interrupted",
            status => status.as_str(),
        };
        for tool in state.tools.take_values() {
            self.emit_tool_artifacts(&tool, true, Some(unfinished_status));
        }
        let subagent_status = match status {
            CursorTurnEnd::Completed => "idle",
            status => status.as_str(),
        };
        let active: Vec<(String, Value)> = state
            .subagents
            .values()
            .filter(|subagent| is_subagent_active(subagent))
            .map(|subagent| (subagent.call_id.clone(), subagent.tool_call.clone()))
            .collect();
        for (call_id, tool_call) in active {
            self.emit_subagent(
                turn,
                state,
                &call_id,
                &tool_call,
                true,
                Some(subagent_status),
            );
        }
        self.complete_reasoning(turn, state);
        self.complete_assistant(turn, state);
    }

    async fn read_context_usage(&self, turn: &ActiveCursorTurn) -> Option<CursorContextUsage> {
        match turn.session.read_context_usage()?.await {
            Ok(usage) => usage,
            Err(cause) => {
                self.log_warning(
                    "orchestration-v2.cursor-context-usage-unavailable",
                    json!({
                        "providerTurnId": turn.provider_turn_id,
                        "cause": runner_error_cause(&cause),
                    }),
                );
                None
            }
        }
    }

    fn turn_terminal(
        &self,
        turn: &ActiveCursorTurn,
        state: &mut ActiveCursorTurnState,
        status: CursorTurnEnd,
        failure: Option<OrchestrationV2ProviderFailure>,
        prompt_dropped: bool,
    ) -> TurnTerminal {
        let prompt_dropped = prompt_dropped.then_some(true);
        let settled = |status| {
            TurnTerminal::Settled(TurnTerminalSettled {
                driver: CURSOR_PROVIDER.to_owned(),
                provider_thread_id: turn.provider_thread_id().to_owned(),
                provider_turn_id: turn.provider_turn_id.clone(),
                run_ordinal: turn.input.run_ordinal,
                status,
                failure: None,
                reason: None,
                thread_disposition: ThreadDisposition::Reusable,
                prompt_dropped,
                retained_runtime_request_ids: None,
            })
        };
        match status {
            CursorTurnEnd::Completed => settled(SettledTurnStatus::Completed),
            CursorTurnEnd::Interrupted => settled(SettledTurnStatus::Interrupted),
            CursorTurnEnd::Cancelled => settled(SettledTurnStatus::Cancelled),
            CursorTurnEnd::Failed => TurnTerminal::Failed(TurnTerminalFailed {
                driver: CURSOR_PROVIDER.to_owned(),
                provider_thread_id: turn.provider_thread_id().to_owned(),
                provider_turn_id: turn.provider_turn_id.clone(),
                run_ordinal: turn.input.run_ordinal,
                failure_item_ordinal: resolve_item_ordinal(
                    turn,
                    state,
                    &format!("terminal-failure:{}", turn.provider_turn_id),
                ),
                failure_item_id: None,
                status: FailedTurnStatus::Failed,
                failure: failure.unwrap_or_else(|| {
                    make_provider_failure(&ProviderFailureInput {
                        class: Some(OrchestrationV2ProviderFailureClass::ProviderError),
                        ..ProviderFailureInput::default()
                    })
                }),
                retry: None,
                retry_started_at: None,
                thread_disposition: ThreadDisposition::Reusable,
                prompt_dropped,
                child_turns_continue: None,
                retained_runtime_request_ids: None,
            }),
        }
    }

    /// `resolveWorkspaceMcpServers`.
    pub async fn resolve_workspace_mcp_servers(
        &self,
        runtime_policy: &ProviderAdapterV2RuntimePolicy,
    ) -> Map<String, Value> {
        let Some(cwd) = &runtime_policy.cwd else {
            return Map::new();
        };
        let include_project = cursor_loads_project_config(runtime_policy, &self.services.platform);
        let servers = (self.services.cursor_workspace_mcp_servers)(
            cwd.clone(),
            self.options.environment.clone(),
            include_project,
        );
        match servers.await {
            Ok(servers) => servers,
            // Unreadable Cursor state leaves startup to the SDK rather than failing the turn.
            Err(cause) => {
                self.log_warning(
                    "orchestration-v2.cursor-workspace-mcp-unresolved",
                    json!({ "cwd": cwd, "cause": cause }),
                );
                Map::new()
            }
        }
    }

    /// `openAgent`.
    pub async fn open_agent(
        &self,
        input: &OpenAgentInput<'_>,
    ) -> Result<CursorLiveAgent, CursorFailure> {
        let _permit = self.agent_permit.lock().await;
        let agent_id = match input.operation {
            OpenAgentOperation::Create => None,
            OpenAgentOperation::Resume { agent_id } => Some(agent_id),
        };
        let existing = self.state().live_agent.clone();
        let same_agent = existing
            .as_ref()
            .filter(|existing| Some(existing.native_thread_id.as_str()) == agent_id);
        if let Some(existing) =
            same_agent.filter(|existing| existing.session.is_alive() != Some(false))
        {
            return Ok(existing.clone());
        }
        let resumed_store_cwd = match (agent_id, same_agent) {
            (None, _) => None,
            (Some(_), Some(existing)) => Some(existing.store_cwd.as_str()),
            (Some(_), None) => self
                .input
                .resume_from_session
                .as_ref()
                .and_then(|session| str_field(session, "cwd")),
        };
        let store_cwd = input
            .store_cwd
            .or(resumed_store_cwd)
            .or(input.runtime_policy.cwd.as_deref())
            .map_or_else(
                ortres_shared::host_process::working_directory,
                str::to_owned,
            );
        if let Some(existing) = &existing {
            let _ = existing.session.close().await;
            self.state().live_agent = None;
        }
        let model_selection = json!(input.model_selection);
        let mcp_session = self.services.mcp_sessions.read(input.thread_id);
        let library_mcp_servers = self.read_library_servers(input.thread_id).await;
        let options = make_cursor_agent_options(&MakeCursorAgentOptionsInput {
            api_key: self.api_key.as_deref(),
            model_selection: &model_selection,
            models: &self.options.models(),
            sdk_models: &self.options.sdk_models(),
            runtime_policy: input.runtime_policy,
            thread_id: input.thread_id,
            mcp_session: mcp_session.as_ref(),
            library_mcp_servers: &library_mcp_servers,
            platform: &self.services.platform,
        });
        if self.services.platform == "win32"
            && input.runtime_policy.sandbox_policy.is_none()
            && input.runtime_policy.runtime_mode != RuntimeMode::FullAccess
            && options.pointer("/local/sandboxOptions/enabled") == Some(&json!(false))
            && !std::mem::replace(&mut self.state().warned_unsupported_sandbox, true)
        {
            self.log_warning(
                "Cursor cannot sandbox the filesystem on Windows; this thread runs without filesystem isolation.",
                json!({}),
            );
        }
        let session = self
            .services
            .runner
            .open(CursorAgentSdkOpenInput {
                operation: if agent_id.is_some() {
                    "resume"
                } else {
                    "create"
                }
                .to_owned(),
                agent_id: agent_id.map(str::to_owned),
                store_cwd: Some(store_cwd.clone()),
                options,
                thread_id: input.thread_id.to_owned(),
                provider_session_id: self.input.provider_session_id.clone(),
            })
            .await
            .map_err(|error| classify_cursor_model_rejection(&model_selection, error))?;
        let next = CursorLiveAgent {
            native_thread_id: session.agent_id(),
            store_cwd,
            session,
        };
        let closed = {
            let mut state = self.state();
            if !state.closed {
                state.live_agent = Some(next.clone());
            }
            state.closed
        };
        if closed {
            let _ = next.session.close().await;
            return Err(ProviderAdapterV2Error::SessionStopped {
                driver: CURSOR_PROVIDER.to_owned(),
            }
            .into());
        }
        Ok(next)
    }

    /// `resolveCursorSkillText`.
    pub async fn resolve_cursor_skill_text(&self, raw_text: &str, cwd: Option<&str>) -> String {
        let mut skills = self.state().cursor_skills.clone();
        if skills.is_none()
            && (has_cursor_skill_mention(raw_text)
                || !cursor_slash_skill_names(raw_text).is_empty())
        {
            let cwd = cwd.map(str::to_owned);
            let environment: Vec<(String, Option<String>)> = self
                .options
                .environment
                .iter()
                .map(|(key, value)| (key.clone(), Some(value.clone())))
                .collect();
            let discovered = tokio::task::spawn_blocking(move || {
                discover_cursor_skills(cwd.as_deref(), &environment)
            })
            .await
            .unwrap_or_default();
            let by_name: HashMap<_, _> = discovered
                .into_iter()
                .filter(|skill| skill.enabled && skill.user_invocable != Some(false))
                .map(|skill| (skill.name.clone(), skill))
                .collect();
            let by_name = Arc::new(by_name);
            self.state().cursor_skills = Some(Arc::clone(&by_name));
            skills = Some(by_name);
        }
        let Some(skills) = skills else {
            return raw_text.to_owned();
        };
        let names: HashSet<String> = skills.keys().cloned().collect();
        let text = rewrite_cursor_skill_mentions(raw_text, &names);
        let mut invoked_names: Vec<String> = cursor_slash_skill_names(&text).into_iter().collect();
        invoked_names.sort_by_key(|name| slash_position(&text, name));
        let mut invoked = Vec::new();
        for name in invoked_names {
            if let Some(skill) = skills.get(&name)
                && skill.user_invocation_only == Some(true)
                && let Ok(contents) = tokio::fs::read(&skill.path).await
            {
                invoked.push((name, String::from_utf8_lossy(&contents).into_owned()));
            }
        }
        append_cursor_invoked_skills(&text, &invoked)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn shell_output_is_read_from_stdout_and_stderr_events() {
        let event = |case: &str| json!({ "case": case, "value": { "data": "out" } });
        assert_eq!(shell_output_text(&event("stdout")), "out");
        assert_eq!(shell_output_text(&event("stderr")), "out");
        assert_eq!(shell_output_text(&event("exit")), "");
        assert_eq!(
            shell_output_text(&json!({ "case": "stdout", "value": { "data": 1 } })),
            ""
        );
    }

    #[test]
    fn invoked_skills_are_ordered_by_where_they_stand() {
        let text = "run /ship-now then /ship and /audit";
        assert_eq!(slash_position(text, "ship"), Some(19));
        assert_eq!(slash_position(text, "ship-now"), Some(4));
        assert_eq!(slash_position(text, "audit"), Some(29));
        assert_eq!(slash_position(text, "gone"), None);
    }
}
