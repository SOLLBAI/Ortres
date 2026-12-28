#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of the end of `openSession` in `packages/provider-acp/src/server/adapter.ts`:
//! `canReportBackgroundWork`, the session's finalizer and `sessionRuntime`.

use std::collections::HashSet;
use std::future::Future;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures::future::BoxFuture;
use futures::stream;
use serde_json::{Map, Value, json};
use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot};

use super::acp_completed_turn_should_terminalize_tool::{
    ACP_STOP_CONFIRM_TIMEOUT_MS, PendingRuntimeRequest, PendingRuntimeRequestKind,
    acp_subagent_has_pending_background_work, empty_snapshot_state,
};
use super::acp_mcp_call_launcher::{
    AcpMcpContext, AcpProviderThreadInput, acp_mcp_activation, make_provider_thread,
    native_thread_id,
};
use super::acp_model_selection_error::{AcpCause, AcpSteerSendInput};
use super::acp_negotiated_flag::{
    AcpForkFromTurnMeta, AcpNegotiatedFlag, STEER_DELIVERY_BOUND, fork_from_turn_meta_for,
};
use super::acp_runtime::{AcpRuntimeRef, AcpSessionActivationOptions};
use super::acp_session::AcpSession;
use super::acp_session_parts::{
    AcpActivateSessionError, AcpAppContextCommit, AcpFinalizeTurnOptions, AcpSessionConfigureError,
};
use super::acp_session_scope::lock;
use super::node_status::{
    AcpDeferred, AcpProjectedToolStatus, AcpRuntimeTeardownState, AcpTurnEndStatus, AcpTurnRef,
    tool_status,
};
use super::prompt_inactivity_paused::{app_context_entries, is_native_slash_command};
use super::start_turn_unlocked::start_cause_value;
use super::{ACP_PROTOCOL, merge_acp_app_context};
use crate::adapter_event::ProviderAdapterV2Event;
use crate::provider_acp_registry::server_probe::acp_registry_probe_result::AcpSessionRuntimeStartResult;
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_adapter_input::{
    ProviderAdapterV2EnsureThreadInput, ProviderAdapterV2InterruptInput,
    ProviderAdapterV2RuntimeRequestResponseInput, ProviderAdapterV2SteerInput,
    ProviderAdapterV2TurnInput, ProviderApprovalDecision,
};
use crate::provider_core::server_app_context::{format_app_context_entry, unsent_app_context};
use crate::provider_core::server_provider_adapter::{
    OrchestrationV2ProviderSession, OrchestrationV2ProviderThread,
    ProviderAdapterV2AwaitBackgroundTasksInput, ProviderAdapterV2AwaitBackgroundTasksResult,
    ProviderAdapterV2EventStream, ProviderAdapterV2ForkThreadInput,
    ProviderAdapterV2ReadThreadSnapshotInput, ProviderAdapterV2ResumeThreadInput,
    ProviderAdapterV2RollbackTarget, ProviderAdapterV2RollbackThreadInput,
    ProviderAdapterV2SessionRuntime, ProviderAdapterV2ThreadSnapshot,
};
use crate::provider_options::ModelSelection;
use crate::server_acp_session_router::AcpError;
use ortres_shared::js_text::js_trim;

/// The `cause` of the errors below.
type StepError = Box<dyn std::error::Error + Send + Sync>;

/// A step's failure as `cause`. `?` boxes the error unions of the parts as they are, so their
/// members are unwrapped here to keep their `_tag`.
fn step_cause(error: StepError) -> Option<Box<Value>> {
    let cause: &AcpCause = &*error;
    let value = if let Some(error) = cause.downcast_ref::<AcpSessionConfigureError>() {
        match error {
            AcpSessionConfigureError::Acp(error) => start_cause_value(error),
            AcpSessionConfigureError::ModelSelection(error) => start_cause_value(error),
        }
    } else if let Some(error) = cause.downcast_ref::<AcpActivateSessionError>() {
        match error {
            AcpActivateSessionError::Acp(error) => start_cause_value(error),
            AcpActivateSessionError::Protocol(error) => error.to_cause(),
        }
    } else {
        start_cause_value(cause)
    };
    Some(Box::new(value))
}

const CLOSE_SESSION_TIMEOUT: Duration = Duration::from_secs(10);
const STOP_CONFIRM_TIMEOUT: Duration = Duration::from_millis(ACP_STOP_CONFIRM_TIMEOUT_MS);

/// Runs its step when dropped: `Effect.onError` and `Effect.onInterrupt` of a droppable future.
struct OnDrop<F: FnOnce()>(Option<F>);

impl<F: FnOnce()> OnDrop<F> {
    fn new(step: F) -> Self {
        Self(Some(step))
    }

    fn disarm(mut self) {
        self.0 = None;
    }
}

impl<F: FnOnce()> Drop for OnDrop<F> {
    fn drop(&mut self) {
        if let Some(step) = self.0.take() {
            step();
        }
    }
}

fn no_runtime() -> AcpError {
    AcpError::transport("The ACP runtime has not started", "runtime is undefined")
}

fn id_of(value: &Value) -> String {
    value["id"].as_str().unwrap_or_default().to_owned()
}

fn app_thread_id(thread: &Value) -> Option<&str> {
    thread["appThreadId"].as_str()
}

fn teardown_tag(state: &AcpRuntimeTeardownState) -> &'static str {
    match state {
        AcpRuntimeTeardownState::Idle => "Idle",
        AcpRuntimeTeardownState::InProgress { .. } => "InProgress",
        AcpRuntimeTeardownState::Failed { .. } => "Failed",
    }
}

fn activation_options(mcp_context: &AcpMcpContext) -> AcpSessionActivationOptions {
    let activation = acp_mcp_activation(mcp_context);
    AcpSessionActivationOptions {
        mcp_servers: Some(activation.mcp_servers),
        acp_mcp_servers: Some(activation.acp_mcp_servers),
        http_mcp_servers: Some(activation.http_mcp_servers),
    }
}

/// `providerThread` with the members a resume or a snapshot sets.
fn idle_thread(thread: &Value, members: Value) -> Value {
    let mut thread = thread.clone();
    if let (Some(thread), Value::Object(members)) = (thread.as_object_mut(), members) {
        thread.extend(members);
    }
    thread
}

/// Ends early when the caller of `interruptTurn` stopped waiting: `restore` of its
/// `uninterruptibleMask`.
async fn restore<T>(interrupted: &AcpDeferred, effect: impl Future<Output = T>) -> Option<T> {
    tokio::select! {
        biased;
        () = interrupted.wait() => None,
        value = effect => Some(value),
    }
}

type TeardownBarrier = AcpDeferred<Result<(), ProviderAdapterV2Error>>;

/// What the first half of `interruptTurn` hands to the second.
struct AcpInterruptTransition {
    context: AcpTurnRef,
    restart_runtime: bool,
    teardown_barrier: Option<TeardownBarrier>,
    settled_soft_interrupt: bool,
}

impl AcpSession {
    /// `canReportBackgroundWork`. A replacement agent can negotiate capabilities the initial agent
    /// did not have.
    pub fn can_report_background_work(&self) -> bool {
        let flavor = self.flavor();
        self.options.continuation_requests.is_some()
            && (flavor.follow_agent_work_state
                || match &flavor.enable_post_settle_continuation {
                    Some(AcpNegotiatedFlag::Fixed(enabled)) => *enabled,
                    Some(AcpNegotiatedFlag::Negotiated(_)) => true,
                    None => false,
                })
    }

    /// `Effect.addFinalizer` of `openSession`. It ends with `session_scope`.
    pub async fn add_session_finalizer(self: &Arc<Self>) {
        let session = Arc::clone(self);
        self.session_scope
            .add_finalizer(async move { session.finalize_session().await })
            .await;
    }

    async fn finalize_session(self: &Arc<Self>) {
        self.continuation_permit
            .with_permit(async {
                self.with_state(|state| {
                    state.continuation_closed = true;
                    state.continuation_generation += 1;
                });
            })
            .await;
        // A session released mid-prompt (worktree handoff) never sees its prompt settle.
        if let Some(open_turn) = self.active_turn().filter(|turn| !lock(turn).finalized) {
            lock(&open_turn).interrupted = true;
            self.finalize_interrupted(&open_turn).await;
        }
        let requests: Vec<PendingRuntimeRequest> =
            self.with_state(|state| state.pending_runtime_requests.values().cloned().collect());
        for request in &requests {
            match &request.kind {
                PendingRuntimeRequestKind::Approval { decision } => {
                    decision.succeed(ProviderApprovalDecision::Cancel);
                }
                PendingRuntimeRequestKind::UserInput { answers } => {
                    answers.succeed(None);
                }
            }
        }
        let closing_error = AcpError::transport(
            "The ACP session closed before its admitted response reached the transport",
            "ACP session transport closed",
        );
        for request in &requests {
            request
                .native_response_acknowledgement
                .succeed(Err(closing_error.clone()));
        }
        let had_outstanding_responses = self.close_native_transport().await;
        let can_close = self.started.get().is_some_and(|started| {
            !started.started.initialize_result["agentCapabilities"]["sessionCapabilities"]["close"]
                .is_null()
        });
        if can_close && let Some(_permit) = self.runtime_transition_permit.take_if_available() {
            let runtime = self.with_state(|state| {
                let idle = matches!(state.runtime_teardown_state, AcpRuntimeTeardownState::Idle);
                state
                    .runtime
                    .clone()
                    .filter(|_| idle && !state.runtime_restart_required)
            });
            if let Some(runtime) = runtime.filter(|_| !had_outstanding_responses) {
                // An agent that never answers would keep its process and this scope open.
                let _ = self
                    .within(CLOSE_SESSION_TIMEOUT, runtime.close_session())
                    .await;
            }
        }
        // TypeScript dies here; the runtime scope still has to close.
        if let Some(assert_complete) = &self.flavor().assert_complete
            && let Err(error) = assert_complete().await
        {
            self.host
                .log_error(&error.error_message, json!({ "driver": self.driver() }));
        }
        if let Some(scope) = self.with_state(|state| state.runtime_scope.clone()) {
            scope.close().await;
        }
    }

    /// `Effect.timeoutOption`.
    async fn within<T>(&self, bound: Duration, effect: impl Future<Output = T>) -> Option<T> {
        tokio::select! {
            biased;
            value = effect => Some(value),
            () = self.host.sleep(bound) => None,
        }
    }

    async fn finalize_interrupted(self: &Arc<Self>, context: &AcpTurnRef) {
        self.parts
            .finalize_turn(
                self,
                context,
                AcpTurnEndStatus::Interrupted,
                None,
                AcpFinalizeTurnOptions::default(),
            )
            .await;
    }

    /// `sessionRuntime.hasPendingBackgroundWork`; `false` for a session without it.
    pub fn has_pending_background_work(self: &Arc<Self>) -> bool {
        if !self.can_report_background_work() {
            return false;
        }
        let (follows, root_session_id) = self.with_state(|state| {
            (
                state.follows_agent_work_state,
                state.active_session_id.clone(),
            )
        });
        if follows
            && root_session_id.is_some_and(|root| self.parts.has_working_descendant(self, &root))
        {
            return true;
        }
        self.with_state(|state| {
            if !state.post_settle_continuation_enabled && !state.follows_agent_work_state {
                return false;
            }
            let agent_works = state.follows_agent_work_state
                && (matches!(
                    state
                        .agent_work
                        .as_ref()
                        .and_then(|work| work["state"].as_str()),
                    Some("running" | "requires_action")
                ) || !state.agent_requests.is_empty());
            agent_works
                || !state.wake_buffer.is_empty()
                || !state.mid_turn_unreported_completed_task_ids.is_empty()
                || state.continuation_requested
                || !state.running_background_task_ids.is_empty()
                || state.active_turn.as_ref().is_some_and(|turn| {
                    lock(turn)
                        .subagents
                        .values()
                        .any(|subagent| acp_subagent_has_pending_background_work(&lock(subagent)))
                })
                || state.carryover_subagents.as_ref().is_some_and(|carryover| {
                    carryover
                        .subagents
                        .iter()
                        .any(|subagent| acp_subagent_has_pending_background_work(&lock(subagent)))
                })
        })
    }

    async fn prepare_terminal_environment(
        &self,
        thread_id: Option<&str>,
        session_id: Option<&str>,
    ) -> AcpMcpContext {
        let mcp_context = self
            .host
            .read_mcp_context(thread_id.map(str::to_owned))
            .await;
        self.with_state(|state| {
            state
                .terminal_environments
                .prepare(&mcp_context, session_id);
        });
        mcp_context
    }

    async fn remember_terminal_environment(&self, thread_id: Option<&str>, session_id: &str) {
        let mcp_context = self
            .host
            .read_mcp_context(thread_id.map(str::to_owned))
            .await;
        self.with_state(|state| {
            state
                .terminal_environments
                .remember(session_id, &mcp_context);
        });
    }

    /// `startReplacementAcpRuntime` that commits with `commitReplacementSession`.
    async fn replace_native_session(
        self: &Arc<Self>,
        thread_id: Option<&str>,
    ) -> Result<AcpSessionRuntimeStartResult, AcpError> {
        let (session, committed_thread_id) = (Arc::clone(self), thread_id.map(str::to_owned));
        self.parts
            .start_replacement_acp_runtime(
                self,
                thread_id,
                Box::new(move |candidate| {
                    Box::pin(async move {
                        session
                            .parts
                            .commit_replacement_session(
                                &session,
                                committed_thread_id.as_deref(),
                                candidate,
                            )
                            .await;
                    })
                }),
            )
            .await
    }

