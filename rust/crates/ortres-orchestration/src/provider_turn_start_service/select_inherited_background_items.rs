//! From the thread's state to an open provider session: what the run may use, the model it runs
//! on, provider turns that earlier runs left behind, and the prompt it sends.

use std::collections::HashSet;
use std::sync::Arc;

use ortres_provider::provider_acp_registry::server_driver::is_acp_registry_check_running;
use ortres_provider::provider_adapter_input::{
    ProviderAdapterV2InterruptInput, ProviderAdapterV2RuntimePolicy,
};
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2SessionRuntime;
use ortres_provider::provider_options::ModelSelection;
use ortres_shared::js_text::js_trim;
use ortres_shared::orchestration_v2_message_sender::with_message_sender_note;
use ortres_shared::server_settings::ANTIGRAVITY_DEFAULT_MODEL;
use ortres_store::payload_scalars::format_iso_millis;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::deliver::{StartFailure, Starting, is_slash_command, write_if_starting};
use super::run_controls::RunControls;
use super::{AbandonedProviderTurn, AbandonedProviderTurnsInput, Stop, settled};
use crate::orchestrator::closure::required;
use crate::orchestrator::helpers::{
    find, is_provider_command, list, parse_goal_command, provider_turn_state, spread, text,
};
use crate::provider_commit_batch::BoxError;
use crate::provider_session_manager::errors::interrupt_cause;
use crate::provider_session_manager::{OpenProviderSessionInput, ProviderSessionManagerV2Error};
use crate::restart_background_note::{
    self, Attempt, BackgroundWorkLossCause, PendingRestartInput, PendingStoppedDelegatedTasksInput,
    PendingStoppedPullRequestWatchesInput, is_restart_note_continuation,
    pending_restart_cancelled_background_work, pending_stopped_delegated_tasks,
    pending_stopped_pull_request_watches, restart_cancelled_background_work_note,
    stopped_delegated_tasks_note, stopped_pull_request_watches_note,
};
use crate::run_execution_service::{
    RunBaseline, RunBaselineInput, RunExecutionCause, SelectInheritedBackgroundTurnItemsInput,
    select_inherited_background_turn_items,
};
use crate::run_output::output_instructions;
use crate::runtime_policy::{RuntimePolicyResolveInput, RuntimePolicyThread, RuntimePolicyV2Error};

/// A stored record as the type another module declares for it.
pub(super) fn decode<T: DeserializeOwned>(record: &Value) -> Result<T, Stop> {
    let decoded = serde_json::from_value(record.clone());
    decoded.map_err(|error| Stop::from(Arc::new(error) as BoxError))
}

/// The provider session of a start, and what its calls run with.
pub(super) struct Opened {
    pub(super) controls: Arc<RunControls>,
    pub(super) runtime_policy: ProviderAdapterV2RuntimePolicy,
    /// The run's own selection.
    pub(super) run_model_selection: ModelSelection,
    /// It, with the model's current slug.
    pub(super) model_selection: ModelSelection,
    pub(super) baseline: RunBaseline,
    pub(super) opens_fresh_session: bool,
    pub(super) session: Arc<dyn ProviderAdapterV2SessionRuntime>,
}

/// What this turn tells the provider besides history.
pub(super) struct Prompt {
    pub(super) user_text: String,
    pub(super) slash_command: bool,
    /// Work that a restart or a Stop ended, or nothing.
    pub(super) restart_note: String,
    pub(super) note_continuation: bool,
}

/// What the model check found.
#[derive(Debug, PartialEq)]
pub(super) enum ModelCheck {
    Run(ModelSelection),
    Unavailable {
        title: &'static str,
        message: String,
    },
}

