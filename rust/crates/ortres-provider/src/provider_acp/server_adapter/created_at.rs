#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `packages/provider-acp/src/server/adapter.ts` `createdAt` to
//! `schedulePostSettleHoldExpiry`: the provider session, and how a turn ends.

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::acp_completed_turn_should_terminalize_tool::{
    AcpCarryoverSubagents, AcpSubagentRef, ActiveAcpSubagent,
    acp_completed_turn_should_terminalize_tool, acp_subagent_has_pending_background_work,
    acp_subagent_status_blocks_turn_settlement,
};
use super::acp_model_selection_error::{AcpRead, acp_per_turn_prompt_usage};
use super::acp_negotiated_flag::{
    AcpAdapterV2SubagentUpdate, AcpSubagentUpdateStatus, can_switch_model_in_session,
    is_compact_command, is_compaction_message,
};
use super::acp_session::{AcpSession, AcpWakeReports};
use super::acp_session_parts::{
    AcpAdapterParts, AcpFinalizePart, AcpFinalizeTurnOptions, AcpSessionConfigureError,
    AcpSessionRef,
};
use super::acp_session_scope::lock;
use super::close_agent_request::resolve_item_ordinal;
use super::node_status::{
    AcpBackgroundCommandStatus, AcpProjectedToolStatus, AcpTurnEndStatus, AcpTurnRef, AcpTurnTool,
    acp_post_settle_continuation_offer_evidence, tool_status,
};
use super::publish_text_segment::subagent_native_task_id;
use super::{ACP_DEFERRED_FINALIZE_DEBOUNCE, ACP_OPEN_REPLY_QUIET_LIMIT};
use crate::acp_tool_call::{AcpToolCallState, AcpToolCallStatus};
use crate::adapter_event::{
    FailedTurnStatus, OrchestrationV2ProviderFailure, OrchestrationV2ProviderFailureClass,
    ProviderAdapterV2Event, ProviderSessionUpdated, ProviderThreadUpdated, ProviderTurnUpdated,
    SettledTurnStatus, ThreadDisposition, ThreadModelSelectionChange, ThreadModelSelectionUpdated,
    TurnTerminal, TurnTerminalFailed, TurnTerminalSettled,
};
use crate::provider_failure::RetryTurnItemStatus;
use crate::provider_failure_text::{ProviderFailureInput, make_provider_failure};
use crate::provider_options::{OptionValue, ProviderOptionSelection};

fn is_open(tool: &AcpToolCallState) -> bool {
    matches!(
        tool_status(tool.status),
        AcpProjectedToolStatus::Pending
            | AcpProjectedToolStatus::Running
            | AcpProjectedToolStatus::Waiting
    )
}

/// `emitSubagent`'s argument for a subagent the turn ends itself.
fn settled_subagent(
    subagent: &ActiveAcpSubagent,
    status: AcpSubagentUpdateStatus,
    result: Option<String>,
) -> AcpAdapterV2SubagentUpdate {
    let text = |key: &str| subagent.task[key].as_str().map(str::to_owned);
    AcpAdapterV2SubagentUpdate {
        native_task_id: subagent_native_task_id(subagent),
        prompt: text("prompt").unwrap_or_default(),
        title: text("title"),
        model: text("model"),
        status,
        child_session_id: subagent.child_session_id.clone(),
        result,
        suppress_normal_tool: true,
    }
}

/// The turn's tools in order. TypeScript iterates the live map, so each is read again when reached.
fn tool_ids(context: &AcpTurnRef) -> Vec<String> {
    lock(context)
        .tool_state
        .tools
        .keys()
        .map(str::to_owned)
        .collect()
}

fn tool_of(context: &AcpTurnRef, tool_call_id: &str) -> Option<AcpTurnTool> {
    lock(context).tool_state.tools.get(tool_call_id).cloned()
}

fn subagents_of(context: &AcpTurnRef) -> Vec<AcpSubagentRef> {
    lock(context).subagents.values().cloned().collect()
}

impl AcpSession {
    /// The end of `openSession`'s setup, after `initial_start`: configures the started session,
    /// assigns `providerSession` and runs `pendingLateSessionSetup`.
    /// `unset_option_defaults` is what `initial_start` returned.
    pub async fn open_provider_session(
        &self,
        unset_option_defaults: Vec<ProviderOptionSelection>,
    ) -> Result<(), AcpSessionConfigureError> {
        let Some(started) = self.started.get() else {
            return Ok(());
        };
        let input = &self.input;
        let is_initial_thread =
            input.initial_native_thread_id.as_ref() == Some(&started.started.session_id);
        let unset_option_defaults = if is_initial_thread {
            Vec::new()
        } else {
            unset_option_defaults
        };
        self.configure_session(
            &started.started,
            &input.model_selection,
            &input.runtime_policy,
            unset_option_defaults,
        )
        .await?;
        self.with_state(|state| {
            state.active_selection = Some(input.model_selection.clone());
            state.active_interaction_mode = Some(input.runtime_policy.interaction_mode);
        });
        let created_at = self.now();
        let mut capabilities = started.capabilities.clone();
        if capabilities["sessions"]["supportsModelSwitchInSession"] != true {
            capabilities["sessions"]["supportsModelSwitchInSession"] =
                json!(self.can_switch_model_now().await);
        }
        let provider_session = json!({
            "id": input.provider_session_id,
            "driver": self.driver(),
            "providerInstanceId": self.options.instance_id,
            "status": "ready",
            "cwd": input.runtime_policy.cwd.clone().unwrap_or_else(|| self.host.cwd()),
            "model": input.model_selection.model,
            "capabilities": capabilities,
            "createdAt": created_at,
            "updatedAt": created_at,
            "lastError": null,
        });
        let pending_late_session_setup = self.with_state(|state| {
            state.provider_session = Some(provider_session);
            state.late_session_setup.open_session_configured = true;
            state.late_session_setup.pending.take()
        });
        if let Some(pending) = pending_late_session_setup {
            pending.await;
        }
        Ok(())
    }

    /// `canSwitchModelInSession` of the live options and setup.
    async fn can_switch_model_now(&self) -> bool {
        let Some(runtime) = self.runtime() else {
            return false;
        };
        let config_options = Value::Array(runtime.get_config_options().await);
        self.with_state(|state| {
            can_switch_model_in_session(
                Some(&config_options),
                state
                    .active_session_setup
                    .as_ref()
                    .and_then(|setup| setup.session_setup_result.get("models")),
            )
        })
    }

    /// Changes `providerSession` and emits it. Both happen under the state lock, which keeps two
    /// updates in order on the queue.
    fn update_provider_session(&self, change: impl FnOnce(&mut Value) -> bool) {
        let now = self.now();
        self.with_state(|state| {
            let Some(provider_session) = state.provider_session.as_mut() else {
                return;
            };
            if !change(provider_session) {
                return;
            }
            provider_session["updatedAt"] = json!(now);
            self.emit_provider_event(ProviderAdapterV2Event::ProviderSessionUpdated(
                ProviderSessionUpdated {
                    driver: self.driver().to_owned(),
                    provider_session: provider_session.clone(),
                },
            ));
        });
    }

    /// `refreshModelSwitchCapability`. Config options can first offer a model after setup, e.g.
    /// when a session/load response arrives after replay idle. Upgrade-only: a later partial config
    /// update must not revoke the switch mid-session.
    pub async fn refresh_model_switch_capability(&self) {
        let supports = |session: &Value| {
            session["capabilities"]["sessions"]["supportsModelSwitchInSession"] == true
        };
        let settled = self.with_state(|state| state.provider_session.as_ref().is_none_or(supports));
        if settled || !self.can_switch_model_now().await {
            return;
        }
        self.update_provider_session(|session| {
            session["capabilities"]["sessions"]["supportsModelSwitchInSession"] = json!(true);
            true
        });
    }

    /// `reportStartupPhase`.
    pub fn report_startup_phase(&self, phase: Option<&str>) {
        self.update_provider_session(|session| {
            if session.get("startupPhase").and_then(Value::as_str) == phase {
                return false;
            }
            match phase {
                Some(phase) => session["startupPhase"] = json!(phase),
                None => {
                    if let Some(session) = session.as_object_mut() {
                        session.shift_remove("startupPhase");
                    }
                }
            }
            true
        });
    }

