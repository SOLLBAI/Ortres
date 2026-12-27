#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `packages/provider-acp/src/server/adapter.ts` `startTurnUnlocked`, `startTurn` and
//! `steerWithPrompt`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde_json::{Value, json};

use super::acp_completed_turn_should_terminalize_tool::AcpSubagentRef;
use super::acp_mcp_call_launcher::native_thread_id;
use super::acp_model_selection_error::{
    AcpCause, AcpModelSelectionError, refused_with_session_intact,
};
use super::acp_negotiated_flag::is_compaction_message;
use super::acp_runtime::AcpPromptOptions;
use super::acp_session::{AcpSession, AcpTurnRoute, AcpWakeReports};
use super::acp_session_parts::{
    AcpActivateSessionError, AcpFinalizeTurnOptions, AcpPromptAppContext, AcpPromptEffect,
    AcpPromptSettle, AcpSessionConfigureError,
};
use super::acp_session_scope::lock;
use super::node_status::{
    AcpDeferred, AcpOrderedMap, AcpPlans, AcpToolState, AcpTurnEndStatus, AcpTurnRef,
    ActiveAcpTurn, ActiveTextStream, PromptOutcomeCheck, acp_is_app_owned_wake_turn,
    acp_is_provider_continuation_message, acp_turn_start_should_preserve_continuation,
};
use super::prompt_inactivity_paused::{
    acp_error_value, app_context_entries, is_native_slash_command,
};
use super::{
    ACP_LOADED_COMMANDS_WAIT, AcpForegroundState, merge_acp_app_context, send_prompt_when_idle,
};
use crate::adapter_event::{ProviderAdapterV2Event, ProviderThreadUpdated, ProviderTurnUpdated};
use crate::provider_adapter_error::{ProviderAdapterFailureReason, ProviderAdapterV2Error};
use crate::provider_adapter_input::{ProviderAdapterV2SteerInput, ProviderAdapterV2TurnInput};
use crate::provider_core::server_app_context::{format_app_context_entry, unsent_app_context};
use crate::provider_options::{ModelSelection, OptionValue};
use crate::server_acp_session_router::AcpError;
use ortres_shared::js_text::locale_compare;

/// What `startTurnUnlocked` fails with before `ProviderAdapterTurnStartError` wraps it.
type StartTurnCause = Box<dyn std::error::Error + Send + Sync>;

// Unwrapped, so that `refusedWithSessionIntact` still finds the model selection error.
fn configure_cause(error: AcpSessionConfigureError) -> StartTurnCause {
    match error {
        AcpSessionConfigureError::Acp(error) => Box::new(error),
        AcpSessionConfigureError::ModelSelection(error) => Box::new(error),
    }
}

/// The cause as JSON, which `curated_cause_messages` reads the user's failure message from.
pub(super) fn start_cause_value(cause: &AcpCause) -> Value {
    if let Some(error) = cause.downcast_ref::<AcpError>() {
        acp_error_value(error)
    } else if let Some(error) = cause.downcast_ref::<ProviderAdapterV2Error>() {
        error.to_cause()
    } else if let Some(error) = cause.downcast_ref::<AcpModelSelectionError>() {
        json!({
            "_tag": AcpModelSelectionError::TAG,
            "message": error.to_string(),
            "model": error.model,
            "cause": start_cause_value(&*error.cause),
        })
    } else {
        json!({ "message": cause.to_string() })
    }
}

fn activate_cause(error: AcpActivateSessionError) -> StartTurnCause {
    match error {
        AcpActivateSessionError::Acp(error) => Box::new(error),
        AcpActivateSessionError::Protocol(error) => Box::new(error),
    }
}

fn option_text(value: &OptionValue) -> String {
    match value {
        OptionValue::Bool(value) => value.to_string(),
        OptionValue::String(value) => value.clone(),
    }
}

/// `modelSelectionsEqual` (`packages/shared/src/model.ts`): the order of the options is ignored.
pub(crate) fn model_selections_equal(left: &ModelSelection, right: &ModelSelection) -> bool {
    let options = |selection: &ModelSelection| {
        let mut options = selection.options.clone().unwrap_or_default();
        options.sort_by(|left, right| {
            locale_compare(&left.id, &right.id)
                .then_with(|| locale_compare(&option_text(&left.value), &option_text(&right.value)))
        });
        options
    };
    left.instance_id == right.instance_id
        && left.model == right.model
        && options(left) == options(right)
}

fn spread(base: &Value, members: &Value) -> Value {
    let mut merged = base.as_object().cloned().unwrap_or_default();
    for (key, value) in members.as_object().into_iter().flatten() {
        merged.insert(key.clone(), value.clone());
    }
    Value::Object(merged)
}

fn non_null(value: Option<&Value>) -> Option<Value> {
    value.filter(|value| !value.is_null()).cloned()
}

impl AcpSession {
    /// Activates and configures the turn's native session; returns its id.
    async fn prepare_turn_session(
        self: &Arc<Self>,
        turn_input: &ProviderAdapterV2TurnInput,
    ) -> Result<String, StartTurnCause> {
        let flavor = self.flavor();
        let selection = &turn_input.model_selection;
        let policy = &turn_input.runtime_policy;
        let thread_id = Some(turn_input.thread_id.as_str());
        self.use_provider_thread_identity(&turn_input.provider_thread);
        // load/resume can invoke client methods; install the incoming policy before activation.
        let previous_selection = self.with_state(|state| {
            state.latest_runtime_policy = policy.clone();
            state.latest_model_selection = selection.clone();
            state.active_selection.clone()
        });
        let selection_needs_restart = previous_selection.is_some_and(|previous| {
            !model_selections_equal(&previous, selection)
                && flavor
                    .selection_requires_runtime_restart
                    .as_ref()
                    .is_some_and(|requires| requires(&previous, selection))
        });
        if selection_needs_restart {
            self.with_state(|state| state.runtime_restart_required = true);
        }
        let requested_session_id = native_thread_id(self.driver(), &turn_input.provider_thread)?;
        let restarted = self
            .parts
            .restart_runtime_after_teardown_if_required(self, thread_id)
            .await?;
        let (needs_activation, configured, setup) = self.with_state(|state| {
            (
                restarted
                    || state.active_session_id.as_deref() != Some(requested_session_id.as_str()),
                state
                    .active_selection
                    .as_ref()
                    .is_some_and(|active| model_selections_equal(active, selection))
                    && state.active_interaction_mode == Some(policy.interaction_mode)
                    && state.configured_runtime_mode == Some(policy.runtime_mode),
                state.active_session_setup.clone(),
            )
        });
        let setup = if needs_activation {
            let activated = self
                .parts
                .activate_session(self, &requested_session_id, thread_id)
                .await
                .map_err(activate_cause)?;
            self.with_state(|state| {
                state.active_session_id = Some(activated.session_id.clone());
                state.loading_session_id = None;
            });
            self.set_active_session_setup(activated.clone());
            activated
        } else if configured {
            return Ok(requested_session_id);
        } else {
            setup.ok_or_else(|| {
                self.protocol_error(
                    format!("ACP session {requested_session_id} has no active setup metadata"),
                    None,
                    None,
                )
            })?
        };
        self.parts
            .configure_session(self, &setup, selection, policy, Vec::new())
            .await
            .map_err(configure_cause)?;
        self.with_state(|state| {
            state.active_selection = Some(selection.clone());
            state.active_interaction_mode = Some(policy.interaction_mode);
        });
        Ok(requested_session_id)
    }