/// Checks a saved model against the catalog of its provider, once that is ready.
pub(super) fn check_model(selection: &ModelSelection, providers: &[Value]) -> ModelCheck {
    let run = || ModelCheck::Run(selection.clone());
    let requested = js_trim(&selection.model);
    if matches!(
        requested,
        "" | "default" | "Default" | "auto" | ANTIGRAVITY_DEFAULT_MODEL
    ) {
        return run();
    }
    let provider = (providers.iter())
        .find(|provider| text(provider, "instanceId") == Some(&selection.instance_id));
    let Some(provider) = provider.filter(|provider| {
        text(provider, "status") == Some("ready")
            && !list(provider, "models").is_empty()
            // Until the agent answered, "Default" stands in for the models it will offer.
            && !is_acp_registry_check_running(provider, false)
    }) else {
        return run();
    };
    let models = list(provider, "models");
    let candidates = || {
        let snapshots = list(provider, "workspaceSnapshots").iter();
        (models.iter()).chain(snapshots.flat_map(|snapshot| list(snapshot, "models")))
    };
    let is_requested = |model: &&Value| text(model, "slug") == Some(requested);
    let is_alias = |model: &&Value| {
        list(model, "aliases")
            .iter()
            .any(|alias| alias.as_str() == Some(requested))
    };
    if let Some(matched) = (candidates().find(is_requested)).or_else(|| candidates().find(is_alias))
    {
        return match text(matched, "unavailableReason") {
            Some(reason) => ModelCheck::Unavailable {
                title: "Model is no longer available",
                message: reason.to_owned(),
            },
            None if is_requested(&matched) => run(),
            None => ModelCheck::Run(ModelSelection {
                model: required(matched, "slug").to_owned(),
                ..selection.clone()
            }),
        };
    }
    let provider_name =
        text(provider, "displayName").unwrap_or_else(|| required(provider, "instanceId"));
    let update_required = list(provider, "updateRequiredModels")
        .iter()
        .find(is_requested);
    if let Some(update_required) = update_required {
        let min_version = required(update_required, "minVersion");
        return ModelCheck::Unavailable {
            title: "Model requires a provider update",
            message: format!(
                "Model \"{requested}\" requires {provider_name} {min_version} or newer. Update the provider in Provider settings or choose another model."
            ),
        };
    }
    let examples: Vec<String> = (models.iter())
        .filter(|model| model.get("unavailableReason").is_none())
        .take(3)
        .map(
            |model| match (required(model, "name"), required(model, "slug")) {
                (name, slug) if name == slug => slug.to_owned(),
                (name, slug) => format!("{name} ({slug})"),
            },
        )
        .collect();
    let examples = if examples.is_empty() {
        String::new()
    } else {
        format!(" (e.g. {})", examples.join(", "))
    };
    ModelCheck::Unavailable {
        title: "Model is no longer available",
        message: format!(
            "Model \"{requested}\" is no longer available for {provider_name}. Choose a replacement model in the model picker{examples} and retry."
        ),
    }
}

/// The session manager answers an open that its own shutdown stopped with this text as the cause.
fn open_failure(error: ProviderSessionManagerV2Error) -> Stop {
    match &error {
        ProviderSessionManagerV2Error::Open { cause, .. } if *cause == Some(interrupt_cause()) => {
            Stop::Interrupted
        }
        _ => error.into(),
    }
}

/// Signing in is up to a person, so a retry cannot help.
fn requires_sign_in(failure: &RunExecutionCause) -> bool {
    let cause = &failure.0["cause"];
    text(cause, "_tag") == Some("ProviderAdapterOpenSessionError")
        && cause["requiresSignIn"] == true
}

impl Starting {
    /// Opens the run's provider session. `None` when the run was settled, or is no longer this
    /// start's.
    pub(super) async fn open(&self) -> Result<Option<Opened>, Stop> {
        let Some(controls) = self.make_run_controls().await? else {
            return Ok(None);
        };
        let run_model_selection: ModelSelection = decode(&self.run["modelSelection"])?;
        let Some(runtime_policy) = self.resolve_runtime_policy(&run_model_selection).await? else {
            return Ok(None);
        };
        if !controls.is_current_attempt_in_status("starting").await? {
            return Ok(None);
        }
        let Some(model_selection) = self.offered_model(&run_model_selection).await? else {
            return Ok(None);
        };
        if !self.stop_abandoned_provider_turns().await? {
            return Ok(None);
        }
        // Opening a session does not prompt the provider, so the workspace is still unchanged.
        let baseline = self.services.run_execution.fork_baseline(RunBaselineInput {
            app_thread: self.records().thread.clone(),
            run: self.run.clone(),
            checkpoint_scope: self.checkpoint_scope.clone(),
        });
        let sessions = &self.services.provider_sessions;
        let broken_native_thread = text(&self.provider_thread, "status") == Some("error");
        // Opened without the broken native id, a session that was not live starts fresh.
        let opens_fresh_session = broken_native_thread
            && !self.provider_thread["nativeThreadRef"].is_null()
            && !sessions.is_live(&self.provider_session_id);
        let open = sessions.open(self.open_session_input(
            &model_selection,
            &runtime_policy,
            broken_native_thread,
        ));
        let session = match settled(open.await.map_err(open_failure))? {
            Ok(session) => session,
            Err(error) => {
                let failed = StartFailure {
                    signal: "provider-session-open-failure",
                    title: "Provider session failed to open",
                };
                if requires_sign_in(&error) {
                    self.settle_start_failure(failed, &error, None).await?;
                } else {
                    self.retry_or_settle(failed, error).await?;
                }
                return Ok(None);
            }
        };
        if !controls.is_current_attempt_in_status("starting").await? {
            return Ok(None);
        }
        Ok(Some(Opened {
            controls,
            runtime_policy,
            run_model_selection,
            model_selection,
            baseline,
            opens_fresh_session,
            session,
        }))
    }