    /// `providerTurnPayload`: an `OrchestrationV2ProviderTurn`.
    pub fn provider_turn_payload(
        &self,
        context: &AcpTurnRef,
        status: &str,
        completed_at: Option<&str>,
    ) -> Value {
        let turn = lock(context);
        let (native_id, strength) = match &turn.native_prompt_id {
            None => (&turn.native_turn_id, "weak"),
            Some(native_prompt_id) => (native_prompt_id, "strong"),
        };
        let mut payload = json!({
            "id": turn.provider_turn_id,
            "providerThreadId": turn.input.provider_thread["id"],
            "nodeId": turn.input.root_node_id,
            "runAttemptId": turn.input.attempt_id,
            "nativeTurnRef": {
                "driver": self.driver(),
                "nativeId": native_id,
                "strength": strength,
            },
            "ordinal": turn.input.provider_turn_ordinal,
            "status": status,
            "startedAt": turn.started_at,
            "completedAt": completed_at,
        });
        if status != "running" && status != "pending" {
            // The prompt tap only captures usage for flavors that declared per-turn counters, so
            // undeclared agents stay unavailable here.
            payload["turnTokenUsage"] = json!(acp_per_turn_prompt_usage(
                turn.prompt_usage.as_ref(),
                !turn.subagents.is_empty(),
                status,
                self.flavor().gemini_prompt_usage,
            ));
        }
        payload
    }

    /// `terminalizeOpenRunOwnedItems`.
    pub async fn terminalize_open_run_owned_items(
        self: &Arc<Self>,
        context: &AcpTurnRef,
        terminalize_subagents: bool,
    ) {
        for tool_call_id in tool_ids(context) {
            if let Some(tool) = tool_of(context, &tool_call_id)
                && is_open(&tool.call)
            {
                self.parts
                    .emit_tool(
                        self,
                        context,
                        tool.call,
                        Some(AcpProjectedToolStatus::Interrupted),
                        None,
                    )
                    .await;
            }
        }
        if !terminalize_subagents {
            return;
        }
        for subagent in subagents_of(context) {
            self.terminalize_subagent_tools(&subagent);
            let update = {
                let subagent = lock(&subagent);
                acp_subagent_status_blocks_turn_settlement(
                    subagent.task["status"].as_str().unwrap_or_default(),
                )
                .then(|| {
                    let result = subagent.task["result"].as_str().map(str::to_owned);
                    settled_subagent(&subagent, AcpSubagentUpdateStatus::Interrupted, result)
                })
            };
            if let Some(update) = update {
                self.emit_subagent(context, &update).await;
            }
        }
    }

    /// `terminalizeOpenForegroundTools`.
    pub async fn terminalize_open_foreground_tools(
        self: &Arc<Self>,
        context: &AcpTurnRef,
        status: AcpBackgroundCommandStatus,
        unstarted_only: bool,
    ) {
        let session = Arc::clone(self);
        let extract_subagent_update: AcpRead<AcpToolCallState, _> =
            Arc::new(move |tool| session.extract_subagent_update(tool));
        let projected_status = match status {
            AcpBackgroundCommandStatus::Completed => AcpProjectedToolStatus::Completed,
            AcpBackgroundCommandStatus::Failed => AcpProjectedToolStatus::Failed,
        };
        for tool_call_id in tool_ids(context) {
            let Some(tool) = tool_of(context, &tool_call_id) else {
                continue;
            };
            if !acp_completed_turn_should_terminalize_tool(
                &tool.call,
                tool.background_command_task_id.as_deref(),
                self.flavor().extract_background_task_id.as_ref(),
                Some(&extract_subagent_update),
            ) || unstarted_only && tool.call.status != Some(AcpToolCallStatus::Pending)
            {
                continue;
            }
            self.parts
                .emit_tool(self, context, tool.call, Some(projected_status), None)
                .await;
        }
    }

    /// `promptStillRunsAfterHold`. `cancelAfterPromptStarts`: waits until the agent started the
    /// prompt or the bound passed since `session/prompt` (since Stop, if none was sent). `false`
    /// when the prompt settled first, so there is nothing to cancel.
    pub async fn prompt_still_runs_after_hold(&self, context: &AcpTurnRef) -> bool {
        let Some(hold) = &self.flavor().cancel_after_prompt_starts else {
            return true;
        };
        let (started, completed) = {
            let turn = lock(context);
            (turn.prompt_started.clone(), turn.completed.clone())
        };
        if started.is_done() {
            return true;
        }
        if let Some(hook) = self
            .options
            .test_hooks
            .as_ref()
            .and_then(|hooks| hooks.on_cancel_held.as_ref())
        {
            hook().await;
        }
        let now = self.host.now_ms();
        let elapsed = now - lock(context).prompt_sent_at.unwrap_or(now);
        let bound = i64::try_from(hold.bound.as_millis()).unwrap_or(i64::MAX);
        let remaining = u64::try_from(bound.saturating_sub(elapsed)).unwrap_or(0);
        let bound_passed = self.host.sleep(Duration::from_millis(remaining));
        tokio::select! {
            biased;
            () = started.wait() => true,
            () = completed.wait() => false,
            () = bound_passed => true,
        }
    }

    /// `quarantineStoppedRun`.
    pub async fn quarantine_stopped_run(&self) {
        let _permit = self.continuation_permit.take().await;
        self.with_state(|state| {
            state.continuation_generation += 1;
            state.stopped_run_quarantine = true;
            state.wake_buffer.clear();
            state.wake_reports = AcpWakeReports::default();
            state.continuation_requested = false;
            state.running_background_task_ids.clear();
            state.detached_background_commands.clear();
            state.mid_turn_unreported_completed_task_ids.clear();
            state.carryover_subagents = None;
            state.last_turn_route = None;
        });
    }

    /// `reportAgentModeChanges`. Re-applying the thread's mode would undo a deliberate exit, such
    /// as leaving plan mode once the plan was approved. Reporting it instead makes picking the old
    /// mode again a real change.
    async fn report_agent_mode_changes(&self, thread_id: &str) {
        let (selection, configured) = self.with_state(|state| {
            (
                state.active_selection.clone(),
                state.configured_modes.clone(),
            )
        });
        let Some(mut selection) = selection else {
            return;
        };
        let Some(options) = selection.options.take() else {
            return;
        };
        let Some(live) = self.read_modes().await else {
            return;
        };
        let mut changes = Vec::new();
        let options = options
            .into_iter()
            .map(|option| {
                let (Some(value), OptionValue::String(selected)) =
                    (live.get(&option.id), &option.value)
                else {
                    return option;
                };
                if configured.get(&option.id) == Some(value) || value == selected {
                    return option;
                }
                changes.push(ThreadModelSelectionChange {
                    id: option.id.clone(),
                    from: selected.clone(),
                    to: value.clone(),
                });
                ProviderOptionSelection {
                    value: OptionValue::String(value.clone()),
                    id: option.id,
                }
            })
            .collect();
        if changes.is_empty() {
            return;
        }
        let instance_id = selection.instance_id.clone();
        selection.options = Some(options);
        self.with_state(|state| {
            state.active_selection = Some(selection);
            state.configured_modes = live;
        });
        self.emit_provider_event(ProviderAdapterV2Event::ThreadModelSelectionUpdated(
            ThreadModelSelectionUpdated {
                driver: self.driver().to_owned(),
                thread_id: thread_id.to_owned(),
                instance_id,
                changes,
            },
        ));
    }

    /// The `/compact` of an agent that reported no compaction item of its own.
    fn complete_compaction(&self, context: &AcpTurnRef, now: &str) {
        let driver = self.driver();
        let native_thread_id = {
            let mut turn = lock(context);
            turn.context_usage = None;
            turn.native_thread_id.clone()
        };
        self.with_state(|state| state.context_usage_by_session_id.remove(&native_thread_id));
        let mut turn = lock(context);
        let native_item_id = format!("{}:compaction", turn.native_turn_id);
        let ordinal = resolve_item_ordinal(&mut turn, &native_item_id);
        self.emit_turn_item(json!({
            "id": self
                .id_allocator
                .turn_item_from_provider_item(driver, &native_item_id),
            "threadId": turn.input.thread_id,
            "runId": turn.input.run_id,
            "nodeId": turn.input.root_node_id,
            "providerThreadId": turn.input.provider_thread["id"],
            "providerTurnId": turn.provider_turn_id,
            "nativeItemRef": { "driver": driver, "nativeId": native_item_id, "strength": "weak" },
            "parentItemId": null,
            "ordinal": ordinal,
            "type": "compaction",
            "driver": driver,
            "status": "completed",
            "title": "Context compacted",
            "startedAt": turn.started_at,
            "completedAt": now,
            "updatedAt": now,
        }));
    }

