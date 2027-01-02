//! One Claude session: its turns, its events, and the operations on its native threads.

use std::collections::HashSet;
use std::future::Future;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use futures::FutureExt as _;
use futures::StreamExt as _;
use futures::future::BoxFuture;
use ortres_provider::adapter_event::ProviderAdapterV2Event;
use ortres_provider::claude_message_text::normalize_claude_session_title;
use ortres_provider::claude_query_options::ClaudeBypassAvailability;
use ortres_provider::claude_query_runner_layer::ClaudeAgentSdkSessionForkInput;
use ortres_provider::claude_query_runner_session::ClaudeAgentSdkQueryRunnerError;
use ortres_provider::claude_result_failure::iso_from_epoch_ms;
use ortres_provider::claude_session_runtime::{
    CLAUDE_QUERY_ENDED_BEFORE_TURN_DETAIL, CLAUDE_STOP_CONFIRM_TIMEOUT_MS, ClaudeAppContext,
    ClaudeQueryExit, ClaudeRequestAnswer, ClaudeSessionRuntime, ClaudeSessionRuntimeError,
    ClaudeStalledTurn, ClaudeSteerStart, ClaudeTurnStart, is_claude_provider_continuation_turn,
};
use ortres_provider::provider_adapter_error::{
    ProviderAdapterFailureReason, ProviderAdapterV2Error,
};
use ortres_provider::provider_adapter_input::{
    PromptSuggestionsFlag, ProviderAdapterV2AppContextEntry, ProviderAdapterV2EnsureThreadInput,
    ProviderAdapterV2InterruptInput, ProviderAdapterV2OpenSessionInput,
    ProviderAdapterV2ResumeTurnInput, ProviderAdapterV2RuntimeRequestResponseInput,
    ProviderAdapterV2SteerInput, ProviderAdapterV2TurnInput, resume_turn_input,
};
use ortres_provider::provider_core::server_id_allocator::derive;
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2ApplyModelSelectionInput, ProviderAdapterV2ApplyThreadTitleInput,
    ProviderAdapterV2AwaitBackgroundTasksInput, ProviderAdapterV2AwaitBackgroundTasksResult,
    ProviderAdapterV2EventStream, ProviderAdapterV2ForkThreadInput,
    ProviderAdapterV2HasPendingBackgroundWorkForThreadOptions, ProviderAdapterV2McpApps,
    ProviderAdapterV2McpSignIn, ProviderAdapterV2ReadThreadSnapshotInput,
    ProviderAdapterV2ResumeThreadInput, ProviderAdapterV2RollbackTarget,
    ProviderAdapterV2RollbackThreadInput, ProviderAdapterV2SessionRuntime,
    ProviderAdapterV2StopSubagentInput, ProviderAdapterV2StopTaskInput,
    ProviderAdapterV2SubagentOutcome, ProviderAdapterV2ThreadSnapshot,
};
use ortres_provider::provider_core::server_random_uuid::random_uuid_v4;
use ortres_provider::provider_options::ModelSelection;
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinSet;

use super::background::{BACKGROUND_MOVE_TIMEOUT, BackgroundWork, continuation_request};
use super::history::{
    NewProviderThread, TranscriptState, fork_up_to_message_id, make_provider_thread, native_id,
    native_thread_id, rollback_resume_session_at, transcript_state,
};
use super::mcp_apps::McpApps;
use super::mcp_sign_in::McpSignIn;
use super::prompt::{
    PromptBudget, PromptInput, add_app_context, make_claude_user_message_with_attachments,
    sdk_user_message, skill_mentions_from,
};
use super::query::{LiveQuery, STOP_CONFIRM_TIMEOUT, driver, no_live_query};
use super::selection::{
    ClaudeHost, apply_prompt_effort_prefix, can_apply_selection_live, compile_selection, to_json,
};
use super::{AdapterState, DRIVER, claude_provider_capabilities_v2, lock, protocol};
use crate::claude_model_options::compile_claude_model_selection;

const RENAME_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a continuation waits for the wake it was started for.
const WAKE_TURN_START_DEADLINE: Duration = Duration::from_secs(2 * 60);
const NO_DEADLINE: i64 = i64::MAX;

pub(super) type Runtime = ClaudeSessionRuntime<ClaudeHost>;
type AdapterResult<T> = Result<T, ProviderAdapterV2Error>;

/// The error that stopped an operation, as the `cause` of the adapter error around it.
pub(super) struct Cause(pub Value);

impl From<Value> for Cause {
    fn from(cause: Value) -> Self {
        Self(cause)
    }
}

impl From<Box<ProviderAdapterV2Error>> for Cause {
    fn from(error: Box<ProviderAdapterV2Error>) -> Self {
        Self(error.to_cause())
    }
}

impl From<ClaudeAgentSdkQueryRunnerError> for Cause {
    fn from(error: ClaudeAgentSdkQueryRunnerError) -> Self {
        Self(error.to_cause())
    }
}

impl From<ClaudeSessionRuntimeError> for Cause {
    fn from(error: ClaudeSessionRuntimeError) -> Self {
        let previous_turn_active = matches!(
            error,
            ClaudeSessionRuntimeError::Protocol {
                reason: Some("previous_turn_active"),
                ..
            }
        );
        let error = ProviderAdapterV2Error::Protocol {
            driver: driver(),
            detail: error.to_string(),
            reason: previous_turn_active
                .then_some(ProviderAdapterFailureReason::PreviousTurnActive),
            payload: None,
            cause: None,
        };
        Self(error.to_cause())
    }
}

impl Cause {
    pub(super) fn boxed(self) -> Option<Box<Value>> {
        Some(Box::new(self.0))
    }
}

/// A failed interrupt, or one the CLI never confirmed.
enum InterruptFailure {
    Failed(Cause),
    NotConfirmed,
}

impl From<Cause> for InterruptFailure {
    fn from(cause: Cause) -> Self {
        Self::Failed(cause)
    }
}

impl From<ClaudeSessionRuntimeError> for InterruptFailure {
    fn from(error: ClaudeSessionRuntimeError) -> Self {
        Self::Failed(error.into())
    }
}

impl From<ClaudeAgentSdkQueryRunnerError> for InterruptFailure {
    fn from(error: ClaudeAgentSdkQueryRunnerError) -> Self {
        Self::Failed(error.into())
    }
}

/// The app context entries the native session does not hold yet.
fn unseen_app_context<'a>(
    app_context: &'a [ProviderAdapterV2AppContextEntry],
    seen: Option<&ClaudeAppContext>,
) -> Vec<&'a ProviderAdapterV2AppContextEntry> {
    app_context
        .iter()
        .filter(|entry| {
            !seen.is_some_and(|seen| {
                seen.iter()
                    .any(|(key, text)| *key == entry.key && *text == entry.text)
            })
        })
        .collect()
}

