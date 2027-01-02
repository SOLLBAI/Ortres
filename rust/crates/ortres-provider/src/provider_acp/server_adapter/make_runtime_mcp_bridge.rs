#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `packages/provider-acp/src/server/adapter.ts` `makeRuntimeMcpBridge` to
//! `configureSession`: starting, restarting and replacing the ACP runtime, and applying a
//! thread's selection to its session.

use std::future::Future;
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::acp_completed_turn_should_terminalize_tool::empty_snapshot_state;
use super::acp_mcp_call_launcher::{AcpMcpContext, acp_mcp_activation};
use super::acp_model_selection_error::{
    AcpApplyModelSelectionInput, AcpModelSelectionError, AcpSessionConfigValue,
};
use super::acp_negotiated_flag::{acp_supports_image_prompts, negotiated_capabilities};
use super::acp_runtime::{AcpRuntimeRef, AcpSessionActivationOptions, AcpSetConfigOptionOptions};
use super::acp_session::{AcpOpenAgentRequests, AcpSession, AcpStartedSession, AcpWakeReports};
use super::acp_session_parts::{
    AcpActivateSessionError, AcpAdapterParts, AcpCommitSessionState, AcpHandlerOptions,
    AcpRuntimeStartPart, AcpSessionConfigureError, AcpSessionRef,
};
use super::acp_session_scope::{AcpScope, lock};
use super::node_status::{AcpNativeBuildConfiguration, AcpOrderedMap, is_acp_plan_mode_id};
use super::{AcpAdapterV2RuntimeInput, AcpCallback};
use crate::acp_session_config::{collect_session_config_option_values, find_model_config_option};
use crate::provider_acp_registry::server_probe::acp_registry_probe_result::AcpSessionRuntimeStartResult;
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_adapter_input::{
    ProviderAdapterV2RuntimePolicy, ProviderInteractionMode, RuntimeMode,
};
use crate::provider_options::{ModelSelection, OptionValue, ProviderOptionSelection};
use crate::server_acp_session_router::AcpError;
use crate::server_mcp_over_acp_bridge::{
    AcpMcpOverAcpBridge, AcpMcpOverAcpBridgeOptions, make_acp_mcp_over_acp_bridge,
};
use crate::server_session_config::{ACP_EMPTY_OPTION_VALUE, ACP_SESSION_MODE_OPTION_ID};

const INVALID_PARAMS: i64 = -32602;

/// Runs its step when dropped: `Effect.onError` and `Effect.onInterrupt` of a droppable future.
struct OnAbandoned<F: FnOnce()>(Option<F>);

impl<F: FnOnce()> OnAbandoned<F> {
    fn new(step: F) -> Self {
        Self(Some(step))
    }

    fn disarm(mut self) {
        self.0 = None;
    }
}

impl<F: FnOnce()> Drop for OnAbandoned<F> {
    fn drop(&mut self) {
        if let Some(step) = self.0.take() {
            step();
        }
    }
}

/// `Scope.close` that finishes even when the caller is interrupted.
async fn close_scope(scope: AcpScope) {
    let _ = tokio::spawn(async move { scope.close().await }).await;
}

/// Closes the scope of a replacement nobody finished, and so ends its process.
fn close_when_abandoned(scope: &AcpScope) -> OnAbandoned<impl FnOnce() + Send + use<>> {
    let scope = scope.clone();
    OnAbandoned::new(move || {
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move { scope.close().await });
        }
    })
}

enum CandidateLifecycle {
    Starting,
    Terminated(AcpError),
    Committed,
}

/// A replacement runtime between its spawn and its commit.
struct Candidate {
    generation: u64,
    scope: AcpScope,
    agent_requests: AcpOpenAgentRequests,
    lifecycle: Arc<Mutex<CandidateLifecycle>>,
    /// `stagedSessionUpdates`; `None` once updates go straight to the projection.
    staged_session_updates: Arc<Mutex<Option<Vec<Value>>>>,
}

struct StartedCandidate {
    runtime: AcpRuntimeRef,
    mcp_bridge: Option<AcpMcpOverAcpBridge>,
    started: AcpSessionRuntimeStartResult,
}

fn mode_rank(mode: RuntimeMode) -> u8 {
    match mode {
        RuntimeMode::ApprovalRequired => 0,
        RuntimeMode::AutoAcceptEdits => 1,
        RuntimeMode::Auto => 2,
        RuntimeMode::FullAccess => 3,
    }
}

/// `isRuntimeModeAbove`.
fn is_runtime_mode_above(mode: RuntimeMode, ceiling: RuntimeMode) -> bool {
    mode_rank(mode) > mode_rank(ceiling)
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn option_by_id<'a>(options: &'a [Value], id: &str) -> Option<&'a Value> {
    options.iter().find(|option| text(option, "id") == Some(id))
}

fn is_select(option: &Value) -> bool {
    text(option, "type") == Some("select")
}

fn has_mode_category(option: &Value) -> bool {
    matches!(
        text(option, "category"),
        Some("mode" | "collaboration_mode")
    )
}

fn offers(option: &Value, value: &str) -> bool {
    collect_session_config_option_values(option)
        .iter()
        .any(|choice| choice == value)
}

fn offers_model(models: &Value, model: &str) -> bool {
    models["availableModels"].as_array().is_some_and(|models| {
        models
            .iter()
            .any(|choice| text(choice, "modelId") == Some(model))
    })
}

fn is_invalid_params(error: &AcpError) -> bool {
    error.error_tag == "AcpRequestError" && error.code == INVALID_PARAMS
}

/// `rejectedModel`. Invalid params is the agent refusing the value, and the runtime raises the
/// same code when the session's model option does not offer it. Other failures, such as sign-in or
/// a lost connection, keep their own error.
fn rejected_model(model: &str) -> impl Fn(AcpError) -> AcpSessionConfigureError + '_ {
    move |error| {
        if is_invalid_params(&error) {
            AcpModelSelectionError {
                model: model.to_owned(),
                cause: Box::new(error),
            }
            .into()
        } else {
            error.into()
        }
    }
}

/// The selections `configureSession` sends as options: explicit ones first, then defaults the
/// thread leaves unset, without those the policy does not allow.
fn option_selections(
    session: &AcpSession,
    model_selection: &ModelSelection,
    runtime_policy: &ProviderAdapterV2RuntimePolicy,
    unset_option_defaults: Vec<ProviderOptionSelection>,
    config_options: &[Value],
) -> Vec<ProviderOptionSelection> {
    let flavor = session.flavor();
    // A picked mode applies only when the flavor places it within the bound; an unknown mode could
    // be the agent's own skip-approval mode. Modes known to be permission levels are also bounded
    // by the thread's runtime mode, so model options cannot widen it.
    let ceiling = match (
        &flavor.runtime_mode_for_session_mode,
        runtime_policy.max_runtime_mode,
    ) {
        (None, max) => max,
        (Some(_), Some(max)) if is_runtime_mode_above(runtime_policy.runtime_mode, max) => {
            Some(max)
        }
        (Some(_), _) => Some(runtime_policy.runtime_mode),
    };
    let is_mode_choice = |id: &str| {
        id == ACP_SESSION_MODE_OPTION_ID
            || config_options
                .iter()
                .any(|option| text(option, "id") == Some(id) && has_mode_category(option))
    };
    let within_ceiling = |selection: &ProviderOptionSelection| {
        let Some(ceiling) = ceiling.filter(|ceiling| *ceiling != RuntimeMode::FullAccess) else {
            return true;
        };
        if !is_mode_choice(&selection.id) {
            return true;
        }
        let granted = match (&selection.value, &flavor.runtime_mode_for_session_mode) {
            (OptionValue::String(value), Some(runtime_mode)) => runtime_mode(value),
            _ => None,
        };
        granted.is_some_and(|granted| !is_runtime_mode_above(granted, ceiling))
    };
    let explicit = model_selection.options.clone().unwrap_or_default();
    let implicit: Vec<_> = unset_option_defaults
        .into_iter()
        .filter(|implicit| !explicit.iter().any(|selection| selection.id == implicit.id))
        .collect();
    explicit
        .into_iter()
        .chain(implicit)
        .filter(|selection| {
            let owned = flavor
                .owned_model_option_ids
                .as_ref()
                .is_some_and(|ids| ids.contains(&selection.id));
            !owned && within_ceiling(selection)
        })
        .map(|mut selection| {
            if selection.value == OptionValue::String(ACP_EMPTY_OPTION_VALUE.to_owned()) {
                selection.value = OptionValue::String(String::new());
            }
            selection
        })
        .collect()
}

impl AcpSession {
    /// `runtime` where TypeScript reads the assigned `let`.
    fn live_runtime(&self) -> Result<AcpRuntimeRef, AcpError> {
        self.runtime().ok_or_else(|| {
            AcpError::transport("use the ACP runtime", "The ACP runtime has not started.")
        })
    }

    /// `makeRuntimeMcpBridge`.
    async fn make_runtime_mcp_bridge(
        &self,
        mcp_context: &AcpMcpContext,
        scope: &AcpScope,
    ) -> Option<AcpMcpOverAcpBridge> {
        let endpoint = mcp_context.endpoint.clone()?;
        let authorization = mcp_context.authorization.clone()?;
        let host = Arc::clone(&self.host);
        let bridge = make_acp_mcp_over_acp_bridge(AcpMcpOverAcpBridgeOptions {
            endpoint,
            authorization,
            allocate_connection_id: Arc::new(move || host.random_uuid()),
            fetch_implementation: None,
        });
        let disposed = bridge.clone();
        scope
            .add_finalizer(async move { disposed.dispose().await })
            .await;
        Some(bridge)
    }

    /// `flavor.makeRuntime` in `scope`: whatever happens to the caller, closing the scope ends
    /// the process.
    async fn make_runtime_in(
        &self,
        scope: &AcpScope,
        thread_id: Option<&str>,
        mut input: AcpAdapterV2RuntimeInput<super::acp_runtime::AcpSharedProcessPoolRef>,
    ) -> Result<AcpRuntimeRef, AcpError> {
        input.agent_scope_thread_id = thread_id.map(str::to_owned);
        let runtime = (self.flavor().make_runtime)(input).await?;
        let disposed = Arc::clone(&runtime);
        scope
            .add_finalizer(async move {
                let _ = tokio::spawn(disposed.dispose()).await;
            })
            .await;
        Ok(runtime)
    }