    /// Emits the ended turn's provider thread and remembers it.
    fn settle_provider_thread(
        &self,
        context: &AcpTurnRef,
        thread_disposition: ThreadDisposition,
        now: &str,
    ) {
        let (native_thread_id, provider_thread) = {
            let turn = lock(context);
            let mut thread = turn.input.provider_thread.clone();
            let run_ordinal = turn.input.run_ordinal;
            thread["providerSessionId"] = json!(self.input.provider_session_id);
            thread["status"] = json!(match thread_disposition {
                ThreadDisposition::Broken => "error",
                ThreadDisposition::Reusable => "active",
            });
            thread["lastRunOrdinal"] = json!(run_ordinal);
            if thread["firstRunOrdinal"].is_null() {
                thread["firstRunOrdinal"] = json!(run_ordinal);
            }
            thread["contextUsage"] = json!(turn.context_usage);
            thread["nativeMetadata"] = json!(turn.native_metadata);
            thread["updatedAt"] = json!(now);
            (turn.native_thread_id.clone(), thread)
        };
        self.with_state(|state| {
            state
                .provider_thread_by_native_session_id
                .insert(native_thread_id, provider_thread.clone());
        });
        self.emit_provider_event(ProviderAdapterV2Event::ProviderThreadUpdated(
            ProviderThreadUpdated {
                driver: self.driver().to_owned(),
                provider_thread,
                pending_background_work: None,
                session_scoped: None,
                retained_native_turn_ids: None,
            },
        ));
    }

    fn turn_terminal(
        &self,
        context: &AcpTurnRef,
        status: AcpTurnEndStatus,
        failure: Option<OrchestrationV2ProviderFailure>,
        child_turns_continue: bool,
        thread_disposition: ThreadDisposition,
    ) -> ProviderAdapterV2Event {
        let mut turn = lock(context);
        let driver = self.driver().to_owned();
        let provider_thread_id = turn.input.provider_thread["id"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let provider_turn_id = turn.provider_turn_id.clone();
        let run_ordinal = turn.input.run_ordinal;
        let status = match status {
            AcpTurnEndStatus::Completed => SettledTurnStatus::Completed,
            AcpTurnEndStatus::Interrupted => SettledTurnStatus::Interrupted,
            AcpTurnEndStatus::Cancelled => SettledTurnStatus::Cancelled,
            AcpTurnEndStatus::Failed => {
                let item = format!("terminal-failure:{provider_turn_id}");
                let failure_item_ordinal = resolve_item_ordinal(&mut turn, &item);
                let retry = turn.provider_retry.as_ref();
                return ProviderAdapterV2Event::TurnTerminal(TurnTerminal::Failed(
                    TurnTerminalFailed {
                        driver,
                        provider_thread_id,
                        provider_turn_id,
                        run_ordinal,
                        failure_item_ordinal,
                        failure_item_id: None,
                        status: FailedTurnStatus::Failed,
                        failure: failure.unwrap_or_else(|| {
                            make_provider_failure(&ProviderFailureInput {
                                class: Some(OrchestrationV2ProviderFailureClass::ProviderError),
                                ..ProviderFailureInput::default()
                            })
                        }),
                        retry: retry.map(|retry| retry.retry),
                        retry_started_at: retry.map(|retry| retry.started_at.clone()),
                        thread_disposition,
                        prompt_dropped: None,
                        child_turns_continue: child_turns_continue.then_some(true),
                        retained_runtime_request_ids: None,
                    },
                ));
            }
        };
        ProviderAdapterV2Event::TurnTerminal(TurnTerminal::Settled(TurnTerminalSettled {
            driver,
            provider_thread_id,
            provider_turn_id,
            run_ordinal,
            status,
            failure: None,
            reason: None,
            thread_disposition,
            prompt_dropped: None,
            retained_runtime_request_ids: None,
        }))
    }

    /// `finalizeTurn`. Only the first call of a turn does anything, and it fixes the status: a Stop
    /// that lands later changes neither the status nor what is carried over.
    pub async fn finalize_turn(
        self: &Arc<Self>,
        context: &AcpTurnRef,
        status: AcpTurnEndStatus,
        failure: Option<OrchestrationV2ProviderFailure>,
        options: AcpFinalizeTurnOptions,
    ) {
        let first = self.with_state(|state| {
            let mut turn = lock(context);
            if turn.finalized {
                return None;
            }
            let settled = if turn.interrupted {
                AcpTurnEndStatus::Interrupted
            } else {
                status
            };
            turn.finalized_status = Some(settled);
            turn.finalized = true;
            Some((
                settled,
                turn.inactivity_watchdog.take(),
                state.stopped_run_quarantine,
            ))
        });
        let Some((settled, watchdog, direct_stop_quarantine)) = first else {
            return;
        };
        let completed = settled == AcpTurnEndStatus::Completed;
        let thread_disposition = options
            .thread_disposition
            .unwrap_or(ThreadDisposition::Reusable);
        if let Some(watchdog) = watchdog {
            watchdog.abort();
        }
        let flavor = self.flavor();
        if flavor.subagents_idle_on_turn_completion {
            let subagent_status = match settled {
                AcpTurnEndStatus::Completed => AcpSubagentUpdateStatus::Idle,
                AcpTurnEndStatus::Interrupted => AcpSubagentUpdateStatus::Interrupted,
                AcpTurnEndStatus::Failed => AcpSubagentUpdateStatus::Failed,
                AcpTurnEndStatus::Cancelled => AcpSubagentUpdateStatus::Cancelled,
            };
            for subagent in subagents_of(context) {
                let update = {
                    let subagent = lock(&subagent);
                    acp_subagent_status_blocks_turn_settlement(
                        subagent.task["status"].as_str().unwrap_or_default(),
                    )
                    .then(|| settled_subagent(&subagent, subagent_status, None))
                };
                if let Some(update) = update {
                    self.emit_subagent(context, &update).await;
                }
            }
        }
        if completed {
            self.terminalize_open_foreground_tools(
                context,
                AcpBackgroundCommandStatus::Completed,
                false,
            )
            .await;
        } else if settled == AcpTurnEndStatus::Interrupted {
            self.terminalize_open_run_owned_items(context, direct_stop_quarantine)
                .await;
        }
        let (thread_id, native_thread_id, message) = {
            let turn = lock(context);
            (
                turn.input.thread_id.clone(),
                turn.native_thread_id.clone(),
                turn.input.message.clone(),
            )
        };
        self.mcp_sessions.clear_tool_results(&thread_id);
        self.close_text_streams(context).await;
        {
            // Ingestion may stop at turn.terminal, before a delayed flush would run.
            let _permit = self.text_emission_permit.take().await;
            for subagent in subagents_of(context) {
                self.flush_pending_subagent_assistant(&subagent);
            }
        }
        let retry_status = match settled {
            AcpTurnEndStatus::Completed => Some(RetryTurnItemStatus::Completed),
            AcpTurnEndStatus::Interrupted => Some(RetryTurnItemStatus::Interrupted),
            AcpTurnEndStatus::Cancelled => Some(RetryTurnItemStatus::Cancelled),
            AcpTurnEndStatus::Failed => None,
        };
        if let Some(retry_status) = retry_status {
            self.emit_provider_retry(context, retry_status);
        }
        let compacts = completed && self.compacts_context();
        if compacts && is_compact_command(&message) {
            self.mark_session_compacted(&native_thread_id, None);
        }
        let now = self.now();
        if compacts
            && is_compaction_message(&message)
            && !tool_ids(context)
                .iter()
                .any(|id| id.starts_with("acp-compaction:"))
        {
            self.complete_compaction(context, &now);
        }
        self.report_agent_mode_changes(&thread_id).await;
        let provider_turn = self.provider_turn_payload(context, settled.as_str(), Some(&now));
        self.emit_provider_event(ProviderAdapterV2Event::ProviderTurnUpdated(
            ProviderTurnUpdated {
                driver: self.driver().to_owned(),
                thread_id: Some(thread_id),
                provider_turn,
                retained_runtime_request_ids: None,
            },
        ));
        self.settle_provider_thread(context, thread_disposition, &now);

        let (root_session_id, follows) = self.with_state(|state| {
            (
                state.active_session_id.clone(),
                state.follows_agent_work_state,
            )
        });
        let child_turns_continue = settled == AcpTurnEndStatus::Failed
            && (options.child_turns_continue
                || follows
                    && root_session_id
                        .is_some_and(|root| self.parts.has_working_descendant(self, &root)));
        let terminal = self.turn_terminal(
            context,
            settled,
            failure,
            child_turns_continue,
            thread_disposition,
        );
        // Another thread can react to turn.terminal at once. Under one lock it cannot see the
        // ended turn as still active, nor have its own first steps undone here.
        self.with_state(|state| {
            self.emit_provider_event(terminal);
            if !direct_stop_quarantine && let Some(session_id) = &state.active_session_id {
                let subagents: Vec<AcpSubagentRef> = lock(context)
                    .subagents
                    .values()
                    .filter(|subagent| acp_subagent_has_pending_background_work(&lock(subagent)))
                    .cloned()
                    .collect();
                if !subagents.is_empty() {
                    state.carryover_subagents = Some(AcpCarryoverSubagents {
                        session_id: session_id.clone(),
                        projects_late_terminals: completed || child_turns_continue,
                        subagents,
                    });
                }
            }
            state.active_turn = None;
            state.steer_injections.clear();
            if !completed {
                state.mid_turn_unreported_completed_task_ids.clear();
            }
        });
        if completed && !direct_stop_quarantine {
            self.detach_background_commands(context);
            self.offer_buffered_wake().await;
        }
        lock(context).completed.succeed(());
    }

    /// Offers a continuation when wake traffic arrived during the turn and nothing still runs.
    async fn offer_buffered_wake(self: &Arc<Self>) {
        let waiting = self.with_state(|state| {
            (state.post_settle_continuation_enabled && state.running_background_task_ids.is_empty())
                .then(|| (state.wake_buffer.clone(), state.active_session_id.clone()))
        });
        let Some((wake_buffer, Some(session_id))) = waiting else {
            return;
        };
        let flavor = self.flavor();
        if wake_buffer.iter().any(|notification| {
            acp_post_settle_continuation_offer_evidence(
                notification,
                flavor.extract_background_tool_mutation.as_ref(),
                flavor.normalize_tool_call.as_ref(),
            )
        }) {
            self.parts.offer_continuation_run(self, &session_id).await;
        }
    }

    /// `scheduleDeferredFinalize`. Boxed because its fiber can schedule the next one.
    pub fn schedule_deferred_finalize<'a>(
        self: &'a Arc<Self>,
        context: &'a AcpTurnRef,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if !self.with_state(|state| state.defers_finalize_for_background_work) {
                return;
            }
            let waits = {
                let turn = lock(context);
                turn.prompt_settled && !turn.finalized && !turn.interrupted
            };
            if !waits || self.parts.has_deferred_background_work(self, context, None) {
                return;
            }
            let (generation, reply_open) = {
                let mut turn = lock(context);
                turn.background_finalize_generation += 1;
                (turn.background_finalize_generation, turn.reply_open)
            };
            let debounce = if reply_open {
                ACP_OPEN_REPLY_QUIET_LIMIT
            } else {
                ACP_DEFERRED_FINALIZE_DEBOUNCE
            };
            let (session, turn) = (Arc::clone(self), Arc::clone(context));
            self.session_scope.fork_in(async move {
                session.host.sleep(debounce).await;
                session
                    .finalize_after_quiet(&turn, generation, reply_open)
                    .await;
            });
            if let Some(hook) = self
                .options
                .test_hooks
                .as_ref()
                .and_then(|hooks| hooks.on_deferred_finalize_scheduled.as_ref())
            {
                hook(debounce).await;
            }
        })
    }

    async fn finalize_after_quiet(
        self: &Arc<Self>,
        context: &AcpTurnRef,
        generation: u64,
        reply_open: bool,
    ) {
        let still_current = || {
            let current = {
                let turn = lock(context);
                !turn.finalized
                    && !turn.interrupted
                    && turn.background_finalize_generation == generation
            };
            current && !self.parts.has_deferred_background_work(self, context, None)
        };
        if !still_current() {
            return;
        }
        let pending_reply = match &self.flavor().has_pending_reply {
            Some(has_pending_reply) if !reply_open => {
                let native_thread_id = lock(context).native_thread_id.clone();
                has_pending_reply(native_thread_id).await
            }
            _ => false,
        };
        if !still_current() {
            return;
        }
        if pending_reply {
            lock(context).reply_open = true;
            self.schedule_deferred_finalize(context).await;
            return;
        }
        self.finalize_with_prompt_status(context).await;
    }

    async fn finalize_with_prompt_status(self: &Arc<Self>, context: &AcpTurnRef) {
        let status = lock(context)
            .prompt_settled_status
            .unwrap_or(AcpTurnEndStatus::Completed);
        self.finalize_turn(context, status, None, AcpFinalizeTurnOptions::default())
            .await;
    }

    /// `schedulePostSettleHoldExpiry`.
    pub fn schedule_post_settle_hold_expiry(self: &Arc<Self>, context: &AcpTurnRef) {
        let Some(hold) = &self.flavor().post_settle_command_hold else {
            return;
        };
        {
            let turn = lock(context);
            if !turn.prompt_settled || turn.finalized {
                return;
            }
        }
        let timeout_millis = i64::try_from(hold.timeout.as_millis()).unwrap_or(i64::MAX);
        let is_command = Arc::clone(&hold.is_command);
        let is_running_command = move |tool: &AcpToolCallState| {
            tool_status(tool.status) == AcpProjectedToolStatus::Running && is_command(tool)
        };
        let mut quiet_since = self.host.now_ms();
        let (session, context) = (Arc::clone(self), Arc::clone(context));
        // Armed even without a command yet: a pending reply can still start one.
        self.session_scope.fork_in(async move {
            loop {
                let last_progress_at = {
                    let turn = lock(&context);
                    if turn.finalized {
                        return;
                    }
                    turn.last_progress_at
                };
                quiet_since = quiet_since.max(last_progress_at);
                let now = session.host.now_ms();
                let remaining = quiet_since.saturating_add(timeout_millis) - now;
                if let Ok(remaining @ 1..) = u64::try_from(remaining) {
                    session.host.sleep(Duration::from_millis(remaining)).await;
                    continue;
                }
                let tools: Vec<AcpToolCallState> = lock(&context)
                    .tool_state
                    .tools
                    .values()
                    .map(|tool| tool.call.clone())
                    .collect();
                if tools.iter().any(&is_running_command)
                    && !session.parts.has_deferred_background_work(
                        &session,
                        &context,
                        Some(&is_running_command),
                    )
                {
                    session.finalize_with_prompt_status(&context).await;
                    return;
                }
                // Something else still holds the turn; count silence again once it clears.
                quiet_since = now;
            }
        });
    }
}