    async fn make_run_controls(&self) -> Result<Option<Arc<RunControls>>, Stop> {
        let projections = &self.services.projections;
        let current = projections.get_runtime_recovery_projection(self.thread_id());
        let current = match settled(current.await)? {
            Ok(current) => current,
            Err(error) => {
                let failed = StartFailure {
                    signal: "runtime-recovery-read-failure",
                    title: "Couldn't read thread state",
                };
                self.retry_or_settle(failed, error).await?;
                return Ok(None);
            }
        };
        let inherited_background_turn_items =
            select_inherited_background_turn_items(SelectInheritedBackgroundTurnItemsInput {
                thread_id: required(&current.thread, "id"),
                current_provider_thread_id: self.provider_thread_id(),
                current_run_ordinal: self.run_ordinal(),
                runs: &current.runs,
                turn_items: &current.turn_items,
            });
        Ok(Some(Arc::new(RunControls {
            projections: Arc::clone(projections),
            records: Arc::clone(&self.services.records),
            thread_id: self.thread_id().to_owned(),
            run_id: self.run_id().to_owned(),
            attempt_id: self.attempt_id().to_owned(),
            provider_thread_id: self.provider_thread_id().to_owned(),
            run_ordinal: self.run_ordinal(),
            worktree_path: text(&self.records().thread, "worktreePath").map(str::to_owned),
            inherited_background_turn_items,
        })))
    }

    async fn resolve_runtime_policy(
        &self,
        model_selection: &ModelSelection,
    ) -> Result<Option<ProviderAdapterV2RuntimePolicy>, Stop> {
        let thread = &self.records().thread;
        let resolved = self
            .services
            .runtime_policy
            .resolve(RuntimePolicyResolveInput {
                thread: RuntimePolicyThread {
                    id: required(thread, "id").to_owned(),
                    project_id: required(thread, "projectId").to_owned(),
                    runtime_mode: decode(&thread["runtimeMode"])?,
                    interaction_mode: decode(&thread["interactionMode"])?,
                    worktree_path: text(thread, "worktreePath").map(str::to_owned),
                },
                model_selection: model_selection.clone(),
            });
        match resolved.await {
            Ok(policy) => Ok(Some(policy)),
            Err(error @ RuntimePolicyV2Error::AboveCeiling { .. }) => {
                let message = error.to_string();
                let failed = StartFailure {
                    signal: "runtime-mode-above-ceiling",
                    title: "Thread mode is above the policy limit",
                };
                (self.settle_start_failure(failed, &error.into(), Some(&message))).await?;
                Ok(None)
            }
            Err(error) => Err(error.into()),
        }
    }

    async fn offered_model(
        &self,
        selection: &ModelSelection,
    ) -> Result<Option<ModelSelection>, Stop> {
        let Some(registry) = &self.services.provider_registry else {
            return Ok(Some(selection.clone()));
        };
        match check_model(selection, &registry.get_providers().await) {
            ModelCheck::Run(selection) => Ok(Some(selection)),
            ModelCheck::Unavailable { title, message } => {
                (self.settle_refused("model-unavailable", title, &message)).await?;
                Ok(None)
            }
        }
    }