    fn provider_thread(&self, native_thread_id: &str, thread_id: &str) -> Value {
        let item_identity_version = self.with_state(|state| state.item_identity_version);
        self.make_thread(
            native_thread_id,
            thread_id,
            item_identity_version,
            None,
            None,
        )
    }

    fn make_thread(
        &self,
        native_thread_id: &str,
        thread_id: &str,
        item_identity_version: Option<u8>,
        owner_node_id: Option<&str>,
        forked_from: Option<Value>,
    ) -> Value {
        make_provider_thread(
            AcpProviderThreadInput {
                driver: self.driver(),
                provider_instance_id: &self.options.instance_id,
                app_thread_id: json!(thread_id),
                provider_session_id: json!(self.input.provider_session_id),
                native_thread_id,
                owner_node_id,
                forked_from,
                item_identity_version,
                now: &self.now(),
            },
            |driver, instance_id, native_thread_id| {
                self.id_allocator
                    .provider_thread(driver, instance_id, native_thread_id)
            },
        )
    }

    async fn ensure_thread_steps(
        self: &Arc<Self>,
        thread_input: &ProviderAdapterV2EnsureThreadInput,
    ) -> Result<Value, StepError> {
        let _permit = self.runtime_transition_permit.take().await;
        let thread_id = thread_input.thread_id.as_str();
        let forces_new = thread_input.force_new_native_thread == Some(true);
        if forces_new {
            if self.active_turn().is_some() || self.has_pending_background_work() {
                return Err(self
                    .protocol_error(
                        "Cannot replace ACP session while a turn or background work is active"
                            .to_owned(),
                        None,
                        None,
                    )
                    .into());
            }
            self.await_runtime_teardown().await?;
            let previous = self.with_state(|state| state.item_identity_version.replace(2));
            self.prepare_terminal_environment(Some(thread_id), None)
                .await;
            if let Err(error) = self.replace_native_session(Some(thread_id)).await {
                self.with_state(|state| state.item_identity_version = previous);
                return Err(error.into());
            }
        }
        let Some(session_id) = self.with_state(|state| state.active_session_id.clone()) else {
            return Err(self
                .protocol_error(
                    "ACP runtime did not produce a session id".to_owned(),
                    None,
                    None,
                )
                .into());
        };
        let mut provider_thread = self.provider_thread(&session_id, thread_id);
        if forces_new && let Some(existing) = &thread_input.existing_provider_thread {
            provider_thread["id"] = existing["id"].clone();
        }
        self.with_state(|state| {
            state
                .provider_thread_by_native_session_id
                .insert(session_id, provider_thread.clone());
        });
        Ok(provider_thread)
    }

    pub async fn ensure_thread(
        self: &Arc<Self>,
        thread_input: &ProviderAdapterV2EnsureThreadInput,
    ) -> Result<Value, ProviderAdapterV2Error> {
        self.ensure_thread_steps(thread_input)
            .await
            .map_err(|error| ProviderAdapterV2Error::EnsureThread {
                driver: self.driver().to_owned(),
                thread_id: thread_input.thread_id.clone(),
                cause: step_cause(error),
            })
    }

    /// The restart and the activation of `resumeThread`; a failure restores the item identity.
    async fn reactivate(
        self: &Arc<Self>,
        thread: &Value,
        session_id: &str,
    ) -> Result<Option<AcpSessionRuntimeStartResult>, StepError> {
        let thread_id = app_thread_id(thread);
        let restarted = self
            .parts
            .restart_runtime_after_teardown_if_required(self, thread_id)
            .await?;
        let active =
            self.with_state(|state| state.active_session_id.as_deref() == Some(session_id));
        if active && !restarted {
            return Ok(None);
        }
        self.with_state(|state| state.snapshot = empty_snapshot_state());
        Ok(Some(
            self.parts
                .activate_session(self, session_id, thread_id)
                .await?,
        ))
    }

    async fn resume_thread_steps(
        self: &Arc<Self>,
        thread_input: &ProviderAdapterV2ResumeThreadInput,
    ) -> Result<Value, StepError> {
        let thread = &thread_input.provider_thread;
        if thread["status"] == "error" {
            // A broken turn left this native history unusable; the caller recovers in a fresh
            // session.
            return Err(self
                .protocol_error(
                    "The native session history is unusable.".to_owned(),
                    None,
                    None,
                )
                .into());
        }
        let _permit = self.runtime_transition_permit.take().await;
        self.await_runtime_teardown().await?;
        let session_id = native_thread_id(self.driver(), thread)?;
        let previous = self.with_state(|state| state.item_identity_version);
        self.use_provider_thread_identity(thread);
        let activated = self
            .reactivate(thread, &session_id)
            .await
            .inspect_err(|_| {
                self.with_state(|state| state.item_identity_version = previous);
            })?;
        if let Some(activated) = activated {
            self.with_state(|state| {
                state.active_session_id = Some(activated.session_id.clone());
                state.loading_session_id = None;
            });
            self.set_active_session_setup(activated.clone());
            let selection = thread_input
                .model_selection
                .as_ref()
                .unwrap_or(&self.input.model_selection);
            let policy = thread_input
                .runtime_policy
                .as_ref()
                .unwrap_or(&self.input.runtime_policy);
            self.parts
                .configure_session(self, &activated, selection, policy, Vec::new())
                .await?;
            self.with_state(|state| {
                state.active_selection = Some(selection.clone());
                state.active_interaction_mode = Some(policy.interaction_mode);
            });
        }
        Ok(idle_thread(
            thread,
            json!({
                "providerSessionId": self.input.provider_session_id,
                "status": "idle",
                "updatedAt": self.now(),
            }),
        ))
    }

    pub async fn resume_thread(
        self: &Arc<Self>,
        thread_input: &ProviderAdapterV2ResumeThreadInput,
    ) -> Result<Value, ProviderAdapterV2Error> {
        self.resume_thread_steps(thread_input)
            .await
            .map_err(|error| ProviderAdapterV2Error::ResumeThread {
                driver: self.driver().to_owned(),
                provider_session_id: self.input.provider_session_id.clone(),
                provider_thread_id: id_of(&thread_input.provider_thread),
                cause: step_cause(error),
            })
    }

    async fn steer_turn_steps(
        self: &Arc<Self>,
        turn_input: &ProviderAdapterV2SteerInput,
    ) -> Result<(), StepError> {
        let flavor = self.flavor();
        let message = &turn_input.message;
        if self
            .started
            .get()
            .is_some_and(|started| started.steers_with_prompt)
        {
            return Ok(self
                .parts
                .steer_with_prompt(self, turn_input.clone())
                .await?);
        }
        // A text-only steer leaves attachments to the orchestrator's restart.
        let text_only =
            flavor.capabilities["turns"]["activeSteeringAcceptsAttachments"] == json!(false);
        let steering = flavor
            .steering
            .as_ref()
            .filter(|_| message.attachments.is_empty() || !text_only);
        let Some(steering) = steering else {
            return Err(ProviderAdapterV2Error::SteerRunUnsupported {
                driver: self.driver().to_owned(),
                provider_thread_id: id_of(&turn_input.provider_thread),
            }
            .into());
        };
        let provider_turn_id = &turn_input.provider_turn_id;
        let context = self.active_turn().filter(|turn| {
            let turn = lock(turn);
            !turn.finalized && turn.provider_turn_id == *provider_turn_id
        });
        let Some(context) = context else {
            return Err(self
                .protocol_error(
                    format!(
                        "Provider turn {provider_turn_id} is not active and cannot be steered."
                    ),
                    None,
                    None,
                )
                .into());
        };
        // An agent that drops an early cancel drops an early steer too.
        if let Some(hold) = &flavor.cancel_after_prompt_starts {
            let prompt_started = lock(&context).prompt_started.clone();
            let _ = self.within(hold.bound, prompt_started.wait()).await;
        }
        let text = self.message_text_with_attachment_paths(&message.text, &message.attachments);
        let images = self
            .parts
            .image_attachment_blocks(self, &message.attachments)
            .await?;
        let offered = app_context_entries(turn_input.app_context.as_deref());
        let slash_command = is_native_slash_command(&message.text);
        let (session_id, compaction_marker, entries, sequence) = self.with_state(|state| {
            let mut turn = lock(&context);
            let session_id = turn.native_thread_id.clone();
            let seen = turn
                .app_context_offered
                .as_deref()
                .or_else(|| state.delivered_app_context.get(&session_id));
            let entries = unsent_app_context(offered.as_deref(), seen, slash_command);
            let sequence = if entries.is_empty() {
                0
            } else {
                turn.app_context_sequence += 1;
                turn.app_context_sequence
            };
            let marker = state.compaction_markers.get(&session_id).copied();
            (session_id, marker, entries, sequence)
        });
        let notes = entries
            .iter()
            .map(format_app_context_entry)
            .collect::<Vec<_>>()
            .join("\n");
        let steer_text = match (entries.is_empty(), text.is_empty()) {
            (true, _) => text,
            (false, true) => notes,
            (false, false) => format!("{notes}\n\n{text}"),
        };
        let steer_id = (steering.send)(AcpSteerSendInput {
            runtime: self.runtime().ok_or_else(no_runtime)?,
            session_id: session_id.clone(),
            text: steer_text,
            images,
        })
        .await?;
        let confirmed = match steer_id {
            None => true,
            Some(steer_id) => {
                self.await_steer(&context, provider_turn_id, &steer_id)
                    .await?
            }
        };
        if !confirmed || entries.is_empty() {
            return Ok(());
        }
        let commits = self.with_state(|state| {
            let mut turn = lock(&context);
            if turn.interrupted
                || state.compaction_markers.get(&session_id).copied() != compaction_marker
            {
                return false;
            }
            let base = turn
                .app_context_offered
                .as_deref()
                .or_else(|| state.delivered_app_context.get(&session_id));
            let merged = merge_acp_app_context(base, &entries);
            turn.app_context_offered = Some(Arc::new(merged));
            true
        });
        if commits {
            self.parts
                .commit_acp_app_context(
                    self,
                    AcpAppContextCommit {
                        context,
                        entries,
                        compaction_marker,
                        sequence,
                    },
                )
                .await;
        }
        Ok(())
    }

    /// Whether the agent confirmed the steer it named `steer_id`. The agent reads a steer at its
    /// next step. One that lands after the last step is dropped, and the turn settles right after;
    /// the orchestrator then sends it as a follow-up. The bound keeps Stop from queueing behind a
    /// tool. A steer still unread at the bound may yet be dropped, so its notes stay unsent.
    async fn await_steer(
        &self,
        context: &AcpTurnRef,
        provider_turn_id: &str,
        steer_id: &str,
    ) -> Result<bool, ProviderAdapterV2Error> {
        let injected = self.steer_injection(steer_id);
        let settled = lock(context).prompt_wire_settled.clone();
        let outcome = self
            .within(STEER_DELIVERY_BOUND, async {
                tokio::select! {
                    biased;
                    () = injected.wait() => false,
                    () = settled.wait() => true,
                }
            })
            .await;
        self.with_state(|state| state.steer_injections.remove(steer_id));
        if outcome == Some(true) && !injected.is_done() {
            return Err(self.protocol_error(
                format!(
                    "Provider turn {provider_turn_id} ended before it read the steering message."
                ),
                None,
                None,
            ));
        }
        Ok(injected.is_done())
    }

    pub async fn steer_turn(
        self: &Arc<Self>,
        turn_input: &ProviderAdapterV2SteerInput,
    ) -> Result<(), ProviderAdapterV2Error> {
        self.steer_turn_steps(turn_input).await.map_err(|cause| {
            match cause.downcast_ref::<ProviderAdapterV2Error>() {
                Some(unsupported @ ProviderAdapterV2Error::SteerRunUnsupported { .. }) => {
                    unsupported.clone()
                }
                _ => ProviderAdapterV2Error::SteerRun {
                    driver: self.driver().to_owned(),
                    provider_thread_id: id_of(&turn_input.provider_thread),
                    provider_turn_id: turn_input.provider_turn_id.clone(),
                    cause: step_cause(cause),
                },
            }
        })
    }

    /// `awaitBackgroundTasks`. The held turn already waits on these commands; their tool calls
    /// carry no task id, so any id matches while one runs on this thread.
    pub fn await_background_tasks(
        &self,
        input: &ProviderAdapterV2AwaitBackgroundTasksInput,
    ) -> ProviderAdapterV2AwaitBackgroundTasksResult {
        let holds_command = self
            .flavor()
            .tool_outlives_prompt
            .as_ref()
            .is_some_and(|outlives| {
                self.with_state(|state| {
                    state.defers_finalize_for_background_work
                        && state.active_turn.as_ref().is_some_and(|turn| {
                            let turn = lock(turn);
                            !turn.finalized
                                && input.provider_thread["nativeThreadRef"]["nativeId"].as_str()
                                    == Some(turn.native_thread_id.as_str())
                                && turn.tool_state.tools.values().any(|tool| {
                                    tool_status(tool.call.status) == AcpProjectedToolStatus::Running
                                        && outlives(&tool.call)
                                })
                        })
                })
            });
        let mut seen = HashSet::new();
        ProviderAdapterV2AwaitBackgroundTasksResult {
            matched: input
                .task_ids
                .iter()
                .filter(|task_id| holds_command && seen.insert(task_id.as_str()))
                .cloned()
                .collect(),
        }
    }