    /// Runs `startup` inside `flavor.withRuntimeStartup`.
    async fn with_runtime_startup<T: Send + 'static>(
        &self,
        startup: impl Future<Output = Result<T, AcpError>> + Send + 'static,
    ) -> Result<T, AcpError> {
        let Some(with_runtime_startup) = &self.flavor().with_runtime_startup else {
            return startup.await;
        };
        let (sender, mut result) = tokio::sync::oneshot::channel();
        with_runtime_startup(Box::pin(async move {
            let started = startup.await;
            let succeeded = started.is_ok();
            let _ = sender.send(started);
            succeeded
        }))
        .await;
        result.try_recv().unwrap_or_else(|_| {
            Err(AcpError::transport(
                "start the ACP runtime",
                "The runtime startup did not run to its end.",
            ))
        })
    }

    /// `spawnAcpRuntime`.
    async fn spawn_acp_runtime(
        self: &Arc<Self>,
        thread_id: Option<&str>,
        resume_session_id: Option<String>,
    ) -> Result<AcpRuntimeRef, AcpError> {
        if let Some(scope) = self.with_state(|state| state.runtime_scope.clone()) {
            close_scope(scope).await;
        }
        let scope = AcpScope::make();
        self.with_state(|state| state.runtime_scope = Some(scope.clone()));
        // The session's own finalizer has already run, so nothing else would close this scope.
        if self.session_scope.is_closed() {
            scope.close().await;
        }
        let mcp_context = self
            .host
            .read_mcp_context(thread_id.map(str::to_owned))
            .await;
        let bridge = self.make_runtime_mcp_bridge(&mcp_context, &scope).await;
        let requests = AcpOpenAgentRequests::default();
        let generation = self.with_state(|state| {
            state.runtime_mcp_bridge = bridge;
            state.open_agent_requests = Arc::clone(&requests);
            state.runtime_callback_generation
        });
        let input =
            self.make_runtime_input(generation, &requests, &mcp_context, resume_session_id, None);
        let runtime = self.make_runtime_in(&scope, thread_id, input).await?;
        self.with_state(|state| state.runtime = Some(Arc::clone(&runtime)));
        Ok(runtime)
    }

    async fn wire_spawned_runtime(
        self: &Arc<Self>,
        runtime: &AcpRuntimeRef,
    ) -> Result<(), AcpError> {
        let generation = self.with_state(|state| state.runtime_callback_generation);
        self.parts
            .wire_acp_runtime_handlers(self, runtime, generation, AcpHandlerOptions::default())
            .await
    }

    /// `startAcpRuntime`.
    async fn start_acp_runtime(
        self: &Arc<Self>,
        thread_id: Option<&str>,
        resume_session_id: Option<String>,
    ) -> Result<AcpSessionRuntimeStartResult, AcpError> {
        if let Some(session_id) = &resume_session_id {
            self.with_state(|state| state.loading_session_id = Some(session_id.clone()));
        }
        let failed = OnAbandoned::new(|| self.with_state(|state| state.loading_session_id = None));
        let (session, thread_id) = (Arc::clone(self), thread_id.map(str::to_owned));
        let started = self
            .with_runtime_startup(async move {
                let runtime = session
                    .spawn_acp_runtime(thread_id.as_deref(), resume_session_id)
                    .await?;
                session.wire_spawned_runtime(&runtime).await?;
                runtime.start().await
            })
            .await?;
        failed.disarm();
        Ok(started)
    }

    /// `restartAcpRuntime`.
    pub async fn restart_acp_runtime(
        self: &Arc<Self>,
        thread_id: Option<&str>,
    ) -> Result<(), AcpError> {
        let runtime = self.spawn_acp_runtime(thread_id, None).await?;
        self.wire_spawned_runtime(&runtime).await
    }

    fn make_candidate(&self) -> Candidate {
        Candidate {
            generation: self.allocate_runtime_callback_generation(),
            scope: AcpScope::make(),
            agent_requests: AcpOpenAgentRequests::default(),
            lifecycle: Arc::new(Mutex::new(CandidateLifecycle::Starting)),
            staged_session_updates: Arc::new(Mutex::new(Some(Vec::new()))),
        }
    }

    /// `handleCandidateTermination`: a candidate that dies before its commit fails the commit.
    fn on_candidate_termination(self: &Arc<Self>, candidate: &Candidate) -> AcpCallback<AcpError> {
        let session = Arc::downgrade(self);
        let lifecycle = Arc::clone(&candidate.lifecycle);
        let generation = candidate.generation;
        Arc::new(move |error| {
            let committed = {
                let mut lifecycle = lock(&lifecycle);
                match *lifecycle {
                    CandidateLifecycle::Committed => true,
                    CandidateLifecycle::Terminated(_) => false,
                    CandidateLifecycle::Starting => {
                        *lifecycle = CandidateLifecycle::Terminated(error);
                        false
                    }
                }
            };
            let session = session.upgrade().filter(|_| committed);
            Box::pin(async move {
                if let Some(session) = session {
                    session
                        .handle_runtime_termination_at_generation(generation)
                        .await;
                }
            })
        })
    }

    async fn start_candidate(
        self: Arc<Self>,
        thread_id: Option<String>,
        candidate: Arc<Candidate>,
    ) -> Result<StartedCandidate, AcpError> {
        let mcp_context = self.host.read_mcp_context(thread_id.clone()).await;
        let mcp_bridge = self
            .make_runtime_mcp_bridge(&mcp_context, &candidate.scope)
            .await;
        let input = self.make_runtime_input(
            candidate.generation,
            &candidate.agent_requests,
            &mcp_context,
            None,
            Some(self.on_candidate_termination(&candidate)),
        );
        let runtime = self
            .make_runtime_in(&candidate.scope, thread_id.as_deref(), input)
            .await?;
        let session = Arc::downgrade(&self);
        let staged = Arc::clone(&candidate.staged_session_updates);
        let generation = candidate.generation;
        runtime
            .handle_session_update(Arc::new(move |notification| {
                let live = match lock(&staged).as_mut() {
                    Some(staged) => {
                        staged.push(notification);
                        None
                    }
                    None => Some(notification),
                };
                let session = session.upgrade();
                Box::pin(async move {
                    match (session, live) {
                        (Some(session), Some(notification)) => {
                            session
                                .parts
                                .project_acp_runtime_session_update(
                                    &session,
                                    generation,
                                    notification,
                                )
                                .await
                        }
                        _ => Ok(()),
                    }
                })
            }))
            .await;
        self.parts
            .wire_acp_runtime_mcp_handlers(&self, &runtime, mcp_bridge.clone())
            .await;
        let started = runtime.start().await?;
        Ok(StartedCandidate {
            runtime,
            mcp_bridge,
            started,
        })
    }

    /// `startReplacementAcpRuntime`. The live runtime keeps its callbacks until the replacement
    /// started; from the commit on, the change cannot be interrupted.
    pub async fn start_replacement_acp_runtime(
        self: &Arc<Self>,
        thread_id: Option<&str>,
        commit_session_state: AcpCommitSessionState,
    ) -> Result<AcpSessionRuntimeStartResult, AcpError> {
        let (previous_scope, previous_generation) = self.with_state(|state| {
            (
                state.runtime_scope.clone(),
                state.runtime_callback_generation,
            )
        });
        self.runtime_callback_permit
            .with_permit(self.await_admitted_native_responses())
            .await;
        let candidate = Arc::new(self.make_candidate());
        let abandoned = close_when_abandoned(&candidate.scope);
        let thread_id = thread_id.map(str::to_owned);
        let started = self
            .with_runtime_startup(
                Arc::clone(self).start_candidate(thread_id.clone(), Arc::clone(&candidate)),
            )
            .await;
        let started = match started {
            Ok(started) => started,
            Err(error) => {
                {
                    let _permit = self.runtime_callback_permit.take().await;
                    self.quarantine_native_transport_at_generation(candidate.generation);
                }
                close_scope(candidate.scope.clone()).await;
                abandoned.disarm();
                return Err(error);
            }
        };

        let result = started.started.clone();
        let permit = self.runtime_callback_permit.take().await;
        let (sender, committed) = tokio::sync::oneshot::channel();
        let session = Arc::clone(self);
        let replacement = Arc::clone(&candidate);
        let _ = self
            .session_scope
            .fork_uninterruptible_in(async move {
                let outcome = session
                    .commit_candidate(
                        thread_id,
                        &replacement,
                        started,
                        previous_scope,
                        previous_generation,
                        commit_session_state,
                    )
                    .await;
                drop(permit);
                if outcome.is_err() {
                    replacement.scope.close().await;
                }
                abandoned.disarm();
                let _ = sender.send(outcome);
            })
            .await;
        match committed.await {
            Ok(outcome) => outcome.map(|()| result),
            // The session closed first, so the commit never ran.
            Err(_) => {
                close_scope(candidate.scope.clone()).await;
                Err(AcpError::transport(
                    "replace the ACP runtime",
                    "The ACP session closed.",
                ))
            }
        }
    }

    async fn commit_candidate(
        self: &Arc<Self>,
        thread_id: Option<String>,
        candidate: &Candidate,
        started: StartedCandidate,
        previous_scope: Option<AcpScope>,
        previous_generation: u64,
        commit_session_state: AcpCommitSessionState,
    ) -> Result<(), AcpError> {
        self.await_admitted_native_responses().await;
        self.parts
            .wire_acp_runtime_handlers(
                self,
                &started.runtime,
                candidate.generation,
                AcpHandlerOptions {
                    session_updates: false,
                    terminals: false,
                    mcp: false,
                    scope: Some(candidate.scope.clone()),
                },
            )
            .await?;
        {
            let mut lifecycle = lock(&candidate.lifecycle);
            if let CandidateLifecycle::Terminated(error) = &*lifecycle {
                return Err(error.clone());
            }
            *lifecycle = CandidateLifecycle::Committed;
        }
        self.quarantine_native_transport_at_generation(previous_generation);
        self.with_state(|state| {
            state.runtime = Some(Arc::clone(&started.runtime));
            state.runtime_scope = Some(candidate.scope.clone());
            state.runtime_mcp_bridge = started.mcp_bridge;
            state.open_agent_requests = Arc::clone(&candidate.agent_requests);
            state.runtime_callback_generation = candidate.generation;
        });
        let mcp_context = self.host.read_mcp_context(thread_id).await;
        self.with_state(|state| {
            state
                .terminal_environments
                .prepare(&mcp_context, Some(&started.started.session_id));
        });
        self.parts
            .wire_acp_runtime_terminal_handlers(self, &started.runtime)
            .await;
        commit_session_state(started.started).await;
        loop {
            let buffered = {
                let mut staged = lock(&candidate.staged_session_updates);
                let buffered = staged.as_mut().map(std::mem::take).unwrap_or_default();
                if buffered.is_empty() {
                    *staged = None;
                }
                buffered
            };
            if buffered.is_empty() {
                break;
            }
            for notification in buffered {
                if let Err(error) = self
                    .parts
                    .project_acp_runtime_session_update_effect(self, notification)
                    .await
                {
                    self.host.log_error(
                        "failed to replay staged ACP session update",
                        json!({ "driver": self.driver(), "cause": error.to_string() }),
                    );
                }
            }
        }
        self.parts.cancel_pending_runtime_requests(self, true).await;
        if let Some(scope) = previous_scope {
            scope.close().await;
        }
        Ok(())
    }

    /// `commitReplacementSession`.
    pub async fn commit_replacement_session(
        &self,
        thread_id: Option<&str>,
        candidate: AcpSessionRuntimeStartResult,
    ) {
        let mcp_context = self
            .host
            .read_mcp_context(thread_id.map(str::to_owned))
            .await;
        self.with_state(|state| {
            state
                .terminal_environments
                .remember(&candidate.session_id, &mcp_context);
            state.runtime_restart_required = false;
            state.active_session_id = Some(candidate.session_id.clone());
        });
        self.set_active_session_setup(candidate);
        self.with_state(|state| {
            state.active_selection = None;
            state.active_interaction_mode = None;
            state.prompt_instruction_states.clear();
            state.prompt_runtime_instructions.clear();
            state.restored_instruction_sessions.clear();
            state.delivered_app_context.clear();
            state.compaction_markers.clear();
            state.completed_compaction_ids.clear();
            state.snapshot = empty_snapshot_state();
        });
        let _permit = self.continuation_permit.take().await;
        self.with_state(|state| {
            state.continuation_generation += 1;
            state.stopped_run_quarantine = false;
            state.wake_buffer.clear();
            state.wake_reports = AcpWakeReports::default();
            state.continuation_requested = false;
            state.running_background_task_ids.clear();
            state.detached_background_commands.clear();
            state.ended_background_task_ids.clear();
            state.mid_turn_unreported_completed_task_ids.clear();
            state.handled_background_task_ids_in_active_turn.clear();
            state.carryover_subagents = None;
            state.suppress_post_settle_monitor_prompt = false;
            state.last_turn_route = None;
        });
    }

    /// The first start of `openSession` (`unsetOptionDefaults` to `supportsImagePrompts`): sets
    /// `started` and returns `unsetOptionDefaults` for [`AcpSession::open_provider_session`].
    pub async fn initial_start(self: &Arc<Self>) -> Result<Vec<ProviderOptionSelection>, AcpError> {
        let flavor = self.flavor();
        let thread_id = Some(self.input.thread_id.as_str());
        // Read before the session exists: its own config updates replace what the client showed.
        let unset_option_defaults = match &flavor.unset_option_defaults {
            Some(read) => read().await,
            None => Vec::new(),
        };
        let initial_native_thread_id = self.input.initial_native_thread_id.clone();
        let started = match self
            .start_acp_runtime(thread_id, initial_native_thread_id.clone())
            .await
        {
            Ok(started) => started,
            Err(error) => {
                let failed_to_reopen = matches!(
                    error.method.as_deref(),
                    Some("session/load" | "session/resume")
                );
                let Some(session_id) = initial_native_thread_id.filter(|_| failed_to_reopen) else {
                    return Err(error);
                };
                self.with_state(|state| {
                    state.initial_session_activation_failure = Some((session_id, error));
                    state.item_identity_version = Some(2);
                    state.runtime_restart_required = false;
                });
                let mcp_context = self
                    .host
                    .read_mcp_context(thread_id.map(str::to_owned))
                    .await;
                self.with_state(|state| {
                    state.terminal_environments.prepare_claimable(&mcp_context);
                });
                self.start_acp_runtime(thread_id, None).await?
            }
        };
        self.with_state(|state| {
            state.active_session_id = Some(started.session_id.clone());
            state.loading_session_id = None;
        });
        self.set_active_session_setup(started.clone());
        let mcp_context = self
            .host
            .read_mcp_context(thread_id.map(str::to_owned))
            .await;
        self.with_state(|state| {
            state
                .terminal_environments
                .remember(&started.session_id, &mcp_context);
        });
        self.live_runtime()?.drain_events().await;
        let initialized = &started.initialize_result;
        let steers_with_prompt = flavor
            .steers_with_prompt
            .as_ref()
            .is_some_and(|steers| steers(initialized));
        let forks_from_turn = flavor
            .fork_from_turn
            .as_ref()
            .is_some_and(|fork| (fork.supported)(initialized));
        let capabilities = negotiated_capabilities(
            &self.host.read_capabilities().await,
            &started,
            flavor.model_option_arrives_late,
            forks_from_turn,
            steers_with_prompt,
        );
        let agent = &initialized["agentCapabilities"];
        let can_load_session = agent["loadSession"] == true;
        let can_resume_session = !agent["sessionCapabilities"]["resume"].is_null();
        let supports_image_prompts = acp_supports_image_prompts(
            Some(flavor.supports_image_prompts),
            Some(agent["promptCapabilities"]["image"] == true),
        );
        self.started.get_or_init(|| AcpStartedSession {
            steers_with_prompt,
            capabilities,
            can_load_session,
            can_resume_session,
            supports_image_prompts,
            started,
        });
        Ok(unset_option_defaults
            .into_iter()
            .filter_map(|selection| serde_json::from_value(selection).ok())
            .collect())
    }

    /// `activateSession`.
    pub async fn activate_session(
        &self,
        session_id: &str,
        thread_id: Option<&str>,
    ) -> Result<AcpSessionRuntimeStartResult, AcpActivateSessionError> {
        let initial_failure = self.with_state(|state| {
            state
                .initial_session_activation_failure
                .take_if(|(failed, _)| failed == session_id)
        });
        if let Some((_, error)) = initial_failure {
            return Err(error.into());
        }
        let mcp_context = self
            .host
            .read_mcp_context(thread_id.map(str::to_owned))
            .await;
        let activation = acp_mcp_activation(&mcp_context);
        let activation = AcpSessionActivationOptions {
            mcp_servers: Some(activation.mcp_servers),
            acp_mcp_servers: Some(activation.acp_mcp_servers),
            http_mcp_servers: Some(activation.http_mcp_servers),
        };
        self.with_state(|state| {
            state
                .terminal_environments
                .prepare(&mcp_context, Some(session_id));
            state.loading_session_id = Some(session_id.to_owned());
        });
        let activated = {
            let _ensuring = OnAbandoned::new(|| self.report_startup_phase(None));
            // Declared second, so it runs before the startup phase is cleared.
            let failed =
                OnAbandoned::new(|| self.with_state(|state| state.loading_session_id = None));
            let (can_load, can_resume) = self.started.get().map_or((false, false), |started| {
                (started.can_load_session, started.can_resume_session)
            });
            if !can_load && !can_resume {
                return Err(AcpActivateSessionError::Protocol(
                    ProviderAdapterV2Error::Protocol {
                        driver: self.driver().to_owned(),
                        detail: format!("ACP driver cannot load or resume session {session_id}"),
                        reason: None,
                        payload: None,
                        cause: None,
                    },
                ));
            }
            self.report_startup_phase(Some("resume"));
            let runtime = self.live_runtime()?;
            let activated = if can_load {
                runtime.load_session(session_id, activation).await?
            } else {
                runtime.resume_session(session_id, activation).await?
            };
            failed.disarm();
            activated
        };
        let mcp_context = self
            .host
            .read_mcp_context(thread_id.map(str::to_owned))
            .await;
        self.with_state(|state| {
            state
                .terminal_environments
                .remember(&activated.session_id, &mcp_context);
        });
        Ok(activated)
    }

    /// `flavor.resolveModelId?.(modelSelection) ?? modelSelection.model`.
    fn requested_model(&self, model_selection: &ModelSelection) -> String {
        self.flavor()
            .resolve_model_id
            .as_ref()
            .and_then(|resolve| resolve(model_selection))
            .unwrap_or_else(|| model_selection.model.clone())
    }

    fn is_custom_model(&self, model: &str) -> bool {
        self.flavor()
            .custom_models
            .as_ref()
            .is_some_and(|models| models.iter().any(|custom| custom == model))
    }

    fn active_models(&self) -> Option<Value> {
        self.with_state(|state| {
            state
                .active_session_setup
                .as_ref()
                .and_then(|setup| setup.session_setup_result.get("models"))
                .cloned()
        })
    }

    /// `validateModelSelection`.
    pub async fn validate_model_selection(
        &self,
        model_selection: &ModelSelection,
    ) -> Result<(), AcpSessionConfigureError> {
        let model = self.requested_model(model_selection);
        if self.flavor().apply_model_selection.is_some()
            || matches!(model.as_str(), "" | "default" | "auto")
            || self.is_custom_model(&model)
        {
            return Ok(());
        }
        let config_options = Value::Array(self.live_runtime()?.get_config_options().await);
        let available = match find_model_config_option(Some(&config_options)) {
            Some(option) => Some(offers(option, &model)),
            None => self
                .active_models()
                .filter(|models| !models.is_null())
                .map(|models| offers_model(&models, &model)),
        };
        if available == Some(false) {
            return Err(AcpModelSelectionError {
                model: model_selection.model.clone(),
                cause: Box::new(AcpError::invalid_params(
                    "The requested model is not available in this session.",
                )),
            }
            .into());
        }
        Ok(())
    }

    /// Applies the model and returns the id the session now uses, when it is known.
    async fn apply_model(
        &self,
        start_result: &AcpSessionRuntimeStartResult,
        model_selection: &ModelSelection,
    ) -> Result<Option<String>, AcpSessionConfigureError> {
        let flavor = self.flavor();
        let requested = self.requested_model(model_selection);
        let rejected_model = rejected_model(&model_selection.model);
        if let Some(apply) = &flavor.apply_model_selection {
            return apply(AcpApplyModelSelectionInput {
                runtime: self.live_runtime()?,
                start_result: start_result.clone(),
                model_selection: model_selection.clone(),
            })
            .await
            .map_err(rejected_model);
        }
        if requested.is_empty() {
            return Ok(None);
        }
        // Stored catalog choices can expire; explicitly configured custom IDs are validated by the
        // agent instead.
        let is_custom = self.is_custom_model(&requested);
        let config_options = Value::Array(self.live_runtime()?.get_config_options().await);
        if let Some(option) = find_model_config_option(Some(&config_options)) {
            if !is_custom && !offers(option, &requested) {
                return Ok(None);
            }
            self.live_runtime()?
                .set_config_option(
                    text(option, "id").unwrap_or_default(),
                    OptionValue::String(requested.clone()),
                    AcpSetConfigOptionOptions {
                        allow_unlisted_value: false,
                        resend_current_value: flavor.always_set_model,
                    },
                )
                .await
                .map_err(rejected_model)?;
            return Ok(Some(requested));
        }
        let models = &start_result.session_setup_result["models"];
        if models.is_null() || !is_custom && !offers_model(models, &requested) {
            return Ok(None);
        }
        if text(models, "currentModelId") != Some(&requested) {
            self.live_runtime()?
                .set_session_model(&requested, None)
                .await
                .map_err(rejected_model)?;
        }
        Ok(Some(requested))
    }

    async fn set_option(&self, id: &str, value: OptionValue) -> Result<(), AcpError> {
        self.live_runtime()?
            .set_config_option(id, value, AcpSetConfigOptionOptions::default())
            .await
            .map(drop)
    }

    /// Sends the picked options the live session offers.
    async fn apply_config_selections(
        &self,
        session_id: &str,
        selections: &[ProviderOptionSelection],
        config_options: &[Value],
    ) -> Result<(), AcpError> {
        // Probe descriptors union models; skip options absent from the live session and use agent
        // defaults.
        let unsupported: Vec<&str> = selections
            .iter()
            .map(|selection| selection.id.as_str())
            .filter(|id| option_by_id(config_options, id).is_none())
            .collect();
        if !unsupported.is_empty() {
            self.host.log_warning(
                "ACP session does not expose requested configuration option(s)",
                json!({
                    "driver": self.driver(),
                    "sessionId": session_id,
                    "optionIds": unsupported,
                }),
            );
        }
        for selection in selections {
            let Some(option) = option_by_id(config_options, &selection.id) else {
                continue;
            };
            // Advertised values union models; skip per-model rejections instead of failing session
            // open.
            if is_select(option)
                && let OptionValue::String(value) = &selection.value
                && !offers(option, value)
            {
                continue;
            }
            match self
                .set_option(&selection.id, selection.value.clone())
                .await
            {
                Err(error) if is_invalid_params(&error) => self.host.log_warning(
                    "ACP session rejected a configuration option value",
                    json!({
                        "optionId": selection.id,
                        "value": selection.value,
                        "detail": error.error_message,
                    }),
                ),
                outcome => outcome?,
            }
        }
        Ok(())
    }

    /// Moves the session into the agent's plan mode, remembering what Build used.
    async fn enter_native_plan(
        &self,
        session_id: &str,
        mode_state: Option<&crate::acp_session_config::AcpSessionModeState>,
        plan_sensitive_options: &[&Value],
    ) -> Result<(), AcpError> {
        self.with_state(|state| {
            state
                .native_build_configuration_by_session_id
                .entry(session_id.to_owned())
                .or_insert_with(|| {
                    Arc::new(AcpNativeBuildConfiguration {
                        mode_id: mode_state.map(|state| state.current_mode_id.clone()),
                        config_options: plan_sensitive_options
                            .iter()
                            .map(|option| AcpSessionConfigValue {
                                id: text(option, "id").unwrap_or_default().to_owned(),
                                value: text(option, "currentValue").unwrap_or_default().to_owned(),
                            })
                            .collect(),
                    })
                });
        });
        if let Some(mode_state) = mode_state
            && let Some(plan_mode) = mode_state
                .available_modes
                .iter()
                .find(|mode| is_acp_plan_mode_id(&mode.id))
            && mode_state.current_mode_id != plan_mode.id
        {
            self.live_runtime()?.set_mode(&plan_mode.id).await?;
        }
        for option in plan_sensitive_options {
            let requested = collect_session_config_option_values(option)
                .into_iter()
                .find(|choice| is_acp_plan_mode_id(choice));
            if let Some(requested) = requested
                && text(option, "currentValue") != Some(&requested)
            {
                self.set_option(
                    text(option, "id").unwrap_or_default(),
                    OptionValue::String(requested),
                )
                .await?;
            }
        }
        Ok(())
    }

    /// Restores the native mode that T3 temporarily replaced for Plan.
    async fn restore_native_build(
        &self,
        session_id: &str,
        has_policy_mode: bool,
        mode_state: Option<&crate::acp_session_config::AcpSessionModeState>,
        config_options: &[Value],
    ) -> Result<(), AcpError> {
        let Some(native_build) = self.with_state(|state| {
            state
                .native_build_configuration_by_session_id
                .get(session_id)
                .cloned()
        }) else {
            return Ok(());
        };
        if !has_policy_mode
            && let (Some(mode_id), Some(mode_state)) = (&native_build.mode_id, mode_state)
            && mode_state.current_mode_id != *mode_id
            && mode_state
                .available_modes
                .iter()
                .any(|mode| mode.id == *mode_id)
        {
            self.live_runtime()?.set_mode(mode_id).await?;
        }
        for saved in &native_build.config_options {
            let Some(option) = config_options
                .iter()
                .find(|option| is_select(option) && text(option, "id") == Some(&saved.id))
            else {
                continue;
            };
            if has_policy_mode && text(option, "category") == Some("mode") {
                continue;
            }
            if text(option, "currentValue") != Some(&saved.value) && offers(option, &saved.value) {
                self.set_option(&saved.id, OptionValue::String(saved.value.clone()))
                    .await?;
            }
        }
        self.with_state(|state| {
            state
                .native_build_configuration_by_session_id
                .remove(session_id);
        });
        Ok(())
    }

    /// `configureSession`.
    pub async fn configure_session(
        &self,
        start_result: &AcpSessionRuntimeStartResult,
        model_selection: &ModelSelection,
        runtime_policy: &ProviderAdapterV2RuntimePolicy,
        unset_option_defaults: Vec<ProviderOptionSelection>,
    ) -> Result<(), AcpSessionConfigureError> {
        let flavor = self.flavor();
        let session_id = start_result.session_id.as_str();
        self.with_state(|state| state.active_selection = None);
        self.validate_model_selection(model_selection).await?;
        if let Some(applied) = self.apply_model(start_result, model_selection).await? {
            self.with_state(|state| {
                if let Some(setup) = state.active_session_setup.as_mut()
                    && let Some(models) = setup
                        .session_setup_result
                        .get_mut("models")
                        .filter(|models| !models.is_null())
                {
                    models["currentModelId"] = json!(applied);
                }
            });
        }
        let config_options = self.live_runtime()?.get_config_options().await;
        let selections = option_selections(
            self,
            model_selection,
            runtime_policy,
            unset_option_defaults,
            &config_options,
        );
        // A native option can carry the synthetic id; then it is an ordinary option.
        let is_synthetic_mode = |selection: &ProviderOptionSelection| {
            selection.id == ACP_SESSION_MODE_OPTION_ID
                && option_by_id(&config_options, ACP_SESSION_MODE_OPTION_ID).is_none()
        };
        let mode_selection = selections
            .iter()
            .find(|selection| is_synthetic_mode(selection))
            .cloned();
        let config_selections: Vec<_> = selections
            .into_iter()
            .filter(|selection| !is_synthetic_mode(selection))
            .collect();
        self.apply_config_selections(session_id, &config_selections, &config_options)
            .await?;
        let policy_config = flavor
            .session_config_for_policy
            .as_ref()
            .map(|config| config(runtime_policy))
            .unwrap_or_default();
        for selection in policy_config {
            let options = self.live_runtime()?.get_config_options().await;
            let Some(option) =
                option_by_id(&options, &selection.id).filter(|option| is_select(option))
            else {
                continue;
            };
            if text(option, "currentValue") != Some(&selection.value)
                && offers(option, &selection.value)
            {
                self.set_option(&selection.id, OptionValue::String(selection.value.clone()))
                    .await?;
            }
        }
        let policy_mode = flavor
            .session_mode_for_policy
            .as_ref()
            .and_then(|mode| mode(runtime_policy));
        let mode_locked = flavor.lock_session_mode_to_policy && policy_mode.is_some();
        if let Some(policy_mode) = &policy_mode {
            self.live_runtime()?.set_mode(policy_mode).await?;
        }
        let mode_state = self.live_runtime()?.get_mode_state().await;
        if !mode_locked
            && let Some(ProviderOptionSelection {
                value: OptionValue::String(selected),
                ..
            }) = &mode_selection
            && let Some(mode_state) = &mode_state
            && mode_state.current_mode_id != *selected
            && mode_state
                .available_modes
                .iter()
                .any(|mode| mode.id == *selected)
        {
            self.live_runtime()?.set_mode(selected).await?;
        }
        let mode_state = self.live_runtime()?.get_mode_state().await;
        let config_options = self.live_runtime()?.get_config_options().await;
        if runtime_policy.interaction_mode == ProviderInteractionMode::Plan {
            let plan_sensitive_options: Vec<&Value> = config_options
                .iter()
                .filter(|option| is_select(option) && has_mode_category(option))
                .collect();
            self.enter_native_plan(session_id, mode_state.as_ref(), &plan_sensitive_options)
                .await?;
        } else {
            self.restore_native_build(
                session_id,
                policy_mode.is_some(),
                mode_state.as_ref(),
                &config_options,
            )
            .await?;
        }
        self.validate_model_selection(model_selection).await?;
        let modes: AcpOrderedMap<String> = self.read_modes().await.unwrap_or_default();
        self.with_state(|state| {
            state.configured_modes = modes;
            state.configured_runtime_mode = Some(runtime_policy.runtime_mode);
        });
        if let Some(on_update) = &flavor.on_session_configuration_update {
            let config_options = self.live_runtime()?.get_config_options().await;
            let mode_state = self.live_runtime()?.get_mode_state().await;
            on_update(config_options, mode_state, self.active_models()).await;
        }
        Ok(())
    }
}