    /// A run that ended without completing can leave its provider turn projected as running when
    /// the agent ignored Stop or an interrupt timed out. Every attempt of such a run owns a
    /// possible abandoned turn, including attempts a steering restart superseded, and the session
    /// cannot be reused until those turns stop. `false` when the start ends here.
    async fn stop_abandoned_provider_turns(&self) -> Result<bool, Stop> {
        let records = self.records();
        let input = AbandonedProviderTurnsInput {
            runs: &records.runs,
            attempts: &records.attempts,
            provider_turns: &records.provider_turns,
        };
        let abandoned =
            super::abandoned_provider_turns(input, self.run_ordinal(), self.provider_thread_id());
        let Some(latest) = abandoned.last() else {
            return Ok(true);
        };
        let live = self
            .services
            .provider_sessions
            .get(&self.provider_session_id);
        if let Some(live) = live.await? {
            // Its run ended without stopping the provider, so recover that exact turn before
            // reusing its native conversation.
            let recovered = live.interrupt_turn(ProviderAdapterV2InterruptInput {
                provider_thread: self.provider_thread.clone(),
                provider_turn_id: required(latest.turn, "id").to_owned(),
                request_runtime_restart: Some(true),
            });
            if let Err(error) = settled(recovered.await)? {
                let failed = StartFailure {
                    signal: "provider-turn-recovery-failure",
                    title: "Provider turn recovery failed",
                };
                self.retry_or_settle(failed, error).await?;
                return Ok(false);
            }
        }
        let now = self.now();
        let interrupted = (abandoned.iter())
            .map(|AbandonedProviderTurn { turn, run }| {
                let payload = spread(turn, json!({ "status": "interrupted", "completedAt": now }));
                let owner = json!({
                    "runId": run["id"],
                    "nodeId": turn["nodeId"],
                    "providerInstanceId": run["providerInstanceId"],
                });
                spread(&self.event("provider-turn.updated", &now, payload), owner)
            })
            .collect();
        self.write_if_starting(interrupted).await
    }

    fn open_session_input(
        &self,
        model_selection: &ModelSelection,
        runtime_policy: &ProviderAdapterV2RuntimePolicy,
        broken_native_thread: bool,
    ) -> OpenProviderSessionInput {
        let sessions = &self.records().provider_sessions;
        let native_id = super::native_id(&self.provider_thread).filter(|_| !broken_native_thread);
        let identity_version = &self.provider_thread["nativeMetadata"]["itemIdentityVersion"];
        // Shown until the run's next update, which every later writer derives from `run` without
        // it.
        let waiting = self.node_event(
            "run.updated",
            "",
            spread(&self.run, json!({ "waitingForCapacity": true })),
        );
        let waiting = write_if_starting(&self.run, self.attempt_id(), vec![waiting]);
        let event_sink = Arc::clone(&self.services.event_sink);
        let now = Arc::clone(&self.services.now);
        OpenProviderSessionInput {
            thread_id: self.thread_id().to_owned(),
            provider_session_id: self.provider_session_id.clone(),
            model_selection: model_selection.clone(),
            runtime_policy: runtime_policy.clone(),
            resume_from_session: find(sessions, Some(&self.provider_session_id)).cloned(),
            initial_native_thread_id: native_id.map(str::to_owned),
            initial_provider_item_identity_version: (identity_version.as_u64())
                .and_then(|version| u8::try_from(version).ok()),
            on_waiting_for_capacity: Some(Box::new(move || {
                Box::pin(async move {
                    let mut waiting = waiting;
                    for event in &mut waiting.events {
                        event["occurredAt"] = json!(format_iso_millis(now()));
                    }
                    let run_id = waiting.run_id.clone();
                    if let Err(error) = event_sink.write_if_run_current(waiting).await {
                        tracing::warn!(run_id, %error, "Could not mark the run as waiting for capacity.");
                    }
                })
            })),
        }
    }

    /// The prompt of this turn, once the session tells which commands its provider takes.
    pub(super) async fn make_prompt(
        &self,
        session: &dyn ProviderAdapterV2SessionRuntime,
    ) -> Result<Prompt, Stop> {
        let message = self.provider_message();
        let message_text = with_message_sender_note(message, &self.provider_message_text());
        let turns = &session.provider_session()["capabilities"]["turns"];
        let goal_driver = matches!(session.driver(), "codex" | "claudeAgent")
            || turns["supportsNativeGoals"] == true;
        let goal_command = goal_driver && parse_goal_command(message).is_some();
        // Part of the user text, so every way a turn starts carries it, after the user's own words.
        let output_schema = (self.run.get("outputSchema").and_then(Value::as_object))
            .filter(|_| !goal_command && !is_provider_command(message));
        let user_text = match output_schema {
            None => message_text,
            Some(schema) => format!("{message_text}\n\n{}", output_instructions(schema)),
        };
        let (restart_note, note_continuation) = self.restart_note().await?;
        Ok(Prompt {
            user_text,
            slash_command: is_slash_command(message),
            restart_note,
            note_continuation,
        })
    }