    fn interrupt_timeout(
        &self,
        turn_input: &ProviderAdapterV2InterruptInput,
    ) -> ProviderAdapterV2Error {
        ProviderAdapterV2Error::InterruptTimeout {
            driver: self.driver().to_owned(),
            provider_thread_id: id_of(&turn_input.provider_thread),
            provider_turn_id: turn_input.provider_turn_id.clone(),
            timeout_ms: STOP_CONFIRM_TIMEOUT.as_secs_f64() * 1000.0,
        }
    }

    /// Quarantines the stopped generation's transport and marks the teardown in progress.
    async fn begin_hard_teardown(self: &Arc<Self>) -> TeardownBarrier {
        let barrier = TeardownBarrier::new();
        let _permit = self.runtime_callback_permit.take().await;
        self.await_admitted_native_responses().await;
        let stopped_generation = self.with_state(|state| state.runtime_callback_generation);
        self.quarantine_native_transport_at_generation(stopped_generation);
        self.with_state(|state| {
            state.runtime_teardown_state = AcpRuntimeTeardownState::InProgress {
                completed: barrier.clone(),
            };
        });
        self.advance_runtime_callback_generation();
        barrier
    }

    /// `poisonTeardown`.
    fn poison_teardown(
        &self,
        barrier: &TeardownBarrier,
        detail: &str,
        payload: Option<Value>,
    ) -> ProviderAdapterV2Error {
        let error = self.protocol_error(detail.to_owned(), None, payload);
        self.with_state(|state| {
            state.runtime_teardown_state = AcpRuntimeTeardownState::Failed {
                error: error.clone(),
            };
        });
        barrier.succeed(Err(error.clone()));
        error
    }

    async fn terminate_runtime(
        &self,
        barrier: &TeardownBarrier,
        failure: &str,
    ) -> Result<(), ProviderAdapterV2Error> {
        let termination = self
            .runtime()
            .and_then(|runtime| runtime.terminate_process_group());
        let Some(termination) = termination else {
            return Err(self.poison_teardown(
                barrier,
                "ACP runtime does not expose its required process-group teardown; the session is poisoned",
                None,
            ));
        };
        if let Err(error) = termination.await {
            let payload = json!({
                "_tag": "AcpProcessGroupTerminationError",
                "detail": error.detail,
                "pid": error.pid,
                "exitCode": error.exit_code,
                "cause": error.cause,
            });
            return Err(self.poison_teardown(barrier, failure, Some(payload)));
        }
        self.with_state(|state| {
            state.runtime_restart_required = true;
            state.runtime_teardown_state = AcpRuntimeTeardownState::Idle;
        });
        barrier.succeed(Ok(()));
        Ok(())
    }

    /// ACP cancel leaves native children alive; close confirms session-wide Stop.
    async fn stop_followed_session(
        self: &Arc<Self>,
        turn_input: &ProviderAdapterV2InterruptInput,
        interrupted: &AcpDeferred,
    ) -> Result<(), StepError> {
        let runtime = self.runtime().ok_or_else(no_runtime)?;
        // Interruptible, or neither this timeout nor the caller's could end a hung close.
        let closed = restore(
            interrupted,
            self.within(STOP_CONFIRM_TIMEOUT, runtime.close_session()),
        )
        .await;
        match closed {
            None => return Err(self.stopped().into()),
            Some(None) => return Err(self.interrupt_timeout(turn_input).into()),
            Some(Some(Err(error))) => {
                return Err(ProviderAdapterV2Error::Protocol {
                    driver: self.driver().to_owned(),
                    detail: "The agent refused to close its session; background work may still run"
                        .to_owned(),
                    reason: None,
                    payload: None,
                    cause: step_cause(error.into()),
                }
                .into());
            }
            Some(Some(Ok(_))) => {}
        }
        let _permit = self.runtime_callback_permit.take().await;
        // Callbacks can settle the turn while close is awaiting confirmation.
        let (context, carryover) = self.with_state(|state| {
            state.stopped_run_quarantine = true;
            state.runtime_restart_required = true;
            state.agent_work = None;
            state.agent_requests.clear();
            state.native_children.clear();
            (state.active_turn.clone(), state.carryover_subagents.clone())
        });
        self.parts.quarantine_stopped_run(self).await;
        if let Some(context) = &context {
            lock(context).interrupted = true;
        }
        self.parts.cancel_pending_runtime_requests(self, true).await;
        self.parts
            .terminalize_carryover_subagents(self, carryover)
            .await;
        if let Some(context) = &context {
            self.finalize_interrupted(context).await;
        }
        Ok(())
    }

    /// Contain orphan runtimes on Stop; session-wide teardown must not touch another active turn.
    async fn contain_orphan_runtime(self: &Arc<Self>) -> Result<(), ProviderAdapterV2Error> {
        let barrier = self.begin_hard_teardown().await;
        let _poison = self.poison_unfinished_teardown(&barrier);
        let carryover = self.with_state(|state| state.carryover_subagents.take());
        self.parts.quarantine_stopped_run(self).await;
        self.parts.cancel_pending_runtime_requests(self, true).await;
        self.parts
            .terminalize_carryover_subagents(self, carryover)
            .await;
        self.terminate_runtime(
            &barrier,
            "ACP orphan runtime process-group teardown failed; the session is poisoned",
        )
        .await
    }

    /// The `catchCause` of a hard teardown: only a panic leaves it in progress.
    fn poison_unfinished_teardown(
        self: &Arc<Self>,
        barrier: &TeardownBarrier,
    ) -> OnDrop<impl FnOnce() + Send + use<>> {
        let (session, barrier) = (Arc::clone(self), barrier.clone());
        OnDrop::new(move || {
            if !barrier.is_done() {
                session.poison_teardown(
                    &barrier,
                    "ACP hard teardown failed unexpectedly; the session is poisoned",
                    None,
                );
            }
        })
    }

    /// The first half of `interruptTurn`; `None` when nothing is left to do.
    async fn begin_interrupt(
        self: &Arc<Self>,
        turn_input: &ProviderAdapterV2InterruptInput,
        interrupted: &AcpDeferred,
    ) -> Result<Option<AcpInterruptTransition>, StepError> {
        let flavor = self.flavor();
        let requests_restart = turn_input.request_runtime_restart == Some(true);
        let context = self.active_turn();
        let active_turn_id = context
            .as_ref()
            .map(|turn| lock(turn).provider_turn_id.clone());
        let is_active = active_turn_id.as_deref() == Some(turn_input.provider_turn_id.as_str());
        let follows = self.with_state(|state| state.follows_agent_work_state);
        if follows && requests_restart && (context.is_none() || is_active) {
            self.with_state(|state| state.pending_stop_close_turn = context);
            return self
                .stop_followed_session(turn_input, interrupted)
                .await
                .map(|()| None);
        }
        // Native return can precede its callback; drain responses under the permit and check wire
        // settlement before cancel.
        let mut settled_soft_interrupt = false;
        if flavor.preserve_runtime_on_settled_interrupt
            && !requests_restart
            && is_active
            && let Some(context) = &context
        {
            let _permit = self.runtime_callback_permit.take().await;
            self.await_admitted_native_responses().await;
            let turn = lock(context);
            settled_soft_interrupt = turn.prompt_settled || turn.prompt_wire_settled.is_done();
        }
        let restart_runtime = !settled_soft_interrupt
            && (requests_restart || flavor.restart_runtime_on_every_interrupt);
        let hard_restart = restart_runtime && flavor.terminate_runtime_process_group_on_interrupt;
        let teardown_state = self.with_state(|state| state.runtime_teardown_state.clone());
        if hard_restart {
            match &teardown_state {
                AcpRuntimeTeardownState::Failed { error } => return Err(error.clone().into()),
                AcpRuntimeTeardownState::InProgress { completed } => {
                    self.host.log_info(
                        "ACP interrupt awaiting in-progress hard teardown",
                        json!({
                            "driver": self.driver(),
                            "providerTurnId": turn_input.provider_turn_id,
                        }),
                    );
                    completed.wait().await?;
                    return Ok(None);
                }
                AcpRuntimeTeardownState::Idle => {}
            }
        }
        let Some(context) = context.clone().filter(|_| is_active) else {
            let contains_orphan = context.is_none() && hard_restart && requests_restart;
            self.host.log_warning(
                if contains_orphan {
                    "ACP Stop raced a soft interrupt that cleared the turn; containing the orphan runtime"
                } else {
                    "ACP interrupt raced transport teardown or a prior Stop; treating as already interrupted"
                },
                json!({
                    "driver": self.driver(),
                    "requestedProviderTurnId": turn_input.provider_turn_id,
                    "activeProviderTurnId": active_turn_id,
                    "hardRestart": hard_restart,
                    "requestRuntimeRestart": requests_restart,
                    "teardownState": teardown_tag(&teardown_state),
                }),
            );
            if contains_orphan {
                self.contain_orphan_runtime().await?;
            }
            return Ok(None);
        };
        let teardown_barrier = if hard_restart {
            Some(self.begin_hard_teardown().await)
        } else {
            None
        };
        Ok(Some(AcpInterruptTransition {
            context,
            restart_runtime,
            teardown_barrier,
            settled_soft_interrupt,
        }))
    }

    /// `runTransition`.
    async fn run_interrupt(
        self: &Arc<Self>,
        turn_input: &ProviderAdapterV2InterruptInput,
        transition: &AcpInterruptTransition,
    ) -> Result<(), StepError> {
        let context = &transition.context;
        let settled = transition.settled_soft_interrupt;
        let barrier = transition.teardown_barrier.as_ref();
        lock(context).interrupted = true;
        if barrier.is_some() || turn_input.request_runtime_restart == Some(true) {
            self.parts.quarantine_stopped_run(self).await;
        }
        // A settled soft interrupt keeps background subagents, and with them their MCP calls.
        self.parts
            .cancel_pending_runtime_requests(self, !settled)
            .await;
        // Finalize before killing so projection catches up and concurrent interrupts see
        // activeTurn cleared.
        let finalizes = {
            let turn = lock(context);
            (barrier.is_some() || turn.prompt_settled || settled) && !turn.finalized
        };
        if finalizes {
            self.finalize_interrupted(context).await;
        }
        if let Some(barrier) = barrier {
            self.terminate_runtime(
                barrier,
                "ACP runtime process-group teardown failed; the session is poisoned",
            )
            .await?;
        } else {
            // Settled soft interrupts have no prompt to cancel; cancel could kill background
            // subagents.
            if !settled && self.parts.prompt_still_runs_after_hold(self, context).await {
                self.runtime().ok_or_else(no_runtime)?.cancel().await?;
            }
            if transition.restart_runtime && self.flavor().restart_runtime_after_interrupt {
                self.with_state(|state| state.runtime_restart_required = true);
            }
        }
        let completed = lock(context).completed.clone();
        // The turn stays open: the agent may still be working, and the user decides whether to
        // Force stop it.
        self.within(STOP_CONFIRM_TIMEOUT, completed.wait())
            .await
            .ok_or_else(|| self.interrupt_timeout(turn_input).into())
    }

    async fn interrupt_steps(
        self: &Arc<Self>,
        turn_input: &ProviderAdapterV2InterruptInput,
        interrupted: &AcpDeferred,
    ) -> Result<(), StepError> {
        let transition = self.begin_interrupt(turn_input, interrupted).await;
        self.with_state(|state| state.pending_stop_close_turn = None);
        let Some(transition) = transition? else {
            return Ok(());
        };
        let run = self.run_interrupt(turn_input, &transition);
        match &transition.teardown_barrier {
            Some(barrier) => {
                let _poison = self.poison_unfinished_teardown(barrier);
                run.await
            }
            None => restore(interrupted, run)
                .await
                .unwrap_or_else(|| Err(self.stopped().into())),
        }
    }

    /// Stands for an interruption, which no caller is left to read.
    fn stopped(&self) -> ProviderAdapterV2Error {
        ProviderAdapterV2Error::SessionStopped {
            driver: self.driver().to_owned(),
        }
    }

    /// Stop's caller times out on this call. The transition runs in its own fiber so a stalled
    /// hard teardown keeps its state and permit without holding the caller.
    pub async fn interrupt_turn(
        self: &Arc<Self>,
        turn_input: ProviderAdapterV2InterruptInput,
    ) -> Result<(), ProviderAdapterV2Error> {
        let permit = self.runtime_transition_permit.take().await;
        let driver = self.driver().to_owned();
        let provider_thread_id = id_of(&turn_input.provider_thread);
        let provider_turn_id = turn_input.provider_turn_id.clone();
        let interrupt_error = |cause| ProviderAdapterV2Error::Interrupt {
            driver,
            provider_thread_id,
            provider_turn_id,
            cause,
        };
        let interrupted = AcpDeferred::new();
        let (answer, answered) = oneshot::channel();
        let (session, stop) = (Arc::clone(self), interrupted.clone());
        let _fiber = self.session_scope.fork_uninterruptible_in(async move {
            let outcome = session.interrupt_steps(&turn_input, &stop).await;
            drop(permit);
            let _ = answer.send(outcome);
        });
        let _interrupts = OnDrop::new(move || {
            interrupted.succeed(());
        });
        match answered.await {
            Ok(outcome) => {
                outcome.map_err(
                    |cause| match cause.downcast_ref::<ProviderAdapterV2Error>() {
                        Some(timeout @ ProviderAdapterV2Error::InterruptTimeout { .. }) => {
                            timeout.clone()
                        }
                        _ => interrupt_error(step_cause(cause)),
                    },
                )
            }
            // The scope closed before the fiber ran, or it panicked.
            Err(_) => Err(interrupt_error(None)),
        }
    }