impl AcpFinalizePart for AcpAdapterParts {
    fn refresh_model_switch_capability<'a>(
        &'a self,
        session: &'a AcpSessionRef,
    ) -> BoxFuture<'a, ()> {
        Box::pin(session.refresh_model_switch_capability())
    }
    fn report_startup_phase<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        phase: Option<&'a str>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move { session.report_startup_phase(phase) })
    }
    fn provider_turn_payload(
        &self,
        session: &AcpSessionRef,
        context: &AcpTurnRef,
        status: &str,
        completed_at: Option<&str>,
    ) -> Value {
        session.provider_turn_payload(context, status, completed_at)
    }
    fn terminalize_open_foreground_tools<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
        status: AcpBackgroundCommandStatus,
        unstarted_only: bool,
    ) -> BoxFuture<'a, ()> {
        Box::pin(session.terminalize_open_foreground_tools(context, status, unstarted_only))
    }
    fn prompt_still_runs_after_hold<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
    ) -> BoxFuture<'a, bool> {
        Box::pin(session.prompt_still_runs_after_hold(context))
    }
    fn quarantine_stopped_run<'a>(&'a self, session: &'a AcpSessionRef) -> BoxFuture<'a, ()> {
        Box::pin(session.quarantine_stopped_run())
    }
    fn finalize_turn<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
        status: AcpTurnEndStatus,
        failure: Option<OrchestrationV2ProviderFailure>,
        options: AcpFinalizeTurnOptions,
    ) -> BoxFuture<'a, ()> {
        Box::pin(session.finalize_turn(context, status, failure, options))
    }
    fn schedule_deferred_finalize<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
    ) -> BoxFuture<'a, ()> {
        session.schedule_deferred_finalize(context)
    }
    fn schedule_post_settle_hold_expiry<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move { session.schedule_post_settle_hold_expiry(context) })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;

    use pretty_assertions::assert_eq;

    use super::super::acp_model_selection_error::{
        AcpCancelAfterPromptStarts, AcpPostSettleCommandHold,
    };
    use super::super::acp_negotiated_flag::AcpAdapterV2TestHooks;
    use super::super::acp_runtime::AcpRuntimeRef;
    use super::super::acp_session::{AcpSessionFlavor, AcpStartedSession};
    use super::super::acp_session_test_support::{RecordingRuntime, TestSession, subagent, turn};
    use super::super::node_status::{AcpActiveProviderRetry, AcpOrderedMap};
    use super::*;
    use crate::provider_acp_registry::server_probe::acp_registry_probe_result::AcpSessionRuntimeStartResult;

    fn tool(id: &str, status: AcpToolCallStatus) -> AcpTurnTool {
        AcpTurnTool {
            call: AcpToolCallState {
                tool_call_id: id.to_owned(),
                kind: None,
                title: None,
                status: Some(status),
                command: None,
                detail: None,
                data: serde_json::Map::new(),
            },
            background_command_task_id: None,
        }
    }

    fn add_tool(context: &AcpTurnRef, tool: AcpTurnTool) {
        lock(context)
            .tool_state
            .tools
            .insert(tool.call.tool_call_id.clone(), tool);
    }

    fn add_subagent(context: &AcpTurnRef) -> AcpSubagentRef {
        let subagent = subagent();
        lock(context)
            .subagents
            .insert("task".to_owned(), Arc::clone(&subagent));
        subagent
    }

    fn activate(test: &TestSession) -> AcpTurnRef {
        let context = turn();
        test.session.with_state(|state| {
            state.active_turn = Some(Arc::clone(&context));
            state.active_session_id = Some("root".to_owned());
        });
        context
    }

    async fn finalize(test: &TestSession, context: &AcpTurnRef, status: AcpTurnEndStatus) {
        test.session
            .finalize_turn(context, status, None, AcpFinalizeTurnOptions::default())
            .await;
    }

    fn types(events: &[Value]) -> Vec<&str> {
        events
            .iter()
            .map(|event| event["type"].as_str().unwrap())
            .collect()
    }

    fn terminals(events: &[Value]) -> Vec<&Value> {
        events
            .iter()
            .filter(|event| event["type"] == "turn.terminal")
            .collect()
    }

    /// `[toolCallId, projectedStatus]` of each `emitTool`.
    fn emitted_tools(test: &TestSession) -> Vec<Value> {
        test.parts
            .arguments("emit_tool")
            .iter()
            .map(|call| json!([call["tool"]["toolCallId"], call["projectedStatus"]]))
            .collect()
    }

    fn live_runtime(test: &TestSession, options: Value, reads: usize) -> Arc<RecordingRuntime> {
        let runtime = Arc::new(RecordingRuntime::default());
        for _ in 0..reads {
            runtime
                .calls
                .queue("get_config_options", options.as_array().unwrap().clone());
            runtime
                .calls
                .queue::<Option<crate::acp_session_config::AcpSessionModeState>>(
                    "get_mode_state",
                    None,
                );
        }
        let live: AcpRuntimeRef = runtime.clone();
        test.session.with_state(|state| state.runtime = Some(live));
        runtime
    }

    #[tokio::test]
    async fn a_completed_turn_ends_its_tools_and_reports_in_order() {
        let mut test = TestSession::open(|_| {}).await;
        let context = activate(&test);
        add_tool(&context, tool("running", AcpToolCallStatus::InProgress));
        add_tool(&context, tool("done", AcpToolCallStatus::Completed));
        let background = AcpTurnTool {
            background_command_task_id: Some("task".to_owned()),
            ..tool("background", AcpToolCallStatus::InProgress)
        };
        add_tool(&context, background);
        test.session.steer_injection("steer");

        finalize(&test, &context, AcpTurnEndStatus::Completed).await;

        assert_eq!(emitted_tools(&test), [json!(["running", "completed"])]);
        let events = test.drain();
        assert_eq!(
            types(&events),
            [
                "provider_turn.updated",
                "provider_thread.updated",
                "turn.terminal"
            ]
        );
        assert_eq!(events[0]["threadId"], "thread");
        let provider_turn = &events[0]["providerTurn"];
        assert_eq!(provider_turn["status"], "completed");
        assert_eq!(provider_turn["completedAt"], "1970-01-01T00:00:00.000Z");
        assert_eq!(
            provider_turn["nativeTurnRef"],
            json!({ "driver": "test", "nativeId": "native-turn", "strength": "weak" })
        );
        assert_eq!(
            events[1]["providerThread"],
            json!({
                "id": "provider-thread",
                "providerSessionId": "provider-session",
                "status": "active",
                "lastRunOrdinal": 1,
                "firstRunOrdinal": 1,
                "contextUsage": null,
                "nativeMetadata": null,
                "updatedAt": "1970-01-01T00:00:00.000Z",
            })
        );
        assert_eq!(events[2]["status"], "completed");
        assert_eq!(events[2]["failure"], Value::Null);
        assert_eq!(events[2]["threadDisposition"], "reusable");
        test.session.with_state(|state| {
            assert!(state.active_turn.is_none());
            assert!(state.steer_injections.is_empty());
            assert!(state.carryover_subagents.is_none());
            assert_eq!(
                state.provider_thread_by_native_session_id["root"],
                events[1]["providerThread"]
            );
        });
        assert!(lock(&context).completed.is_done());
        assert_eq!(
            lock(&context).finalized_status,
            Some(AcpTurnEndStatus::Completed)
        );
    }

    #[tokio::test]
    async fn a_second_finalizer_does_nothing() {
        let mut test = TestSession::open(|_| {}).await;
        let context = activate(&test);
        finalize(&test, &context, AcpTurnEndStatus::Completed).await;
        test.drain();
        let next = activate(&test);

        finalize(&test, &context, AcpTurnEndStatus::Failed).await;

        assert!(test.drain().is_empty());
        // The turn that runs by now is left alone.
        assert!(Arc::ptr_eq(&test.session.active_turn().unwrap(), &next));
        assert_eq!(
            lock(&context).finalized_status,
            Some(AcpTurnEndStatus::Completed)
        );
    }

    #[tokio::test]
    async fn two_finalizers_at_once_end_the_turn_once() {
        let mut test = TestSession::open(|_| {}).await;
        let context = activate(&test);

        tokio::join!(
            finalize(&test, &context, AcpTurnEndStatus::Failed),
            finalize(&test, &context, AcpTurnEndStatus::Completed),
        );

        let events = test.drain();
        assert_eq!(terminals(&events).len(), 1);
        assert_eq!(terminals(&events)[0]["status"], "failed");
    }

    #[tokio::test]
    async fn a_stop_during_the_finalizer_changes_neither_status_nor_carryover() {
        let mut test = TestSession::open(|_| {}).await;
        let context = activate(&test);
        add_subagent(&context);
        let permit = test.session.text_emission_permit.take().await;
        let (session, finalizing) = (Arc::clone(&test.session), Arc::clone(&context));
        let finalizer = tokio::spawn(async move {
            session
                .finalize_turn(
                    &finalizing,
                    AcpTurnEndStatus::Completed,
                    None,
                    AcpFinalizeTurnOptions::default(),
                )
                .await;
        });
        test.settle().await;
        assert!(lock(&context).finalized);
        assert!(!lock(&context).completed.is_done());

        lock(&context).interrupted = true;
        test.session.quarantine_stopped_run().await;
        finalize(&test, &context, AcpTurnEndStatus::Interrupted).await;
        assert!(test.drain().is_empty());
        drop(permit);
        finalizer.await.unwrap();

        let events = test.drain();
        assert_eq!(terminals(&events).len(), 1);
        assert_eq!(terminals(&events)[0]["status"], "completed");
        test.session
            .with_state(|state| assert!(state.carryover_subagents.is_some()));
    }

    // Port of the finalizer in "direct Stop on a deferred subagent hold terminalizes the subagent
    // and does not carry it forward".
    #[tokio::test]
    async fn a_direct_stop_ends_subagents_and_carries_none_forward() {
        let mut test = TestSession::open(|_| {}).await;
        let context = activate(&test);
        add_tool(&context, tool("running", AcpToolCallStatus::InProgress));
        let subagent = add_subagent(&context);
        lock(&context).interrupted = true;
        test.session.quarantine_stopped_run().await;

        finalize(&test, &context, AcpTurnEndStatus::Completed).await;

        assert_eq!(emitted_tools(&test), [json!(["running", "interrupted"])]);
        assert_eq!(lock(&subagent).task["status"], "interrupted");
        let events = test.drain();
        assert_eq!(terminals(&events)[0]["status"], "interrupted");
        test.session
            .with_state(|state| assert!(state.carryover_subagents.is_none()));
    }

    #[tokio::test]
    async fn an_interrupt_without_quarantine_carries_subagents_forward() {
        let mut test = TestSession::open(|_| {}).await;
        let context = activate(&test);
        let subagent = add_subagent(&context);
        test.session.with_state(|state| {
            state
                .mid_turn_unreported_completed_task_ids
                .insert("task".to_owned());
        });

        finalize(&test, &context, AcpTurnEndStatus::Interrupted).await;

        assert_eq!(lock(&subagent).task["status"], "running");
        assert_eq!(terminals(&test.drain())[0]["status"], "interrupted");
        test.session.with_state(|state| {
            let carryover = state.carryover_subagents.as_ref().unwrap();
            assert_eq!(carryover.session_id, "root");
            assert!(!carryover.projects_late_terminals);
            assert!(Arc::ptr_eq(&carryover.subagents[0], &subagent));
            assert!(state.mid_turn_unreported_completed_task_ids.is_empty());
        });
    }

    #[tokio::test]
    async fn completed_turns_idle_the_subagents_of_such_a_flavor() {
        for (status, expected) in [
            (AcpTurnEndStatus::Completed, "idle"),
            (AcpTurnEndStatus::Failed, "failed"),
            (AcpTurnEndStatus::Cancelled, "cancelled"),
        ] {
            let test =
                TestSession::open(|flavor| flavor.subagents_idle_on_turn_completion = true).await;
            let context = activate(&test);
            let subagent = add_subagent(&context);
            finalize(&test, &context, status).await;
            assert_eq!(lock(&subagent).task["status"], expected);
        }
    }

    // Port of the finalizer in "emits coalesced subagent text before a failed turn's terminal".
    #[tokio::test]
    async fn waiting_subagent_text_precedes_a_failed_terminal() {
        let mut test = TestSession::open(|_| {}).await;
        let context = activate(&test);
        let subagent = add_subagent(&context);
        {
            let mut subagent = lock(&subagent);
            subagent
                .assistant_messages
                .insert("child:message".to_owned(), "ONE TWO".to_owned());
            subagent
                .pending_assistant_messages
                .insert("child:message".to_owned(), ());
        }

        finalize(&test, &context, AcpTurnEndStatus::Failed).await;

        let events = test.drain();
        let text = events
            .iter()
            .position(|event| event.to_string().contains("ONE TWO"))
            .unwrap();
        let terminal = events
            .iter()
            .position(|event| event["type"] == "turn.terminal")
            .unwrap();
        assert!(text < terminal);
    }

    #[tokio::test]
    async fn a_failed_turn_reports_its_failure_and_retry() {
        let mut test = TestSession::open(|_| {}).await;
        let context = activate(&test);
        let failure = make_provider_failure(&ProviderFailureInput {
            class: Some(OrchestrationV2ProviderFailureClass::UsageLimit),
            ..ProviderFailureInput::default()
        });
        let retry = serde_json::from_value(json!({
            "attempt": 2,
            "maxAttempts": 3,
            "retryDelayMs": null,
        }))
        .unwrap();
        lock(&context).provider_retry = Some(AcpActiveProviderRetry {
            failure: failure.clone(),
            retry,
            started_at: "then".to_owned(),
            item_ordinal: 201,
        });

        test.session
            .finalize_turn(
                &context,
                AcpTurnEndStatus::Failed,
                Some(failure.clone()),
                AcpFinalizeTurnOptions {
                    child_turns_continue: true,
                    thread_disposition: Some(ThreadDisposition::Broken),
                },
            )
            .await;

        let events = test.drain();
        assert_eq!(events[1]["providerThread"]["status"], "error");
        let terminal = terminals(&events)[0];
        assert_eq!(terminal["failure"], serde_json::to_value(&failure).unwrap());
        assert_eq!(terminal["childTurnsContinue"], true);
        assert_eq!(terminal["retry"]["attempt"], 2);
        assert_eq!(terminal["retryStartedAt"], "then");
        assert_eq!(terminal["threadDisposition"], "broken");
    }

    #[tokio::test]
    async fn children_that_still_work_continue_after_a_failure() {
        for (follows, working) in [(true, true), (true, false), (false, true)] {
            let mut test = TestSession::open(|_| {}).await;
            let context = activate(&test);
            test.session
                .with_state(|state| state.follows_agent_work_state = follows);
            test.parts.queue("has_working_descendant", working);
            finalize(&test, &context, AcpTurnEndStatus::Failed).await;
            let events = test.drain();
            let terminal = terminals(&events)[0];
            assert_eq!(terminal["failure"]["class"], "provider_error");
            assert_eq!(
                terminal.get("childTurnsContinue"),
                (follows && working).then_some(&json!(true))
            );
        }
    }

    #[tokio::test]
    async fn a_compact_command_reports_a_compaction_the_agent_did_not() {
        for reported in [false, true] {
            let mut test = TestSession::open(|flavor| flavor.supports_compaction = true).await;
            let context = activate(&test);
            {
                let mut turn = lock(&context);
                turn.input.message = serde_json::from_value(json!({
                    "messageId": "message",
                    "text": "/compact",
                    "attachments": [],
                    "createdBy": "user",
                    "creationSource": "web",
                }))
                .unwrap();
                turn.context_usage = Some(json!({ "usedTokens": 1 }));
            }
            if reported {
                add_tool(
                    &context,
                    tool("acp-compaction:1", AcpToolCallStatus::Completed),
                );
            }
            test.session.with_state(|state| {
                state
                    .context_usage_by_session_id
                    .insert("root".to_owned(), json!({}));
            });

            finalize(&test, &context, AcpTurnEndStatus::Completed).await;

            let events = test.drain();
            let items: Vec<_> = events
                .iter()
                .filter(|event| event["type"] == "turn_item.updated")
                .map(|event| &event["turnItem"])
                .collect();
            test.session.with_state(|state| {
                assert_eq!(state.compaction_markers.len(), 1);
                assert_eq!(
                    state.context_usage_by_session_id.contains_key("root"),
                    reported
                );
            });
            if reported {
                assert!(items.is_empty());
                continue;
            }
            assert_eq!(items.len(), 1);
            assert_eq!(items[0]["id"], "item:native-turn:compaction");
            assert_eq!(items[0]["type"], "compaction");
            assert_eq!(items[0]["title"], "Context compacted");
            assert_eq!(items[0]["status"], "completed");
            assert_eq!(lock(&context).context_usage, None);
        }
    }

    // Port of the report in "reports a mode the agent left itself so picking it again is sent".
    #[tokio::test]
    async fn reports_the_mode_the_agent_left_itself() {
        let mut test = TestSession::open(|_| {}).await;
        let context = activate(&test);
        let options = json!([{
            "id": "mode",
            "category": "mode",
            "type": "select",
            "currentValue": "ask",
            "options": [{ "value": "ask" }, { "value": "architect" }],
        }]);
        live_runtime(&test, options, 2);
        let picked = |value: &str| {
            serde_json::from_value::<crate::provider_options::ModelSelection>(json!({
                "instanceId": "instance",
                "model": "default",
                "options": [{ "id": "mode", "value": value }, { "id": "fast", "value": true }],
            }))
            .unwrap()
        };
        let mut configured = AcpOrderedMap::default();
        configured.insert("mode".to_owned(), "architect".to_owned());
        test.session.with_state(|state| {
            state.active_selection = Some(picked("architect"));
            state.configured_modes = configured;
        });

        finalize(&test, &context, AcpTurnEndStatus::Completed).await;

        let events = test.drain();
        assert_eq!(events[0]["type"], "thread_model_selection.updated");
        assert_eq!(events[0]["threadId"], "thread");
        assert_eq!(events[0]["instanceId"], "instance");
        assert_eq!(
            events[0]["changes"],
            json!([{ "id": "mode", "from": "architect", "to": "ask" }])
        );
        test.session.with_state(|state| {
            assert_eq!(state.active_selection, Some(picked("ask")));
            assert_eq!(
                state.configured_modes.get("mode").map(String::as_str),
                Some("ask")
            );
        });

        // Nothing changed since, so the next turn reports nothing.
        let context = activate(&test);
        finalize(&test, &context, AcpTurnEndStatus::Completed).await;
        assert_eq!(types(&test.drain())[0], "provider_turn.updated");
    }

    #[tokio::test]
    async fn wake_traffic_of_the_turn_offers_a_continuation() {
        let update = json!({
            "sessionId": "root",
            "update": {
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "The build is done" },
            },
        });
        for (status, enabled, running, quarantined, offers) in [
            (AcpTurnEndStatus::Completed, true, false, false, true),
            (AcpTurnEndStatus::Failed, true, false, false, false),
            (AcpTurnEndStatus::Completed, false, false, false, false),
            (AcpTurnEndStatus::Completed, true, true, false, false),
            (AcpTurnEndStatus::Completed, true, false, true, false),
        ] {
            let test = TestSession::open(|_| {}).await;
            let context = activate(&test);
            test.session.with_state(|state| {
                state.post_settle_continuation_enabled = enabled;
                state.stopped_run_quarantine = quarantined;
                state.wake_buffer.push(update.clone());
                if running {
                    state.running_background_task_ids.insert("task".to_owned());
                }
            });
            test.parts.queue("offer_continuation_run", true);
            finalize(&test, &context, status).await;
            assert_eq!(
                test.parts.calls().contains(&"offer_continuation_run"),
                offers
            );
        }
    }

    #[tokio::test]
    async fn ends_only_unstarted_tools_when_asked() {
        let test = TestSession::open(|_| {}).await;
        let context = turn();
        add_tool(&context, tool("pending", AcpToolCallStatus::Pending));
        add_tool(&context, tool("running", AcpToolCallStatus::InProgress));
        test.session
            .terminalize_open_foreground_tools(&context, AcpBackgroundCommandStatus::Failed, true)
            .await;
        assert_eq!(emitted_tools(&test), [json!(["pending", "failed"])]);
    }

    #[tokio::test]
    async fn stopping_a_run_drops_its_background_state() {
        let test = TestSession::open(|_| {}).await;
        test.session.with_state(|state| {
            state.wake_buffer.push(json!({}));
            state.continuation_requested = true;
            state.running_background_task_ids.insert("task".to_owned());
            state
                .mid_turn_unreported_completed_task_ids
                .insert("task".to_owned());
            state.carryover_subagents = Some(AcpCarryoverSubagents {
                session_id: "root".to_owned(),
                projects_late_terminals: true,
                subagents: vec![subagent()],
            });
        });
        test.session.quarantine_stopped_run().await;
        test.session.with_state(|state| {
            assert_eq!(state.continuation_generation, 1);
            assert!(state.stopped_run_quarantine);
            assert!(state.wake_buffer.is_empty());
            assert!(!state.continuation_requested);
            assert!(state.running_background_task_ids.is_empty());
            assert!(state.mid_turn_unreported_completed_task_ids.is_empty());
            assert!(state.carryover_subagents.is_none());
        });
    }

    fn cancel_hold(flavor: &mut AcpSessionFlavor) {
        flavor.cancel_after_prompt_starts = Some(AcpCancelAfterPromptStarts {
            is_start: Arc::new(|_| true),
            bound: Duration::from_secs(10),
        });
    }

    #[tokio::test]
    async fn a_cancel_waits_for_the_start_the_end_or_the_bound() {
        enum End {
            Started,
            Completed,
            Bound,
        }
        for (end, still_runs) in [
            (End::Started, true),
            (End::Completed, false),
            (End::Bound, true),
        ] {
            let held = Arc::new(Mutex::new(0));
            let counted = Arc::clone(&held);
            let test = TestSession::open_with(cancel_hold, |input| {
                input.options.test_hooks = Some(AcpAdapterV2TestHooks {
                    on_deferred_finalize_scheduled: None,
                    on_cancel_held: Some(Arc::new(move || {
                        *lock(&counted) += 1;
                        Box::pin(std::future::ready(()))
                    })),
                    after_prompt_wire_settled: None,
                    after_prompt_settled_with_background_work: None,
                    after_prompt_callback: None,
                    on_native_response_lifecycle: None,
                });
            })
            .await;
            let context = turn();
            lock(&context).prompt_sent_at = Some(0);
            test.host.advance(Duration::from_secs(4));
            let (session, waiting) = (Arc::clone(&test.session), Arc::clone(&context));
            let hold =
                tokio::spawn(async move { session.prompt_still_runs_after_hold(&waiting).await });
            test.settle().await;
            assert!(!hold.is_finished());
            assert_eq!(*lock(&held), 1);
            assert_eq!(*lock(&test.host.sleeps), [Duration::from_secs(6)]);
            match end {
                End::Started => {
                    lock(&context).prompt_started.succeed(());
                }
                End::Completed => {
                    lock(&context).completed.succeed(());
                }
                End::Bound => test.host.advance(Duration::from_secs(6)),
            }
            assert_eq!(hold.await.unwrap(), still_runs);
        }
    }

    #[tokio::test]
    async fn a_cancel_is_not_held_without_a_reason() {
        let test = TestSession::open(|_| {}).await;
        assert!(test.session.prompt_still_runs_after_hold(&turn()).await);
        let test = TestSession::open(cancel_hold).await;
        let context = turn();
        lock(&context).prompt_started.succeed(());
        assert!(test.session.prompt_still_runs_after_hold(&context).await);
        assert!(lock(&test.host.sleeps).is_empty());
    }

    async fn deferring(configure: impl FnOnce(&mut AcpSessionFlavor)) -> (TestSession, AcpTurnRef) {
        let test = TestSession::open(configure).await;
        let context = activate(&test);
        test.session
            .with_state(|state| state.defers_finalize_for_background_work = true);
        lock(&context).prompt_settled = true;
        (test, context)
    }

    fn deferred_work(test: &TestSession, answers: &[bool]) {
        for answer in answers {
            test.parts.queue("has_deferred_background_work", *answer);
        }
    }

    #[tokio::test]
    async fn a_quiet_turn_finalizes_after_the_debounce() {
        let (mut test, context) = deferring(|_| {}).await;
        lock(&context).prompt_settled_status = Some(AcpTurnEndStatus::Cancelled);
        deferred_work(&test, &[false; 4]);
        test.session.schedule_deferred_finalize(&context).await;
        test.settle().await;
        assert_eq!(*lock(&test.host.sleeps), [ACP_DEFERRED_FINALIZE_DEBOUNCE]);
        test.host.advance(Duration::from_millis(2_999));
        test.settle().await;
        assert!(!lock(&context).finalized);
        test.host.advance(Duration::from_millis(1));
        test.settle().await;
        assert_eq!(terminals(&test.drain())[0]["status"], "cancelled");
    }

    #[tokio::test]
    async fn a_later_schedule_replaces_an_earlier_one() {
        let (mut test, context) = deferring(|_| {}).await;
        deferred_work(&test, &[false; 6]);
        test.session.schedule_deferred_finalize(&context).await;
        test.settle().await;
        test.host.advance(Duration::from_secs(2));
        test.session.schedule_deferred_finalize(&context).await;
        test.settle().await;
        test.host.advance(Duration::from_secs(1));
        test.settle().await;
        assert!(!lock(&context).finalized);
        test.host.advance(Duration::from_secs(2));
        test.settle().await;
        assert_eq!(terminals(&test.drain()).len(), 1);
    }

    #[tokio::test]
    async fn work_or_a_stop_during_the_debounce_keeps_the_turn() {
        let (test, context) = deferring(|_| {}).await;
        deferred_work(&test, &[false, true]);
        test.session.schedule_deferred_finalize(&context).await;
        test.settle().await;
        test.host.advance(ACP_DEFERRED_FINALIZE_DEBOUNCE);
        test.settle().await;
        assert!(!lock(&context).finalized);

        deferred_work(&test, &[false]);
        test.session.schedule_deferred_finalize(&context).await;
        test.settle().await;
        lock(&context).interrupted = true;
        test.host.advance(ACP_DEFERRED_FINALIZE_DEBOUNCE);
        test.settle().await;
        assert!(!lock(&context).finalized);
    }

    #[tokio::test]
    async fn schedules_nothing_for_a_turn_that_does_not_wait() {
        let (test, context) = deferring(|_| {}).await;
        deferred_work(&test, &[true]);
        test.session.schedule_deferred_finalize(&context).await;
        for change in [
            (|turn| turn.prompt_settled = false)
                as fn(&mut super::super::node_status::ActiveAcpTurn),
            |turn| turn.finalized = true,
            |turn| turn.interrupted = true,
        ] {
            let context = turn();
            lock(&context).prompt_settled = true;
            change(&mut lock(&context));
            test.session.schedule_deferred_finalize(&context).await;
        }
        test.session
            .with_state(|state| state.defers_finalize_for_background_work = false);
        test.session.schedule_deferred_finalize(&context).await;
        test.settle().await;
        assert!(lock(&test.host.sleeps).is_empty());
        assert_eq!(lock(&context).background_finalize_generation, 0);
    }

    #[tokio::test]
    async fn a_pending_reply_extends_the_wait_once() {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&asked);
        let (mut test, context) = deferring(|flavor| {
            flavor.has_pending_reply = Some(Arc::new(move |session_id| {
                lock(&seen).push(session_id);
                Box::pin(std::future::ready(true))
            }));
        })
        .await;
        deferred_work(&test, &[false; 6]);
        test.session.schedule_deferred_finalize(&context).await;
        test.settle().await;
        test.host.advance(ACP_DEFERRED_FINALIZE_DEBOUNCE);
        test.settle().await;
        assert!(lock(&context).reply_open);
        assert!(!lock(&context).finalized);
        assert_eq!(
            *lock(&test.host.sleeps),
            [ACP_DEFERRED_FINALIZE_DEBOUNCE, ACP_OPEN_REPLY_QUIET_LIMIT]
        );
        test.host.advance(ACP_OPEN_REPLY_QUIET_LIMIT);
        test.settle().await;
        assert_eq!(terminals(&test.drain())[0]["status"], "completed");
        assert_eq!(*lock(&asked), ["root"]);
    }

    fn command_hold(flavor: &mut AcpSessionFlavor) {
        flavor.post_settle_command_hold = Some(AcpPostSettleCommandHold {
            timeout: Duration::from_secs(60),
            is_command: Arc::new(|tool| tool.tool_call_id == "command"),
        });
    }

    #[tokio::test]
    async fn a_silent_command_stops_holding_the_turn() {
        let mut test = TestSession::open(command_hold).await;
        let context = activate(&test);
        test.session.schedule_post_settle_hold_expiry(&context);
        test.settle().await;
        assert!(lock(&test.host.sleeps).is_empty());

        lock(&context).prompt_settled = true;
        test.session.schedule_post_settle_hold_expiry(&context);
        add_tool(&context, tool("command", AcpToolCallStatus::InProgress));
        test.settle().await;
        test.host.advance(Duration::from_secs(50));
        lock(&context).last_progress_at = 50_000;
        test.host.advance(Duration::from_secs(10));
        test.settle().await;
        assert!(!lock(&context).finalized);
        assert_eq!(
            *lock(&test.host.sleeps),
            [Duration::from_secs(60), Duration::from_secs(50)]
        );
        // Other work still holds the turn, so the silence is counted again.
        deferred_work(&test, &[true, false]);
        test.host.advance(Duration::from_secs(50));
        test.settle().await;
        assert!(!lock(&context).finalized);
        test.host.advance(Duration::from_secs(60));
        test.settle().await;
        assert_eq!(terminals(&test.drain())[0]["status"], "completed");
        assert_eq!(emitted_tools(&test), [json!(["command", "completed"])]);
    }

    #[tokio::test]
    async fn the_hold_expiry_ends_with_the_turn() {
        let test = TestSession::open(command_hold).await;
        let context = activate(&test);
        lock(&context).prompt_settled = true;
        test.session.schedule_post_settle_hold_expiry(&context);
        test.settle().await;
        finalize(&test, &context, AcpTurnEndStatus::Completed).await;
        test.host.advance(Duration::from_secs(60));
        test.settle().await;
        assert_eq!(lock(&test.host.sleeps).len(), 1);
    }

    #[tokio::test]
    async fn describes_a_provider_turn() {
        let test = TestSession::open(|_| {}).await;
        let context = turn();
        let running = test
            .session
            .provider_turn_payload(&context, "running", None);
        assert_eq!(
            running,
            json!({
                "id": "provider-turn",
                "providerThreadId": "provider-thread",
                "nodeId": "root-node",
                "runAttemptId": "attempt",
                "nativeTurnRef": {
                    "driver": "test",
                    "nativeId": "native-turn",
                    "strength": "weak",
                },
                "ordinal": 2,
                "status": "running",
                "startedAt": "1970-01-01T00:00:00.000Z",
                "completedAt": null,
            })
        );
        lock(&context).native_prompt_id = Some("prompt".to_owned());
        let ended = test
            .session
            .provider_turn_payload(&context, "completed", Some("later"));
        assert_eq!(
            ended["nativeTurnRef"],
            json!({ "driver": "test", "nativeId": "prompt", "strength": "strong" })
        );
        assert_eq!(ended["completedAt"], "later");
        assert!(ended["turnTokenUsage"].is_object());
    }

    fn started_session(session_id: &str) -> AcpStartedSession {
        AcpStartedSession {
            started: AcpSessionRuntimeStartResult {
                session_id: session_id.to_owned(),
                initialize_result: json!({}),
                session_setup_result: json!({}),
            },
            steers_with_prompt: false,
            capabilities: json!({ "sessions": { "supportsModelSwitchInSession": false } }),
            can_load_session: false,
            can_resume_session: false,
            supports_image_prompts: false,
        }
    }

    fn effort() -> Value {
        json!([{
            "id": "effort",
            "category": "other",
            "type": "select",
            "currentValue": "low",
            "options": [{ "value": "low" }, { "value": "high" }],
        }])
    }

    #[tokio::test]
    async fn opens_the_provider_session_and_runs_the_late_setup() {
        // Unset defaults go only to a session the thread did not have before.
        for (session_id, writes) in [("root", 0), ("fresh", 1)] {
            let mut test = TestSession::open(|_| {}).await;
            let runtime = live_runtime(&test, effort(), 10);
            runtime
                .calls
                .queue::<Result<Value, crate::server_acp_session_router::AcpError>>(
                    "set_config_option",
                    Ok(json!({})),
                );
            test.session.started.set(started_session(session_id)).ok();
            let ran = Arc::new(Mutex::new(false));
            let late = Arc::clone(&ran);
            test.session.with_state(|state| {
                state.late_session_setup.pending =
                    Some(Box::pin(async move { *lock(&late) = true }));
            });

            test.session
                .open_provider_session(vec![ProviderOptionSelection {
                    id: "effort".to_owned(),
                    value: OptionValue::String("high".to_owned()),
                }])
                .await
                .unwrap();

            assert_eq!(lock(&runtime.sent).len(), writes);
            assert!(*lock(&ran));
            assert!(test.drain().is_empty());
            test.session.with_state(|state| {
                assert!(state.late_session_setup.open_session_configured);
                assert_eq!(
                    state.active_selection.as_ref(),
                    Some(&test.session.input.model_selection)
                );
                assert_eq!(
                    state.provider_session,
                    Some(json!({
                        "id": "provider-session",
                        "driver": "test",
                        "providerInstanceId": "instance",
                        "status": "ready",
                        "cwd": "/work",
                        "model": "model",
                        "capabilities": {
                            "sessions": { "supportsModelSwitchInSession": false },
                        },
                        "createdAt": "1970-01-01T00:00:00.000Z",
                        "updatedAt": "1970-01-01T00:00:00.000Z",
                        "lastError": null,
                    }))
                );
            });
        }
    }

    #[tokio::test]
    async fn upgrades_the_model_switch_capability_once() {
        let mut test = TestSession::open(|_| {}).await;
        test.session.refresh_model_switch_capability().await;
        assert!(test.drain().is_empty());

        test.session.with_state(|state| {
            state.provider_session = Some(json!({
                "capabilities": { "sessions": { "supportsModelSwitchInSession": false } },
            }));
        });
        live_runtime(&test, effort(), 1);
        test.session.refresh_model_switch_capability().await;
        assert!(test.drain().is_empty());

        let model = json!([{ "id": "model", "category": "model", "type": "select" }]);
        let runtime = live_runtime(&test, model, 1);
        test.session.refresh_model_switch_capability().await;
        test.session.refresh_model_switch_capability().await;
        let events = test.drain();
        assert_eq!(types(&events), ["provider_session.updated"]);
        assert_eq!(
            events[0]["providerSession"]["capabilities"]["sessions"]["supportsModelSwitchInSession"],
            true
        );
        assert_eq!(runtime.calls.calls(), ["get_config_options"]);
    }

    #[tokio::test]
    async fn reports_each_startup_phase_once() {
        let mut test = TestSession::open(|_| {}).await;
        test.session.report_startup_phase(Some("resume"));
        assert!(test.drain().is_empty());
        test.session
            .with_state(|state| state.provider_session = Some(json!({ "id": "session" })));
        test.host.advance(Duration::from_secs(1));
        for phase in [None, Some("resume"), Some("resume"), None, None] {
            test.session.report_startup_phase(phase);
        }
        let sessions: Vec<Value> = test
            .drain()
            .into_iter()
            .map(|event| event["providerSession"].clone())
            .collect();
        let updated_at = "1970-01-01T00:00:01.000Z";
        assert_eq!(
            sessions,
            [
                json!({ "id": "session", "startupPhase": "resume", "updatedAt": updated_at }),
                json!({ "id": "session", "updatedAt": updated_at }),
            ]
        );
    }
}