fn app_context_entries(app_context: &[ProviderAdapterV2AppContextEntry]) -> ClaudeAppContext {
    app_context
        .iter()
        .map(|entry| (entry.key.clone(), entry.text.clone()))
        .collect()
}

pub(super) struct SessionInner {
    pub(super) state: Arc<AdapterState>,
    pub(super) provider_session_id: String,
    provider_session: Value,
    pub(super) session_cwd: String,
    pub(super) prompt_suggestions: Option<PromptSuggestionsFlag>,
    /// Owns what the session's messages mean. Locked before `live`, never while awaiting.
    runtime: Mutex<Runtime>,
    live: Mutex<Option<Arc<LiveQuery>>>,
    /// One prompt is built and committed at a time: each reserves from the same budget.
    prompting: tokio::sync::Mutex<()>,
    pub(super) opened: Mutex<HashSet<String>>,
    /// Sessions Claude Code reported gone on resume; `resume_thread` fails them into a fresh one.
    pub(super) missing: Mutex<HashSet<String>>,
    pub(super) bypass: Mutex<Option<(Option<String>, ClaudeBypassAvailability)>>,
    pub(super) events: mpsc::UnboundedSender<ProviderAdapterV2Event>,
    received: Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<ProviderAdapterV2Event>>>,
    /// When the timer task looks at the runtime next, in milliseconds since 1970.
    scheduled: AtomicI64,
    rescheduled: Arc<Notify>,
    pub(super) background: BackgroundWork,
    pub(super) this: Weak<SessionInner>,
    /// Dropped with the session, which ends its tasks.
    tasks: Mutex<JoinSet<()>>,
}

/// When the runtime has to be looked at again.
fn next_deadline(runtime: &Runtime) -> i64 {
    let flush = runtime
        .next_delta_flush_at_ms()
        .and_then(|at| i64::try_from(at).ok());
    flush
        .into_iter()
        .chain(runtime.next_stall_check_at_ms())
        .min()
        .unwrap_or(NO_DEADLINE)
}

impl SessionInner {
    pub(super) fn now(&self) -> i64 {
        (self.state.input.clock)()
    }

    fn now_iso(&self) -> String {
        iso_from_epoch_ms(self.now())
    }

    /// Runs `step` on the runtime and publishes what it emitted, in order.
    pub(super) fn with_runtime<R>(&self, step: impl FnOnce(&mut Runtime) -> R) -> R {
        let (result, answers) = {
            let mut runtime = lock(&self.runtime);
            let result = step(&mut runtime);
            for event in runtime.take_events() {
                // The receiver lives as long as the session.
                let _ = self.events.send(event);
            }
            for request in runtime.take_continuation_requests() {
                self.state
                    .input
                    .continuation_requests
                    .offer(continuation_request(&self.this, request));
            }
            self.follow_up(&mut runtime);
            if next_deadline(&runtime) < self.scheduled.load(Ordering::Relaxed) {
                self.rescheduled.notify_one();
            }
            (result, runtime.take_request_answers())
        };
        if !answers.is_empty()
            && let Some(live) = self.live()
        {
            for answer in answers {
                let live = Arc::clone(&live);
                self.spawn(async move {
                    match answer {
                        ClaudeRequestAnswer::ToolPermission { request, result } => {
                            live.answer_permission(*request, result).await;
                        }
                        ClaudeRequestAnswer::Callback { request_id, result } => {
                            live.answer_callback(&request_id, Ok(result)).await;
                        }
                    }
                });
            }
        }
        result
    }

    pub(super) fn live(&self) -> Option<Arc<LiveQuery>> {
        lock(&self.live).clone()
    }