    async fn respond_steps(
        self: &Arc<Self>,
        request_input: &ProviderAdapterV2RuntimeRequestResponseInput,
    ) -> Result<(), StepError> {
        let request_id = &request_input.request_id;
        self.await_runtime_teardown().await?;
        let pending = self.with_state(|state| {
            state
                .pending_runtime_requests
                .get(request_id)
                .filter(|pending| pending.generation == state.runtime_callback_generation)
                .cloned()
        });
        let fail = |detail: String| StepError::from(self.protocol_error(detail, None, None));
        let Some(pending) = pending else {
            return Err(fail(format!("No pending ACP runtime request {request_id}")));
        };
        let settled = match &pending.kind {
            PendingRuntimeRequestKind::UserInput { answers } => {
                let given: Option<Map<String, Value>> = request_input
                    .answers
                    .as_ref()
                    .and_then(Value::as_object)
                    .cloned();
                answers.succeed(given)
            }
            PendingRuntimeRequestKind::Approval { decision } => {
                let Some(given) = request_input.decision else {
                    return Err(fail(format!(
                        "ACP approval request {request_id} requires a decision"
                    )));
                };
                decision.succeed(given)
            }
        };
        if !settled {
            return Err(fail(format!(
                "ACP runtime request {request_id} was already resolved"
            )));
        }
        let acknowledgement = pending.native_response_acknowledgement;
        self.await_native_response_acknowledgements(vec![(
            Some(pending.transport_request_id),
            acknowledgement.clone(),
        )])
        .await;
        Ok(acknowledgement.wait().await?)
    }

    pub async fn respond_to_runtime_request(
        self: &Arc<Self>,
        request_input: ProviderAdapterV2RuntimeRequestResponseInput,
    ) -> Result<(), ProviderAdapterV2Error> {
        let permit = self.runtime_transition_permit.take().await;
        let session = Arc::clone(self);
        let request_id = request_input.request_id.clone();
        // Its own task: from here on the caller cannot interrupt it.
        let responded = tokio::spawn(async move {
            let _permit = permit;
            session.respond_steps(&request_input).await
        })
        .await;
        match responded {
            Ok(Ok(())) => Ok(()),
            failed => Err(ProviderAdapterV2Error::RuntimeRequestResponse {
                driver: self.driver().to_owned(),
                request_id,
                cause: match failed {
                    Ok(Err(error)) => step_cause(error),
                    Err(error) => step_cause(error.into()),
                    Ok(Ok(())) => None,
                },
            }),
        }
    }

    fn negotiated(&self, thread_capability: &str) -> bool {
        self.started
            .get()
            .is_some_and(|started| started.capabilities["threads"][thread_capability] == true)
    }

    /// Makes a session opened outside a turn the active one; its next turn configures it.
    fn adopt_unconfigured_session(&self, setup: AcpSessionRuntimeStartResult) {
        self.with_state(|state| {
            state.active_session_id = Some(setup.session_id.clone());
            state.active_selection = None;
            state.active_interaction_mode = None;
        });
        self.set_active_session_setup(setup);
    }

    async fn load_snapshot(
        &self,
        thread_id: Option<&str>,
        session_id: &str,
    ) -> Result<(), StepError> {
        if !self.negotiated("canReadThreadSnapshot") {
            return Err(self
                .protocol_error(
                    "ACP driver does not support session/load snapshots".to_owned(),
                    None,
                    None,
                )
                .into());
        }
        self.with_state(|state| state.snapshot = empty_snapshot_state());
        let mcp_context = self
            .prepare_terminal_environment(thread_id, Some(session_id))
            .await;
        let runtime = self.runtime().ok_or_else(no_runtime)?;
        self.with_state(|state| state.loading_session_id = Some(session_id.to_owned()));
        let failed = OnDrop::new(|| self.with_state(|state| state.loading_session_id = None));
        let activated = runtime
            .load_session(session_id, activation_options(&mcp_context))
            .await?;
        failed.disarm();
        self.remember_terminal_environment(thread_id, &activated.session_id)
            .await;
        self.with_state(|state| state.loading_session_id = None);
        self.adopt_unconfigured_session(activated);
        Ok(())
    }

    /// The transcript and its reasoning ids, both in transcript order.
    fn snapshot_messages(&self) -> (Vec<Value>, Vec<String>) {
        self.with_state(|state| {
            let snapshot = &state.snapshot;
            let ordered: Vec<&Value> = snapshot
                .order
                .iter()
                .filter_map(|key| snapshot.messages.get(key))
                .collect();
            let position = |id: &str| {
                ordered
                    .iter()
                    .position(|message| message["id"].as_str() == Some(id))
                    .unwrap_or(usize::MAX)
            };
            let mut reasoning_ids: Vec<String> = snapshot.reasoning_ids.iter().cloned().collect();
            reasoning_ids.sort_by_cached_key(|id| (position(id), id.clone()));
            let messages = ordered
                .iter()
                .filter(|message| {
                    !js_trim(message["text"].as_str().unwrap_or_default()).is_empty()
                        || message["attachments"]
                            .as_array()
                            .is_some_and(|attachments| !attachments.is_empty())
                })
                .map(|message| (*message).clone())
                .collect();
            (messages, reasoning_ids)
        })
    }

    async fn read_thread_snapshot_steps(
        self: &Arc<Self>,
        thread: &Value,
    ) -> Result<ProviderAdapterV2ThreadSnapshot, StepError> {
        let _permit = self.runtime_transition_permit.take().await;
        self.await_runtime_teardown().await?;
        self.use_provider_thread_identity(thread);
        let thread_id = app_thread_id(thread);
        self.parts
            .restart_runtime_after_teardown_if_required(self, thread_id)
            .await?;
        let session_id = native_thread_id(self.driver(), thread)?;
        let active =
            self.with_state(|state| state.active_session_id.as_deref() == Some(&session_id));
        if !active {
            self.load_snapshot(thread_id, &session_id).await?;
        }
        let (messages, reasoning_message_ids) = self.snapshot_messages();
        Ok(ProviderAdapterV2ThreadSnapshot {
            provider_thread: idle_thread(
                thread,
                json!({
                    "providerSessionId": self.input.provider_session_id,
                    "status": "idle",
                    "updatedAt": self.now(),
                }),
            ),
            // Imports read only the transcript; turns reach orchestration as events.
            messages,
            reasoning_message_ids: Some(reasoning_message_ids),
            runtime_requests: Vec::new(),
            provider_payload: Some(json!({ "protocol": ACP_PROTOCOL, "sessionId": session_id })),
        })
    }

    pub async fn read_thread_snapshot(
        self: &Arc<Self>,
        snapshot_input: &ProviderAdapterV2ReadThreadSnapshotInput,
    ) -> Result<ProviderAdapterV2ThreadSnapshot, ProviderAdapterV2Error> {
        let thread = &snapshot_input.provider_thread;
        self.read_thread_snapshot_steps(thread)
            .await
            .map_err(|error| ProviderAdapterV2Error::ReadThreadSnapshot {
                driver: self.driver().to_owned(),
                provider_thread_id: id_of(thread),
                cause: step_cause(error),
            })
    }

    async fn rollback_thread_steps(
        self: &Arc<Self>,
        thread: &Value,
    ) -> Result<ProviderAdapterV2ThreadSnapshot, StepError> {
        let _permit = self.runtime_transition_permit.take().await;
        if let Some(turn) = self.active_turn() {
            let provider_turn_id = lock(&turn).provider_turn_id.clone();
            return Err(self
                .protocol_error(
                    format!(
                        "Cannot roll back ACP provider thread {} while turn {provider_turn_id} is active",
                        id_of(thread)
                    ),
                    None,
                    None,
                )
                .into());
        }
        self.await_runtime_teardown().await?;
        self.with_state(|state| state.item_identity_version = Some(2));
        let thread_id = app_thread_id(thread);
        self.prepare_terminal_environment(thread_id, None).await;
        let replacement = match self.replace_native_session(thread_id).await {
            Ok(replacement) => replacement,
            Err(_) => self.replace_native_session(thread_id).await?,
        };
        let native_metadata = idle_thread(
            Some(&thread["nativeMetadata"])
                .filter(|metadata| metadata.is_object())
                .unwrap_or(&json!({})),
            json!({ "itemIdentityVersion": 2 }),
        );
        Ok(ProviderAdapterV2ThreadSnapshot {
            provider_thread: idle_thread(
                thread,
                json!({
                    "nativeThreadRef": {
                        "driver": self.driver(),
                        "nativeId": replacement.session_id,
                        "strength": "strong",
                    },
                    "nativeConversationHeadRef": null,
                    "nativeMetadata": native_metadata,
                    "status": "idle",
                    "updatedAt": self.now(),
                }),
            ),
            messages: Vec::new(),
            reasoning_message_ids: None,
            runtime_requests: Vec::new(),
            provider_payload: None,
        })
    }

    pub async fn rollback_thread(
        self: &Arc<Self>,
        rollback_input: &ProviderAdapterV2RollbackThreadInput,
    ) -> Result<ProviderAdapterV2ThreadSnapshot, ProviderAdapterV2Error> {
        let thread = &rollback_input.provider_thread;
        self.rollback_thread_steps(thread).await.map_err(|error| {
            let (ProviderAdapterV2RollbackTarget::ThreadStart { checkpoint_id, .. }
            | ProviderAdapterV2RollbackTarget::ProviderTurn { checkpoint_id, .. }) =
                &rollback_input.target;
            ProviderAdapterV2Error::RollbackThread {
                driver: self.driver().to_owned(),
                provider_thread_id: id_of(thread),
                checkpoint_id: Some(checkpoint_id.clone()),
                cause: step_cause(error),
            }
        })
    }

    async fn fork_thread_steps(
        self: &Arc<Self>,
        fork_input: &ProviderAdapterV2ForkThreadInput,
    ) -> Result<Value, StepError> {
        let _permit = self.runtime_transition_permit.take().await;
        self.await_runtime_teardown().await?;
        let source = &fork_input.source_provider_thread;
        self.use_provider_thread_identity(source);
        self.parts
            .restart_runtime_after_teardown_if_required(self, app_thread_id(source))
            .await?;
        let fail =
            |detail: &str| StepError::from(self.protocol_error(detail.to_owned(), None, None));
        if !self.negotiated("canForkThread") {
            return Err(fail("ACP driver did not negotiate session/fork"));
        }
        let fork_meta = match fork_from_turn_meta_for(
            self.driver(),
            self.flavor().fork_from_turn.as_ref(),
            self.negotiated("canForkFromTurn"),
            fork_input,
        ) {
            AcpForkFromTurnMeta::Head => None,
            AcpForkFromTurnMeta::Turn(meta) => Some(meta),
            AcpForkFromTurnMeta::Unavailable => {
                return Err(fail(
                    "ACP session/fork can only fork the current session head",
                ));
            }
        };
        let source_session_id = native_thread_id(self.driver(), source)?;
        let target = fork_input.target_thread_id.as_str();
        let mcp_context = self.prepare_terminal_environment(Some(target), None).await;
        let runtime: AcpRuntimeRef = self.runtime().ok_or_else(no_runtime)?;
        let forked = runtime
            .fork_session(
                &source_session_id,
                activation_options(&mcp_context),
                fork_meta,
            )
            .await?;
        let session_id = forked.session_id.clone();
        self.remember_terminal_environment(Some(target), &session_id)
            .await;
        self.adopt_unconfigured_session(forked);
        self.with_state(|state| state.item_identity_version = Some(2));
        let mut forked_from = json!({ "providerThreadId": source["id"] });
        if let Some(provider_turn_id) = &fork_input.provider_turn_id {
            forked_from["providerTurnId"] = json!(provider_turn_id);
        }
        let provider_thread = self.make_thread(
            &session_id,
            target,
            Some(2),
            fork_input.owner_node_id.as_deref(),
            Some(forked_from),
        );
        self.with_state(|state| {
            state
                .provider_thread_by_native_session_id
                .insert(session_id, provider_thread.clone());
        });
        Ok(provider_thread)
    }

    pub async fn fork_thread(
        self: &Arc<Self>,
        fork_input: &ProviderAdapterV2ForkThreadInput,
    ) -> Result<Value, ProviderAdapterV2Error> {
        self.fork_thread_steps(fork_input).await.map_err(|error| {
            ProviderAdapterV2Error::ForkThread {
                driver: self.driver().to_owned(),
                provider_thread_id: id_of(&fork_input.source_provider_thread),
                cause: step_cause(error),
            }
        })
    }
}

/// A TypeScript getter that reads a live value, for a trait that returns a reference: every new
/// value is appended and stays until the session ends.
pub struct LiveValue<T>(OnceLock<Box<LiveEntry<T>>>);

struct LiveEntry<T> {
    value: T,
    next: LiveValue<T>,
}

impl<T: Clone + PartialEq> LiveValue<T> {
    #[allow(clippy::new_without_default)]
    pub const fn new() -> Self {
        Self(OnceLock::new())
    }

    pub fn read(&self, current: &T) -> &T {
        let mut slot = self;
        loop {
            let entry = slot.0.get_or_init(|| {
                Box::new(LiveEntry {
                    value: current.clone(),
                    next: Self::new(),
                })
            });
            if entry.next.0.get().is_none() && entry.value == *current {
                return &entry.value;
            }
            slot = &entry.next;
        }
    }
}