impl AcpRuntimeStartPart for AcpAdapterParts {
    fn restart_acp_runtime<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        thread_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), AcpError>> {
        Box::pin(session.restart_acp_runtime(thread_id))
    }
    fn start_replacement_acp_runtime<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        thread_id: Option<&'a str>,
        commit_session_state: AcpCommitSessionState,
    ) -> BoxFuture<'a, Result<AcpSessionRuntimeStartResult, AcpError>> {
        Box::pin(session.start_replacement_acp_runtime(thread_id, commit_session_state))
    }
    fn commit_replacement_session<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        thread_id: Option<&'a str>,
        candidate: AcpSessionRuntimeStartResult,
    ) -> BoxFuture<'a, ()> {
        Box::pin(session.commit_replacement_session(thread_id, candidate))
    }
    fn activate_session<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        session_id: &'a str,
        thread_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<AcpSessionRuntimeStartResult, AcpActivateSessionError>> {
        Box::pin(session.activate_session(session_id, thread_id))
    }
    fn validate_model_selection<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        model_selection: &'a ModelSelection,
    ) -> BoxFuture<'a, Result<(), AcpSessionConfigureError>> {
        Box::pin(session.validate_model_selection(model_selection))
    }
    fn configure_session<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        start_result: &'a AcpSessionRuntimeStartResult,
        model_selection: &'a ModelSelection,
        runtime_policy: &'a ProviderAdapterV2RuntimePolicy,
        unset_option_defaults: Vec<ProviderOptionSelection>,
    ) -> BoxFuture<'a, Result<(), AcpSessionConfigureError>> {
        Box::pin(session.configure_session(
            start_result,
            model_selection,
            runtime_policy,
            unset_option_defaults,
        ))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::collections::{HashMap, VecDeque};

    use pretty_assertions::assert_eq;
    use tokio::task::JoinHandle;

    use super::super::acp_completed_turn_should_terminalize_tool::AcpCarryoverSubagents;
    use super::super::acp_runtime::AcpSharedProcessPoolRef;
    use super::super::acp_session::{AcpSessionFlavor, AcpTurnRoute};
    use super::super::acp_session_test_support::{RecordingRuntime, TestSession, subagent};
    use super::super::node_status::AcpDeferred;
    use super::*;
    use crate::acp_session_config::{AcpSessionMode, AcpSessionModeState};

    type Started = Result<AcpSessionRuntimeStartResult, AcpError>;

    /// `makeRuntime` that hands out the runtimes it was given, and keeps each input.
    #[derive(Default)]
    struct Factory {
        runtimes: Mutex<VecDeque<Arc<RecordingRuntime>>>,
        inputs: Mutex<Vec<AcpAdapterV2RuntimeInput<AcpSharedProcessPoolRef>>>,
        /// When set, `makeRuntime` waits for it.
        gate: Mutex<Option<AcpDeferred>>,
    }

    impl Factory {
        fn install(self: &Arc<Self>, flavor: &mut AcpSessionFlavor) {
            let factory = Arc::clone(self);
            flavor.make_runtime = Arc::new(move |input| {
                lock(&factory.inputs).push(input);
                let gate = lock(&factory.gate).clone();
                let runtime = lock(&factory.runtimes).pop_front();
                Box::pin(async move {
                    if let Some(gate) = gate {
                        gate.wait().await;
                    }
                    let runtime: AcpRuntimeRef =
                        runtime.ok_or_else(|| AcpError::invalid_params("no runtime"))?;
                    Ok(runtime)
                })
            });
        }

        fn add(&self, start: Started) -> Arc<RecordingRuntime> {
            let runtime = Arc::new(RecordingRuntime::default());
            runtime.calls.queue("start", start);
            lock(&self.runtimes).push_back(Arc::clone(&runtime));
            runtime
        }

        fn resumes(&self) -> Vec<Option<String>> {
            lock(&self.inputs)
                .iter()
                .map(|input| input.resume_session_id.clone())
                .collect()
        }

        /// Ends the process of the `index`th runtime.
        async fn terminate(&self, index: usize, detail: &str) {
            let on_termination = Arc::clone(&lock(&self.inputs)[index].on_termination);
            on_termination(AcpError::transport(detail, "exit")).await;
        }
    }

    async fn open() -> (TestSession, Arc<Factory>) {
        open_with(|_| {}).await
    }

    async fn open_with(
        configure: impl FnOnce(&mut AcpSessionFlavor),
    ) -> (TestSession, Arc<Factory>) {
        let factory = Arc::new(Factory::default());
        let test = TestSession::open(|flavor| {
            factory.install(flavor);
            configure(flavor);
        })
        .await;
        test.session.add_runtime_scope_finalizer().await;
        (test, factory)
    }

    fn started(session_id: &str) -> AcpSessionRuntimeStartResult {
        AcpSessionRuntimeStartResult {
            session_id: session_id.to_owned(),
            initialize_result: json!({}),
            session_setup_result: json!({}),
        }
    }

    fn method_error(method: &str) -> AcpError {
        AcpError {
            method: Some(method.to_owned()),
            ..AcpError::invalid_params("stale")
        }
    }

    fn wires(test: &TestSession, times: usize) {
        for _ in 0..times {
            test.parts
                .queue("wire_acp_runtime_handlers", Ok::<(), AcpError>(()));
        }
    }

    fn is_live(test: &TestSession, runtime: &Arc<RecordingRuntime>) -> bool {
        let expected: AcpRuntimeRef = runtime.clone();
        test.session
            .runtime()
            .is_some_and(|live| Arc::ptr_eq(&live, &expected))
    }

    fn disposed(runtime: &RecordingRuntime) -> bool {
        runtime.calls.calls().contains(&"dispose")
    }

    fn loading(test: &TestSession) -> Option<String> {
        test.session
            .with_state(|state| state.loading_session_id.clone())
    }

    /// A session whose first runtime runs, and the factory for the next one.
    async fn running() -> (TestSession, Arc<Factory>, Arc<RecordingRuntime>) {
        let (test, factory) = open().await;
        let first = factory.add(Ok(started("root")));
        wires(&test, 1);
        test.session.restart_acp_runtime(None).await.unwrap();
        test.parts.take_calls();
        (test, factory, first)
    }

    fn no_commit() -> AcpCommitSessionState {
        Box::new(|_| Box::pin(std::future::ready(())))
    }

    fn replace(test: &TestSession, commit: AcpCommitSessionState) -> JoinHandle<Started> {
        let session = Arc::clone(&test.session);
        tokio::spawn(async move {
            session
                .start_replacement_acp_runtime(Some("thread"), commit)
                .await
        })
    }

    async fn send_update(runtime: &RecordingRuntime, name: &str) {
        let handler = lock(&runtime.notification_handlers)["handle_session_update"].clone();
        handler(json!({ "sessionId": name })).await.unwrap();
    }

    // Port of the start in "loads the persisted ACP session during startup without creating a
    // throwaway session".
    #[tokio::test]
    async fn starts_with_the_persisted_session() {
        let (test, factory) = open_with(|flavor| {
            flavor.steers_with_prompt = Some(Arc::new(|initialized| initialized["steer"] == true));
            flavor.unset_option_defaults = Some(Arc::new(|| {
                Box::pin(std::future::ready(vec![
                    json!({ "id": "effort", "value": "high" }),
                ]))
            }));
        })
        .await;
        let result = AcpSessionRuntimeStartResult {
            initialize_result: json!({
                "steer": true,
                "agentCapabilities": {
                    "loadSession": true,
                    "sessionCapabilities": { "resume": {} },
                    "promptCapabilities": { "image": true },
                },
            }),
            ..started("root")
        };
        let runtime = factory.add(Ok(result.clone()));
        wires(&test, 1);

        let unset = test.session.initial_start().await.unwrap();

        assert_eq!(
            unset,
            [ProviderOptionSelection {
                id: "effort".to_owned(),
                value: OptionValue::String("high".to_owned()),
            }]
        );
        assert_eq!(factory.resumes(), [Some("root".to_owned())]);
        assert_eq!(
            lock(&factory.inputs)[0].agent_scope_thread_id.as_deref(),
            Some("thread")
        );
        assert_eq!(runtime.calls.calls(), ["start", "drain_events"]);
        assert_eq!(test.parts.calls(), ["wire_acp_runtime_handlers"]);
        assert_eq!(loading(&test), None);
        let session = &test.session;
        session.with_state(|state| {
            assert_eq!(state.active_session_id.as_deref(), Some("root"));
            assert_eq!(state.item_identity_version, None);
            assert_eq!(state.active_session_setup, Some(result.clone()));
        });
        let kept = session.started.get().unwrap();
        assert_eq!(kept.started, result);
        assert!(kept.steers_with_prompt);
        assert!(kept.can_load_session);
        assert!(kept.can_resume_session);
        assert!(kept.supports_image_prompts);
    }

    // Port of the start in "preserves new-session fallback when an eager ACP session load is
    // stale", and of the first refusal of its `resumeThread`.
    #[tokio::test]
    async fn starts_a_new_session_when_the_persisted_one_is_stale() {
        for method in ["session/load", "session/resume"] {
            let (test, factory) = open().await;
            let stale = factory.add(Err(method_error(method)));
            let fresh = factory.add(Ok(started("fresh")));
            wires(&test, 2);

            test.session.initial_start().await.unwrap();

            assert_eq!(factory.resumes(), [Some("root".to_owned()), None]);
            assert!(disposed(&stale));
            assert!(!disposed(&fresh));
            assert!(is_live(&test, &fresh));
            test.session.with_state(|state| {
                assert_eq!(state.item_identity_version, Some(2));
                assert_eq!(state.active_session_id.as_deref(), Some("fresh"));
            });

            let error = test
                .session
                .activate_session("root", Some("thread"))
                .await
                .unwrap_err();
            assert!(
                matches!(error, AcpActivateSessionError::Acp(error) if error == method_error(method))
            );
            test.session
                .with_state(|state| assert!(state.initial_session_activation_failure.is_none()));
        }
    }

    #[tokio::test]
    async fn other_start_failures_are_final() {
        let (test, factory) = open().await;
        let runtime = factory.add(Err(method_error("initialize")));
        wires(&test, 1);

        let error = test.session.initial_start().await.unwrap_err();

        assert_eq!(error, method_error("initialize"));
        assert_eq!(factory.resumes().len(), 1);
        assert_eq!(loading(&test), None);
        assert!(test.session.started.get().is_none());
        test.session.session_scope.close().await;
        assert!(disposed(&runtime));
    }

    #[tokio::test]
    async fn an_interrupted_start_forgets_the_loading_session() {
        let (test, factory) = open().await;
        *lock(&factory.gate) = Some(AcpDeferred::new());
        let session = Arc::clone(&test.session);
        let start = tokio::spawn(async move { session.initial_start().await.map(drop) });
        test.settle().await;
        assert_eq!(loading(&test).as_deref(), Some("root"));

        start.abort();
        assert!(start.await.unwrap_err().is_cancelled());

        assert_eq!(loading(&test), None);
    }

    #[tokio::test]
    async fn closing_the_session_during_a_start_ends_the_process() {
        let (test, factory) = open().await;
        let gate = AcpDeferred::new();
        *lock(&factory.gate) = Some(gate.clone());
        let runtime = factory.add(Ok(started("root")));
        wires(&test, 1);
        let session = Arc::clone(&test.session);
        let restart = tokio::spawn(async move { session.restart_acp_runtime(None).await });
        test.settle().await;

        test.session.session_scope.close().await;
        assert!(!disposed(&runtime));
        gate.succeed(());
        restart.await.unwrap().unwrap();

        assert!(disposed(&runtime));
    }

    #[tokio::test]
    async fn a_start_after_the_session_closed_ends_its_process() {
        let (test, factory) = open().await;
        let runtime = factory.add(Ok(started("root")));
        wires(&test, 1);
        test.session.session_scope.close().await;

        test.session.restart_acp_runtime(None).await.unwrap();

        assert!(disposed(&runtime));
    }

    #[tokio::test]
    async fn a_restart_closes_the_previous_runtime_first() {
        let (test, factory, first) = running().await;
        let first_requests = test
            .session
            .with_state(|state| Arc::clone(&state.open_agent_requests));
        let second = factory.add(Ok(started("root")));
        wires(&test, 1);

        test.session
            .restart_acp_runtime(Some("thread"))
            .await
            .unwrap();

        assert!(disposed(&first));
        assert!(is_live(&test, &second));
        assert!(second.calls.calls().is_empty());
        assert_eq!(factory.resumes(), [None, None]);
        assert!(!Arc::ptr_eq(
            &first_requests,
            &test
                .session
                .with_state(|state| Arc::clone(&state.open_agent_requests))
        ));
    }

    #[tokio::test]
    async fn runs_the_startup_inside_the_flavors_wrapper() {
        let (test, factory) = open_with(|flavor| {
            flavor.with_runtime_startup = Some(Arc::new(|startup| {
                Box::pin(async move {
                    assert!(startup.await);
                })
            }));
        })
        .await;
        factory.add(Ok(started("root")));
        wires(&test, 1);
        assert_eq!(
            test.session
                .start_acp_runtime(None, Some("root".to_owned()))
                .await,
            Ok(started("root"))
        );
        // Only a failure clears it here; `initial_start` clears it after a success.
        assert_eq!(loading(&test).as_deref(), Some("root"));

        let (test, factory) = open_with(|flavor| {
            flavor.with_runtime_startup = Some(Arc::new(|_| Box::pin(std::future::ready(()))));
        })
        .await;
        let error = test
            .session
            .start_acp_runtime(None, None)
            .await
            .unwrap_err();
        assert_eq!(error.tag(), "AcpTransportError");
        assert!(factory.resumes().is_empty());
    }

    #[tokio::test]
    async fn bridges_mcp_only_with_an_endpoint_and_an_authorization() {
        let (test, factory) = open().await;
        factory.add(Ok(started("root")));
        factory.add(Ok(started("root")));
        wires(&test, 2);
        let has_bridge = || {
            test.session
                .with_state(|state| state.runtime_mcp_bridge.is_some())
        };
        lock(&test.host.mcp_context).endpoint = Some("http://127.0.0.1:1/mcp".to_owned());
        test.session.restart_acp_runtime(None).await.unwrap();
        assert!(!has_bridge());

        lock(&test.host.mcp_context).authorization = Some("Bearer test".to_owned());
        test.session.restart_acp_runtime(None).await.unwrap();
        assert!(has_bridge());
    }

    #[tokio::test]
    async fn a_replacement_takes_over_after_it_started() {
        let (test, factory, first) = running().await;
        let second = factory.add(Ok(started("second")));
        wires(&test, 1);
        for _ in 0..2 {
            test.parts.queue(
                "project_acp_runtime_session_update_effect",
                Ok::<(), AcpError>(()),
            );
        }
        let session = Arc::downgrade(&test.session);
        let (old, new) = (Arc::clone(&first), Arc::clone(&second));
        let commit: AcpCommitSessionState = Box::new(move |started| {
            Box::pin(async move {
                assert_eq!(started.session_id, "second");
                let session = session.upgrade().unwrap();
                let live = session.runtime().unwrap();
                let expected: AcpRuntimeRef = new.clone();
                assert!(Arc::ptr_eq(&live, &expected));
                assert!(!disposed(&old));
                // Updates that arrive before the commit ends are replayed, not lost.
                send_update(&new, "a").await;
                send_update(&new, "b").await;
            })
        });

        let result = replace(&test, commit).await.unwrap();

        assert_eq!(result, Ok(started("second")));
        assert_eq!(
            test.parts.take_calls(),
            [
                "wire_acp_runtime_mcp_handlers",
                "wire_acp_runtime_handlers",
                "wire_acp_runtime_terminal_handlers",
                "project_acp_runtime_session_update_effect",
                "project_acp_runtime_session_update_effect",
                "cancel_pending_runtime_requests",
            ]
        );
        assert!(disposed(&first));
        assert!(!disposed(&second));
        assert!(is_live(&test, &second));
        assert_eq!(
            test.session
                .with_state(|state| state.runtime_callback_generation),
            1
        );

        test.parts
            .queue("project_acp_runtime_session_update", Ok::<(), AcpError>(()));
        send_update(&second, "live").await;
        assert_eq!(
            test.parts.take_calls(),
            ["project_acp_runtime_session_update"]
        );
        test.session.session_scope.close().await;
        assert!(disposed(&second));
    }

    #[tokio::test]
    async fn a_failed_replay_does_not_stop_the_replacement() {
        let (test, factory, _first) = running().await;
        let second = factory.add(Ok(started("second")));
        wires(&test, 1);
        for answer in [Err(AcpError::invalid_params("bad")), Ok(())] {
            test.parts
                .queue::<Result<(), AcpError>>("project_acp_runtime_session_update_effect", answer);
        }
        let new = Arc::clone(&second);
        let commit: AcpCommitSessionState = Box::new(move |_| {
            Box::pin(async move {
                send_update(&new, "a").await;
                send_update(&new, "b").await;
            })
        });

        replace(&test, commit).await.unwrap().unwrap();

        assert_eq!(
            *lock(&test.host.logs),
            ["failed to replay staged ACP session update"]
        );
        assert!(is_live(&test, &second));
    }

    // Port of the replacement in "quarantines callbacks from a failed rollback replacement before
    // retrying".
    #[tokio::test]
    async fn a_replacement_that_fails_after_its_spawn_ends_its_process() {
        let (test, factory, first) = running().await;
        let failed = factory.add(Err(method_error("session/new")));

        let result = replace(&test, no_commit()).await.unwrap();

        assert_eq!(result, Err(method_error("session/new")));
        assert!(disposed(&failed));
        assert!(!disposed(&first));
        assert!(is_live(&test, &first));
        assert_eq!(
            test.session
                .with_state(|state| state.runtime_callback_generation),
            0
        );
        // The dead candidate reaches neither the live turn nor the restart flag.
        factory.terminate(1, "late").await;
        test.session
            .with_state(|state| assert!(!state.runtime_restart_required));

        let retried = factory.add(Ok(started("retried")));
        wires(&test, 1);
        replace(&test, no_commit()).await.unwrap().unwrap();
        assert!(is_live(&test, &retried));
        assert_eq!(
            test.session
                .with_state(|state| state.runtime_callback_generation),
            2
        );
    }

    #[tokio::test]
    async fn a_replacement_that_cannot_wire_its_handlers_ends_its_process() {
        let (test, factory, first) = running().await;
        let failed = factory.add(Ok(started("second")));
        test.parts.queue::<Result<(), AcpError>>(
            "wire_acp_runtime_handlers",
            Err(AcpError::invalid_params("wire")),
        );

        let result = replace(&test, no_commit()).await.unwrap();

        assert_eq!(result, Err(AcpError::invalid_params("wire")));
        assert!(disposed(&failed));
        assert!(is_live(&test, &first));
    }

    #[tokio::test]
    async fn a_replacement_that_dies_before_its_commit_is_not_installed() {
        let (test, factory, first) = running().await;
        let dead = factory.add(Ok(started("second")));
        wires(&test, 1);
        let permit = test.session.runtime_callback_permit.take().await;
        let gate = AcpDeferred::new();
        *lock(&factory.gate) = Some(gate.clone());
        let replacing = replace(&test, no_commit());
        drop(permit);
        test.settle().await;
        // Held again, so the replacement starts but waits for its commit.
        let permit = test.session.runtime_callback_permit.take().await;
        gate.succeed(());
        test.settle().await;
        factory.terminate(1, "first").await;
        factory.terminate(1, "second").await;
        drop(permit);

        let result = replacing.await.unwrap();

        assert_eq!(result, Err(AcpError::transport("first", "exit")));
        assert!(disposed(&dead));
        assert!(!disposed(&first));
        assert!(is_live(&test, &first));
    }

    #[tokio::test]
    async fn a_committed_replacement_that_dies_requires_a_restart() {
        let (test, factory, _first) = running().await;
        factory.add(Ok(started("second")));
        wires(&test, 1);
        replace(&test, no_commit()).await.unwrap().unwrap();

        factory.terminate(1, "died").await;

        test.session
            .with_state(|state| assert!(state.runtime_restart_required));
    }

    #[tokio::test]
    async fn an_interrupted_replacement_ends_its_process() {
        let (test, factory) = open_with(|flavor| {
            flavor.with_runtime_startup = Some(Arc::new(|startup| {
                Box::pin(async move {
                    startup.await;
                    std::future::pending::<()>().await;
                })
            }));
        })
        .await;
        let first = factory.add(Ok(started("root")));
        wires(&test, 1);
        test.session.restart_acp_runtime(None).await.unwrap();
        let second = factory.add(Ok(started("second")));
        let replacing = replace(&test, no_commit());
        test.settle().await;
        assert_eq!(second.calls.calls(), ["start"]);

        replacing.abort();
        assert!(replacing.await.unwrap_err().is_cancelled());
        test.settle().await;

        assert!(disposed(&second));
        assert!(!disposed(&first));
        assert!(is_live(&test, &first));
    }

    #[tokio::test]
    async fn an_interrupt_during_the_commit_does_not_stop_it() {
        let (test, factory, first) = running().await;
        let second = factory.add(Ok(started("second")));
        wires(&test, 1);
        let gate = AcpDeferred::new();
        let held = gate.clone();
        let replacing = replace(
            &test,
            Box::new(move |_| Box::pin(async move { held.wait().await })),
        );
        test.settle().await;
        assert!(is_live(&test, &second));

        replacing.abort();
        assert!(replacing.await.unwrap_err().is_cancelled());
        assert!(!disposed(&first));
        gate.succeed(());
        test.settle().await;

        assert!(disposed(&first));
        assert!(!disposed(&second));
        assert!(
            test.session
                .runtime_callback_permit
                .take_if_available()
                .is_some()
        );
    }

    #[tokio::test]
    async fn closing_the_session_before_the_commit_ends_the_replacement() {
        let (test, factory, first) = running().await;
        let gate = AcpDeferred::new();
        *lock(&factory.gate) = Some(gate.clone());
        let second = factory.add(Ok(started("second")));
        let replacing = replace(&test, no_commit());
        test.settle().await;

        test.session.session_scope.close().await;
        assert!(disposed(&first));
        gate.succeed(());
        let result = replacing.await.unwrap();

        assert_eq!(result.unwrap_err().tag(), "AcpTransportError");
        assert!(disposed(&second));
        assert!(is_live(&test, &first));
    }

    #[tokio::test]
    async fn committing_a_replacement_session_forgets_the_old_conversation() {
        let (test, _factory) = open().await;
        let environment = HashMap::from([("KEY".to_owned(), "value".to_owned())]);
        lock(&test.host.mcp_context).process_environment = Some(environment.clone());
        test.session.with_state(|state| {
            state.runtime_restart_required = true;
            state.active_selection = Some(test.session.input.model_selection.clone());
            state.active_interaction_mode = Some(ProviderInteractionMode::Plan);
            state
                .prompt_runtime_instructions
                .insert("root".to_owned(), "old".to_owned());
            state
                .delivered_app_context
                .insert("root".to_owned(), HashMap::new());
            state.compaction_markers.insert("root".to_owned(), 1);
            state.completed_compaction_ids.insert("done".to_owned());
            state.snapshot.order.push("message".to_owned());
            state.stopped_run_quarantine = true;
            state.wake_buffer.push(json!({}));
            state.continuation_requested = true;
            state.running_background_task_ids.insert("task".to_owned());
            state
                .ended_background_task_ids
                .insert("ended".to_owned(), ());
            state
                .mid_turn_unreported_completed_task_ids
                .insert("task".to_owned());
            state
                .handled_background_task_ids_in_active_turn
                .insert("task".to_owned());
            state.carryover_subagents = Some(AcpCarryoverSubagents {
                session_id: "root".to_owned(),
                projects_late_terminals: true,
                subagents: vec![subagent()],
            });
            state.suppress_post_settle_monitor_prompt = true;
            state.last_turn_route = Some(AcpTurnRoute {
                thread_id: "thread".to_owned(),
                provider_thread_id: "provider-thread".to_owned(),
            });
        });

        test.session
            .commit_replacement_session(Some("thread"), started("new"))
            .await;

        test.session.with_state(|state| {
            assert!(!state.runtime_restart_required);
            assert_eq!(state.active_session_id.as_deref(), Some("new"));
            assert_eq!(state.active_session_setup, Some(started("new")));
            assert_eq!(state.active_selection, None);
            assert_eq!(state.active_interaction_mode, None);
            assert!(state.prompt_runtime_instructions.is_empty());
            assert!(state.delivered_app_context.is_empty());
            assert!(state.compaction_markers.is_empty());
            assert!(state.completed_compaction_ids.is_empty());
            assert!(state.snapshot.order.is_empty());
            assert_eq!(state.continuation_generation, 1);
            assert!(!state.stopped_run_quarantine);
            assert!(state.wake_buffer.is_empty());
            assert!(!state.continuation_requested);
            assert!(state.running_background_task_ids.is_empty());
            assert!(!state.ended_background_task_ids.contains_key("ended"));
            assert!(state.mid_turn_unreported_completed_task_ids.is_empty());
            assert!(state.handled_background_task_ids_in_active_turn.is_empty());
            assert!(state.carryover_subagents.is_none());
            assert!(!state.suppress_post_settle_monitor_prompt);
            assert_eq!(state.last_turn_route, None);
            assert_eq!(
                state.terminal_environments.environment_for_session("new"),
                Some(environment.clone())
            );
        });
    }

    fn phases(test: &mut TestSession) -> Vec<Value> {
        test.drain()
            .into_iter()
            .map(|event| event["providerSession"]["startupPhase"].clone())
            .collect()
    }

    async fn activatable(can_load: bool, can_resume: bool) -> (TestSession, Arc<RecordingRuntime>) {
        let (test, _factory, runtime) = running().await;
        test.session
            .started
            .set(AcpStartedSession {
                started: started("root"),
                steers_with_prompt: false,
                capabilities: json!({}),
                can_load_session: can_load,
                can_resume_session: can_resume,
                supports_image_prompts: false,
            })
            .unwrap();
        test.session
            .with_state(|state| state.provider_session = Some(json!({ "id": "provider-session" })));
        (test, runtime)
    }

    #[tokio::test]
    async fn activates_a_session_by_load_or_else_by_resume() {
        for (can_load, function) in [(true, "load_session"), (false, "resume_session")] {
            let (mut test, runtime) = activatable(can_load, true).await;
            runtime
                .calls
                .queue::<Started>(function, Ok(started("other")));

            let activated = test
                .session
                .activate_session("other", Some("thread"))
                .await
                .unwrap();

            assert_eq!(activated, started("other"));
            assert_eq!(*lock(&runtime.sent), [(function, json!("other"))]);
            assert_eq!(phases(&mut test), [json!("resume"), Value::Null]);
            // The caller clears it once it adopted the session.
            assert_eq!(loading(&test).as_deref(), Some("other"));
        }
    }

    #[tokio::test]
    async fn a_failed_activation_ends_the_resume_phase() {
        let (mut test, runtime) = activatable(true, false).await;
        runtime
            .calls
            .queue::<Started>("load_session", Err(method_error("session/load")));

        let error = test.session.activate_session("other", None).await;

        assert!(matches!(error, Err(AcpActivateSessionError::Acp(_))));
        assert_eq!(loading(&test), None);
        assert_eq!(phases(&mut test), [json!("resume"), Value::Null]);
    }

    #[tokio::test]
    async fn an_agent_without_load_and_resume_cannot_activate_a_session() {
        let (mut test, runtime) = activatable(false, false).await;

        let error = test
            .session
            .activate_session("other", None)
            .await
            .unwrap_err();

        assert_eq!(
            error.to_string(),
            "test provider protocol error: ACP driver cannot load or resume session other."
        );
        assert!(runtime.calls.calls().is_empty());
        assert_eq!(loading(&test), None);
        assert!(phases(&mut test).is_empty());
    }

    fn select(id: &str, category: &str, current: &str, values: &[&str]) -> Value {
        let options: Vec<Value> = values
            .iter()
            .map(|value| json!({ "value": value, "name": value }))
            .collect();
        json!({
            "id": id,
            "name": id,
            "category": category,
            "type": "select",
            "currentValue": current,
            "options": options,
        })
    }

    fn modes(current: &str, available: &[&str]) -> AcpSessionModeState {
        AcpSessionModeState {
            current_mode_id: current.to_owned(),
            available_modes: available
                .iter()
                .map(|id| AcpSessionMode {
                    id: (*id).to_owned(),
                    name: (*id).to_owned(),
                    description: None,
                })
                .collect(),
        }
    }

    /// Makes a runtime live that keeps answering with this configuration.
    fn configured(
        test: &TestSession,
        options: &[Value],
        mode_state: Option<AcpSessionModeState>,
    ) -> Arc<RecordingRuntime> {
        let runtime = Arc::new(RecordingRuntime::default());
        for _ in 0..24 {
            runtime.calls.queue("get_config_options", options.to_vec());
            runtime.calls.queue("get_mode_state", mode_state.clone());
        }
        let live: AcpRuntimeRef = runtime.clone();
        test.session.with_state(|state| state.runtime = Some(live));
        runtime
    }

    fn accept(runtime: &RecordingRuntime, function: &'static str, times: usize) {
        for _ in 0..times {
            runtime
                .calls
                .queue::<Result<Value, AcpError>>(function, Ok(json!({})));
        }
    }

    fn selection(model: &str, options: &[(&str, &str)]) -> ModelSelection {
        ModelSelection {
            instance_id: "instance".to_owned(),
            model: model.to_owned(),
            options: (!options.is_empty()).then(|| picks(options)),
        }
    }

    fn picks(options: &[(&str, &str)]) -> Vec<ProviderOptionSelection> {
        options
            .iter()
            .map(|(id, value)| ProviderOptionSelection {
                id: (*id).to_owned(),
                value: OptionValue::String((*value).to_owned()),
            })
            .collect()
    }

    fn policy(interaction_mode: ProviderInteractionMode) -> ProviderAdapterV2RuntimePolicy {
        ProviderAdapterV2RuntimePolicy {
            runtime_mode: RuntimeMode::FullAccess,
            interaction_mode,
            cwd: None,
            approval_policy: None,
            sandbox_policy: None,
            max_runtime_mode: None,
            workspace: None,
        }
    }

    async fn configure(
        test: &TestSession,
        selection: &ModelSelection,
        policy: &ProviderAdapterV2RuntimePolicy,
    ) -> Result<(), AcpSessionConfigureError> {
        test.session
            .configure_session(&started("root"), selection, policy, Vec::new())
            .await
    }

    /// `[id, value]` of each option write, and the plain id of each mode or model write.
    fn writes(runtime: &RecordingRuntime) -> Vec<Value> {
        lock(&runtime.sent)
            .iter()
            .map(|(function, sent)| match *function {
                "set_config_option" => json!([sent["id"], sent["value"]]),
                function => json!([function, sent]),
            })
            .collect()
    }

    // Port of the configuration in "reapplies a selection after a switch away from it failed
    // partway".
    #[tokio::test]
    async fn a_failed_switch_forgets_the_active_selection() {
        let (test, _factory) = open().await;
        let default = policy(ProviderInteractionMode::Default);
        let model = |current| select("model", "model", current, &["composer-2", "fast"]);
        let runtime = configured(
            &test,
            &[model("composer-2")],
            Some(modes("ask", &["ask", "code"])),
        );
        accept(&runtime, "set_config_option", 1);
        runtime
            .calls
            .queue::<Result<Value, AcpError>>("set_mode", Err(AcpError::invalid_params("mode")));
        test.session.with_state(|state| {
            state.active_selection = Some(selection("composer-2", &[]));
        });

        let failed = configure(
            &test,
            &selection("fast", &[(ACP_SESSION_MODE_OPTION_ID, "code")]),
            &default,
        )
        .await;

        assert!(matches!(failed, Err(AcpSessionConfigureError::Acp(_))));
        test.session
            .with_state(|state| assert_eq!(state.active_selection, None));
        assert_eq!(
            writes(&runtime),
            [json!(["model", "fast"]), json!(["set_mode", "code"])]
        );

        let runtime = configured(&test, &[model("fast")], None);
        accept(&runtime, "set_config_option", 1);
        configure(&test, &selection("composer-2", &[]), &default)
            .await
            .unwrap();
        assert_eq!(writes(&runtime), [json!(["model", "composer-2"])]);
    }

    // Port of the sent values in "keeps an agent's empty-valued default choice selectable".
    #[tokio::test]
    async fn sends_the_agents_empty_choice_as_an_empty_value() {
        let (test, _factory) = open().await;
        let runtime = configured(
            &test,
            &[select("agent", "other", "", &["", "example"])],
            None,
        );
        accept(&runtime, "set_config_option", 2);
        for value in ["example", ACP_EMPTY_OPTION_VALUE] {
            configure(
                &test,
                &selection("default", &[("agent", value)]),
                &policy(ProviderInteractionMode::Default),
            )
            .await
            .unwrap();
        }
        assert_eq!(
            writes(&runtime),
            [json!(["agent", "example"]), json!(["agent", ""])]
        );
    }

    // Port of the mode writes in "restores the native build mode after a Plan turn that followed a
    // late session/load", for a session whose mode is an option and one whose mode is native.
    #[tokio::test]
    async fn plan_switches_the_native_mode_and_build_restores_it() {
        let (test, _factory) = open().await;
        let values = ["ask", "architect", "code"];
        let build = policy(ProviderInteractionMode::Default);
        let plan = policy(ProviderInteractionMode::Plan);
        let picked = selection("default", &[]);
        let state = |current: &str| {
            (
                [select("mode", "mode", current, &values)],
                Some(modes(current, &values)),
            )
        };

        let (options, mode_state) = state("ask");
        let runtime = configured(&test, &options, mode_state);
        accept(&runtime, "set_config_option", 1);
        accept(&runtime, "set_mode", 1);
        configure(&test, &picked, &plan).await.unwrap();
        let to_plan = [
            json!(["set_mode", "architect"]),
            json!(["mode", "architect"]),
        ];
        assert_eq!(writes(&runtime), to_plan);

        // A second Plan turn keeps what Build used and writes nothing.
        let (options, mode_state) = state("architect");
        let runtime = configured(&test, &options, mode_state.clone());
        configure(&test, &picked, &plan).await.unwrap();
        assert!(writes(&runtime).is_empty());

        let runtime = configured(&test, &options, mode_state);
        accept(&runtime, "set_config_option", 1);
        accept(&runtime, "set_mode", 1);
        configure(&test, &picked, &build).await.unwrap();
        let to_build = [json!(["set_mode", "ask"]), json!(["mode", "ask"])];
        assert_eq!(writes(&runtime), to_build);
        test.session.with_state(|state| {
            assert!(state.native_build_configuration_by_session_id.is_empty());
        });
    }

    #[tokio::test]
    async fn a_policy_mode_wins_over_the_restored_and_the_picked_mode() {
        let (test, _factory) = open_with(|flavor| {
            flavor.lock_session_mode_to_policy = true;
            flavor.session_mode_for_policy = Some(Arc::new(|_| Some("yolo".to_owned())));
        })
        .await;
        test.session.with_state(|state| {
            state.native_build_configuration_by_session_id.insert(
                "root".to_owned(),
                Arc::new(AcpNativeBuildConfiguration {
                    mode_id: Some("ask".to_owned()),
                    config_options: vec![
                        AcpSessionConfigValue {
                            id: "mode".to_owned(),
                            value: "ask".to_owned(),
                        },
                        AcpSessionConfigValue {
                            id: "collaboration".to_owned(),
                            value: "ask".to_owned(),
                        },
                    ],
                }),
            );
        });
        let values = ["ask", "plan"];
        let runtime = configured(
            &test,
            &[
                select("mode", "mode", "plan", &values),
                select("collaboration", "collaboration_mode", "plan", &values),
            ],
            Some(modes("plan", &["ask", "plan", "yolo"])),
        );
        accept(&runtime, "set_mode", 1);
        accept(&runtime, "set_config_option", 1);

        configure(
            &test,
            &selection("default", &[(ACP_SESSION_MODE_OPTION_ID, "ask")]),
            &policy(ProviderInteractionMode::Default),
        )
        .await
        .unwrap();

        assert_eq!(
            writes(&runtime),
            [json!(["set_mode", "yolo"]), json!(["collaboration", "ask"])]
        );
    }

    #[tokio::test]
    async fn skips_and_logs_options_the_session_does_not_take() {
        let (test, _factory) = open_with(|flavor| {
            flavor.owned_model_option_ids = Some(vec!["owned".to_owned()]);
        })
        .await;
        let runtime = configured(
            &test,
            &[
                select("effort", "other", "low", &["low", "high"]),
                select("speed", "other", "slow", &["slow", "fast"]),
                select("owned", "other", "a", &["a", "b"]),
            ],
            None,
        );
        runtime.calls.queue::<Result<Value, AcpError>>(
            "set_config_option",
            Err(AcpError::invalid_params("no")),
        );
        accept(&runtime, "set_config_option", 1);
        let picked = selection(
            "default",
            &[
                ("missing", "x"),
                ("effort", "extreme"),
                ("speed", "fast"),
                ("owned", "b"),
            ],
        );

        test.session
            .configure_session(
                &started("root"),
                &picked,
                &policy(ProviderInteractionMode::Default),
                picks(&[("effort", "high"), ("speed", "slow")]),
            )
            .await
            .unwrap();

        // "extreme" is not advertised, and an unset default never overrides an explicit pick.
        assert_eq!(writes(&runtime), [json!(["speed", "fast"])]);
        assert_eq!(
            *lock(&test.host.logs),
            [
                "ACP session does not expose requested configuration option(s)",
                "ACP session rejected a configuration option value",
            ]
        );
    }

    #[tokio::test]
    async fn applies_unset_defaults_and_keeps_other_option_errors() {
        let (test, _factory) = open().await;
        let runtime = configured(
            &test,
            &[select("effort", "other", "low", &["low", "high"])],
            None,
        );
        let lost = AcpError::transport("write", "closed");
        runtime
            .calls
            .queue::<Result<Value, AcpError>>("set_config_option", Err(lost.clone()));

        let result = test
            .session
            .configure_session(
                &started("root"),
                &selection("default", &[]),
                &policy(ProviderInteractionMode::Default),
                picks(&[("effort", "high")]),
            )
            .await;

        assert!(matches!(result, Err(AcpSessionConfigureError::Acp(error)) if error == lost));
        assert_eq!(writes(&runtime), [json!(["effort", "high"])]);
    }

    #[tokio::test]
    async fn a_picked_mode_stays_within_the_threads_bound() {
        let runtime_mode = |mode: &str| match mode {
            "safe" => Some(RuntimeMode::ApprovalRequired),
            "yolo" => Some(RuntimeMode::FullAccess),
            _ => None,
        };
        // (places modes, runtime mode, max, picked mode, sent)
        let cases = [
            (false, RuntimeMode::FullAccess, None, "yolo", true),
            (false, RuntimeMode::ApprovalRequired, None, "yolo", true),
            (
                false,
                RuntimeMode::FullAccess,
                Some(RuntimeMode::Auto),
                "safe",
                false,
            ),
            (true, RuntimeMode::ApprovalRequired, None, "safe", true),
            (true, RuntimeMode::ApprovalRequired, None, "yolo", false),
            (true, RuntimeMode::ApprovalRequired, None, "other", false),
            (true, RuntimeMode::FullAccess, None, "other", true),
            (
                true,
                RuntimeMode::FullAccess,
                Some(RuntimeMode::Auto),
                "yolo",
                false,
            ),
            (
                true,
                RuntimeMode::FullAccess,
                Some(RuntimeMode::Auto),
                "safe",
                true,
            ),
        ];
        for (places, mode, max, picked, sent) in cases {
            let (test, _factory) = open_with(|flavor| {
                if places {
                    flavor.runtime_mode_for_session_mode = Some(Arc::new(runtime_mode));
                }
            })
            .await;
            let values = ["safe", "yolo", "other", "current"];
            let runtime = configured(&test, &[select("mode", "mode", "current", &values)], None);
            accept(&runtime, "set_config_option", 1);
            configure(
                &test,
                &selection("default", &[("mode", picked)]),
                &ProviderAdapterV2RuntimePolicy {
                    runtime_mode: mode,
                    max_runtime_mode: max,
                    ..policy(ProviderInteractionMode::Default)
                },
            )
            .await
            .unwrap();
            assert_eq!(
                writes(&runtime).len(),
                usize::from(sent),
                "{places} {mode:?} {max:?} {picked}"
            );
        }
    }

    #[tokio::test]
    async fn applies_the_policys_options_that_differ_and_are_offered() {
        let (test, _factory) = open_with(|flavor| {
            flavor.session_config_for_policy = Some(Arc::new(|_| {
                [("a", "on"), ("b", "on"), ("c", "on"), ("d", "on")]
                    .map(|(id, value)| AcpSessionConfigValue {
                        id: id.to_owned(),
                        value: value.to_owned(),
                    })
                    .to_vec()
            }));
        })
        .await;
        let runtime = configured(
            &test,
            &[
                select("a", "other", "off", &["on", "off"]),
                select("b", "other", "on", &["on", "off"]),
                select("c", "other", "off", &["off"]),
            ],
            None,
        );
        accept(&runtime, "set_config_option", 1);
        configure(
            &test,
            &selection("default", &[]),
            &policy(ProviderInteractionMode::Default),
        )
        .await
        .unwrap();
        assert_eq!(writes(&runtime), [json!(["a", "on"])]);
    }

    #[tokio::test]
    async fn switches_the_model_through_the_model_state() {
        let updates = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&updates);
        let (test, _factory) = open_with(|flavor| {
            flavor.on_session_configuration_update =
                Some(Arc::new(move |_options, _modes, models| {
                    lock(&seen).push(models);
                    Box::pin(std::future::ready(()))
                }));
        })
        .await;
        let setup = AcpSessionRuntimeStartResult {
            session_setup_result: json!({ "models": {
                "currentModelId": "a",
                "availableModels": [{ "modelId": "a" }, { "modelId": "b" }],
            } }),
            ..started("root")
        };
        test.session.set_active_session_setup(setup.clone());
        let runtime = configured(&test, &[], None);
        accept(&runtime, "set_session_model", 1);
        let policy = policy(ProviderInteractionMode::Default);
        for model in ["a", "b"] {
            test.session
                .configure_session(&setup, &selection(model, &[]), &policy, Vec::new())
                .await
                .unwrap();
        }
        assert_eq!(writes(&runtime), [json!(["set_session_model", "b"])]);
        let current: Vec<Value> = lock(&updates)
            .iter()
            .map(|models| models.as_ref().unwrap()["currentModelId"].clone())
            .collect();
        assert_eq!(current, [json!("a"), json!("b")]);
        test.session.with_state(|state| {
            assert_eq!(state.configured_runtime_mode, Some(RuntimeMode::FullAccess));
        });
    }

    #[tokio::test]
    async fn rejects_a_model_the_session_does_not_offer() {
        let (test, _factory) = open_with(|flavor| {
            flavor.custom_models = Some(vec!["custom".to_owned()]);
        })
        .await;
        let runtime = configured(&test, &[select("model", "model", "a", &["a"])], None);
        for model in ["", "default", "auto", "custom", "a"] {
            test.session
                .validate_model_selection(&selection(model, &[]))
                .await
                .unwrap();
        }
        assert_eq!(runtime.calls.calls(), ["get_config_options"]);

        let error = test
            .session
            .validate_model_selection(&selection("gone", &[]))
            .await
            .unwrap_err();
        let AcpSessionConfigureError::ModelSelection(error) = error else {
            panic!("unexpected {error}");
        };
        assert_eq!(error.model, "gone");
        assert_eq!(
            error
                .cause
                .downcast_ref::<AcpError>()
                .unwrap()
                .error_message,
            "The requested model is not available in this session."
        );

        // A session that reports no models cannot tell.
        configured(&test, &[], None);
        test.session
            .validate_model_selection(&selection("gone", &[]))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn names_the_model_only_when_the_agent_refused_the_value() {
        let refused = AcpError::invalid_params("no");
        let lost = AcpError::transport("write", "closed");
        for (error, names_model) in [(refused, true), (lost, false)] {
            let (test, _factory) = open_with(|flavor| {
                flavor.custom_models = Some(vec!["custom".to_owned()]);
                flavor.always_set_model = true;
            })
            .await;
            let runtime = configured(&test, &[select("model", "model", "a", &["a"])], None);
            runtime
                .calls
                .queue::<Result<Value, AcpError>>("set_config_option", Err(error));
            let result = configure(
                &test,
                &selection("custom", &[]),
                &policy(ProviderInteractionMode::Default),
            )
            .await
            .unwrap_err();
            assert_eq!(
                matches!(result, AcpSessionConfigureError::ModelSelection(_)),
                names_model
            );
            assert_eq!(lock(&runtime.sent)[0].1["resendCurrentValue"], true);
        }
    }

    #[tokio::test]
    async fn lets_the_flavor_apply_the_model() {
        let (test, _factory) = open_with(|flavor| {
            flavor.apply_model_selection = Some(Arc::new(|input| {
                Box::pin(std::future::ready(Ok(Some(format!(
                    "applied-{}",
                    input.model_selection.model
                )))))
            }));
        })
        .await;
        test.session
            .set_active_session_setup(AcpSessionRuntimeStartResult {
                session_setup_result: json!({ "models": { "currentModelId": "a" } }),
                ..started("root")
            });
        let runtime = configured(&test, &[select("model", "model", "a", &["a"])], None);
        configure(
            &test,
            &selection("b", &[]),
            &policy(ProviderInteractionMode::Default),
        )
        .await
        .unwrap();
        assert!(writes(&runtime).is_empty());
        assert_eq!(
            test.session.active_models(),
            Some(json!({ "currentModelId": "applied-b" }))
        );
    }
}