    /// Checked after activation: a loaded session advertises its own commands.
    async fn can_compact_session(&self, session_id: &str) -> bool {
        let flavor = self.flavor();
        if flavor.compact_via_advertised_command {
            let mut names = self.advertised_command_names.subscribe();
            let advertised = tokio::select! {
                biased;
                names = names.wait_for(|names| names.contains_key(session_id)) => names
                    .ok()
                    .is_some_and(|names| {
                        names
                            .get(session_id)
                            .is_some_and(|names| names.contains("compact"))
                    }),
                () = self.host.sleep(ACP_LOADED_COMMANDS_WAIT) => false,
            };
            if !advertised {
                return false;
            }
        }
        flavor.compact_session.as_ref().is_none_or(|compact| {
            self.with_state(|state| {
                state
                    .active_session_setup
                    .as_ref()
                    .is_some_and(|setup| (compact.supported)(&setup.initialize_result))
            })
        })
    }

    async fn start_turn_steps(
        self: &Arc<Self>,
        turn_input: &ProviderAdapterV2TurnInput,
    ) -> Result<(), StartTurnCause> {
        self.await_runtime_teardown().await?;
        if let Some(existing) = self.active_turn() {
            let provider_turn_id = lock(&existing).provider_turn_id.clone();
            return Err(self
                .protocol_error(
                    format!("ACP provider turn {provider_turn_id} is still active"),
                    Some(ProviderAdapterFailureReason::PreviousTurnActive),
                    None,
                )
                .into());
        }
        let session_id = self.prepare_turn_session(turn_input).await?;
        let provider_thread_id = turn_input.provider_thread["id"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let compacts = is_compaction_message(&turn_input.message);
        if compacts && !self.can_compact_session(&session_id).await {
            return Err(ProviderAdapterV2Error::CompactionUnsupported {
                driver: self.driver().to_owned(),
                provider_thread_id,
            }
            .into());
        }
        self.parts
            .validate_model_selection(self, &turn_input.model_selection)
            .await
            .map_err(configure_cause)?;
        let is_app_owned_wake_turn = acp_is_app_owned_wake_turn(&turn_input.message);
        // Continuations consume existing wake traffic without re-prompting ACP.
        let is_continuation_turn = self.with_state(|state| {
            state.last_turn_route = Some(AcpTurnRoute {
                thread_id: turn_input.thread_id.clone(),
                provider_thread_id,
            });
            state.suppress_post_settle_monitor_prompt = false;
            state.handled_background_task_ids_in_active_turn.clear();
            if !is_app_owned_wake_turn {
                state.mid_turn_unreported_completed_task_ids.clear();
            }
            (state.post_settle_continuation_enabled || state.follows_agent_work_state)
                && acp_is_provider_continuation_message(&turn_input.message)
        });
        let continuation_was_requested = {
            let _permit = self.continuation_permit.take().await;
            self.with_state(|state| {
                let was_requested = state.continuation_requested;
                let preserve = acp_turn_start_should_preserve_continuation(
                    was_requested,
                    is_continuation_turn,
                    state.wake_buffer.len(),
                );
                if !is_continuation_turn && !is_app_owned_wake_turn && !preserve {
                    state.wake_buffer.clear();
                    state.wake_reports = AcpWakeReports::default();
                }
                if !preserve {
                    state.continuation_generation += 1;
                    state.continuation_requested = false;
                }
                was_requested
            })
        };
        let prompt_parts = if is_continuation_turn {
            None
        } else {
            Some(
                self.parts
                    .resolve_prompt_parts(self, turn_input, &session_id)
                    .await?,
            )
        };
        let context = self.make_active_turn(turn_input, &session_id, prompt_parts.as_ref());
        let carryover = self.attach_turn(&context, turn_input, &session_id).await;
        // Every attach ends the deferred-terminal contract, but only the queued provider
        // continuation owns wake traffic. A user turn may start before that continuation and must
        // leave its buffer intact.
        self.parts
            .project_deferred_carryover_terminals(self, carryover)
            .await;
        // Retain projected terminals during wake drain so monotonic guards reject replayed spawns.
        let Some(prompt_parts) = prompt_parts else {
            self.drain_continuation(&context, &session_id, continuation_was_requested)
                .await;
            return Ok(());
        };
        let check_prompt_outcome = match &self.flavor().watch_prompt_outcome {
            Some(watch) => Some(watch(session_id.clone()).await),
            None => None,
        };
        let generation = self.with_state(|state| state.runtime_callback_generation);
        let now = self.host.now_ms();
        let options = {
            let mut turn = lock(&context);
            turn.prompt_sent_at = Some(now);
            AcpPromptOptions {
                dispatched: Some(turn.prompt_dispatched.clone()),
                released: Some(turn.foreground_idle.clone()),
            }
        };
        self.watch_turn_inactivity(&context, generation, check_prompt_outcome.clone());
        let app_context = (!prompt_parts.app_context_entries.is_empty()).then(|| {
            let mut turn = lock(&context);
            turn.app_context_sequence += 1;
            AcpPromptAppContext {
                entries: prompt_parts.app_context_entries.clone(),
                offered: turn.app_context_offered.clone(),
                before: None,
                compaction_marker: prompt_parts.compaction_marker,
                sequence: turn.app_context_sequence,
            }
        });
        let compact_session = compacts && self.flavor().compact_session.is_some();
        let prompt = if compact_session {
            self.compaction_effect(&context, session_id)
        } else {
            self.prompt_effect(&context, prompt_parts.prompt.clone(), options)
        };
        let following = self.parts.follow_prompt(
            self,
            &context,
            prompt,
            AcpPromptSettle {
                generation,
                check_prompt_outcome,
                prompt_parts: Some(prompt_parts),
                app_context,
                compact_session,
            },
        );
        let _fiber = self.session_scope.fork_in(following);
        Ok(())
    }

    fn make_active_turn(
        &self,
        turn_input: &ProviderAdapterV2TurnInput,
        session_id: &str,
        prompt_parts: Option<&super::acp_session_parts::AcpPromptParts>,
    ) -> AcpTurnRef {
        let started_at = self.now();
        let native_turn_id = format!("{session_id}:turn:{}", turn_input.provider_turn_ordinal);
        let provider_turn_id = self.item_ids().provider_turn(&native_turn_id);
        let thread = &turn_input.provider_thread;
        self.with_state(|state| {
            let thread_metadata = non_null(thread.get("nativeMetadata"));
            let native_metadata = match state.native_metadata_by_session_id.get(session_id) {
                None => thread_metadata,
                Some(remembered) => Some(spread(
                    thread_metadata.as_ref().unwrap_or(&Value::Null),
                    remembered,
                )),
            };
            if let Some(metadata) = &native_metadata {
                state
                    .native_metadata_by_session_id
                    .insert(session_id.to_owned(), metadata.clone());
            }
            let protocol_v2 = state
                .active_session_setup
                .as_ref()
                .is_some_and(|setup| setup.initialize_result["protocolVersion"] == json!(2));
            let app_context_offered = prompt_parts
                .filter(|parts| {
                    !parts.app_context_entries.is_empty()
                        && state.compaction_markers.get(session_id).copied()
                            == parts.compaction_marker
                })
                .map(|parts| {
                    Arc::new(merge_acp_app_context(
                        state.delivered_app_context.get(session_id),
                        &parts.app_context_entries,
                    ))
                });
            Arc::new(std::sync::Mutex::new(ActiveAcpTurn {
                input: turn_input.clone(),
                provider_turn_id,
                native_thread_id: session_id.to_owned(),
                native_turn_id,
                started_at,
                completed: AcpDeferred::new(),
                item_ordinals: HashMap::new(),
                outgoing_prompt: prompt_parts
                    .filter(|_| protocol_v2)
                    .map(|parts| parts.prompt.clone()),
                app_context_offered,
                app_context_committed_sequence: HashMap::new(),
                app_context_sequence: 0,
                consumed_prompt_message_id: None,
                user: ActiveTextStream::default(),
                assistant: ActiveTextStream::default(),
                reasoning: ActiveTextStream::default(),
                provider_retry: None,
                context_usage: state
                    .context_usage_by_session_id
                    .get(session_id)
                    .cloned()
                    .or_else(|| non_null(thread.get("contextUsage"))),
                native_metadata,
                tool_state: AcpToolState::default(),
                claimed_tool_results: HashMap::new(),
                drained_tool_result_keys: HashSet::new(),
                blocked_input_recovery_keys: HashSet::new(),
                attempted_input_recovery_keys: HashSet::new(),
                stopped_tool_call_ids: HashSet::new(),
                subagents: AcpOrderedMap::default(),
                subagents_by_session_id: AcpOrderedMap::default(),
                pending_subagent_notifications: AcpOrderedMap::default(),
                tool_call_ids_by_background_task_id: HashMap::new(),
                background_commands: AcpOrderedMap::default(),
                persistent_background_task_ids: HashSet::new(),
                awaiting_background_hydration: HashSet::new(),
                pending_injected_report: HashSet::new(),
                early_injected_report_observed: false,
                plans: AcpPlans::default(),
                interrupted: false,
                finalized: false,
                finalized_status: None,
                prompt_settled: false,
                prompt_settled_status: None,
                work_accepted: false,
                prompt_wire_settled: AcpDeferred::new(),
                prompt_dispatched: AcpDeferred::new(),
                foreground_idle: AcpDeferred::new(),
                prompt_sequence: 0,
                outcome_resumed: false,
                prompt_sent_at: None,
                prompt_started: AcpDeferred::new(),
                prompt_usage: None,
                background_finalize_generation: 0,
                reply_open: false,
                native_prompt_id: None,
                last_progress_at: 0,
                last_agent_update_at: None,
                inactivity_watchdog: None,
            }))
        })
    }

    /// Makes `context` the active turn and announces it; returns the subagents it took over.
    async fn attach_turn(
        self: &Arc<Self>,
        context: &AcpTurnRef,
        turn_input: &ProviderAdapterV2TurnInput,
        session_id: &str,
    ) -> Vec<AcpSubagentRef> {
        let carryover = self
            .with_state(|state| state.carryover_subagents.take())
            .filter(|carryover| carryover.session_id == session_id)
            .map(|carryover| carryover.subagents)
            .unwrap_or_default();
        for subagent in &carryover {
            let (native_id, child_session_id) = {
                let subagent = lock(subagent);
                (
                    subagent
                        .task
                        .pointer("/nativeTaskRef/nativeId")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    subagent.child_session_id.clone(),
                )
            };
            let mut turn = lock(context);
            if let Some(native_id) = native_id {
                turn.subagents.insert(native_id, Arc::clone(subagent));
            }
            if let Some(child_session_id) = child_session_id {
                turn.subagents_by_session_id
                    .insert(child_session_id, Arc::clone(subagent));
            }
        }
        self.with_state(|state| {
            state.active_turn = Some(Arc::clone(context));
            state.stopped_run_quarantine = false;
        });
        let driver = self.driver().to_owned();
        let provider_turn = self
            .parts
            .provider_turn_payload(self, context, "running", None);
        self.emit_provider_event(ProviderAdapterV2Event::ProviderTurnUpdated(
            ProviderTurnUpdated {
                driver: driver.clone(),
                thread_id: Some(turn_input.thread_id.clone()),
                provider_turn,
                retained_runtime_request_ids: None,
            },
        ));
        let (started_at, provider_thread) = {
            let turn = lock(context);
            (
                turn.started_at.clone(),
                spread(
                    &turn_input.provider_thread,
                    &json!({
                        "providerSessionId": self.input.provider_session_id,
                        "status": "active",
                        "contextUsage": turn.context_usage,
                        "nativeMetadata": turn.native_metadata,
                        "updatedAt": turn.started_at,
                    }),
                ),
            )
        };
        self.with_state(|state| {
            state
                .provider_thread_by_native_session_id
                .insert(session_id.to_owned(), provider_thread.clone());
        });
        self.emit_provider_event(ProviderAdapterV2Event::ProviderThreadUpdated(
            ProviderThreadUpdated {
                driver,
                provider_thread,
                pending_background_work: None,
                session_scoped: None,
                retained_native_turn_ids: None,
            },
        ));
        self.remember_user_message(turn_input, &started_at);
        if self.with_state(|state| state.follows_agent_work_state) {
            self.runtime_callback_permit
                .with_permit(self.parts.sync_native_children(self, context))
                .await;
        }
        let attached = self.with_state(|state| std::mem::take(&mut state.turn_attached));
        attached.succeed(true);
        carryover
    }

    fn remember_user_message(&self, turn_input: &ProviderAdapterV2TurnInput, started_at: &str) {
        let message = &turn_input.message;
        let mut remembered = json!({
            "createdBy": message.created_by,
            "creationSource": message.creation_source,
        });
        if let Some(scheduled_task_id) = &message.scheduled_task_id {
            remembered["scheduledTaskId"] = json!(scheduled_task_id);
        }
        if let Some(sender_thread_id) = &message.sender_thread_id {
            remembered["senderThreadId"] = json!(sender_thread_id);
        }
        self.remember_snapshot_message(spread(
            &remembered,
            &json!({
                "id": message.message_id,
                "threadId": turn_input.thread_id,
                "runId": turn_input.run_id,
                "nodeId": turn_input.root_node_id,
                "role": "user",
                "text": message.text,
                "attachments": message.attachments,
                "streaming": false,
                "createdAt": started_at,
                "updatedAt": started_at,
            }),
        ));
    }

    /// `takeWakeBuffer`: other sessions' notifications are dropped.
    fn take_wake_buffer(&self, session_id: &str) -> Vec<Value> {
        self.with_state(|state| std::mem::take(&mut state.wake_buffer))
            .into_iter()
            .filter(|notification| notification["sessionId"] == session_id)
            .collect()
    }

    async fn drain_continuation(
        self: &Arc<Self>,
        context: &AcpTurnRef,
        session_id: &str,
        continuation_was_requested: bool,
    ) {
        let follows = self.with_state(|state| {
            state.continuation_requested = false;
            let AcpWakeReports { reports, offered } = std::mem::take(&mut state.wake_reports);
            for (key, report) in reports.iter().filter(|(key, _)| !offered.contains(*key)) {
                state
                    .wake_reports
                    .reports
                    .insert(key.to_owned(), report.clone());
            }
            state.follows_agent_work_state
        });
        if follows {
            let _permit = self.runtime_callback_permit.take().await;
            let live_work = self.with_state(|state| state.agent_work.clone());
            for notification in self.take_wake_buffer(session_id) {
                self.parts.handle_session_update(self, &notification).await;
            }
            self.with_state(|state| state.agent_work = live_work);
            lock(context).work_accepted = true;
            self.parts.settle_idle_work(self, context).await;
            return;
        }
        let drained = self.take_wake_buffer(session_id);
        for notification in &drained {
            self.parts.handle_session_update(self, notification).await;
        }
        let foreground = || self.with_state(|state| state.root_foreground_work);
        // A root woken after foreground idle ends on its next idle report.
        if !drained.is_empty() && foreground().is_some() {
            let _permit = self.runtime_callback_permit.take().await;
            if foreground() == Some(AcpForegroundState::Idle) {
                self.finalize_completed(context).await;
            } else {
                lock(context).work_accepted = true;
            }
            return;
        }
        {
            let mut turn = lock(context);
            turn.prompt_settled = true;
            turn.prompt_settled_status = Some(AcpTurnEndStatus::Completed);
        }
        // The replayed reply ended before the prompt counted as settled.
        self.parts.idle_reported_subagents(self, context).await;
        if drained.is_empty() {
            let defers = self.with_state(|state| state.defers_finalize_for_background_work);
            if continuation_was_requested && defers {
                self.schedule_or_rearm(context).await;
            } else {
                self.finalize_completed(context).await;
            }
            return;
        }
        if !lock(context).finalized {
            self.parts
                .schedule_post_settle_hold_expiry(self, context)
                .await;
            self.schedule_or_rearm(context).await;
        }
    }

    async fn finalize_completed(self: &Arc<Self>, context: &AcpTurnRef) {
        self.parts
            .finalize_turn(
                self,
                context,
                AcpTurnEndStatus::Completed,
                None,
                AcpFinalizeTurnOptions::default(),
            )
            .await;
    }

    async fn schedule_or_rearm(self: &Arc<Self>, context: &AcpTurnRef) {
        if self.parts.has_deferred_background_work(self, context, None) {
            self.parts.rearm_deferred_finalize(self, context).await;
        } else {
            self.parts.schedule_deferred_finalize(self, context).await;
        }
    }

    fn watch_turn_inactivity(
        self: &Arc<Self>,
        context: &AcpTurnRef,
        generation: u64,
        check_prompt_outcome: Option<PromptOutcomeCheck>,
    ) {
        let Some(timeout_millis) = self.prompt_inactivity_timeout_millis() else {
            return;
        };
        let (session, watched) = (Arc::clone(self), Arc::clone(context));
        let watchdog = self.session_scope.fork_in(async move {
            session
                .parts
                .watch_prompt_inactivity(
                    &session,
                    &watched,
                    generation,
                    timeout_millis,
                    check_prompt_outcome,
                )
                .await;
        });
        lock(context).inactivity_watchdog = Some(watchdog);
    }

    /// `sendPromptWhenIdle` of `runtime.prompt`; `runtime` is read anew for each resend.
    fn prompt_effect(
        self: &Arc<Self>,
        context: &AcpTurnRef,
        prompt: Vec<Value>,
        options: AcpPromptOptions,
    ) -> AcpPromptEffect {
        let (session, context) = (Arc::clone(self), Arc::clone(context));
        Box::new(move |superseded| {
            Box::pin(async move {
                send_prompt_when_idle(
                    &*context,
                    || {
                        let answer = session.runtime().map(|runtime| {
                            runtime.prompt(json!({ "prompt": prompt }), options.clone())
                        });
                        async move {
                            match answer {
                                Some(answer) => answer.await,
                                None => Err(no_runtime()),
                            }
                        }
                    },
                    || superseded(),
                    || session.host.now_ms(),
                    |delay| session.host.sleep(delay),
                )
                .await
            })
        })
    }

    fn compaction_effect(
        self: &Arc<Self>,
        context: &AcpTurnRef,
        session_id: String,
    ) -> AcpPromptEffect {
        let (session, context) = (Arc::clone(self), Arc::clone(context));
        Box::new(move |_superseded| {
            Box::pin(async move {
                lock(&context).prompt_dispatched.succeed(());
                let runtime = session.runtime().ok_or_else(no_runtime)?;
                if let Some(compaction) = &session.flavor().compact_session {
                    (compaction.compact)(runtime, session_id).await?;
                }
                Ok(json!({ "stopReason": "end_turn" }))
            })
        })
    }

    /// `startTurnUnlocked`; the caller holds the transition permit.
    pub async fn start_turn_unlocked(
        self: &Arc<Self>,
        turn_input: &ProviderAdapterV2TurnInput,
    ) -> Result<(), ProviderAdapterV2Error> {
        self.start_turn_steps(turn_input).await.map_err(|cause| {
            let cause: &AcpCause = &*cause;
            ProviderAdapterV2Error::TurnStart {
                driver: self.driver().to_owned(),
                thread_id: turn_input.thread_id.clone(),
                provider_thread_id: turn_input.provider_thread["id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                run_id: turn_input.run_id.clone(),
                cause: Some(Box::new(start_cause_value(cause))),
                // The prompt is sent from a forked fiber, and its failures settle the turn instead
                // of reaching here, so no prompt was sent when this fails.
                refused_before_prompt: refused_with_session_intact(cause).then_some(true),
            }
        })
    }

    pub async fn start_turn(
        self: &Arc<Self>,
        turn_input: &ProviderAdapterV2TurnInput,
    ) -> Result<(), ProviderAdapterV2Error> {
        self.runtime_transition_permit
            .with_permit(self.start_turn_unlocked(turn_input))
            .await
    }

    pub async fn steer_with_prompt(
        self: &Arc<Self>,
        turn_input: &ProviderAdapterV2SteerInput,
    ) -> Result<(), ProviderAdapterV2Error> {
        let message = &turn_input.message;
        let text = self.message_text_with_attachment_paths(&message.text, &message.attachments);
        let attachment_blocks = self
            .parts
            .prompt_attachment_blocks(self, &text, &message.attachments)
            .await?;
        let transition = self.runtime_transition_permit.take().await;
        let context = self.active_turn().filter(|turn| {
            let turn = lock(turn);
            !turn.finalized
                && !turn.interrupted
                && turn.provider_turn_id == turn_input.provider_turn_id
        });
        let Some(context) = context else {
            return Err(self.protocol_error(
                format!(
                    "Provider turn {} is not active and cannot be steered.",
                    turn_input.provider_turn_id
                ),
                None,
                None,
            ));
        };
        let generation = self.with_state(|state| state.runtime_callback_generation);
        let native_thread_id = lock(&context).native_thread_id.clone();
        let check_prompt_outcome = match &self.flavor().watch_prompt_outcome {
            Some(watch) => Some(watch(native_thread_id).await),
            None => None,
        };
        let dispatched = AcpDeferred::new();
        let steered = self
            .run_runtime_callback_at_generation(generation, async {
                self.send_steer(
                    &context,
                    turn_input,
                    text,
                    attachment_blocks,
                    generation,
                    check_prompt_outcome,
                    dispatched.clone(),
                )
            })
            .await;
        if steered != Some(true) {
            return Err(self.protocol_error(
                format!(
                    "Provider turn {} ended before it could be steered.",
                    turn_input.provider_turn_id
                ),
                None,
                None,
            ));
        }
        drop(transition);
        dispatched.wait().await;
        // A wake run sent no prompt, so its inactivity watchdog waits for this one.
        lock(&context).prompt_dispatched.succeed(());
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn send_steer(
        self: &Arc<Self>,
        context: &AcpTurnRef,
        turn_input: &ProviderAdapterV2SteerInput,
        text: String,
        attachment_blocks: Vec<Value>,
        generation: u64,
        check_prompt_outcome: Option<PromptOutcomeCheck>,
        dispatched: AcpDeferred,
    ) -> bool {
        let now = self.host.now_ms();
        let app_context = app_context_entries(turn_input.app_context.as_deref());
        let slash_command = is_native_slash_command(&turn_input.message.text);
        let sent = self.with_state(|state| {
            let mut turn = lock(context);
            if turn.finalized || turn.interrupted {
                return None;
            }
            let compaction_marker = state
                .compaction_markers
                .get(&turn.native_thread_id)
                .copied();
            let seen = turn
                .app_context_offered
                .as_deref()
                .or_else(|| state.delivered_app_context.get(&turn.native_thread_id));
            let entries = unsent_app_context(app_context.as_deref(), seen, slash_command);
            let mut prompt: Vec<Value> = entries
                .iter()
                .map(|entry| json!({ "type": "text", "text": format_app_context_entry(entry) }))
                .collect();
            let steer_app_context = (!entries.is_empty()).then(|| {
                let offered = Arc::new(merge_acp_app_context(seen, &entries));
                (offered, turn.app_context_offered.clone())
            });
            let steer_app_context = steer_app_context.map(|(offered, before)| {
                turn.app_context_sequence += 1;
                turn.app_context_offered = Some(Arc::clone(&offered));
                AcpPromptAppContext {
                    entries,
                    offered: Some(offered),
                    before,
                    compaction_marker,
                    sequence: turn.app_context_sequence,
                }
            });
            prompt.push(json!({ "type": "text", "text": text }));
            prompt.extend(attachment_blocks);
            // The steer prompt carries the turn on, also past a prompt that already settled.
            let released = std::mem::take(&mut turn.foreground_idle);
            if turn.prompt_wire_settled.is_done() {
                turn.prompt_wire_settled = AcpDeferred::new();
            }
            turn.prompt_settled = false;
            turn.prompt_settled_status = None;
            turn.background_finalize_generation += 1;
            turn.prompt_sent_at = Some(now);
            turn.last_progress_at = now;
            if let Some(watchdog) = turn.inactivity_watchdog.take() {
                watchdog.abort();
            }
            let released_for_steer = turn.foreground_idle.clone();
            Some((prompt, steer_app_context, released, released_for_steer))
        });
        let Some((prompt, app_context, released, released_for_steer)) = sent else {
            return false;
        };
        self.watch_turn_inactivity(context, generation, check_prompt_outcome.clone());
        let prompt = self.prompt_effect(
            context,
            prompt,
            AcpPromptOptions {
                dispatched: Some(dispatched),
                released: Some(released_for_steer),
            },
        );
        let following = self.parts.follow_prompt(
            self,
            context,
            prompt,
            AcpPromptSettle {
                generation,
                check_prompt_outcome,
                prompt_parts: None,
                app_context,
                compact_session: false,
            },
        );
        let _fiber = self.session_scope.fork_in(following);
        released.succeed(());
        true
    }
}

/// TypeScript's `runtime` is always assigned before a turn starts.
fn no_runtime() -> AcpError {
    AcpError::transport("The ACP runtime has not started", "runtime is undefined")
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use crate::provider_failure_text::{ProviderFailureInput, make_provider_failure};
    use std::time::Duration;

    use pretty_assertions::assert_eq;

    use super::super::acp_completed_turn_should_terminalize_tool::AcpCarryoverSubagents;
    use super::super::acp_model_selection_error::{AcpCompactSession, AcpModelSelectionError};
    use super::super::acp_session::AcpSessionFlavor;
    use super::super::acp_session_parts::AcpPromptParts;
    use super::super::acp_session_test_support::{
        RecordingRuntime, TestSession, subagent, turn, turn_input,
    };
    use super::*;
    use crate::provider_acp_registry::server_probe::acp_registry_probe_result::AcpSessionRuntimeStartResult;
    use crate::provider_core::server_app_context::AppContextEntry;
    use crate::provider_options::ProviderOptionSelection;

    type Configured = Result<(), AcpSessionConfigureError>;

    struct Fixture {
        test: TestSession,
        runtime: Arc<RecordingRuntime>,
    }

    fn setup() -> AcpSessionRuntimeStartResult {
        AcpSessionRuntimeStartResult {
            session_id: "root".to_owned(),
            initialize_result: json!({ "protocolVersion": 2 }),
            session_setup_result: json!({}),
        }
    }

    fn input() -> ProviderAdapterV2TurnInput {
        let mut input = turn_input();
        input.provider_thread = json!({
            "id": "provider-thread",
            "nativeThreadRef": { "nativeId": "root" },
            "contextUsage": { "usedTokens": 1 },
            "nativeMetadata": { "a": 1, "b": 1 },
            "status": "idle",
        });
        input
    }

    fn continuation() -> ProviderAdapterV2TurnInput {
        let mut input = input();
        input.message.created_by = serde_json::from_value(json!("agent")).unwrap();
        input.message.creation_source = serde_json::from_value(json!("provider")).unwrap();
        input
    }

    fn compaction() -> ProviderAdapterV2TurnInput {
        let mut input = input();
        input.message.text = "/compact".to_owned();
        input
    }

    fn parts(entries: Vec<AppContextEntry>) -> AcpPromptParts {
        AcpPromptParts {
            prompt: vec![json!({ "type": "text", "text": "Go" })],
            instruction_state: None,
            runtime_instructions: None,
            app_context_entries: entries,
            compaction_marker: None,
        }
    }

    fn note(text: &str) -> AppContextEntry {
        AppContextEntry {
            key: "note".to_owned(),
            text: text.to_owned(),
            trusted: Some(true),
        }
    }

    /// The session `root` is active and configured for [`input`].
    async fn ready(configure: impl FnOnce(&mut AcpSessionFlavor)) -> Fixture {
        let test = TestSession::open(configure).await;
        let runtime = Arc::new(RecordingRuntime::default());
        let input = input();
        test.session.with_state(|state| {
            state.runtime = Some(runtime.clone());
            state.active_session_id = Some("root".to_owned());
            state.active_session_setup = Some(setup());
            state.active_selection = Some(input.model_selection.clone());
            state.active_interaction_mode = Some(input.runtime_policy.interaction_mode);
            state.configured_runtime_mode = Some(input.runtime_policy.runtime_mode);
        });
        Fixture { test, runtime }
    }

    impl Fixture {
        fn queue_preparation(&self) {
            self.test.parts.queue::<Result<bool, AcpError>>(
                "restart_runtime_after_teardown_if_required",
                Ok(false),
            );
            self.test
                .parts
                .queue::<Configured>("validate_model_selection", Ok(()));
            self.test
                .parts
                .queue("provider_turn_payload", json!({ "id": "provider-turn" }));
        }

        fn queue_prompt(&self, entries: Vec<AppContextEntry>) {
            self.queue_preparation();
            self.test
                .parts
                .queue::<Result<AcpPromptParts, ProviderAdapterV2Error>>(
                    "resolve_prompt_parts",
                    Ok(parts(entries)),
                );
            self.runtime
                .calls
                .queue::<Result<Value, AcpError>>("prompt", Ok(json!({})));
        }

        async fn start(
            &self,
            input: &ProviderAdapterV2TurnInput,
        ) -> Result<(), ProviderAdapterV2Error> {
            let started = self.test.session.start_turn(input).await;
            self.test.settle().await;
            started
        }

        fn active(&self) -> AcpTurnRef {
            self.test.session.active_turn().unwrap()
        }
    }

    fn start_error(refused: bool, cause: &AcpCause) -> Result<(), ProviderAdapterV2Error> {
        Err(ProviderAdapterV2Error::TurnStart {
            driver: "test".to_owned(),
            thread_id: "thread".to_owned(),
            provider_thread_id: "provider-thread".to_owned(),
            run_id: "run".to_owned(),
            cause: Some(Box::new(start_cause_value(cause))),
            refused_before_prompt: refused.then_some(true),
        })
    }

    fn compaction_unsupported() -> Result<(), ProviderAdapterV2Error> {
        start_error(
            true,
            &ProviderAdapterV2Error::CompactionUnsupported {
                driver: "test".to_owned(),
                provider_thread_id: "provider-thread".to_owned(),
            },
        )
    }

    /// What the user reads when the start fails.
    fn shown(started: Result<(), ProviderAdapterV2Error>) -> String {
        make_provider_failure(&ProviderFailureInput {
            cause: Some(&json!(started.unwrap_err())),
            ..ProviderFailureInput::default()
        })
        .message
    }

    #[test]
    fn selections_are_equal_in_any_option_order() {
        let selection = |options: &[(&str, bool)]| ModelSelection {
            instance_id: "instance".to_owned(),
            model: "model".to_owned(),
            options: Some(
                options
                    .iter()
                    .map(|(id, value)| ProviderOptionSelection {
                        id: (*id).to_owned(),
                        value: OptionValue::Bool(*value),
                    })
                    .collect(),
            ),
        };
        let left = selection(&[("a", true), ("b", false)]);
        assert!(model_selections_equal(
            &left,
            &selection(&[("b", false), ("a", true)])
        ));
        assert!(!model_selections_equal(&left, &selection(&[("a", true)])));
        let none = ModelSelection {
            options: None,
            ..selection(&[])
        };
        assert!(model_selections_equal(&none, &selection(&[])));
    }

    #[tokio::test]
    async fn sends_the_prompt_of_a_configured_session() {
        let mut fixture = ready(|_| {}).await;
        fixture.test.session.with_state(|state| {
            state
                .native_metadata_by_session_id
                .insert("root".to_owned(), json!({ "b": 2 }));
            state.wake_buffer.push(json!({}));
        });
        let attached = fixture
            .test
            .session
            .with_state(|state| state.turn_attached.clone());
        fixture.queue_prompt(vec![note("N")]);
        assert_eq!(fixture.start(&input()).await, Ok(()));
        assert_eq!(
            fixture.test.parts.calls(),
            [
                "restart_runtime_after_teardown_if_required",
                "validate_model_selection",
                "resolve_prompt_parts",
                "provider_turn_payload",
                "project_deferred_carryover_terminals",
                "follow_prompt"
            ]
        );
        assert_eq!(
            *lock(&fixture.runtime.sent),
            [(
                "prompt",
                json!({ "prompt": [{ "type": "text", "text": "Go" }] })
            )]
        );
        assert_eq!(
            fixture.test.parts.arguments("follow_prompt"),
            [json!({
                "generation": 0,
                "hasPromptParts": true,
                "appContextSequence": 1,
                "compactSession": false,
            })]
        );
        assert_eq!(attached.poll(), Some(true));
        let events = fixture.test.drain();
        assert_eq!(
            events,
            [
                json!({
                    "type": "provider_turn.updated",
                    "driver": "test",
                    "threadId": "thread",
                    "providerTurn": { "id": "provider-turn" },
                }),
                json!({
                    "type": "provider_thread.updated",
                    "driver": "test",
                    "providerThread": {
                        "id": "provider-thread",
                        "nativeThreadRef": { "nativeId": "root" },
                        "contextUsage": { "usedTokens": 1 },
                        "nativeMetadata": { "a": 1, "b": 2 },
                        "status": "active",
                        "providerSessionId": "provider-session",
                        "updatedAt": "1970-01-01T00:00:00.000Z",
                    },
                }),
            ]
        );
        fixture.test.session.with_state(|state| {
            assert!(state.wake_buffer.is_empty());
            assert_eq!(state.continuation_generation, 1);
            assert_eq!(state.snapshot.order, ["message"]);
            assert_eq!(state.snapshot.messages["message"]["role"], "user");
            assert_eq!(
                state.native_metadata_by_session_id["root"],
                json!({ "a": 1, "b": 2 })
            );
        });
        let active = fixture.active();
        let turn = lock(&active);
        assert_eq!(
            (turn.native_turn_id.as_str(), turn.provider_turn_id.as_str()),
            ("root:turn:2", "turn:root:turn:2")
        );
        assert!(turn.prompt_dispatched.is_done() && turn.inactivity_watchdog.is_none());
        assert_eq!(turn.app_context_offered.as_ref().unwrap()["note"], "N");
        assert_eq!(turn.outgoing_prompt.as_ref().unwrap().len(), 1);
        assert_eq!(turn.prompt_sent_at, Some(0));
    }

    #[tokio::test]
    async fn a_running_turn_blocks_the_next() {
        let fixture = ready(|_| {}).await;
        fixture
            .test
            .session
            .with_state(|state| state.active_turn = Some(turn()));
        let error = fixture.test.session.start_turn_steps(&input()).await;
        assert_eq!(
            fixture.start(&input()).await,
            start_error(false, &**error.as_ref().unwrap_err())
        );
        assert!(fixture.test.parts.calls().is_empty());
        assert_eq!(
            error.unwrap_err().to_string(),
            "test provider protocol error: ACP provider turn provider-turn is still active."
        );
    }

    #[tokio::test]
    async fn activates_and_configures_another_session() {
        let fixture = ready(|_| {}).await;
        fixture
            .test
            .session
            .with_state(|state| state.active_session_id = Some("other".to_owned()));
        let parts = &fixture.test.parts;
        parts.queue::<Result<AcpSessionRuntimeStartResult, AcpActivateSessionError>>(
            "activate_session",
            Ok(setup()),
        );
        parts.queue::<Configured>("configure_session", Ok(()));
        fixture.queue_prompt(vec![]);
        assert_eq!(fixture.start(&input()).await, Ok(()));
        assert_eq!(
            parts.calls()[1..4],
            [
                "activate_session",
                "configure_session",
                "validate_model_selection"
            ]
        );
        fixture.test.session.with_state(|state| {
            assert_eq!(state.active_session_id.as_deref(), Some("root"));
        });
        assert_eq!(
            parts.arguments("follow_prompt")[0]["appContextSequence"],
            Value::Null
        );
    }

    #[tokio::test]
    async fn a_changed_selection_configures_again_and_may_restart() {
        let fixture = ready(|flavor| {
            flavor.selection_requires_runtime_restart =
                Some(Arc::new(|previous, next| previous.model != next.model));
        })
        .await;
        let mut changed = input();
        changed.model_selection.model = "next".to_owned();
        fixture
            .test
            .parts
            .queue::<Configured>("configure_session", Ok(()));
        fixture.queue_prompt(vec![]);
        assert_eq!(fixture.start(&changed).await, Ok(()));
        assert_eq!(fixture.test.parts.calls()[1], "configure_session");
        fixture.test.session.with_state(|state| {
            assert!(state.runtime_restart_required);
            assert_eq!(state.active_selection.as_ref().unwrap().model, "next");
        });

        let missing = ready(|_| {}).await;
        missing
            .test
            .session
            .with_state(|state| state.active_session_setup = None);
        missing.test.parts.queue::<Result<bool, AcpError>>(
            "restart_runtime_after_teardown_if_required",
            Ok(false),
        );
        let error = missing.test.session.start_turn_steps(&changed).await;
        assert_eq!(
            error.unwrap_err().to_string(),
            "test provider protocol error: ACP session root has no active setup metadata."
        );
    }

    #[tokio::test]
    async fn a_refused_model_leaves_the_session_usable() {
        for (error, refused, message) in [
            (
                AcpSessionConfigureError::ModelSelection(AcpModelSelectionError {
                    model: "model".to_owned(),
                    cause: Box::new(AcpError::invalid_params("no")),
                }),
                Some(true),
                "The agent did not accept the model \"model\". Choose another model for this provider, then retry.",
            ),
            (
                AcpSessionConfigureError::Acp(AcpError {
                    code: -32000,
                    ..AcpError::invalid_params("no")
                }),
                None,
                "The provider needs you to sign in. Sign in from its provider settings or with its own CLI or app, then retry the turn.",
            ),
        ] {
            let fixture = ready(|_| {}).await;
            let parts = &fixture.test.parts;
            parts.queue::<Result<bool, AcpError>>(
                "restart_runtime_after_teardown_if_required",
                Ok(false),
            );
            parts.queue::<Configured>("validate_model_selection", Err(error));
            let started = fixture.start(&input()).await;
            assert!(matches!(
                &started,
                Err(ProviderAdapterV2Error::TurnStart { refused_before_prompt, .. })
                    if *refused_before_prompt == refused
            ));
            assert_eq!(shown(started), message);
            assert!(fixture.test.session.active_turn().is_none());
        }
    }

    fn compacts(flavor: &mut AcpSessionFlavor, supported: bool) {
        flavor.compact_session = Some(AcpCompactSession {
            supported: Arc::new(move |_| supported),
            compact: Arc::new(|_, session_id| {
                Box::pin(std::future::ready(if session_id == "root" {
                    Ok(())
                } else {
                    Err(AcpError::invalid_params("other session"))
                }))
            }),
        });
    }

    #[tokio::test]
    async fn compacts_natively_or_refuses() {
        let fixture = ready(|flavor| compacts(flavor, true)).await;
        fixture.queue_prompt(vec![]);
        assert_eq!(fixture.start(&compaction()).await, Ok(()));
        assert!(lock(&fixture.runtime.sent).is_empty());
        assert_eq!(
            fixture.test.parts.arguments("follow_prompt")[0]["compactSession"],
            true
        );
        assert!(lock(&fixture.active()).prompt_dispatched.is_done());

        let fixture = ready(|flavor| compacts(flavor, false)).await;
        fixture.test.parts.queue::<Result<bool, AcpError>>(
            "restart_runtime_after_teardown_if_required",
            Ok(false),
        );
        let started = fixture.start(&compaction()).await;
        assert_eq!(started, compaction_unsupported());
        assert_eq!(
            shown(started),
            "This provider does not support /compact. Start a new thread to continue with a fresh context."
        );
    }

    #[tokio::test]
    async fn waits_for_the_advertised_compact_command() {
        let advertised = ready(|flavor| flavor.compact_via_advertised_command = true).await;
        advertised.queue_prompt(vec![]);
        let starting = tokio::spawn({
            let session = Arc::clone(&advertised.test.session);
            async move { session.start_turn(&compaction()).await }
        });
        advertised.test.settle().await;
        assert!(!starting.is_finished());
        advertised
            .test
            .session
            .advertised_command_names
            .send_modify(|names| {
                names.insert("root".to_owned(), HashSet::from(["compact".to_owned()]));
            });
        assert_eq!(starting.await.unwrap(), Ok(()));

        let silent = ready(|flavor| flavor.compact_via_advertised_command = true).await;
        silent.test.parts.queue::<Result<bool, AcpError>>(
            "restart_runtime_after_teardown_if_required",
            Ok(false),
        );
        let starting = tokio::spawn({
            let session = Arc::clone(&silent.test.session);
            async move { session.start_turn(&compaction()).await }
        });
        silent.test.settle().await;
        silent.test.host.advance(ACP_LOADED_COMMANDS_WAIT);
        assert_eq!(starting.await.unwrap(), compaction_unsupported());
    }

    #[tokio::test]
    async fn takes_over_the_subagents_of_its_session() {
        for (session_id, expected) in [("root", 1), ("other", 0)] {
            let fixture = ready(|_| {}).await;
            fixture.test.session.with_state(|state| {
                state.carryover_subagents = Some(AcpCarryoverSubagents {
                    session_id: session_id.to_owned(),
                    projects_late_terminals: false,
                    subagents: vec![subagent()],
                });
            });
            fixture.queue_prompt(vec![]);
            assert_eq!(fixture.start(&input()).await, Ok(()));
            let active = fixture.active();
            let turn = lock(&active);
            assert_eq!(
                (turn.subagents.len(), turn.subagents_by_session_id.len()),
                (expected, expected)
            );
            assert!(
                fixture
                    .test
                    .session
                    .with_state(|state| state.carryover_subagents.is_none())
            );
        }
    }

    #[tokio::test]
    async fn a_user_turn_keeps_the_wake_of_a_requested_continuation() {
        let fixture = ready(|_| {}).await;
        fixture.test.session.with_state(|state| {
            state.continuation_requested = true;
            state.wake_buffer.push(json!({}));
        });
        fixture.queue_prompt(vec![]);
        assert_eq!(fixture.start(&input()).await, Ok(()));
        fixture.test.session.with_state(|state| {
            assert!(state.continuation_requested);
            assert_eq!(
                (state.wake_buffer.len(), state.continuation_generation),
                (1, 0)
            );
        });
    }

    async fn drain(
        wakes: &[&str],
        adjust: impl FnOnce(&mut super::super::acp_session::AcpSessionState),
        deferred: Option<bool>,
    ) -> (Fixture, Vec<&'static str>) {
        let fixture = ready(|_| {}).await;
        fixture.test.session.with_state(|state| {
            state.post_settle_continuation_enabled = true;
            state
                .wake_buffer
                .extend(wakes.iter().map(|id| json!({ "sessionId": id })));
            adjust(state);
        });
        fixture.queue_preparation();
        if let Some(deferred) = deferred {
            fixture
                .test
                .parts
                .queue("has_deferred_background_work", deferred);
        }
        assert_eq!(fixture.start(&continuation()).await, Ok(()));
        let calls = fixture.test.parts.calls();
        let from = calls
            .iter()
            .position(|call| *call == "project_deferred_carryover_terminals")
            .unwrap();
        (fixture, calls[from + 1..].to_vec())
    }

    #[tokio::test]
    async fn an_empty_continuation_ends_at_once_or_waits_for_background_work() {
        let (fixture, calls) = drain(&["other"], |_| {}, None).await;
        assert_eq!(calls, ["idle_reported_subagents", "finalize_turn"]);
        assert!(lock(&fixture.active()).prompt_settled);
        assert!(lock(&fixture.runtime.sent).is_empty());
        for (deferred, last) in [
            (true, "rearm_deferred_finalize"),
            (false, "schedule_deferred_finalize"),
        ] {
            let requested = |state: &mut super::super::acp_session::AcpSessionState| {
                state.continuation_requested = true;
                state.defers_finalize_for_background_work = true;
            };
            let (_, calls) = drain(&[], requested, Some(deferred)).await;
            assert_eq!(
                calls,
                [
                    "idle_reported_subagents",
                    "has_deferred_background_work",
                    last
                ]
            );
        }
    }

    #[tokio::test]
    async fn a_continuation_replays_the_buffered_updates() {
        let (_, calls) = drain(&["root", "other", "root"], |_| {}, Some(true)).await;
        assert_eq!(
            calls,
            [
                "handle_session_update",
                "handle_session_update",
                "idle_reported_subagents",
                "schedule_post_settle_hold_expiry",
                "has_deferred_background_work",
                "rearm_deferred_finalize"
            ]
        );
        let idle = |state: &mut super::super::acp_session::AcpSessionState| {
            state.root_foreground_work = Some(AcpForegroundState::Idle);
        };
        let (_, calls) = drain(&["root"], idle, None).await;
        assert_eq!(calls, ["handle_session_update", "finalize_turn"]);
        let running = |state: &mut super::super::acp_session::AcpSessionState| {
            state.root_foreground_work = Some(AcpForegroundState::Running);
        };
        let (fixture, calls) = drain(&["root"], running, None).await;
        assert_eq!(calls, ["handle_session_update"]);
        assert!(lock(&fixture.active()).work_accepted);
    }

    #[tokio::test]
    async fn a_followed_agent_keeps_its_live_work_state() {
        let (fixture, calls) = drain(
            &["root"],
            |state| {
                state.follows_agent_work_state = true;
                state.agent_work = Some(json!({ "state": "running" }));
            },
            None,
        )
        .await;
        assert_eq!(calls, ["handle_session_update", "settle_idle_work"]);
        assert!(fixture.test.parts.calls().contains(&"sync_native_children"));
        assert_eq!(
            fixture
                .test
                .session
                .with_state(|state| state.agent_work.clone()),
            Some(json!({ "state": "running" }))
        );
        assert!(lock(&fixture.active()).work_accepted);
    }

    fn steer(text: &str) -> ProviderAdapterV2SteerInput {
        let input = input();
        ProviderAdapterV2SteerInput {
            thread_id: input.thread_id,
            run_id: input.run_id,
            provider_thread: input.provider_thread,
            provider_turn_id: "provider-turn".to_owned(),
            message: crate::provider_adapter_input::ProviderAdapterV2TurnMessage {
                text: text.to_owned(),
                ..input.message
            },
            model_selection: None,
            app_context: Some(vec![
                crate::provider_adapter_input::ProviderAdapterV2AppContextEntry {
                    key: "note".to_owned(),
                    text: "N".to_owned(),
                    trusted: Some(true),
                },
            ]),
        }
    }

    fn queue_blocks(fixture: &Fixture) {
        fixture
            .test
            .parts
            .queue::<Result<Vec<Value>, ProviderAdapterV2Error>>(
                "prompt_attachment_blocks",
                Ok(vec![json!({ "type": "image" })]),
            );
    }

    #[tokio::test]
    async fn a_steer_reopens_a_settled_turn() {
        let fixture = ready(|flavor| {
            flavor.prompt_inactivity_timeout = Some(Duration::from_secs(60));
        })
        .await;
        let context = turn();
        let released = lock(&context).foreground_idle.clone();
        let old_watchdog = tokio::spawn(std::future::pending::<()>());
        {
            let mut turn = lock(&context);
            turn.prompt_settled = true;
            turn.prompt_settled_status = Some(AcpTurnEndStatus::Completed);
            turn.prompt_wire_settled.succeed(());
            turn.inactivity_watchdog = Some(old_watchdog);
        }
        fixture
            .test
            .session
            .with_state(|state| state.active_turn = Some(Arc::clone(&context)));
        fixture.test.host.advance(Duration::from_millis(5));
        queue_blocks(&fixture);
        fixture
            .runtime
            .calls
            .queue::<Result<Value, AcpError>>("prompt", Ok(json!({})));
        assert_eq!(
            fixture.test.session.steer_with_prompt(&steer("More")).await,
            Ok(())
        );
        fixture.test.settle().await;
        assert_eq!(
            *lock(&fixture.runtime.sent),
            [(
                "prompt",
                json!({ "prompt": [
                    { "type": "text", "text": "<note>N</note>" },
                    { "type": "text", "text": "More" },
                    { "type": "image" },
                ] })
            )]
        );
        assert_eq!(
            fixture.test.parts.calls(),
            [
                "prompt_attachment_blocks",
                "follow_prompt",
                "watch_prompt_inactivity"
            ]
        );
        assert_eq!(
            fixture.test.parts.arguments("follow_prompt"),
            [json!({
                "generation": 0,
                "hasPromptParts": false,
                "appContextSequence": 1,
                "compactSession": false,
            })]
        );
        let turn = lock(&context);
        assert!(released.is_done() && !turn.foreground_idle.is_done());
        assert!(!turn.prompt_wire_settled.is_done() && turn.prompt_dispatched.is_done());
        assert!(!turn.prompt_settled && turn.prompt_settled_status.is_none());
        assert_eq!(
            (
                turn.prompt_sent_at,
                turn.last_progress_at,
                turn.background_finalize_generation
            ),
            (Some(5), 5, 1)
        );
        assert_eq!(turn.app_context_offered.as_ref().unwrap()["note"], "N");
    }

    #[tokio::test]
    async fn a_slash_steer_carries_no_notes() {
        let fixture = ready(|_| {}).await;
        fixture
            .test
            .session
            .with_state(|state| state.active_turn = Some(turn()));
        queue_blocks(&fixture);
        fixture
            .runtime
            .calls
            .queue::<Result<Value, AcpError>>("prompt", Ok(json!({})));
        fixture
            .test
            .session
            .steer_with_prompt(&steer(" /help"))
            .await
            .unwrap();
        assert_eq!(
            lock(&fixture.runtime.sent)[0].1["prompt"][0]["text"],
            " /help"
        );
        assert!(lock(&fixture.active()).app_context_offered.is_none());
    }

    #[tokio::test]
    async fn a_steer_needs_its_running_turn() {
        let refused = |fixture: &Fixture, detail: &str| {
            Err(fixture
                .test
                .session
                .protocol_error(detail.to_owned(), None, None))
        };
        let not_active = "Provider turn provider-turn is not active and cannot be steered.";
        let fixture = ready(|_| {}).await;
        let attempt = async || {
            queue_blocks(&fixture);
            fixture.test.session.steer_with_prompt(&steer("More")).await
        };
        assert_eq!(attempt().await, refused(&fixture, not_active));
        let context = turn();
        fixture
            .test
            .session
            .with_state(|state| state.active_turn = Some(Arc::clone(&context)));
        lock(&context).interrupted = true;
        assert_eq!(attempt().await, refused(&fixture, not_active));
        lock(&context).interrupted = false;
        lock(&context).provider_turn_id = "other".to_owned();
        assert_eq!(attempt().await, refused(&fixture, not_active));

        lock(&context).provider_turn_id = "provider-turn".to_owned();
        fixture.test.session.with_state(|state| {
            state.runtime_teardown_state =
                super::super::node_status::AcpRuntimeTeardownState::InProgress {
                    completed: AcpDeferred::new(),
                };
        });
        assert_eq!(
            attempt().await,
            refused(
                &fixture,
                "Provider turn provider-turn ended before it could be steered."
            )
        );
    }

    #[tokio::test]
    async fn the_turn_futures_are_send() {
        fn assert_send(_: impl Send) {}
        let fixture = ready(|_| {}).await;
        let (input, steer) = (input(), steer(""));
        assert_send(fixture.test.session.start_turn(&input));
        assert_send(fixture.test.session.steer_with_prompt(&steer));
    }
}