/// `sessionRuntime`. TypeScript's caller closes the session's scope; here `close` does, or else
/// dropping this.
pub struct AcpSessionRuntime {
    session: Arc<AcpSession>,
    events: Option<Arc<AsyncMutex<mpsc::UnboundedReceiver<ProviderAdapterV2Event>>>>,
    provider_session: LiveValue<Value>,
    shared_process_key: LiveValue<String>,
}

impl AcpSessionRuntime {
    /// `session` has started and has its finalizer.
    pub fn new(session: Arc<AcpSession>) -> Self {
        Self {
            events: session
                .take_events()
                .map(|events| Arc::new(AsyncMutex::new(events))),
            session,
            provider_session: LiveValue::new(),
            shared_process_key: LiveValue::new(),
        }
    }

    fn run<T, F>(&self, step: impl FnOnce(Arc<AcpSession>) -> F) -> BoxFuture<'static, T>
    where
        F: Future<Output = T> + Send + 'static,
    {
        Box::pin(step(Arc::clone(&self.session)))
    }

    /// Read live: a restart with other launch arguments moves the session to another process.
    fn live_shared_process_key(&self) -> Option<String> {
        self.session.shared_processes.as_ref()?;
        let runtime = self.session.with_state(|state| {
            state
                .runtime
                .clone()
                .filter(|_| state.runtime_scope.is_some())
        })?;
        runtime.shared_process_key()
    }
}

impl Drop for AcpSessionRuntime {
    fn drop(&mut self) {
        let scope = self.session.session_scope.clone();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move { scope.close().await });
        }
    }
}

impl ProviderAdapterV2SessionRuntime for AcpSessionRuntime {
    fn instance_id(&self) -> &str {
        &self.session.options.instance_id
    }

    fn driver(&self) -> &str {
        self.session.driver()
    }

    fn provider_session_id(&self) -> &str {
        &self.session.input.provider_session_id
    }

    fn provider_session(&self) -> OrchestrationV2ProviderSession {
        self.session
            .with_state(|state| state.provider_session.clone())
            .unwrap_or_default()
    }

    fn can_resume_after_restart(&self) -> Option<bool> {
        self.session
            .started
            .get()
            .map(|started| started.can_load_session || started.can_resume_session)
    }

    fn shared_process_key(&self) -> Option<&str> {
        let key = self.live_shared_process_key()?;
        Some(self.shared_process_key.read(&key))
    }

    fn will_share_process_with(&self, cwd: &str) -> Option<bool> {
        let shared_processes = self.session.shared_processes.as_ref()?;
        Some(
            self.live_shared_process_key()
                .is_some_and(|key| shared_processes.can_join(&key, cwd)),
        )
    }