    /// The provider turn marks cancellation work delivered; restart continuations use their own
    /// text or resume natively.
    async fn restart_note(&self) -> Result<(String, bool), Stop> {
        let records = self.records();
        let runs = (records.runs.iter())
            .map(decode::<restart_background_note::Run>)
            .collect::<Result<Vec<_>, _>>()?;
        let run: restart_background_note::Run = decode(&self.run)?;
        let provider_turns: Vec<_> = records
            .provider_turns
            .iter()
            .map(provider_turn_state)
            .collect();
        let attempts: Vec<Attempt> = (records.attempts.iter())
            .map(|attempt| Attempt {
                id: required(attempt, "id").to_owned(),
                run_id: required(attempt, "runId").to_owned(),
            })
            .collect();
        let compaction_message_ids: HashSet<String> = (records.messages.iter())
            .filter(|message| is_slash_command(message))
            .map(|message| required(message, "id").to_owned())
            .collect();
        let restart_cancelled_work =
            pending_restart_cancelled_background_work(&PendingRestartInput {
                runs: &runs,
                provider_turns: &provider_turns,
                compaction_message_ids: &compaction_message_ids,
                run: &run,
                attempts: &attempts,
            });
        // The turn start context omits settled tasks, so read them only after a Stop disposed
        // some. A failed read fails the start: a turn that ran without the note would count as
        // telling it.
        let stopped_run_ids: Vec<String> = (runs.iter())
            .filter(|source| {
                source.provider_thread_id == run.provider_thread_id
                    && (source.delegated_completion.as_ref())
                        .is_some_and(|completion| completion.disposition == "stopped")
            })
            .map(|source| source.id.clone())
            .collect();
        let stopped_tasks = if stopped_run_ids.is_empty()
            || compaction_message_ids.contains(&run.user_message_id)
        {
            Vec::new()
        } else {
            let filter = ProjectionRecordFilter {
                subagent_run_ids: Some(stopped_run_ids),
                ..ProjectionRecordFilter::default()
            };
            let fields = [ProjectionRecordField::Subagents];
            let stopped = (self.services.records)
                .get_thread_records(self.thread_id(), &fields, filter)
                .await?;
            let subagents = (stopped.subagents.iter())
                .map(decode)
                .collect::<Result<Vec<_>, _>>()?;
            pending_stopped_delegated_tasks(&PendingStoppedDelegatedTasksInput {
                provider_thread_id: run.provider_thread_id.as_deref(),
                runs: &runs,
                provider_turns: &provider_turns,
                attempts: &attempts,
                subagents: &subagents,
                compaction_message_ids: &compaction_message_ids,
            })
        };
        let stopped_watches = if compaction_message_ids.contains(&run.user_message_id) {
            Vec::new()
        } else {
            let pull_requests: Vec<restart_background_note::PullRequestLink> =
                list(&records.thread, "pullRequests")
                    .into_iter()
                    .map(decode)
                    .collect::<Result<Vec<_>, _>>()?;
            pending_stopped_pull_request_watches(&PendingStoppedPullRequestWatchesInput {
                provider_thread_id: run.provider_thread_id.as_deref(),
                runs: &runs,
                provider_turns: &provider_turns,
                attempts: &attempts,
                pull_requests: &pull_requests,
                compaction_message_ids: &compaction_message_ids,
            })
        };
        let mut notes = Vec::new();
        if !restart_cancelled_work.is_empty() {
            let cause = BackgroundWorkLossCause::ServerRestart;
            notes.push(restart_cancelled_background_work_note(
                &restart_cancelled_work,
                cause,
            ));
        }
        if !stopped_tasks.is_empty() {
            notes.push(stopped_delegated_tasks_note(&stopped_tasks));
        }
        if !stopped_watches.is_empty() {
            notes.push(stopped_pull_request_watches_note(&stopped_watches));
        }
        let note_continuation =
            is_restart_note_continuation(&run, &runs, &provider_turns, &attempts);
        Ok((notes.join("\n\n"), note_continuation))
    }

    /// `linkedServerModelWindow`: the context window that a linked inference server enforces.
    pub(super) async fn linked_server_model_window(
        &self,
        selection: &ModelSelection,
    ) -> Option<u64> {
        let inference_servers = self.services.inference_servers.as_ref()?;
        let settings = self.services.server_settings.get_settings().await.ok()?;
        let served = inference_servers
            .served_context_window_for_model(&settings, selection)
            .await;
        if let Some(inference_server_id) = served.unmatched {
            tracing::warn!(
                instance_id = selection.instance_id,
                inference_server_id,
                "linked inference server does not list the turn's model"
            );
        }
        served.window
    }
}