    pub(super) fn is_live(&self, live: &Arc<LiveQuery>) -> bool {
        lock(&self.live)
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, live))
    }

    pub(super) fn install_live(&self, live: Arc<LiveQuery>) {
        *lock(&self.live) = Some(live);
    }

    /// Whether `live` still was the live query.
    pub(super) fn remove_live(&self, live: &Arc<LiveQuery>) -> bool {
        let mut current = lock(&self.live);
        let owned = current
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, live));
        if owned {
            *current = None;
        }
        owned
    }

    pub(super) fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) {
        let mut tasks = lock(&self.tasks);
        while tasks.try_join_next().is_some() {}
        tasks.spawn(task);
    }

    /// The live query of a provider thread that is not being closed.
    pub(super) fn live_for(&self, provider_thread: &Value) -> Option<Arc<LiveQuery>> {
        let native_thread_id = native_id(provider_thread)?;
        self.live()
            .filter(|live| live.native_thread_id == native_thread_id)
            .filter(|_| !self.with_runtime(|runtime| runtime.is_query_stopping()))
    }

    /// `applySessionTitle`'s rename: whether it succeeded, or `None` when none was due.
    async fn rename_session(&self, live: &LiveQuery, title: &str) -> Option<bool> {
        let needed = self.with_runtime(|runtime| {
            runtime.session_title_needs_rename(&live.native_thread_id, title)
        });
        if !needed {
            return None;
        }
        let renamed = tokio::time::timeout(RENAME_TIMEOUT, live.query.rename_session(title)).await;
        Some(matches!(renamed, Ok(Ok(()))))
    }

    /// `startTurn`.
    async fn start_turn(self: &Arc<Self>, input: ProviderAdapterV2TurnInput) -> AdapterResult<()> {
        self.begin_turn(&input)
            .await
            .map_err(|cause| ProviderAdapterV2Error::TurnStart {
                driver: driver(),
                thread_id: input.thread_id.clone(),
                provider_thread_id: input.provider_thread["id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                run_id: input.run_id.clone(),
                cause: cause.boxed(),
                refused_before_prompt: None,
            })
    }

    async fn begin_turn(self: &Arc<Self>, input: &ProviderAdapterV2TurnInput) -> Result<(), Cause> {
        self.state.reload_catalog().await?;
        let native_thread_id = native_thread_id(&input.provider_thread)?;
        let turn = to_json(input);
        let prompting = self.prompting.lock().await;
        self.with_runtime(|runtime| runtime.prepare_turn(&turn))?;
        let attached = self.attach_turn(input, turn, &native_thread_id).await;
        drop(prompting);
        let Some((live, message, reserved)) = attached? else {
            return Ok(());
        };
        if let Err(error) = live.query.offer(message, None).await {
            self.with_runtime(|runtime| runtime.release_prompt(&native_thread_id, reserved));
            return Err(error.into());
        }
        Ok(())
    }

    /// Builds the prompt, opens the query and makes the turn active. Returns the prompt to offer.
    async fn attach_turn(
        self: &Arc<Self>,
        input: &ProviderAdapterV2TurnInput,
        turn: Value,
        native_thread_id: &str,
    ) -> Result<Option<(Arc<LiveQuery>, Value, Reservation)>, Cause> {
        let continuation = is_claude_provider_continuation_turn(&turn);
        let resume = input.resume == Some(true);
        // Fresh uuids: native sessions can outlive this database, and Claude skips prompts it
        // recorded before.
        let prompt_uuid = (!continuation).then(random_uuid_v4);
        let policy = self.query_policy(&input.runtime_policy).await?;
        let (remaining, seen) = self.with_runtime(|runtime| {
            (
                runtime.remaining_attachment_budget(native_thread_id),
                runtime.seen_app_context(native_thread_id).cloned(),
            )
        });
        let mut budget = PromptBudget::new(remaining);
        let app_context = input.app_context.as_deref().unwrap_or_default();
        let opened = async {
            let mut context_sent = false;
            let message = match prompt_uuid.as_deref() {
                None => None,
                Some(uuid) if resume => Some(sdk_user_message(json!([]), None, Some(uuid))),
                Some(uuid) => {
                    let mut message = self.turn_message(input, uuid, &mut budget)?;
                    context_sent = add_app_context(
                        &mut message,
                        &unseen_app_context(app_context, seen.as_ref()),
                        &mut budget,
                    );
                    Some(message)
                }
            };
            let live = self.open_query(input, native_thread_id, policy).await?;
            Ok::<_, Cause>((message, context_sent, live))
        }
        .await;
        let (message, context_sent, live) = match opened {
            Ok(opened) => opened,
            Err(cause) => {
                self.with_runtime(|runtime| runtime.report_attachment_budget(native_thread_id));
                return Err(cause);
            }
        };
        let title = input.app_thread["title"].as_str();
        let session_title_renamed = match title {
            Some(title) => self.rename_session(&live, title).await,
            None => None,
        };
        let auto_compact_window = self.state.settings.auto_compact_window(
            live.settings_cwd.as_deref(),
            &compile_claude_model_selection(&to_json(&input.model_selection), None).api_model_id,
            live.launch_arg_settings.as_ref(),
        );
        let provider_turn_id = derive::provider_turn(DRIVER, &format!("turn:{}", input.attempt_id));
        let reserved = budget.reserved;
        let arrived_at = if continuation || resume {
            self.await_replay_needs(input, native_thread_id).await
        } else {
            None
        };
        let started = self.with_runtime(|runtime| {
            if !self.is_live(&live) || runtime.is_query_stopping() {
                runtime.report_attachment_budget(native_thread_id);
                return Err(query_ended_before_turn(&live));
            }
            runtime.set_auto_compact_window(auto_compact_window);
            live.serve_thread(&input.thread_id);
            runtime.set_frame_time(arrived_at);
            let started = runtime.start_turn(ClaudeTurnStart {
                input: turn,
                prompt: reserved,
                query_policy: (&live.policy).into(),
                session_title_renamed,
                prompt_uuid: prompt_uuid.clone(),
            });
            runtime.set_frame_time(None);
            started?;
            if context_sent {
                runtime.offer_app_context(app_context_entries(app_context));
            }
            Ok((
                !resume && runtime.waits_for_wake(&provider_turn_id),
                runtime.active_provider_turn_id() == Some(provider_turn_id.as_str()),
            ))
        });
        let (waits_for_wake, still_active) = started?;
        if waits_for_wake {
            self.spawn(end_unopened_wake(Arc::downgrade(self), provider_turn_id));
        }
        // A resumed turn can be settled by what the process already said.
        Ok(message
            .filter(|_| still_active)
            .map(|message| (live, message, reserved)))
    }

    /// What the runtime needs before a turn replays the wake buffer. Returns when the replay was
    /// asked for, if that took a wait for a transcript's flush.
    async fn await_replay_needs(
        &self,
        input: &ProviderAdapterV2TurnInput,
        native_thread_id: &str,
    ) -> Option<i64> {
        let asked_at = self.now();
        let (lookups, flush) = self.with_runtime(|runtime| {
            (
                runtime.buffered_subagent_lookups(native_thread_id),
                runtime.drain_flush_wait_ms(native_thread_id),
            )
        });
        self.look_up_subagents(
            native_thread_id,
            input.runtime_policy.cwd.clone(),
            &input.thread_id,
            lookups,
        )
        .await;
        if flush == 0 {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(flush)).await;
        Some(asked_at)
    }

    fn turn_message(
        &self,
        input: &ProviderAdapterV2TurnInput,
        uuid: &str,
        budget: &mut PromptBudget,
    ) -> Result<Value, Cause> {
        let selection = compile_selection(&input.model_selection, &self.state.catalog());
        let text =
            apply_prompt_effort_prefix(&input.message.text, selection.prompt_effort.as_deref());
        let skills = self
            .state
            .user_invocable_skills(input.runtime_policy.cwd.as_deref());
        let message = make_claude_user_message_with_attachments(
            &PromptInput {
                text: &text,
                attachments: &input.message.attachments,
                priority: None,
                uuid: Some(uuid),
                attachments_dir: &self.state.input.attachments_dir,
                skills: Some(&skills),
                // Mentions in inline handoff history are history, not this turn's skill.
                skill_mentions_from: skill_mentions_from(
                    &text,
                    &input.message.text,
                    input.inline_context_length,
                ),
            },
            budget,
        )?;
        Ok(message)
    }

    /// `steerTurn`.
    async fn steer_turn(self: &Arc<Self>, input: ProviderAdapterV2SteerInput) -> AdapterResult<()> {
        self.send_steer(&input)
            .await
            .map_err(|cause| ProviderAdapterV2Error::SteerRun {
                driver: driver(),
                provider_thread_id: input.provider_thread["id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                provider_turn_id: input.provider_turn_id.clone(),
                cause: cause.boxed(),
            })
    }

    fn is_active(&self, provider_turn_id: &str) -> bool {
        self.with_runtime(|runtime| runtime.active_provider_turn_id() == Some(provider_turn_id))
    }

    async fn send_steer(
        self: &Arc<Self>,
        input: &ProviderAdapterV2SteerInput,
    ) -> Result<(), Cause> {
        let moves_deadline = tokio::time::Instant::now() + BACKGROUND_MOVE_TIMEOUT;
        self.state.reload_catalog().await?;
        let live = self
            .live()
            .ok_or_else(|| no_live_query(&input.provider_thread))?;
        if !self.is_active(&input.provider_turn_id) {
            return Err(not_the_active_turn(&input.provider_turn_id));
        }
        // Before the prompt is built, so a turn that starts meanwhile need not wait for the moves.
        self.move_foreground_subagents(&live, moves_deadline).await;
        let _prompting = self.prompting.lock().await;
        let steer_uuid = random_uuid_v4();
        let native_thread_id = live.native_thread_id.as_str();
        // A selection sent with the steer applies to the running turn when the live process can
        // switch to it.
        let live_selection = match &input.model_selection {
            None => None,
            Some(selection) => {
                let catalog = self
                    .state
                    .routed_catalog(
                        live.settings_cwd.as_deref(),
                        live.launch_arg_settings.as_ref(),
                    )
                    .await?;
                let next = compile_selection(selection, &catalog);
                let running = live.selection();
                let switches = !live.runs_selection(&next)
                    && can_apply_selection_live(&running, &next)
                    && (running.api_model_id == next.api_model_id
                        || live.opened_permission_mode() == live.policy.permission_mode);
                switches.then_some(next)
            }
        };
        let Some((turn_selection, turn_cwd, remaining, seen)) = self.with_runtime(|runtime| {
            let (selection, cwd) = runtime.active_turn_selection()?;
            Some((
                selection,
                cwd,
                runtime.remaining_attachment_budget(native_thread_id),
                runtime.seen_app_context(native_thread_id).cloned(),
            ))
        }) else {
            return Err(ended_before_steer(&input.provider_turn_id));
        };
        let prompt_effort = match &live_selection {
            Some(selection) => selection.prompt_effort.clone(),
            None => {
                let catalog = to_json(self.state.catalog().as_ref());
                compile_claude_model_selection(&turn_selection, Some(&catalog)).prompt_effort
            }
        };
        let mut budget = PromptBudget::new(remaining);
        let app_context = input.app_context.as_deref().unwrap_or_default();
        let text = apply_prompt_effort_prefix(&input.message.text, prompt_effort.as_deref());
        let skills = self.state.user_invocable_skills(turn_cwd.as_deref());
        let built = make_claude_user_message_with_attachments(
            &PromptInput {
                text: &text,
                attachments: &input.message.attachments,
                // "now" makes Claude Code cancel the tool calls in flight and report them as a
                // user refusal.
                priority: Some("next"),
                uuid: Some(&steer_uuid),
                attachments_dir: &self.state.input.attachments_dir,
                skills: Some(&skills),
                skill_mentions_from: 0,
            },
            &mut budget,
        );
        let prepared = async {
            let mut message = built?;
            let context_sent = add_app_context(
                &mut message,
                &unseen_app_context(app_context, seen.as_ref()),
                &mut budget,
            );
            if let Some(selection) = &live_selection {
                live.apply_selection(selection).await?;
            }
            Ok::<_, Cause>((message, context_sent))
        }
        .await;
        let sent = prepared.and_then(|(message, context_sent)| {
            self.with_runtime(|runtime| {
                // The turn can end while the selection change is answered. A steer offered then
                // would start a turn nobody asked for.
                if !self.is_live(&live)
                    || runtime.active_provider_turn_id() != Some(input.provider_turn_id.as_str())
                {
                    return Err(ended_before_steer(&input.provider_turn_id));
                }
                runtime.steer_turn(ClaudeSteerStart {
                    input: to_json(input),
                    steer_uuid: steer_uuid.clone(),
                    prompt: budget.reserved,
                })?;
                if context_sent {
                    // A steer carries only the notes it adds. Keep the entries the turn already
                    // delivered so completion does not forget them.
                    let mut offered = seen.unwrap_or_default();
                    for (key, text) in app_context_entries(app_context) {
                        match offered.iter_mut().find(|(known, _)| *known == key) {
                            Some(known) => known.1 = text,
                            None => offered.push((key, text)),
                        }
                    }
                    runtime.offer_steer_app_context(&steer_uuid, offered);
                }
                Ok(message)
            })
        });
        let message = match sent {
            Ok(message) => message,
            Err(cause) => {
                self.with_runtime(|runtime| runtime.report_attachment_budget(native_thread_id));
                return Err(cause);
            }
        };
        if let Err(error) = live.query.offer(message, None).await {
            self.with_runtime(|runtime| runtime.withdraw_steer(&steer_uuid));
            return Err(error.into());
        }
        Ok(())
    }

    /// `interruptTurn`.
    async fn interrupt_turn(&self, input: ProviderAdapterV2InterruptInput) -> AdapterResult<()> {
        let provider_thread_id = input.provider_thread["id"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let provider_turn_id = input.provider_turn_id.clone();
        self.stop_turn(&input)
            .await
            .map_err(|failure| match failure {
                InterruptFailure::Failed(cause) => ProviderAdapterV2Error::Interrupt {
                    driver: driver(),
                    provider_thread_id,
                    provider_turn_id,
                    cause: cause.boxed(),
                },
                InterruptFailure::NotConfirmed => ProviderAdapterV2Error::InterruptTimeout {
                    driver: driver(),
                    provider_thread_id,
                    provider_turn_id,
                    timeout_ms: CLAUDE_STOP_CONFIRM_TIMEOUT_MS as f64,
                },
            })
    }

    async fn stop_turn(
        &self,
        input: &ProviderAdapterV2InterruptInput,
    ) -> Result<(), InterruptFailure> {
        let live = self.live();
        let has_turn = self.with_runtime(|runtime| runtime.active_provider_turn_id().is_some());
        if !has_turn && input.request_runtime_restart == Some(true) {
            if let Some(native_thread_id) = native_id(&input.provider_thread) {
                if let Some(live) = live.filter(|live| live.native_thread_id == native_thread_id) {
                    self.close_live(&live).await;
                }
                if self
                    .live()
                    .is_none_or(|live| live.native_thread_id != native_thread_id)
                {
                    self.with_runtime(|runtime| runtime.reset_idle_thread(native_thread_id));
                }
            }
            return Ok(());
        }
        let live = live.ok_or_else(|| no_live_query(&input.provider_thread))?;
        self.with_runtime(|runtime| runtime.interrupt_turn(&to_json(input)))?;
        self.stop_query(&live).await
    }

    /// Asks the CLI to stop, ends it, and waits until it did. A turn whose CLI does not confirm
    /// stays open: it may still be working, and the user decides whether to force it.
    async fn stop_query(&self, live: &LiveQuery) -> Result<(), InterruptFailure> {
        if !live.is_closed() {
            let interrupted =
                tokio::time::timeout(STOP_CONFIRM_TIMEOUT, live.query.interrupt()).await;
            // Teardown can close the CLI between the check and the write.
            if let Ok(Err(error)) = interrupted
                && !live.is_closed()
            {
                return Err(error.into());
            }
            live.query.close().await;
        }
        if live.wait_closed(STOP_CONFIRM_TIMEOUT).await {
            return Ok(());
        }
        tracing::warn!(
            provider_session_id = self.provider_session_id,
            "orchestration-v2.claude-query-interrupt-timeout"
        );
        Err(InterruptFailure::NotConfirmed)
    }

    /// `failStalledTurn`: stops the turn the runtime already marked, and settles it without the
    /// CLI when that does not confirm.
    async fn fail_stalled_turn(&self, stalled: ClaudeStalledTurn) {
        let Some(live) = self.live() else {
            return;
        };
        let stopped = tokio::time::timeout(STOP_CONFIRM_TIMEOUT, self.stop_query(&live)).await;
        if let Ok(Err(InterruptFailure::Failed(cause))) = stopped {
            tracing::warn!(cause = %cause.0, "orchestration-v2.claude-retry-budget-stop-failed");
        }
        let still_stalled = self.with_runtime(|runtime| {
            let stalled = self.is_live(&live) && runtime.is_still_stalled(&stalled);
            if stalled {
                runtime.stop_stalled_query();
            }
            stalled
        });
        if still_stalled {
            let _ = tokio::time::timeout(STOP_CONFIRM_TIMEOUT, live.query.close()).await;
            self.settle_ended_query(&live, ClaudeQueryExit::default())
                .await;
        }
    }

    async fn ensure_thread(&self, input: ProviderAdapterV2EnsureThreadInput) -> Value {
        let native_thread_id = self.state.input.query_runner.allocate_session_id();
        let provider_thread = make_provider_thread(NewProviderThread {
            provider_instance_id: &self.state.input.instance_id,
            provider_session_id: &self.provider_session_id,
            app_thread_id: json!(input.thread_id),
            native_thread_id: &native_thread_id,
            native_metadata: input
                .title
                .as_deref()
                .map(|title| json!({ "title": normalize_claude_session_title(Some(title)) })),
            now: self.now_iso(),
            ..NewProviderThread::default()
        });
        self.with_runtime(|runtime| {
            if let Some(title) = &input.title {
                runtime.set_applied_session_title(&native_thread_id, title);
            }
            runtime.remember_thread(&provider_thread);
        });
        provider_thread
    }

    fn resume_thread(&self, input: ProviderAdapterV2ResumeThreadInput) -> Result<Value, Cause> {
        let mut provider_thread = input.provider_thread;
        let native_thread_id = native_id(&provider_thread).map(str::to_owned);
        if let Some(native_thread_id) = &native_thread_id {
            self.with_runtime(|runtime| {
                runtime.adopt_recorded_title(&provider_thread, native_thread_id);
            });
            // A live process holds the conversation even before saving it.
            let is_open = self
                .live()
                .is_some_and(|live| live.native_thread_id == *native_thread_id);
            if !is_open {
                self.check_resumable(
                    native_thread_id,
                    input.imported_native_session == Some(true),
                )?;
            }
        }
        let title = native_thread_id.as_ref().and_then(|native_thread_id| {
            self.with_runtime(|runtime| {
                runtime
                    .applied_session_title(native_thread_id)
                    .map(str::to_owned)
            })
        });
        provider_thread["providerSessionId"] = json!(self.provider_session_id);
        provider_thread["status"] = json!("idle");
        if let Some(title) = title {
            if !provider_thread["nativeMetadata"].is_object() {
                provider_thread["nativeMetadata"] = json!({});
            }
            provider_thread["nativeMetadata"]["title"] =
                json!(normalize_claude_session_title(Some(&title)));
        }
        provider_thread["updatedAt"] = json!(self.now_iso());
        self.with_runtime(|runtime| runtime.remember_thread(&provider_thread));
        Ok(provider_thread)
    }

    /// Metadata-only transcripts can be neither resumed nor recreated: failing here starts a
    /// fresh session with a handoff.
    fn check_resumable(&self, native_thread_id: &str, imported: bool) -> Result<(), Cause> {
        if lock(&self.missing).contains(native_thread_id) {
            return Err(protocol(format!(
                "Claude Code has no conversation {native_thread_id} to resume."
            ))
            .into());
        }
        let projects = self.state.settings.projects_directory(&self.session_cwd);
        match transcript_state(&projects, native_thread_id) {
            // A session imported from the terminal has history but no provider turns of ours;
            // opening it as a new one fails with "already in use".
            TranscriptState::Conversation => {
                lock(&self.opened).insert(native_thread_id.to_owned());
                Ok(())
            }
            // An unreadable transcript leaves the resume to the CLI. Opening a missing imported
            // session would start an empty one under its id.
            TranscriptState::Missing if !imported => Ok(()),
            TranscriptState::Missing | TranscriptState::Empty => Err(protocol(format!(
                "Claude session {native_thread_id} has no conversation to resume."
            ))
            .into()),
        }
    }

    async fn apply_model_selection(&self, input: ProviderAdapterV2ApplyModelSelectionInput) {
        let Some(live) = self.live_for(&input.provider_thread) else {
            return;
        };
        let catalog = self
            .state
            .routed_catalog(
                live.settings_cwd.as_deref(),
                live.launch_arg_settings.as_ref(),
            )
            .await;
        // The next turn applies the selection.
        let Ok(catalog) = catalog else {
            return;
        };
        let selection = compile_selection(&input.model_selection, &catalog);
        let running = live.selection();
        // A model change still waits for the next turn, which checks it against the turn's
        // permission mode.
        if live.runs_selection(&selection)
            || running.api_model_id != selection.api_model_id
            || !can_apply_selection_live(&running, &selection)
        {
            return;
        }
        // After a failed update the next turn applies the selection again.
        if let Err(error) = live.apply_selection(&selection).await {
            tracing::warn!(%error, "orchestration-v2.claude-live-selection-failed");
        }
    }

    async fn apply_thread_title(&self, input: ProviderAdapterV2ApplyThreadTitleInput) {
        let Some(live) = self.live_for(&input.provider_thread) else {
            return;
        };
        if let Some(renamed) = self.rename_session(&live, &input.title).await {
            self.with_runtime(|runtime| {
                runtime.record_session_title(&live.native_thread_id, &input.title, renamed);
            });
        }
    }

    async fn respond(
        &self,
        input: &ProviderAdapterV2RuntimeRequestResponseInput,
    ) -> Result<(), Cause> {
        let (live, answer) = self.with_runtime(|runtime| {
            let answer = runtime.respond_to_runtime_request(&to_json(input))?;
            Ok::<_, ClaudeSessionRuntimeError>((self.live(), answer))
        })?;
        let Some(live) = live else {
            return Ok(());
        };
        match answer {
            ClaudeRequestAnswer::ToolPermission { request, result } => {
                live.answer_permission(*request, result).await;
            }
            ClaudeRequestAnswer::Callback { request_id, result } => {
                live.answer_callback(&request_id, Ok(result)).await;
            }
        }
        Ok(())
    }

    fn refuse_active_turn(&self, action: &str, provider_thread: &Value) -> Result<(), Cause> {
        let active =
            self.with_runtime(|runtime| runtime.active_provider_turn_id().map(str::to_owned));
        match active {
            None => Ok(()),
            Some(active) => Err(protocol(format!(
                "Cannot {action} Claude provider thread {} while provider turn {active} is active.",
                provider_thread["id"].as_str().unwrap_or_default()
            ))
            .into()),
        }
    }

    async fn rollback_thread(
        &self,
        input: ProviderAdapterV2RollbackThreadInput,
    ) -> Result<ProviderAdapterV2ThreadSnapshot, RollbackFailure> {
        self.refuse_active_turn("roll back", &input.provider_thread)?;
        let native_thread_id = native_thread_id(&input.provider_thread).map_err(Cause::from)?;
        self.close_live_for(&native_thread_id).await;
        // The rewound history may no longer hold the turns that carried app notes.
        self.with_runtime(|runtime| runtime.forget_delivered_app_context(&native_thread_id));
        let now = self.now_iso();
        let resume_session_at =
            rollback_resume_session_at(&input).map_err(|error| match *error {
                refused @ ProviderAdapterV2Error::RollbackThread { .. } => {
                    RollbackFailure::Refused(Box::new(refused))
                }
                other => RollbackFailure::Failed(Box::new(other).into()),
            })?;
        let previous = input.provider_thread;
        let provider_thread = match (&input.target, resume_session_at) {
            (ProviderAdapterV2RollbackTarget::ThreadStart { .. }, None) => {
                let reset = self.state.input.query_runner.allocate_session_id();
                let mut thread = make_provider_thread(NewProviderThread {
                    provider_instance_id: &self.state.input.instance_id,
                    provider_session_id: &self.provider_session_id,
                    app_thread_id: previous["appThreadId"].clone(),
                    owner_node_id: previous["ownerNodeId"].clone(),
                    native_thread_id: &reset,
                    forked_from: previous["forkedFrom"].clone(),
                    native_metadata: None,
                    now,
                });
                thread["handoffIds"] = previous["handoffIds"].clone();
                thread
            }
            (
                ProviderAdapterV2RollbackTarget::ThreadStart {
                    app_run_ordinal, ..
                }
                | ProviderAdapterV2RollbackTarget::ProviderTurn {
                    app_run_ordinal, ..
                },
                head,
            ) => {
                let mut thread = previous;
                thread["providerSessionId"] = json!(self.provider_session_id);
                thread["nativeConversationHeadRef"] = match head {
                    None => Value::Null,
                    Some(head) => {
                        json!({ "driver": DRIVER, "nativeId": head, "strength": "weak" })
                    }
                };
                thread["status"] = json!("idle");
                thread["lastRunOrdinal"] = json!(app_run_ordinal);
                thread["updatedAt"] = json!(now);
                thread
            }
        };
        Ok(ProviderAdapterV2ThreadSnapshot {
            provider_thread,
            messages: Vec::new(),
            reasoning_message_ids: None,
            runtime_requests: Vec::new(),
            provider_payload: None,
        })
    }

    async fn fork_thread(&self, input: ProviderAdapterV2ForkThreadInput) -> Result<Value, Cause> {
        self.refuse_active_turn("fork", &input.source_provider_thread)?;
        let source_native_thread_id = native_thread_id(&input.source_provider_thread)?;
        self.close_live_for(&source_native_thread_id).await;
        // A moved project still has its transcript under the original cwd, so the SDK finds the
        // session by id within this Claude home.
        let options = match fork_up_to_message_id(&input)? {
            None => json!({}),
            Some(message_id) => json!({ "upToMessageId": message_id }),
        };
        let forked = Arc::clone(&self.state.input.query_runner)
            .fork_session(ClaudeAgentSdkSessionForkInput {
                session_id: source_native_thread_id,
                options,
                environment: self.state.input.environment.clone(),
                thread_id: input.target_thread_id.clone(),
                provider_session_id: self.provider_session_id.clone(),
            })
            .await?;
        lock(&self.opened).insert(forked.session_id.clone());
        // Native forks retain document and image history. Inheriting the full current usage even
        // at an earlier fork point is conservative.
        let budget = &input.source_provider_thread["nativeMetadata"]["claudeAttachmentBudget"];
        let mut metadata = serde_json::Map::new();
        if let Some(head) = forked.head_message_id {
            metadata.insert("forkHeadMessageId".to_owned(), json!(head));
        }
        if !budget.is_null() {
            metadata.insert("claudeAttachmentBudget".to_owned(), budget.clone());
        }
        let mut forked_from = json!({ "providerThreadId": input.source_provider_thread["id"] });
        if let Some(turn_id) = &input.provider_turn_id {
            forked_from["providerTurnId"] = json!(turn_id);
        }
        Ok(make_provider_thread(NewProviderThread {
            provider_instance_id: &self.state.input.instance_id,
            provider_session_id: &self.provider_session_id,
            app_thread_id: json!(input.target_thread_id),
            owner_node_id: json!(input.owner_node_id),
            native_thread_id: &forked.session_id,
            forked_from,
            native_metadata: (!metadata.is_empty()).then_some(Value::Object(metadata)),
            now: self.now_iso(),
        }))
    }

    /// How long until the runtime has to be looked at, recording when that is.
    fn schedule(&self) -> Option<Duration> {
        let deadline = self.with_runtime(|runtime| {
            let deadline = next_deadline(runtime);
            self.scheduled.store(deadline, Ordering::Relaxed);
            deadline
        });
        (deadline != NO_DEADLINE).then(|| {
            let delay = u64::try_from(deadline.saturating_sub(self.now())).unwrap_or(0);
            Duration::from_millis(delay.max(1))
        })
    }

    async fn close(&self) {
        // The tasks end first, so closing settles nothing but the cards still open.
        lock(&self.tasks).abort_all();
        if let Some(live) = self.live() {
            // Marked first so a concurrent Stop tolerates writes to the closing CLI.
            live.mark_closed();
            live.query.close().await;
        }
        self.with_runtime(|runtime| runtime.withdraw_requests());
    }
}

type Reservation = ortres_provider::claude_session_runtime::ClaudePromptReservation;

/// A refused rollback already is the adapter error the caller reads.
enum RollbackFailure {
    Refused(Box<ProviderAdapterV2Error>),
    Failed(Cause),
}

impl From<Cause> for RollbackFailure {
    fn from(cause: Cause) -> Self {
        Self::Failed(cause)
    }
}

fn query_ended_before_turn(live: &LiveQuery) -> Cause {
    Box::new(ProviderAdapterV2Error::Protocol {
        driver: driver(),
        detail: CLAUDE_QUERY_ENDED_BEFORE_TURN_DETAIL.to_owned(),
        reason: None,
        payload: None,
        cause: live.exit_cause().map(Box::new),
    })
    .into()
}

fn not_the_active_turn(provider_turn_id: &str) -> Cause {
    protocol(format!(
        "Claude provider turn {provider_turn_id} is not the active turn."
    ))
    .into()
}

fn ended_before_steer(provider_turn_id: &str) -> Cause {
    protocol(format!(
        "Claude provider turn {provider_turn_id} ended before the steer was sent."
    ))
    .into()
}

/// Flushes streamed text and watches for stalled turns, until the session is dropped.
async fn run_timers(session: Weak<SessionInner>, rescheduled: Arc<Notify>) {
    loop {
        let Some(delay) = session.upgrade().map(|session| session.schedule()) else {
            return;
        };
        let Some(delay) = delay else {
            rescheduled.notified().await;
            continue;
        };
        tokio::select! {
            () = rescheduled.notified() => continue,
            () = tokio::time::sleep(delay) => {}
        }
        let Some(session) = session.upgrade() else {
            return;
        };
        let stalled = session.with_runtime(|runtime| {
            runtime.flush_due_deltas();
            runtime.check_stalled_turn()
        });
        if let Some(stalled) = stalled {
            let stopping = Arc::downgrade(&session);
            session.spawn(async move {
                if let Some(session) = stopping.upgrade() {
                    session.fail_stalled_turn(stalled).await;
                }
            });
        }
    }
}

async fn end_unopened_wake(session: Weak<SessionInner>, provider_turn_id: String) {
    tokio::time::sleep(WAKE_TURN_START_DEADLINE).await;
    if let Some(session) = session.upgrade() {
        session.with_runtime(|runtime| {
            if runtime.waits_for_wake(&provider_turn_id) {
                tracing::warn!(
                    provider_turn_id,
                    "orchestration-v2.claude-wake-turn-never-opened"
                );
                runtime.complete_unopened_wake(&provider_turn_id);
            }
        });
    }
}

/// `ProviderAdapterV2SessionRuntime` of the Claude adapter.
pub(super) struct ClaudeSession {
    inner: Arc<SessionInner>,
}

impl ClaudeSession {
    pub(super) fn open(state: Arc<AdapterState>, input: ProviderAdapterV2OpenSessionInput) -> Self {
        let now = iso_from_epoch_ms((state.input.clock)());
        let session_cwd = input
            .runtime_policy
            .cwd
            .clone()
            .unwrap_or_else(ortres_shared::host_process::working_directory);
        let provider_session = json!({
            "id": input.provider_session_id,
            "driver": DRIVER,
            "providerInstanceId": state.input.instance_id,
            "status": "ready",
            "cwd": session_cwd,
            "model": input.model_selection.model,
            "capabilities": claude_provider_capabilities_v2(),
            "createdAt": now,
            "updatedAt": now,
            "lastError": null,
        });
        let variable = |wanted: &str| {
            let environment = &state.input.environment;
            let set = environment.iter().find(|(name, _)| name == wanted);
            set.map(|(_, value)| value.clone())
        };
        let claude_config_dir = variable("CLAUDE_CONFIG_DIR");
        let host = ClaudeHost {
            clock: Arc::clone(&state.input.clock),
            catalog: Arc::clone(&state.catalog),
            scoped_limit_names: Arc::clone(&state.input.hooks.scoped_limit_names),
            claude_config_dir: claude_config_dir.clone(),
            task_list_id: variable("CLAUDE_CODE_TASK_LIST_ID"),
            home_directory: state.input.home_directory.clone(),
            session_cwd: session_cwd.clone(),
            state: Arc::clone(&state),
        };
        let mut runtime =
            ClaudeSessionRuntime::new(host, input.provider_session_id.clone(), claude_config_dir);
        runtime.set_provider_session(provider_session.clone());
        let (events, received) = mpsc::unbounded_channel();
        let inner = Arc::new_cyclic(|this| SessionInner {
            state,
            provider_session_id: input.provider_session_id,
            provider_session,
            session_cwd,
            prompt_suggestions: input.prompt_suggestions,
            runtime: Mutex::new(runtime),
            live: Mutex::new(None),
            prompting: tokio::sync::Mutex::new(()),
            opened: Mutex::default(),
            missing: Mutex::default(),
            bypass: Mutex::new(None),
            events,
            received: Arc::new(tokio::sync::Mutex::new(received)),
            scheduled: AtomicI64::new(NO_DEADLINE),
            rescheduled: Arc::new(Notify::new()),
            background: BackgroundWork::default(),
            this: Weak::clone(this),
            tasks: Mutex::new(JoinSet::new()),
        });
        inner.spawn(run_timers(
            Arc::downgrade(&inner),
            Arc::clone(&inner.rescheduled),
        ));
        Self { inner }
    }
}

fn provider_thread_id(provider_thread: &Value) -> String {
    provider_thread["id"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

impl ProviderAdapterV2SessionRuntime for ClaudeSession {
    fn instance_id(&self) -> &str {
        &self.inner.state.input.instance_id
    }

    fn driver(&self) -> &str {
        DRIVER
    }

    fn provider_session_id(&self) -> &str {
        &self.inner.provider_session_id
    }

    fn provider_session(&self) -> Value {
        self.inner.provider_session.clone()
    }

    fn events(&self) -> ProviderAdapterV2EventStream {
        let received = Arc::clone(&self.inner.received);
        futures::stream::unfold(received, |received| async move {
            let event = received.lock().await.recv().await?;
            Some((Ok(event), received))
        })
        .boxed()
    }

    fn close(&self) -> Option<BoxFuture<'static, ()>> {
        let session = Arc::clone(&self.inner);
        Some(async move { session.close().await }.boxed())
    }

    fn has_pending_background_work(&self) -> Option<BoxFuture<'static, bool>> {
        let pending = self
            .inner
            .with_runtime(|runtime| runtime.has_pending_background_work());
        Some(std::future::ready(pending).boxed())
    }

    fn has_pending_background_work_for_thread(
        &self,
        provider_thread: Value,
        options: Option<ProviderAdapterV2HasPendingBackgroundWorkForThreadOptions>,
    ) -> Option<BoxFuture<'static, bool>> {
        let include_subagents =
            options.is_some_and(|options| options.include_subagents == Some(true));
        let pending = native_id(&provider_thread).is_some_and(|native_thread_id| {
            self.inner.with_runtime(|runtime| {
                runtime.has_pending_background_work_for_thread(native_thread_id, include_subagents)
            })
        });
        Some(std::future::ready(pending).boxed())
    }

    fn owes_background_wake(&self, provider_thread: Value) -> Option<BoxFuture<'static, bool>> {
        let native_thread_id = native_id(&provider_thread)?;
        let owed = self
            .inner
            .with_runtime(|runtime| !runtime.owed_wake_tasks(native_thread_id).is_empty());
        Some(std::future::ready(owed).boxed())
    }

    fn background_tasks_end_with_process(&self) -> Option<bool> {
        Some(true)
    }

    fn get_model_context_window(
        &self,
        model_selection: &ModelSelection,
        _cwd: Option<&str>,
    ) -> Option<u64> {
        let selection = to_json(model_selection);
        self.inner
            .with_runtime(|runtime| runtime.model_context_window(&selection))
    }

    fn ensure_thread(
        &self,
        input: ProviderAdapterV2EnsureThreadInput,
    ) -> BoxFuture<'static, AdapterResult<Value>> {
        let session = Arc::clone(&self.inner);
        async move { Ok(session.ensure_thread(input).await) }.boxed()
    }

    fn resume_thread(
        &self,
        input: ProviderAdapterV2ResumeThreadInput,
    ) -> BoxFuture<'static, AdapterResult<Value>> {
        let session = Arc::clone(&self.inner);
        async move {
            let provider_thread_id = provider_thread_id(&input.provider_thread);
            session
                .resume_thread(input)
                .map_err(|cause| ProviderAdapterV2Error::ResumeThread {
                    driver: driver(),
                    provider_session_id: session.provider_session_id.clone(),
                    provider_thread_id,
                    cause: cause.boxed(),
                })
        }
        .boxed()
    }

    fn start_turn(
        &self,
        input: ProviderAdapterV2TurnInput,
    ) -> BoxFuture<'static, AdapterResult<()>> {
        let session = Arc::clone(&self.inner);
        async move { session.start_turn(input).await }.boxed()
    }

    fn resume_turn(
        &self,
        input: ProviderAdapterV2ResumeTurnInput,
    ) -> Option<BoxFuture<'static, AdapterResult<()>>> {
        Some(self.start_turn(resume_turn_input(input)))
    }

    fn compact_thread(
        &self,
        mut input: ProviderAdapterV2TurnInput,
    ) -> Option<BoxFuture<'static, AdapterResult<()>>> {
        input.message.text = "/compact".to_owned();
        Some(self.start_turn(input))
    }

    fn stop_task(
        &self,
        input: ProviderAdapterV2StopTaskInput,
    ) -> Option<BoxFuture<'static, AdapterResult<()>>> {
        let session = Arc::clone(&self.inner);
        Some(async move { session.stop_workflow(input).await }.boxed())
    }

    fn await_background_tasks(
        &self,
        input: ProviderAdapterV2AwaitBackgroundTasksInput,
    ) -> Option<BoxFuture<'static, AdapterResult<ProviderAdapterV2AwaitBackgroundTasksResult>>>
    {
        let session = Arc::clone(&self.inner);
        Some(async move { Ok(session.await_background_tasks(&input)) }.boxed())
    }

    fn stop_subagent(
        &self,
        input: ProviderAdapterV2StopSubagentInput,
    ) -> Option<BoxFuture<'static, AdapterResult<Option<ProviderAdapterV2SubagentOutcome>>>> {
        let session = Arc::clone(&self.inner);
        Some(async move { session.stop_subagent(input).await }.boxed())
    }

    fn steer_turn(
        &self,
        input: ProviderAdapterV2SteerInput,
    ) -> BoxFuture<'static, AdapterResult<()>> {
        let session = Arc::clone(&self.inner);
        async move { session.steer_turn(input).await }.boxed()
    }

    fn apply_model_selection(
        &self,
        input: ProviderAdapterV2ApplyModelSelectionInput,
    ) -> Option<BoxFuture<'static, AdapterResult<()>>> {
        let session = Arc::clone(&self.inner);
        let apply = async move {
            session.apply_model_selection(input).await;
            Ok(())
        };
        Some(apply.boxed())
    }

    fn apply_thread_title(
        &self,
        input: ProviderAdapterV2ApplyThreadTitleInput,
    ) -> Option<BoxFuture<'static, AdapterResult<()>>> {
        let session = Arc::clone(&self.inner);
        let apply = async move {
            session.apply_thread_title(input).await;
            Ok(())
        };
        Some(apply.boxed())
    }

    fn interrupt_turn(
        &self,
        input: ProviderAdapterV2InterruptInput,
    ) -> BoxFuture<'static, AdapterResult<()>> {
        let session = Arc::clone(&self.inner);
        async move { session.interrupt_turn(input).await }.boxed()
    }

    fn respond_to_runtime_request(
        &self,
        input: ProviderAdapterV2RuntimeRequestResponseInput,
    ) -> BoxFuture<'static, AdapterResult<()>> {
        let session = Arc::clone(&self.inner);
        async move {
            session.respond(&input).await.map_err(|cause| {
                ProviderAdapterV2Error::RuntimeRequestResponse {
                    driver: driver(),
                    request_id: input.request_id.clone(),
                    cause: cause.boxed(),
                }
            })
        }
        .boxed()
    }

    fn read_thread_snapshot(
        &self,
        input: ProviderAdapterV2ReadThreadSnapshotInput,
    ) -> BoxFuture<'static, AdapterResult<ProviderAdapterV2ThreadSnapshot>> {
        std::future::ready(Err(ProviderAdapterV2Error::ReadThreadSnapshot {
            driver: driver(),
            provider_thread_id: provider_thread_id(&input.provider_thread),
            cause: Some(Box::new(json!(
                "Claude V2 adapter does not implement snapshots."
            ))),
        }))
        .boxed()
    }

    fn mcp_apps(&self) -> Option<Arc<dyn ProviderAdapterV2McpApps>> {
        Some(Arc::new(McpApps(Arc::clone(&self.inner))))
    }

    fn mcp_sign_in(&self) -> Option<Arc<dyn ProviderAdapterV2McpSignIn>> {
        Some(Arc::new(McpSignIn(Arc::clone(&self.inner))))
    }

    fn rollback_thread(
        &self,
        input: ProviderAdapterV2RollbackThreadInput,
    ) -> BoxFuture<'static, AdapterResult<ProviderAdapterV2ThreadSnapshot>> {
        let session = Arc::clone(&self.inner);
        async move {
            let provider_thread_id = provider_thread_id(&input.provider_thread);
            session
                .rollback_thread(input)
                .await
                .map_err(|failure| match failure {
                    RollbackFailure::Refused(error) => *error,
                    RollbackFailure::Failed(cause) => ProviderAdapterV2Error::RollbackThread {
                        driver: driver(),
                        provider_thread_id,
                        checkpoint_id: None,
                        cause: cause.boxed(),
                    },
                })
        }
        .boxed()
    }

    fn fork_thread(
        &self,
        input: ProviderAdapterV2ForkThreadInput,
    ) -> BoxFuture<'static, AdapterResult<Value>> {
        let session = Arc::clone(&self.inner);
        async move {
            let provider_thread_id = provider_thread_id(&input.source_provider_thread);
            session
                .fork_thread(input)
                .await
                .map_err(|cause| ProviderAdapterV2Error::ForkThread {
                    driver: driver(),
                    provider_thread_id,
                    cause: cause.boxed(),
                })
        }
        .boxed()
    }
}