    fn close(&self) -> Option<BoxFuture<'static, ()>> {
        let scope = self.session.session_scope.clone();
        Some(Box::pin(async move { scope.close().await }))
    }

    fn events(&self) -> ProviderAdapterV2EventStream {
        let Some(events) = self.events.clone() else {
            return Box::pin(stream::pending());
        };
        Box::pin(stream::unfold(events, |events| async move {
            let event = events.lock().await.recv().await?;
            Some((Ok(event), events))
        }))
    }

    fn has_pending_background_work(&self) -> Option<BoxFuture<'static, bool>> {
        self.session
            .can_report_background_work()
            .then(|| self.run(|session| async move { session.has_pending_background_work() }))
    }

    fn get_model_context_window(
        &self,
        model_selection: &ModelSelection,
        _cwd: Option<&str>,
    ) -> Option<u64> {
        let read = self.session.flavor().get_model_context_window.as_ref()?;
        let setup = self
            .session
            .with_state(|state| state.active_session_setup.clone())?;
        read(model_selection, &setup)
    }

    fn ensure_thread(
        &self,
        input: ProviderAdapterV2EnsureThreadInput,
    ) -> BoxFuture<'static, Result<OrchestrationV2ProviderThread, ProviderAdapterV2Error>> {
        self.run(|session| async move { session.ensure_thread(&input).await })
    }

    fn resume_thread(
        &self,
        input: ProviderAdapterV2ResumeThreadInput,
    ) -> BoxFuture<'static, Result<OrchestrationV2ProviderThread, ProviderAdapterV2Error>> {
        self.run(|session| async move { session.resume_thread(&input).await })
    }

    fn start_turn(
        &self,
        input: ProviderAdapterV2TurnInput,
    ) -> BoxFuture<'static, Result<(), ProviderAdapterV2Error>> {
        self.run(|session| async move { session.start_turn(&input).await })
    }

    fn compact_thread(
        &self,
        mut input: ProviderAdapterV2TurnInput,
    ) -> Option<BoxFuture<'static, Result<(), ProviderAdapterV2Error>>> {
        self.session.compacts_context().then(|| {
            "/compact".clone_into(&mut input.message.text);
            self.start_turn(input)
        })
    }

    fn steer_turn(
        &self,
        input: ProviderAdapterV2SteerInput,
    ) -> BoxFuture<'static, Result<(), ProviderAdapterV2Error>> {
        self.run(|session| async move { session.steer_turn(&input).await })
    }

    fn await_background_tasks(
        &self,
        input: ProviderAdapterV2AwaitBackgroundTasksInput,
    ) -> Option<
        BoxFuture<
            'static,
            Result<ProviderAdapterV2AwaitBackgroundTasksResult, ProviderAdapterV2Error>,
        >,
    > {
        self.session.flavor().tool_outlives_prompt.as_ref()?;
        Some(self.run(|session| async move { Ok(session.await_background_tasks(&input)) }))
    }

    fn interrupt_turn(
        &self,
        input: ProviderAdapterV2InterruptInput,
    ) -> BoxFuture<'static, Result<(), ProviderAdapterV2Error>> {
        self.run(|session| async move { session.interrupt_turn(input).await })
    }

    fn respond_to_runtime_request(
        &self,
        input: ProviderAdapterV2RuntimeRequestResponseInput,
    ) -> BoxFuture<'static, Result<(), ProviderAdapterV2Error>> {
        self.run(|session| async move { session.respond_to_runtime_request(input).await })
    }

    fn read_thread_snapshot(
        &self,
        input: ProviderAdapterV2ReadThreadSnapshotInput,
    ) -> BoxFuture<'static, Result<ProviderAdapterV2ThreadSnapshot, ProviderAdapterV2Error>> {
        self.run(|session| async move { session.read_thread_snapshot(&input).await })
    }

    fn rollback_thread(
        &self,
        input: ProviderAdapterV2RollbackThreadInput,
    ) -> BoxFuture<'static, Result<ProviderAdapterV2ThreadSnapshot, ProviderAdapterV2Error>> {
        self.run(|session| async move { session.rollback_thread(&input).await })
    }

    fn fork_thread(
        &self,
        input: ProviderAdapterV2ForkThreadInput,
    ) -> BoxFuture<'static, Result<OrchestrationV2ProviderThread, ProviderAdapterV2Error>> {
        self.run(|session| async move { session.fork_thread(&input).await })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use futures::StreamExt;
    use pretty_assertions::assert_eq;

    use super::super::acp_completed_turn_should_terminalize_tool::AcpCarryoverSubagents;
    use super::super::acp_model_selection_error::{
        AcpCancelAfterPromptStarts, AcpForkFromTurn, AcpSteering,
    };
    use super::super::acp_runtime::AcpSharedProcessPool;
    use super::super::acp_session::{AcpSessionFlavor, AcpSessionState, AcpStartedSession};
    use super::super::acp_session_parts::{AcpActivateSessionError, AcpSessionConfigureError};
    use super::super::acp_session_scope::AcpScope;
    use super::super::acp_session_test_support::{
        RecordingRuntime, TestSession, subagent, turn, turn_input,
    };
    use super::super::node_status::AcpTurnTool;
    use super::super::prompt_inactivity_paused::acp_error_value;
    use super::*;
    use crate::acp_tool_call::{AcpToolCallState, AcpToolCallStatus};
    use crate::server_acp_session_runtime::AcpProcessGroupTerminationError;

    type Replacement = Result<AcpSessionRuntimeStartResult, AcpError>;
    type Restarted = Result<bool, AcpError>;
    type Terminated = Option<Result<(), AcpProcessGroupTerminationError>>;
    type Closed = Result<Value, AcpError>;

    struct Fixture {
        test: TestSession,
        runtime: Arc<RecordingRuntime>,
    }

    fn setup(session_id: &str) -> AcpSessionRuntimeStartResult {
        AcpSessionRuntimeStartResult {
            session_id: session_id.to_owned(),
            initialize_result: json!({
                "protocolVersion": 2,
                "agentCapabilities": { "sessionCapabilities": { "close": {} } },
            }),
            session_setup_result: json!({}),
        }
    }

    async fn ready_with(
        configure: impl FnOnce(&mut AcpSessionFlavor),
        continues: bool,
        capabilities: Value,
        steers_with_prompt: bool,
    ) -> Fixture {
        let test = TestSession::open_with(configure, |input| {
            if continues {
                input.options.continuation_requests =
                    Some(Arc::new(|_| Box::pin(std::future::ready(()))));
            }
        })
        .await;
        let runtime = Arc::new(RecordingRuntime::default());
        test.session.with_state(|state| {
            state.runtime = Some(runtime.clone());
            state.active_session_id = Some("root".to_owned());
        });
        let _ = test.session.started.set(AcpStartedSession {
            started: setup("root"),
            steers_with_prompt,
            capabilities,
            can_load_session: false,
            can_resume_session: true,
            supports_image_prompts: false,
        });
        Fixture { test, runtime }
    }

    async fn ready(configure: impl FnOnce(&mut AcpSessionFlavor)) -> Fixture {
        ready_with(configure, false, json!({}), false).await
    }

    impl Fixture {
        fn session(&self) -> &Arc<AcpSession> {
            &self.test.session
        }

        fn state<R>(&self, step: impl FnOnce(&mut AcpSessionState) -> R) -> R {
            self.session().with_state(step)
        }

        fn attach(&self) -> AcpTurnRef {
            let context = turn();
            self.state(|state| state.active_turn = Some(Arc::clone(&context)));
            context
        }

        fn queue_restart(&self) {
            self.test
                .parts
                .queue::<Restarted>("restart_runtime_after_teardown_if_required", Ok(false));
        }

        fn protocol(&self, detail: &str) -> String {
            self.session()
                .protocol_error(detail.to_owned(), None, None)
                .to_string()
        }

        fn protocol_cause(&self, detail: &str) -> Option<Box<Value>> {
            let error = self.session().protocol_error(detail.to_owned(), None, None);
            Some(Box::new(error.to_cause()))
        }

        fn logs(&self) -> Vec<String> {
            lock(&self.test.host.logs).clone()
        }
    }

    fn thread() -> Value {
        json!({
            "id": "provider-thread",
            "appThreadId": "thread",
            "nativeThreadRef": { "nativeId": "root" },
            "nativeMetadata": { "itemIdentityVersion": 2 },
            "status": "active",
        })
    }

    fn refused() -> AcpError {
        AcpError::invalid_params("no")
    }

    fn tool(status: AcpToolCallStatus) -> AcpTurnTool {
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
        }
    }

    #[tokio::test]
    async fn background_work_is_reported_only_with_a_continuation() {
        let flags: [(bool, Option<AcpNegotiatedFlag>, bool, bool); 6] = [
            (true, None, true, true),
            (true, None, false, false),
            (false, None, true, false),
            (false, Some(AcpNegotiatedFlag::Fixed(true)), true, true),
            (false, Some(AcpNegotiatedFlag::Fixed(false)), true, false),
            (
                false,
                Some(AcpNegotiatedFlag::Negotiated(Arc::new(|_| false))),
                true,
                true,
            ),
        ];
        for (follows, post_settle, continues, expected) in flags {
            let fixture = ready_with(
                |flavor| {
                    flavor.follow_agent_work_state = follows;
                    flavor.enable_post_settle_continuation = post_settle;
                },
                continues,
                json!({}),
                false,
            )
            .await;
            assert_eq!(fixture.session().can_report_background_work(), expected);
            let runtime = AcpSessionRuntime::new(Arc::clone(fixture.session()));
            assert_eq!(runtime.has_pending_background_work().is_some(), expected);
        }
    }

    #[tokio::test]
    async fn each_kind_of_background_work_counts() {
        let pending = async |adjust: fn(&mut AcpSessionState)| {
            let fixture = ready_with(
                |flavor| flavor.follow_agent_work_state = true,
                true,
                json!({}),
                false,
            )
            .await;
            fixture.test.parts.queue("has_working_descendant", false);
            fixture.state(|state| {
                state.post_settle_continuation_enabled = true;
                adjust(state);
            });
            fixture.session().has_pending_background_work()
        };
        assert!(!pending(|_| {}).await);
        let kinds: [fn(&mut AcpSessionState); 9] = [
            |state| {
                state.follows_agent_work_state = true;
                state.agent_work = Some(json!({ "state": "running" }));
            },
            |state| {
                state.follows_agent_work_state = true;
                state.agent_work = Some(json!({ "state": "requires_action" }));
            },
            |state| {
                state.follows_agent_work_state = true;
                state.agent_requests.insert(1);
            },
            |state| state.wake_buffer.push(json!({})),
            |state| {
                state
                    .mid_turn_unreported_completed_task_ids
                    .insert("task".to_owned());
            },
            |state| state.continuation_requested = true,
            |state| {
                state.running_background_task_ids.insert("task".to_owned());
            },
            |state| {
                let context = turn();
                lock(&context)
                    .subagents
                    .insert("task".to_owned(), subagent());
                state.active_turn = Some(context);
            },
            |state| {
                state.carryover_subagents = Some(AcpCarryoverSubagents {
                    session_id: "root".to_owned(),
                    projects_late_terminals: false,
                    subagents: vec![subagent()],
                });
            },
        ];
        for kind in kinds {
            assert!(pending(kind).await);
        }
        assert!(
            !pending(|state| {
                state.post_settle_continuation_enabled = false;
                state.wake_buffer.push(json!({}));
            })
            .await
        );
        assert!(!pending(|state| state.agent_work = Some(json!({ "state": "running" }))).await);
    }

    #[tokio::test]
    async fn a_working_descendant_is_background_work() {
        let fixture = ready_with(
            |flavor| flavor.follow_agent_work_state = true,
            true,
            json!({}),
            false,
        )
        .await;
        fixture.state(|state| state.follows_agent_work_state = true);
        fixture.test.parts.queue("has_working_descendant", true);
        assert!(fixture.session().has_pending_background_work());
    }

    fn ensure_input(force: bool) -> ProviderAdapterV2EnsureThreadInput {
        let input = turn_input();
        ProviderAdapterV2EnsureThreadInput {
            thread_id: "thread".to_owned(),
            title: None,
            model_selection: input.model_selection,
            runtime_policy: input.runtime_policy,
            provider_session_id: None,
            existing_provider_thread: Some(json!({ "id": "existing" })),
            force_new_native_thread: force.then_some(true),
        }
    }

    #[tokio::test]
    async fn ensures_a_thread_of_the_active_session() {
        let fixture = ready(|_| {}).await;
        let ensured = fixture
            .session()
            .ensure_thread(&ensure_input(false))
            .await
            .unwrap();
        assert_eq!(ensured["id"], "provider-thread:root");
        assert_eq!(ensured["appThreadId"], "thread");
        assert_eq!(ensured["providerSessionId"], "provider-session");
        fixture.state(|state| {
            assert_eq!(state.provider_thread_by_native_session_id["root"], ensured);
            state.active_session_id = None;
        });
        let session = fixture.session();
        assert_eq!(
            session
                .ensure_thread_steps(&ensure_input(false))
                .await
                .unwrap_err()
                .to_string(),
            fixture.protocol("ACP runtime did not produce a session id")
        );
        assert_eq!(
            session.ensure_thread(&ensure_input(false)).await,
            Err(ProviderAdapterV2Error::EnsureThread {
                driver: "test".to_owned(),
                thread_id: "thread".to_owned(),
                cause: fixture.protocol_cause("ACP runtime did not produce a session id"),
            })
        );
    }

    #[tokio::test]
    async fn a_forced_thread_replaces_the_native_session() {
        let fixture = ready(|_| {}).await;
        let parts = &fixture.test.parts;
        parts.queue::<Replacement>("start_replacement_acp_runtime", Ok(setup("root")));
        let ensured = fixture
            .session()
            .ensure_thread(&ensure_input(true))
            .await
            .unwrap();
        assert_eq!(ensured["id"], "existing");
        assert_eq!(
            ensured["nativeMetadata"],
            json!({ "itemIdentityVersion": 2 })
        );

        fixture.state(|state| state.item_identity_version = None);
        parts.queue::<Replacement>("start_replacement_acp_runtime", Err(refused()));
        assert!(
            fixture
                .session()
                .ensure_thread(&ensure_input(true))
                .await
                .is_err()
        );
        assert_eq!(fixture.state(|state| state.item_identity_version), None);

        fixture.attach();
        assert_eq!(
            fixture
                .session()
                .ensure_thread_steps(&ensure_input(true))
                .await
                .unwrap_err()
                .to_string(),
            fixture
                .protocol("Cannot replace ACP session while a turn or background work is active")
        );
    }

    fn resume_input(thread: Value) -> ProviderAdapterV2ResumeThreadInput {
        serde_json::from_value(json!({ "providerThread": thread })).unwrap()
    }

    #[tokio::test]
    async fn resumes_the_active_session_without_loading_it() {
        let fixture = ready(|_| {}).await;
        fixture.queue_restart();
        let resumed = fixture
            .session()
            .resume_thread(&resume_input(thread()))
            .await
            .unwrap();
        assert_eq!(
            resumed,
            json!({
                "id": "provider-thread",
                "appThreadId": "thread",
                "nativeThreadRef": { "nativeId": "root" },
                "nativeMetadata": { "itemIdentityVersion": 2 },
                "status": "idle",
                "providerSessionId": "provider-session",
                "updatedAt": "1970-01-01T00:00:00.000Z",
            })
        );
        assert_eq!(fixture.state(|state| state.item_identity_version), Some(2));
    }

    #[tokio::test]
    async fn resumes_another_session_or_restores_the_identity() {
        let fixture = ready(|_| {}).await;
        let parts = &fixture.test.parts;
        fixture.state(|state| {
            state.active_session_id = Some("other".to_owned());
            state.snapshot.order.push("old".to_owned());
        });
        fixture.queue_restart();
        parts.queue::<Result<AcpSessionRuntimeStartResult, AcpActivateSessionError>>(
            "activate_session",
            Err(refused().into()),
        );
        let input = resume_input(thread());
        assert_eq!(
            fixture.session().resume_thread(&input).await,
            Err(ProviderAdapterV2Error::ResumeThread {
                driver: "test".to_owned(),
                provider_session_id: "provider-session".to_owned(),
                provider_thread_id: "provider-thread".to_owned(),
                cause: Some(Box::new(acp_error_value(&refused()))),
            })
        );
        assert_eq!(fixture.state(|state| state.item_identity_version), None);

        fixture.queue_restart();
        parts.queue::<Result<AcpSessionRuntimeStartResult, AcpActivateSessionError>>(
            "activate_session",
            Ok(setup("root")),
        );
        parts.queue::<Result<(), AcpSessionConfigureError>>("configure_session", Ok(()));
        fixture.session().resume_thread(&input).await.unwrap();
        fixture.state(|state| {
            assert_eq!(state.active_session_id.as_deref(), Some("root"));
            assert!(state.snapshot.order.is_empty() && state.active_session_setup.is_some());
            assert_eq!(state.active_selection.as_ref().unwrap().model, "model");
        });
    }

    #[tokio::test]
    async fn an_unusable_history_does_not_resume() {
        let fixture = ready(|_| {}).await;
        let mut broken = thread();
        broken["status"] = json!("error");
        assert_eq!(
            fixture
                .session()
                .resume_thread_steps(&resume_input(broken))
                .await
                .unwrap_err()
                .to_string(),
            fixture.protocol("The native session history is unusable.")
        );
    }

    fn steer(text: &str, attachments: &Value) -> ProviderAdapterV2SteerInput {
        let mut message = json!(turn_input().message);
        message["text"] = json!(text);
        message["attachments"] = attachments.clone();
        serde_json::from_value(json!({
            "threadId": "thread",
            "runId": "run",
            "providerThread": { "id": "provider-thread" },
            "providerTurnId": "provider-turn",
            "message": message,
            "appContext": [{ "key": "note", "text": "N", "trusted": true }],
        }))
        .unwrap()
    }

    type SentSteers = Arc<std::sync::Mutex<Vec<(String, String)>>>;

    fn steering(flavor: &mut AcpSessionFlavor, steer_id: Option<&'static str>) -> SentSteers {
        let sent = SentSteers::default();
        let record = Arc::clone(&sent);
        flavor.steering = Some(AcpSteering {
            send: Arc::new(move |input| {
                lock(&record).push((input.session_id, input.text));
                Box::pin(std::future::ready(Ok(steer_id.map(str::to_owned))))
            }),
            injected_steer_id: None,
        });
        sent
    }

    async fn steering_fixture(steer_id: Option<&'static str>) -> (Fixture, SentSteers) {
        let mut sent = SentSteers::default();
        let fixture = ready(|flavor| sent = steering(flavor, steer_id)).await;
        for _ in 0..2 {
            fixture
                .test
                .parts
                .queue::<Result<Vec<Value>, ProviderAdapterV2Error>>(
                    "image_attachment_blocks",
                    Ok(vec![]),
                );
        }
        (fixture, sent)
    }

    #[tokio::test]
    async fn steers_with_the_unsent_notes() {
        let (fixture, sent) = steering_fixture(None).await;
        let context = fixture.attach();
        let session = fixture.session();
        assert_eq!(session.steer_turn(&steer("More", &json!([]))).await, Ok(()));
        assert_eq!(session.steer_turn(&steer("", &json!([]))).await, Ok(()));
        assert_eq!(
            *lock(&sent),
            [
                ("root".to_owned(), "<note>N</note>\n\nMore".to_owned()),
                ("root".to_owned(), String::new()),
            ]
        );
        assert!(
            fixture
                .test
                .parts
                .calls()
                .contains(&"commit_acp_app_context")
        );
        assert_eq!(
            lock(&context).app_context_offered.as_ref().unwrap()["note"],
            "N"
        );

        let (fixture, sent) = steering_fixture(None).await;
        fixture.attach();
        fixture
            .session()
            .steer_turn(&steer("", &json!([])))
            .await
            .unwrap();
        assert_eq!(lock(&sent)[0].1, "<note>N</note>");
    }

    #[tokio::test]
    async fn a_steer_counts_once_the_agent_read_it() {
        let start = |fixture: &Fixture| {
            let session = Arc::clone(fixture.session());
            tokio::spawn(async move { session.steer_turn_steps(&steer("More", &json!([]))).await })
        };
        let (read, _) = steering_fixture(Some("steer")).await;
        let context = read.attach();
        let steering = start(&read);
        read.test.settle().await;
        assert!(!steering.is_finished());
        read.session().steer_injection("steer").succeed(());
        steering.await.unwrap().unwrap();
        assert!(lock(&context).app_context_offered.is_some());
        assert!(read.state(|state| state.steer_injections.is_empty()));

        let (dropped, _) = steering_fixture(Some("steer")).await;
        let context = dropped.attach();
        lock(&context).prompt_wire_settled.succeed(());
        assert_eq!(
            start(&dropped).await.unwrap().unwrap_err().to_string(),
            dropped
                .protocol("Provider turn provider-turn ended before it read the steering message.")
        );

        let (unread, _) = steering_fixture(Some("steer")).await;
        let context = unread.attach();
        let steering = start(&unread);
        unread.test.settle().await;
        unread.test.host.advance(STEER_DELIVERY_BOUND);
        steering.await.unwrap().unwrap();
        assert!(lock(&context).app_context_offered.is_none());
    }

    #[tokio::test]
    async fn a_steer_waits_until_the_prompt_starts() {
        let bound = Duration::from_secs(3);
        let fixture = ready(|flavor| {
            let _ = steering(flavor, None);
            flavor.cancel_after_prompt_starts = Some(AcpCancelAfterPromptStarts {
                is_start: Arc::new(|_| false),
                bound,
            });
        })
        .await;
        fixture
            .test
            .parts
            .queue::<Result<Vec<Value>, ProviderAdapterV2Error>>(
                "image_attachment_blocks",
                Ok(vec![]),
            );
        fixture.attach();
        let session = Arc::clone(fixture.session());
        let steering =
            tokio::spawn(async move { session.steer_turn(&steer("More", &json!([]))).await });
        fixture.test.settle().await;
        assert!(!steering.is_finished());
        fixture.test.host.advance(bound);
        assert_eq!(steering.await.unwrap(), Ok(()));
    }

    #[tokio::test]
    async fn unsupported_and_inactive_steers_fail() {
        let unsupported = Err(ProviderAdapterV2Error::SteerRunUnsupported {
            driver: "test".to_owned(),
            provider_thread_id: "provider-thread".to_owned(),
        });
        let plain = ready(|_| {}).await;
        assert_eq!(
            plain.session().steer_turn(&steer("More", &json!([]))).await,
            unsupported
        );
        let text_only = ready(|flavor| {
            let _ = steering(flavor, None);
            flavor.capabilities = json!({ "turns": { "activeSteeringAcceptsAttachments": false } });
        })
        .await;
        text_only.attach();
        assert_eq!(
            text_only
                .session()
                .steer_turn(&steer("More", &json!([{ "type": "file" }])))
                .await,
            unsupported
        );

        let (inactive, _) = steering_fixture(None).await;
        let input = steer("More", &json!([]));
        assert_eq!(
            inactive
                .session()
                .steer_turn_steps(&input)
                .await
                .unwrap_err()
                .to_string(),
            inactive.protocol("Provider turn provider-turn is not active and cannot be steered.")
        );
        assert_eq!(
            inactive.session().steer_turn(&input).await,
            Err(ProviderAdapterV2Error::SteerRun {
                driver: "test".to_owned(),
                provider_thread_id: "provider-thread".to_owned(),
                provider_turn_id: "provider-turn".to_owned(),
                cause: inactive.protocol_cause(
                    "Provider turn provider-turn is not active and cannot be steered."
                ),
            })
        );
    }

    #[tokio::test]
    async fn an_agent_that_steers_with_prompts_gets_one() {
        let fixture = ready_with(|_| {}, false, json!({}), true).await;
        fixture
            .test
            .parts
            .queue::<Result<(), ProviderAdapterV2Error>>("steer_with_prompt", Ok(()));
        let input = steer("More", &json!([]));
        assert_eq!(fixture.session().steer_turn(&input).await, Ok(()));
        assert_eq!(fixture.test.parts.calls(), ["steer_with_prompt"]);
    }

    #[tokio::test]
    async fn any_task_matches_while_a_command_outlives_the_prompt() {
        let fixture = ready(|flavor| flavor.tool_outlives_prompt = Some(Arc::new(|_| true))).await;
        let context = fixture.attach();
        fixture.state(|state| state.defers_finalize_for_background_work = true);
        let wait = || {
            let input = ProviderAdapterV2AwaitBackgroundTasksInput {
                provider_thread: thread(),
                task_ids: vec!["b".to_owned(), "a".to_owned(), "b".to_owned()],
                awaited: true,
            };
            fixture.session().await_background_tasks(&input).matched
        };
        assert!(wait().is_empty());
        let put = |status| {
            lock(&context)
                .tool_state
                .tools
                .insert("tool".to_owned(), tool(status));
        };
        put(AcpToolCallStatus::InProgress);
        assert_eq!(wait(), ["b", "a"]);
        put(AcpToolCallStatus::Completed);
        assert!(wait().is_empty());
        put(AcpToolCallStatus::InProgress);
        lock(&context).finalized = true;
        assert!(wait().is_empty());
    }

    fn interrupt(restart: bool) -> ProviderAdapterV2InterruptInput {
        ProviderAdapterV2InterruptInput {
            provider_thread: thread(),
            provider_turn_id: "provider-turn".to_owned(),
            request_runtime_restart: restart.then_some(true),
        }
    }

    fn timed_out() -> Result<(), ProviderAdapterV2Error> {
        Err(ProviderAdapterV2Error::InterruptTimeout {
            driver: "test".to_owned(),
            provider_thread_id: "provider-thread".to_owned(),
            provider_turn_id: "provider-turn".to_owned(),
            timeout_ms: 10_000.0,
        })
    }

    fn interrupt_failed(cause: Option<Box<Value>>) -> Result<(), ProviderAdapterV2Error> {
        Err(ProviderAdapterV2Error::Interrupt {
            driver: "test".to_owned(),
            provider_thread_id: "provider-thread".to_owned(),
            provider_turn_id: "provider-turn".to_owned(),
            cause,
        })
    }

    #[tokio::test]
    async fn a_soft_interrupt_cancels_and_waits_for_the_turn() {
        let fixture = ready(|flavor| flavor.restart_runtime_after_interrupt = true).await;
        let context = fixture.attach();
        let queue = || {
            fixture
                .test
                .parts
                .queue("prompt_still_runs_after_hold", true);
            fixture
                .runtime
                .calls
                .queue::<Result<(), AcpError>>("cancel", Ok(()));
        };
        queue();
        let session = Arc::clone(fixture.session());
        let stopping = tokio::spawn(async move { session.interrupt_turn(interrupt(true)).await });
        fixture.test.settle().await;
        assert!(lock(&context).interrupted && !stopping.is_finished());
        lock(&context).completed.succeed(());
        assert_eq!(stopping.await.unwrap(), Ok(()));
        assert_eq!(
            fixture.test.parts.take_calls(),
            [
                "quarantine_stopped_run",
                "cancel_pending_runtime_requests",
                "prompt_still_runs_after_hold"
            ]
        );
        assert_eq!(fixture.runtime.calls.calls(), ["cancel"]);
        assert!(fixture.state(|state| state.runtime_restart_required));

        queue();
        let context = fixture.attach();
        let session = Arc::clone(fixture.session());
        let stopping = tokio::spawn(async move { session.interrupt_turn(interrupt(false)).await });
        fixture.test.settle().await;
        fixture.test.host.advance(STOP_CONFIRM_TIMEOUT);
        assert_eq!(stopping.await.unwrap(), timed_out());
        assert!(!lock(&context).finalized);
        assert!(
            !fixture
                .test
                .parts
                .calls()
                .contains(&"quarantine_stopped_run")
        );
    }

    #[tokio::test]
    async fn a_settled_prompt_is_finalized_without_a_cancel() {
        let fixture = ready(|flavor| flavor.preserve_runtime_on_settled_interrupt = true).await;
        let context = fixture.attach();
        lock(&context).prompt_wire_settled.succeed(());
        lock(&context).completed.succeed(());
        assert_eq!(
            fixture.session().interrupt_turn(interrupt(false)).await,
            Ok(())
        );
        assert_eq!(
            fixture.test.parts.calls(),
            ["cancel_pending_runtime_requests", "finalize_turn"]
        );
        assert_eq!(
            fixture.test.parts.arguments("finalize_turn")[0]["status"],
            "interrupted"
        );
        assert!(fixture.runtime.calls.calls().is_empty());
    }

    #[tokio::test]
    async fn an_abandoned_soft_interrupt_releases_the_permit() {
        let fixture = ready(|_| {}).await;
        fixture.attach();
        fixture
            .test
            .parts
            .queue("prompt_still_runs_after_hold", false);
        let session = Arc::clone(fixture.session());
        let stopping = tokio::spawn(async move { session.interrupt_turn(interrupt(false)).await });
        fixture.test.settle().await;
        let permit = &fixture.session().runtime_transition_permit;
        assert!(permit.take_if_available().is_none());
        stopping.abort();
        fixture.test.settle().await;
        assert!(permit.take_if_available().is_some());
    }

    fn hard(flavor: &mut AcpSessionFlavor) {
        flavor.terminate_runtime_process_group_on_interrupt = true;
    }

    fn teardown(fixture: &Fixture) -> &'static str {
        fixture.state(|state| teardown_tag(&state.runtime_teardown_state))
    }

    #[tokio::test]
    async fn a_hard_restart_finalizes_and_kills_the_process_group() {
        let fixture = ready(hard).await;
        let context = fixture.attach();
        lock(&context).completed.succeed(());
        fixture
            .runtime
            .calls
            .queue::<Terminated>("terminate_process_group", Some(Ok(())));
        assert_eq!(
            fixture.session().interrupt_turn(interrupt(true)).await,
            Ok(())
        );
        assert_eq!(
            fixture.test.parts.calls(),
            [
                "quarantine_stopped_run",
                "cancel_pending_runtime_requests",
                "finalize_turn"
            ]
        );
        assert_eq!(teardown(&fixture), "Idle");
        fixture.state(|state| {
            assert!(state.runtime_restart_required);
            assert_eq!(state.runtime_callback_generation, 1);
        });
    }

    #[tokio::test]
    async fn a_failed_teardown_poisons_the_session() {
        let missing = "ACP runtime does not expose its required process-group teardown; the session is poisoned";
        let failed = "ACP runtime process-group teardown failed; the session is poisoned";
        let cases: [(Terminated, &str); 2] = [
            (None, missing),
            (
                Some(Err(AcpProcessGroupTerminationError::new("alive"))),
                failed,
            ),
        ];
        for (termination, detail) in cases {
            let fixture = ready(hard).await;
            fixture.attach();
            fixture
                .runtime
                .calls
                .queue("terminate_process_group", termination);
            let session = fixture.session();
            let mut cause = fixture.protocol_cause(detail);
            // A teardown that ran and failed keeps its own error.
            if detail == failed
                && let Some(cause) = cause.as_mut()
            {
                cause["payload"] = json!({
                    "_tag": "AcpProcessGroupTerminationError", "detail": "alive",
                    "pid": null, "exitCode": null, "cause": null,
                });
            }
            assert_eq!(
                session.interrupt_turn(interrupt(true)).await,
                interrupt_failed(cause.clone())
            );
            assert_eq!(teardown(&fixture), "Failed");
            assert_eq!(
                session
                    .await_runtime_teardown()
                    .await
                    .unwrap_err()
                    .to_string(),
                fixture.protocol(detail)
            );
            assert_eq!(
                session.interrupt_turn(interrupt(true)).await,
                interrupt_failed(cause)
            );
        }
    }

    #[tokio::test]
    async fn a_second_hard_stop_waits_for_the_first() {
        let fixture = ready(hard).await;
        let completed = TeardownBarrier::new();
        fixture.state(|state| {
            state.runtime_teardown_state = AcpRuntimeTeardownState::InProgress {
                completed: completed.clone(),
            };
        });
        let session = Arc::clone(fixture.session());
        let stopping = tokio::spawn(async move { session.interrupt_turn(interrupt(true)).await });
        fixture.test.settle().await;
        assert!(!stopping.is_finished());
        completed.succeed(Ok(()));
        assert_eq!(stopping.await.unwrap(), Ok(()));
        assert_eq!(
            fixture.logs(),
            ["ACP interrupt awaiting in-progress hard teardown"]
        );
    }

    #[tokio::test]
    async fn an_orphan_runtime_is_contained() {
        let fixture = ready(hard).await;
        fixture
            .runtime
            .calls
            .queue::<Terminated>("terminate_process_group", Some(Ok(())));
        assert_eq!(
            fixture.session().interrupt_turn(interrupt(true)).await,
            Ok(())
        );
        assert_eq!(
            fixture.test.parts.calls(),
            [
                "quarantine_stopped_run",
                "cancel_pending_runtime_requests",
                "terminalize_carryover_subagents"
            ]
        );
        assert_eq!(
            fixture.logs(),
            [
                "ACP Stop raced a soft interrupt that cleared the turn; containing the orphan runtime"
            ]
        );
        assert_eq!(teardown(&fixture), "Idle");
    }

    #[tokio::test]
    async fn another_turn_is_left_alone() {
        let fixture = ready(hard).await;
        let context = fixture.attach();
        lock(&context).provider_turn_id = "newer".to_owned();
        assert_eq!(
            fixture.session().interrupt_turn(interrupt(true)).await,
            Ok(())
        );
        assert!(!lock(&context).interrupted);
        assert_eq!(
            fixture.logs(),
            [
                "ACP interrupt raced transport teardown or a prior Stop; treating as already interrupted"
            ]
        );
    }

    #[tokio::test]
    async fn stop_closes_a_followed_session() {
        let fixture = ready(|_| {}).await;
        let context = fixture.attach();
        fixture.state(|state| {
            state.follows_agent_work_state = true;
            state.agent_requests.insert(1);
        });
        let calls = &fixture.runtime.calls;
        calls.queue::<Closed>("close_session", Ok(json!({})));
        let session = fixture.session();
        assert_eq!(session.interrupt_turn(interrupt(true)).await, Ok(()));
        assert_eq!(
            fixture.test.parts.take_calls(),
            [
                "quarantine_stopped_run",
                "cancel_pending_runtime_requests",
                "terminalize_carryover_subagents",
                "finalize_turn"
            ]
        );
        assert!(lock(&context).interrupted);
        fixture.state(|state| {
            assert!(state.stopped_run_quarantine && state.runtime_restart_required);
            assert!(state.agent_requests.is_empty() && state.pending_stop_close_turn.is_none());
        });

        calls.queue::<Closed>("close_session", Err(refused()));
        assert_eq!(
            session
                .interrupt_steps(&interrupt(true), &AcpDeferred::new())
                .await
                .unwrap_err()
                .to_string(),
            fixture
                .protocol("The agent refused to close its session; background work may still run")
        );
        assert!(fixture.test.parts.calls().is_empty());
    }

    fn pending(fixture: &Fixture, kind: PendingRuntimeRequestKind, generation: u64) {
        let acknowledgement = AcpDeferred::new();
        acknowledgement.succeed(Ok(()));
        fixture.state(|state| {
            state.pending_runtime_requests.insert(
                "request".to_owned(),
                PendingRuntimeRequest {
                    generation,
                    native_response_acknowledgement: acknowledgement,
                    transport_request_id: "1".to_owned(),
                    request_id: "request".to_owned(),
                    runtime_request: json!({}),
                    node: json!({}),
                    turn_item: json!({}),
                    kind,
                },
            );
        });
    }

    fn response(
        decision: Option<ProviderApprovalDecision>,
    ) -> ProviderAdapterV2RuntimeRequestResponseInput {
        ProviderAdapterV2RuntimeRequestResponseInput {
            request_id: "request".to_owned(),
            decision,
            feedback: None,
            answers: Some(json!({ "q": "a" })),
        }
    }

    #[tokio::test]
    async fn answers_a_pending_request_once() {
        let fixture = ready(|_| {}).await;
        let session = fixture.session();
        let accept = response(Some(ProviderApprovalDecision::Accept));
        let fails = async |input: &ProviderAdapterV2RuntimeRequestResponseInput, detail: &str| {
            assert_eq!(
                session.respond_steps(input).await.unwrap_err().to_string(),
                fixture.protocol(detail)
            );
        };
        fails(&accept, "No pending ACP runtime request request").await;
        let decision = AcpDeferred::new();
        let approval = || PendingRuntimeRequestKind::Approval {
            decision: decision.clone(),
        };
        pending(&fixture, approval(), 7);
        fails(&accept, "No pending ACP runtime request request").await;
        pending(&fixture, approval(), 0);
        fails(
            &response(None),
            "ACP approval request request requires a decision",
        )
        .await;
        assert_eq!(
            session.respond_to_runtime_request(accept.clone()).await,
            Ok(())
        );
        assert_eq!(decision.poll(), Some(ProviderApprovalDecision::Accept));
        fails(&accept, "ACP runtime request request was already resolved").await;
        assert_eq!(
            session.respond_to_runtime_request(accept).await,
            Err(ProviderAdapterV2Error::RuntimeRequestResponse {
                driver: "test".to_owned(),
                request_id: "request".to_owned(),
                cause: fixture.protocol_cause("ACP runtime request request was already resolved"),
            })
        );

        let answers = AcpDeferred::new();
        let kind = PendingRuntimeRequestKind::UserInput {
            answers: answers.clone(),
        };
        pending(&fixture, kind, 0);
        session
            .respond_to_runtime_request(response(None))
            .await
            .unwrap();
        assert_eq!(json!(answers.poll().unwrap()), json!({ "q": "a" }));
    }

    #[tokio::test]
    async fn reads_the_active_transcript() {
        let fixture = ready(|_| {}).await;
        fixture.queue_restart();
        fixture.state(|state| {
            let snapshot = &mut state.snapshot;
            for (id, text, attachments) in [
                ("b", "B", json!([])),
                ("blank", " ", json!([])),
                ("image", "", json!([{}])),
                ("a", "A", json!([])),
            ] {
                snapshot.order.push(id.to_owned());
                snapshot.messages.insert(
                    id.to_owned(),
                    json!({ "id": id, "text": text, "attachments": attachments }),
                );
            }
            snapshot.reasoning_ids = HashSet::from(["a".to_owned(), "b".to_owned()]);
        });
        let input = ProviderAdapterV2ReadThreadSnapshotInput {
            provider_thread: thread(),
        };
        let snapshot = fixture
            .session()
            .read_thread_snapshot(&input)
            .await
            .unwrap();
        let ids: Vec<&Value> = snapshot
            .messages
            .iter()
            .map(|message| &message["id"])
            .collect();
        assert_eq!(ids, ["b", "image", "a"]);
        assert_eq!(
            snapshot.reasoning_message_ids,
            Some(vec!["b".to_owned(), "a".to_owned()])
        );
        assert_eq!(snapshot.provider_thread["status"], "idle");
        assert_eq!(
            snapshot.provider_payload,
            Some(json!({ "protocol": "acp.ndjson-jsonrpc", "sessionId": "root" }))
        );
    }

    #[tokio::test]
    async fn loads_the_transcript_of_another_session() {
        let input = ProviderAdapterV2ReadThreadSnapshotInput {
            provider_thread: thread(),
        };
        let other = async |can_read: bool| {
            let capabilities = json!({ "threads": { "canReadThreadSnapshot": can_read } });
            let fixture = ready_with(|_| {}, false, capabilities, false).await;
            fixture.state(|state| {
                state.active_session_id = Some("other".to_owned());
                state.active_selection = Some(turn_input().model_selection);
            });
            fixture.queue_restart();
            fixture
        };
        let unable = other(false).await;
        assert_eq!(
            unable
                .session()
                .read_thread_snapshot_steps(&thread())
                .await
                .unwrap_err()
                .to_string(),
            unable.protocol("ACP driver does not support session/load snapshots")
        );
        let loads = other(true).await;
        let queue = |answer: Replacement| loads.runtime.calls.queue("load_session", answer);
        queue(Err(refused()));
        assert_eq!(
            loads.session().read_thread_snapshot(&input).await,
            Err(ProviderAdapterV2Error::ReadThreadSnapshot {
                driver: "test".to_owned(),
                provider_thread_id: "provider-thread".to_owned(),
                cause: Some(Box::new(acp_error_value(&refused()))),
            })
        );
        assert!(loads.state(|state| state.loading_session_id.is_none()));
        loads.queue_restart();
        queue(Ok(setup("root")));
        loads.session().read_thread_snapshot(&input).await.unwrap();
        loads.state(|state| {
            assert_eq!(state.active_session_id.as_deref(), Some("root"));
            assert!(state.active_selection.is_none() && state.loading_session_id.is_none());
        });
    }

    fn rollback() -> ProviderAdapterV2RollbackThreadInput {
        let mut thread = thread();
        thread["nativeMetadata"] = json!({ "a": 1 });
        ProviderAdapterV2RollbackThreadInput {
            provider_thread: thread,
            target: ProviderAdapterV2RollbackTarget::ThreadStart {
                checkpoint_id: "checkpoint".to_owned(),
                app_run_ordinal: 0,
            },
            provider_thread_turns: vec![],
        }
    }

    #[tokio::test]
    async fn a_rollback_starts_a_fresh_session_and_retries_once() {
        let fixture = ready(|_| {}).await;
        let queue = |answer: Replacement| {
            fixture
                .test
                .parts
                .queue("start_replacement_acp_runtime", answer);
        };
        queue(Err(refused()));
        queue(Ok(setup("fresh")));
        let session = fixture.session();
        let snapshot = session.rollback_thread(&rollback()).await.unwrap();
        let thread = &snapshot.provider_thread;
        assert_eq!(
            thread["nativeThreadRef"],
            json!({ "driver": "test", "nativeId": "fresh", "strength": "strong" })
        );
        assert_eq!(
            thread["nativeMetadata"],
            json!({ "a": 1, "itemIdentityVersion": 2 })
        );
        assert_eq!(thread["nativeConversationHeadRef"], Value::Null);
        assert!(snapshot.messages.is_empty());

        queue(Err(refused()));
        queue(Err(refused()));
        assert_eq!(
            session.rollback_thread(&rollback()).await,
            Err(ProviderAdapterV2Error::RollbackThread {
                driver: "test".to_owned(),
                provider_thread_id: "provider-thread".to_owned(),
                checkpoint_id: Some("checkpoint".to_owned()),
                cause: Some(Box::new(acp_error_value(&refused()))),
            })
        );
        fixture.attach();
        assert_eq!(
            session
                .rollback_thread_steps(&rollback().provider_thread)
                .await
                .unwrap_err()
                .to_string(),
            fixture.protocol(
                "Cannot roll back ACP provider thread provider-thread while turn provider-turn is active"
            )
        );
    }

    fn fork_input(turn_id: Option<&str>) -> ProviderAdapterV2ForkThreadInput {
        serde_json::from_value(json!({
            "sourceProviderThread": thread(),
            "sourceProviderTurns": [
                {
                    "id": "first",
                    "providerThreadId": "provider-thread",
                    "ordinal": 1,
                    "nativeTurnRef": { "driver": "test", "nativeId": "native", "strength": "strong" },
                },
                { "id": "last", "providerThreadId": "provider-thread", "ordinal": 2 },
            ],
            "providerTurnId": turn_id,
            "targetThreadId": "target",
            "ownerNodeId": "owner",
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn forks_the_head_or_a_named_turn() {
        let forks = json!({ "threads": { "canForkThread": true, "canForkFromTurn": true } });
        for turn_id in [None, Some("first")] {
            let fixture = ready_with(
                |flavor| {
                    flavor.fork_from_turn = Some(AcpForkFromTurn {
                        supported: Arc::new(|_| true),
                        native_turn_id: Arc::new(|_| None),
                        fork_meta: Arc::new(|id| json!({ "turn": id })),
                    });
                },
                false,
                forks.clone(),
                false,
            )
            .await;
            fixture.queue_restart();
            fixture
                .runtime
                .calls
                .queue::<Replacement>("fork_session", Ok(setup("forked")));
            let forked = fixture
                .session()
                .fork_thread(&fork_input(turn_id))
                .await
                .unwrap();
            assert_eq!(forked["id"], "provider-thread:forked");
            assert_eq!(
                (&forked["appThreadId"], &forked["ownerNodeId"]),
                (&json!("target"), &json!("owner"))
            );
            let mut forked_from = json!({ "providerThreadId": "provider-thread" });
            if let Some(turn_id) = turn_id {
                forked_from["providerTurnId"] = json!(turn_id);
            }
            assert_eq!(forked["forkedFrom"], forked_from);
            fixture.state(|state| {
                assert_eq!(state.active_session_id.as_deref(), Some("forked"));
                assert_eq!(state.provider_thread_by_native_session_id["forked"], forked);
            });
        }
    }

    #[tokio::test]
    async fn an_unavailable_fork_fails() {
        for (can_fork, detail) in [
            (false, "ACP driver did not negotiate session/fork"),
            (
                true,
                "ACP session/fork can only fork the current session head",
            ),
        ] {
            let capabilities = json!({ "threads": { "canForkThread": can_fork } });
            let fixture = ready_with(|_| {}, false, capabilities, false).await;
            let input = fork_input(Some("first"));
            fixture.queue_restart();
            let error = fixture.session().fork_thread_steps(&input).await;
            assert_eq!(error.unwrap_err().to_string(), fixture.protocol(detail));
            fixture.queue_restart();
            assert_eq!(
                fixture.session().fork_thread(&input).await,
                Err(ProviderAdapterV2Error::ForkThread {
                    driver: "test".to_owned(),
                    provider_thread_id: "provider-thread".to_owned(),
                    cause: fixture.protocol_cause(detail),
                })
            );
        }
    }

    #[tokio::test]
    async fn closing_the_session_ends_its_turn_requests_and_runtime() {
        let fixture = ready(|flavor| {
            flavor.assert_complete =
                Some(Arc::new(|| Box::pin(std::future::ready(Err(refused())))));
        })
        .await;
        let context = fixture.attach();
        let (decision, answers) = (AcpDeferred::new(), AcpDeferred::new());
        pending(
            &fixture,
            PendingRuntimeRequestKind::Approval {
                decision: decision.clone(),
            },
            0,
        );
        fixture.state(|state| {
            let mut asked = state
                .pending_runtime_requests
                .get("request")
                .cloned()
                .unwrap();
            asked.kind = PendingRuntimeRequestKind::UserInput {
                answers: answers.clone(),
            };
            asked.native_response_acknowledgement = AcpDeferred::new();
            state
                .pending_runtime_requests
                .insert("asked".to_owned(), asked);
        });
        let runtime_scope = AcpScope::make();
        fixture.state(|state| state.runtime_scope = Some(runtime_scope.clone()));
        fixture
            .runtime
            .calls
            .queue::<Closed>("close_session", Ok(json!({})));
        fixture.session().add_session_finalizer().await;
        fixture.session().session_scope.close().await;
        assert!(lock(&context).interrupted);
        assert_eq!(fixture.test.parts.calls(), ["finalize_turn"]);
        assert_eq!(decision.poll(), Some(ProviderApprovalDecision::Cancel));
        assert_eq!(answers.poll(), Some(None));
        assert_eq!(fixture.runtime.calls.calls(), ["close_session"]);
        assert_eq!(fixture.logs(), ["no"]);
        assert!(runtime_scope.is_closed());
        fixture.state(|state| {
            assert!(state.continuation_closed);
            let asked = state.pending_runtime_requests.get("asked").unwrap();
            let acknowledged = asked.native_response_acknowledgement.poll().unwrap();
            assert_eq!(
                acknowledged.unwrap_err().error_message,
                "ACP transport operation failed: The ACP session closed before its admitted response reached the transport."
            );
        });
    }

    #[tokio::test]
    async fn a_runtime_due_for_a_restart_is_not_asked_to_close() {
        let fixture = ready(|_| {}).await;
        fixture.state(|state| state.runtime_restart_required = true);
        fixture.session().add_session_finalizer().await;
        fixture.session().session_scope.close().await;
        assert!(fixture.runtime.calls.calls().is_empty());
    }

    struct Pool;

    impl AcpSharedProcessPool for Pool {
        fn can_join(&self, key: &str, cwd: &str) -> bool {
            (key, cwd) == ("key", "/free")
        }
    }

    #[tokio::test]
    async fn the_runtime_reads_live_values() {
        let test = TestSession::open_with(
            |flavor| {
                flavor.supports_compaction = true;
                flavor.get_model_context_window = Some(Arc::new(|_, _| Some(9)));
            },
            |input| input.shared_processes = Some(Arc::new(Pool)),
        )
        .await;
        let session = Arc::clone(&test.session);
        let mut runtime = AcpSessionRuntime::new(Arc::clone(&session));
        // The test session already took the events.
        assert!(runtime.events.is_none());
        let (events, receiver) = mpsc::unbounded_channel();
        runtime.events = Some(Arc::new(AsyncMutex::new(receiver)));
        for status in ["ready", "running", "ready"] {
            session.with_state(|state| state.provider_session = Some(json!({ "status": status })));
            assert_eq!(runtime.provider_session()["status"], status);
        }
        assert_eq!(runtime.shared_process_key(), None);
        assert_eq!(runtime.will_share_process_with("/free"), Some(false));
        let agent = Arc::new(RecordingRuntime::default());
        for _ in 0..3 {
            agent
                .calls
                .queue("shared_process_key", Some("key".to_owned()));
        }
        session.with_state(|state| {
            state.runtime = Some(agent);
            state.runtime_scope = Some(AcpScope::make());
        });
        assert_eq!(runtime.shared_process_key(), Some("key"));
        assert_eq!(runtime.will_share_process_with("/free"), Some(true));
        assert_eq!(runtime.will_share_process_with("/held"), Some(false));

        let selection = turn_input().model_selection;
        assert_eq!(runtime.get_model_context_window(&selection, None), None);
        session.set_active_session_setup(setup("root"));
        assert_eq!(runtime.get_model_context_window(&selection, None), Some(9));
        assert!(runtime.compact_thread(turn_input()).is_some());

        events
            .send(ProviderAdapterV2Event::ProviderSessionUpdated(
                crate::adapter_event::ProviderSessionUpdated {
                    driver: "test".to_owned(),
                    provider_session: json!({}),
                },
            ))
            .unwrap();
        assert!(runtime.events().next().await.unwrap().is_ok());

        runtime.close().unwrap().await;
        assert!(session.session_scope.is_closed());
    }
}
