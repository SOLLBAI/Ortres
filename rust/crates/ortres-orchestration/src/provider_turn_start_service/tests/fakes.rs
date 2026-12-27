//! What the service of the harness runs on: the store, the workspace, the provider and its
//! sessions.

use std::sync::Arc;

use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::{self, BoxStream};
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::{
    ProviderAdapterV2EnsureThreadInput, ProviderAdapterV2InterruptInput,
    ProviderAdapterV2ResumeTurnInput, ProviderAdapterV2RuntimePolicy,
    ProviderAdapterV2RuntimeRequestResponseInput, ProviderAdapterV2SteerInput,
    ProviderAdapterV2TurnInput, resume_turn_input,
};
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2EventStream, ProviderAdapterV2ForkThreadInput,
    ProviderAdapterV2ReadThreadSnapshotInput, ProviderAdapterV2ResumeThreadInput,
    ProviderAdapterV2RollbackThreadInput, ProviderAdapterV2SessionRuntime,
    ProviderAdapterV2ThreadSnapshot,
};
use ortres_shared::server_settings::ServerSettings;
use ortres_store::control_reads::{ControlReadError, ProjectionStoreV2Error, ReadCause};
use ortres_store::domain_event::normalize_domain_event;
use ortres_store::thread_pull_requests::{ChangeRequestHosts, ChangeRequestLink};
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Value, json};

use super::super::*;
use super::harness::{
    AT, Go, NEW_INSTANCE, PARENT, PREVIOUS_TURN, PROJECT_ROOT, PROVIDER_SESSION, PROVIDER_THREAD,
    RUN, RootRun, World, recreated_worktree, unavailable,
};
use crate::context_handoff_service::{
    ContextHandoffPrepareError, ContextHandoffServiceV2, PrepareForkDeltaInput,
    PrepareLegacyImportInput, PrepareProviderHandoffInput, PrepareSideChatContextInput,
    PreparedHandoff,
};
use crate::event_sink::EventSinkWriteError;
use crate::event_sink::write_effect::{
    ConditionalWriteResult, WriteIfRunCurrentInput, WriteIfUnchangedInput, WriteWithEffectsInput,
};
use crate::orchestrator::helpers::{find, spread};
use crate::orchestrator::projection_in_memory::apply_to_projection;
use crate::provider_commit_batch::{AfterFn, BoxError, CanBatchFn, ProcessFn, StreamPriority};
use crate::provider_session_manager::errors::interrupt_cause;
use crate::provider_session_manager::{
    DetachProviderSessionInput, ForgetLoadedProviderThreadInput, OpenProviderSessionInput,
    ProviderSessionManagerV2Error, ProviderSessionManagerV2Shape, ReleaseProviderSessionInput,
    ReleaseUnlessBusyInput,
};
use crate::run_execution_service::{
    RunBaseline, RunBaselineInput, RunExecutionEventSink, RunExecutionIngestError,
    RunExecutionServerSettings, RunExecutionServiceV2Error, RunExecutionServiceV2StartRootRunInput,
};
use crate::runtime_policy::{ResolvedRuntimePolicy, RuntimePolicyResolveInput, RuntimePolicyV2};
use crate::turn_item_position_store::TurnItemPositionStoreError;

type Read<'a, T> = BoxFuture<'a, Result<T, ProjectionStoreV2Error>>;
type Written<'a, T> = BoxFuture<'a, Result<T, EventSinkWriteError>>;
type Adapted<T> = BoxFuture<'static, Result<T, ProviderAdapterV2Error>>;
type Managed<T> = BoxFuture<'static, Result<T, ProviderSessionManagerV2Error>>;

/// No event of a start names a pull request.
struct NoHosts;

impl ChangeRequestHosts for NoHosts {
    fn parse_change_request_url(&self, _url: &str) -> Option<ChangeRequestLink> {
        None
    }

    fn canonical_repository_key(&self, key: &str) -> String {
        key.to_owned()
    }

    fn has_repository_key(&self, _key: &str) -> bool {
        false
    }
}

fn write_error(events: usize) -> EventSinkWriteError {
    EventSinkWriteError {
        event_count: i64::try_from(events).unwrap(),
        command_id: None,
        cause: Some(json!("storage unavailable")),
    }
}

impl World {
    /// `failReadIfRunning`
    fn fail_read_if_running(&self, thread_id: &str) -> Result<(), ProjectionStoreV2Error> {
        if self.options.fail_reads_after_running && self.run_status() == "running" {
            return Err(unavailable(thread_id));
        }
        Ok(())
    }

    fn commit(&self, events: &[Value]) {
        let mut state = self.state();
        for event in events {
            normalize_domain_event(event).unwrap_or_else(|error| panic!("{error} {event}"));
            state.events.push(event.clone());
            let projection = std::mem::take(&mut state.projection);
            state.projection = apply_to_projection(projection, event, &NoHosts);
        }
    }
}

impl ProviderTurnStartProjections for World {
    fn get_turn_start_context<'a>(
        &'a self,
        thread_id: &'a str,
        _run_id: &'a str,
    ) -> Read<'a, TurnStartContext> {
        Box::pin(async move {
            let records = self.projection();
            let has_conversation = records.messages.iter().any(|message| {
                let is_compaction =
                    text(message, "text").unwrap().trim().to_lowercase() == "/compact";
                message["role"] == "user" && (!is_compaction || message["attachments"] != json!([]))
            });
            let unavailable = || unavailable(thread_id);
            (self.try_step("getTurnStartContext", unavailable)).await?;
            Ok(TurnStartContext {
                records,
                has_conversation,
            })
        })
    }

    fn get_turn_start_history<'a>(
        &'a self,
        thread_id: &'a str,
        run_ids: Option<Vec<String>>,
    ) -> Read<'a, Vec<Value>> {
        Box::pin(async move {
            let unavailable = || unavailable(thread_id);
            (self.try_step("getTurnStartHistory", unavailable)).await?;
            let options = &self.options;
            match &options.history {
                Some(history) => Ok((history.iter())
                    .filter(|item| {
                        run_ids
                            .as_ref()
                            .is_none_or(|ids| ids.iter().any(|id| text(item, "runId") == Some(id)))
                    })
                    .cloned()
                    .collect()),
                None if options.side_chat.is_some() || options.previous_turn.is_some() => {
                    Ok(Vec::new())
                }
                None => Err(unavailable()),
            }
        })
    }

    fn get_runtime_recovery_projection<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> Read<'a, ThreadRecords> {
        Box::pin(async move {
            let records = self.projection();
            let unavailable = || unavailable(thread_id);
            (self.try_step("getRuntimeRecoveryProjection", unavailable)).await?;
            if self.options.recovery_read_failure {
                return Err(ControlReadError::read(thread_id, ReadCause::Rejected).into());
            }
            self.fail_read_if_running(thread_id)?;
            Ok(records)
        })
    }
}

impl ProviderTurnStartRecords for World {
    fn get_run<'a>(&'a self, thread_id: &'a str, run_id: &'a str) -> Read<'a, Option<Value>> {
        Box::pin(async move {
            let run = find(&self.projection().runs, Some(run_id)).cloned();
            (self.try_step("getRun", || unavailable(thread_id))).await?;
            self.fail_read_if_running(thread_id)?;
            Ok(run)
        })
    }

    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        _fields: &'a [ProjectionRecordField],
        _filter: ProjectionRecordFilter,
    ) -> Read<'a, ThreadRecords> {
        Box::pin(async move {
            let records = if thread_id == PARENT {
                self.state().parent.clone()
            } else {
                self.projection()
            };
            (self.try_step("getThreadRecords", || unavailable(thread_id))).await?;
            Ok(records)
        })
    }

    fn has_unpaired_run_interrupt_request<'a>(
        &'a self,
        _thread_id: &'a str,
        _request_id: &'a str,
        _result_id: &'a str,
    ) -> Read<'a, bool> {
        Box::pin(async { Ok(false) })
    }
}

impl RunExecutionEventSink for World {
    fn consume_provider_events(
        &self,
        mut source: BoxStream<'static, Result<Value, BoxError>>,
        process: ProcessFn,
        after: AfterFn,
        _can_batch: CanBatchFn,
        _priority: Option<StreamPriority>,
    ) -> BoxFuture<'_, Result<(), BoxError>> {
        Box::pin(async move {
            while let Some(event) = source.next().await {
                process(event?).await?;
                if after().await? {
                    break;
                }
            }
            Ok(())
        })
    }

    fn write_with_effects(&self, input: WriteWithEffectsInput) -> Written<'_, Vec<Value>> {
        Box::pin(async move {
            let failed = || write_error(input.events.len());
            self.try_step("write", failed).await?;
            self.commit(&input.events);
            Ok(Vec::new())
        })
    }

    fn write_if_run_current(
        &self,
        input: WriteIfRunCurrentInput,
    ) -> Written<'_, ConditionalWriteResult> {
        Box::pin(async move {
            self.state().guarded_writes.push(input.clone());
            let failed = || write_error(input.events.len());
            self.try_step("writeIfRunCurrent", failed).await?;
            if self.options.write_failure {
                return Err(failed());
            }
            let run = self.run();
            let committed = text(&run, "activeAttemptId") == Some(&input.active_attempt_id)
                && text(&run, "status") == Some(&input.expected_status);
            if committed {
                self.commit(&input.events);
            }
            // A start can also be stopped between its write and the answer to it.
            self.try_step("written", failed).await?;
            Ok(ConditionalWriteResult {
                committed,
                stored_events: Vec::new(),
            })
        })
    }

    fn write_if_turn_item_unchanged(
        &self,
        _input: WriteIfUnchangedInput,
    ) -> Written<'_, ConditionalWriteResult> {
        panic!("not mocked")
    }

    fn write_if_subagent_unchanged(
        &self,
        _input: WriteIfUnchangedInput,
    ) -> Written<'_, ConditionalWriteResult> {
        panic!("not mocked")
    }
}

impl RunExecutionServerSettings for World {
    fn get_settings(&self) -> BoxFuture<'_, Result<ServerSettings, BoxError>> {
        panic!("nothing here reads the settings")
    }
}

impl ContextHandoffServiceV2 for World {
    fn prepare_legacy_import(&self, _input: PrepareLegacyImportInput) -> PreparedHandoff<'_> {
        panic!("not mocked")
    }

    fn prepare_fork_delta(&self, _input: PrepareForkDeltaInput) -> PreparedHandoff<'_> {
        panic!("not mocked")
    }

    fn prepare_provider_handoff(&self, input: PrepareProviderHandoffInput) -> PreparedHandoff<'_> {
        Box::pin(async move {
            let nth = {
                let handoffs = &mut self.state().handoffs;
                handoffs.push(input.clone());
                handoffs.len()
            };
            let failed = || ContextHandoffPrepareError {
                thread_id: input.thread_id.clone(),
                target_run_id: input.target_run_id.clone(),
                from_provider_thread_ids: input.from_provider_thread_ids.clone(),
                to_provider_thread_id: input.to_provider_thread_id.clone(),
                cause: Some("storage unavailable".to_owned()),
            };
            (self.try_step("prepareProviderHandoff", failed)).await?;
            let options = &self.options;
            let forks = (options.side_chat.as_ref())
                .is_some_and(|side_chat| side_chat.native_fork_from.is_some());
            assert!(
                forks || options.history.is_some() || options.runs_turns,
                "history read must fail first"
            );
            let id = if forks {
                "side-chat-fork-context".to_owned()
            } else {
                format!("recovery-context-{nth}")
            };
            let mut handoff = json!({
                "id": id,
                "threadId": input.thread_id,
                "targetRunId": input.target_run_id,
                "fromProviderThreadIds": input.from_provider_thread_ids,
                "toProviderThreadId": input.to_provider_thread_id,
                "coveredRunOrdinals": {
                    "from": input.covered_run_ordinals.from,
                    "to": input.covered_run_ordinals.to,
                },
                "strategy": input.strategy.as_str(),
                "status": "ready",
                "summaryMessageId": null,
                "summaryText": "PARENT_HISTORY",
                "createdByProviderInstanceId": input.to_provider_instance_id,
                "createdAt": input.created_at,
                "updatedAt": input.created_at,
            });
            if let Some(transfer_id) = input.transfer_id {
                handoff["transferId"] = json!(transfer_id);
            }
            Ok(handoff)
        })
    }

    fn prepare_side_chat_context(
        &self,
        _input: PrepareSideChatContextInput,
    ) -> PreparedHandoff<'_> {
        panic!("not mocked")
    }
}

impl ProviderTurnStartPositions for World {
    fn allocate_at_run_start<'a>(
        &'a self,
        thread_id: &'a str,
        turn_item_id: &'a str,
        _run_id: &'a str,
        _run_ordinal: i64,
    ) -> BoxFuture<'a, Result<i64, TurnItemPositionStoreError>> {
        Box::pin(async move {
            let failed = || TurnItemPositionStoreError {
                thread_id: thread_id.to_owned(),
                turn_item_id: turn_item_id.to_owned(),
                cause: Some("storage unavailable".to_owned()),
            };
            self.try_step("allocatePosition", failed).await?;
            Ok(2_000_000)
        })
    }
}

impl ProviderTurnStartLeases for World {
    fn with_turn_start_reservation<'a>(
        &'a self,
        cwd: &'a str,
        startup: BoxFuture<'a, ()>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let reservation = self.leases.reservation(cwd);
            let _reserved = reservation.read().await;
            startup.await;
        })
    }

    fn with_workspace_lease<'a>(
        &'a self,
        worktree_path: &'a str,
        startup: BoxFuture<'a, ()>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let folder = self.leases.folder(worktree_path);
            let _held = folder.lock().await;
            startup.await;
        })
    }
}

/// An error whose `message` is shown to the person.
fn tagged(tag: &str, message: &str) -> RunExecutionCause {
    RunExecutionCause(json!({ "_tag": tag, "message": message }))
}

impl ProviderTurnStartProjects for World {
    fn get_workspace_root<'a>(
        &'a self,
        _project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, RunExecutionCause>> {
        Box::pin(async move {
            let failed = || tagged("ProjectServiceError", "Could not read the project.");
            self.try_step("getWorkspaceRoot", failed).await?;
            Ok(Some(PROJECT_ROOT.to_owned()))
        })
    }
}

impl ProviderTurnStartWorktrees for World {
    fn restore_missing_worktree<'a>(
        &'a self,
        thread: &'a Value,
    ) -> BoxFuture<'a, Result<Option<RecreatedWorktree>, RunExecutionCause>> {
        Box::pin(async move {
            let Some(worktree_path) = text(thread, "worktreePath") else {
                return Ok(None);
            };
            if !self.state().worktree_missing {
                return Ok(None);
            }
            let private = json!({
                "_tag": "GitCommandError",
                "message": "fatal: private git diagnostic",
            });
            match self.step("createWorktree").await {
                Go::On => {}
                Go::Fail => {
                    let RunExecutionCause(mut error) = tagged(
                        "ThreadWorktreeRecreateError",
                        &format!(
                            "Could not recreate the worktree for branch 'feature/restore' at {worktree_path}."
                        ),
                    );
                    error["cause"] = private;
                    return Err(RunExecutionCause(error));
                }
                Go::Interrupt => return Err(tagged("InterruptError", "")),
            }
            self.state().worktree_missing = false;
            Ok(Some(recreated_worktree(&self.options)))
        })
    }

    fn take_recreated(&self, _thread_id: &str) -> Option<RecreatedWorktree> {
        self.state().recreated.take()
    }
}

impl ProviderTurnStartSetupScripts for World {
    fn run_for_thread(
        &self,
        input: SetupScriptInput,
    ) -> BoxFuture<'_, Result<Option<StartedSetupScript>, RunExecutionCause>> {
        Box::pin(async move {
            self.state().setups.push(input.clone());
            let failed = || {
                tagged(
                    "ProjectSetupScriptRunnerError",
                    "Could not start the script.",
                )
            };
            self.try_step("runSetup", failed).await?;
            let Some(r#async) = self.options.setup_script else {
                return Ok(None);
            };
            // Opening the setup terminal takes the workspace lease.
            drop(self.leases.hold(&input.worktree_path).await);
            let mut done = self.setup_done.subscribe();
            let observed = self.setup_observed.clone();
            Ok(Some(StartedSetupScript {
                r#async,
                completion: Box::pin(async move {
                    let completion = *done.wait_for(Option::is_some).await.unwrap();
                    observed.open();
                    completion.unwrap()
                }),
            }))
        })
    }
}

impl ProviderTurnStartAuth for World {
    fn try_handle_prompt_command(
        &self,
        input: TryHandlePromptCommandInput,
    ) -> BoxFuture<'_, Result<bool, String>> {
        Box::pin(async move {
            self.state().commands.push(input);
            match self.step("tryHandlePromptCommand").await {
                Go::On => Ok(true),
                Go::Fail => Err("The provider refused to sign out.".to_owned()),
                Go::Interrupt => Ok(false),
            }
        })
    }
}

impl ProviderTurnStartProviders for World {
    fn get_providers(&self) -> BoxFuture<'_, Vec<Value>> {
        let providers = self.options.providers.clone();
        Box::pin(async move { providers.unwrap_or_default() })
    }
}

impl RuntimePolicyV2 for World {
    fn resolve(
        &self,
        input: RuntimePolicyResolveInput,
    ) -> BoxFuture<'static, ResolvedRuntimePolicy> {
        let world = self.this();
        Box::pin(async move {
            let RuntimePolicyResolveInput {
                thread,
                model_selection,
            } = input;
            world.state().policies.push(thread.clone());
            let failed = || RuntimePolicyV2Error::Resolve {
                project_id: thread.project_id.clone(),
                provider_instance_id: model_selection.instance_id.clone(),
                cause: None,
            };
            world.try_step("resolveRuntimePolicy", failed).await?;
            let cwd = (thread.worktree_path.clone())
                .unwrap_or_else(|| "/tmp/native-account-command".to_owned());
            Ok(ProviderAdapterV2RuntimePolicy {
                runtime_mode: thread.runtime_mode,
                interaction_mode: thread.interaction_mode,
                cwd: Some(cwd),
                approval_policy: None,
                sandbox_policy: None,
                max_runtime_mode: None,
                workspace: None,
            })
        })
    }
}

impl ProviderTurnStartRunExecution for World {
    fn fork_baseline(&self, _input: RunBaselineInput) -> RunBaseline {
        RunBaseline::fork(async {})
    }

    fn start_root_run(
        &self,
        input: RunExecutionServiceV2StartRootRunInput,
    ) -> BoxFuture<'_, Result<(), RunExecutionServiceV2Error>> {
        Box::pin(async move {
            self.state().root_runs.push(RootRun {
                app_thread: input.app_thread.clone(),
                provider_thread: input.provider_thread.clone(),
                runtime_policy: input.runtime_policy.clone(),
                resume: input.resume,
                related_thread_ids: input.related_thread_ids.clone(),
                related_provider_thread_ids: input.related_provider_thread_ids.clone(),
                should_start_provider_turn: input.should_start_provider_turn.clone().unwrap(),
                should_finalize_run: input.should_finalize_run.clone().unwrap(),
            });
            let failed = |cause| {
                RunExecutionServiceV2Error::Ingest(RunExecutionIngestError {
                    run_id: RUN.to_owned(),
                    cause: Some(cause),
                })
            };
            let options = &self.options;
            (self.try_step("startRootRun", || failed(tagged("Error", "")))).await?;
            let execution = self.state().execution.clone();
            if let Some(execution) = execution {
                let ended = execution.start_root_run(input).await;
                let cause = match ended.clone() {
                    Ok(()) => None,
                    Err(RunExecutionServiceV2Error::Start(error)) => error.cause,
                    Err(RunExecutionServiceV2Error::Ingest(error)) => error.cause,
                };
                self.state().execution_errors.extend(cause);
                return ended;
            }
            if options.side_chat.is_none() && !options.runs_turns {
                let runs = options.fail_reads_after_running || options.previous_turn.is_some();
                assert!(runs, "A local command must not start a native turn.");
                let busy = self.state().provider_busy;
                assert!(!busy, "The previous provider turn is still running.");
                return Ok(());
            }
            let started = if input.resume == Some(true) {
                (input.session)
                    .resume_turn(resume_input(&input))
                    .expect("the session resumes")
            } else {
                input.session.start_turn(turn_input(&input))
            };
            started.await.map_err(|error| failed(error.into()))
        })
    }
}

fn turn_input(input: &RunExecutionServiceV2StartRootRunInput) -> ProviderAdapterV2TurnInput {
    ProviderAdapterV2TurnInput {
        app_thread: input.app_thread.clone(),
        thread_id: text(&input.app_thread, "id").unwrap().to_owned(),
        run_id: text(&input.run, "id").unwrap().to_owned(),
        run_ordinal: number(&input.run, "ordinal").unsigned_abs(),
        native_thread_has_turns: input.native_thread_has_turns,
        provider_turn_ordinal: input.provider_turn_ordinal,
        restart_continuation_of_run_id: None,
        resume: input.resume,
        attempt_id: input.attempt_id.clone(),
        root_node_id: text(&input.root_node, "id").unwrap().to_owned(),
        provider_thread: input.provider_thread.clone(),
        message: input.message.clone(),
        inline_context_length: None,
        model_selection: input.model_selection.clone(),
        runtime_policy: input.runtime_policy.clone(),
        app_context: None,
    }
}

fn resume_input(
    input: &RunExecutionServiceV2StartRootRunInput,
) -> ProviderAdapterV2ResumeTurnInput {
    let turn = turn_input(input);
    ProviderAdapterV2ResumeTurnInput {
        app_thread: turn.app_thread,
        thread_id: turn.thread_id,
        run_id: turn.run_id,
        run_ordinal: turn.run_ordinal,
        native_thread_has_turns: turn.native_thread_has_turns,
        provider_turn_ordinal: turn.provider_turn_ordinal,
        restart_continuation_of_run_id: turn.restart_continuation_of_run_id,
        attempt_id: turn.attempt_id,
        root_node_id: turn.root_node_id,
        provider_thread: turn.provider_thread,
        message_id: turn.message.message_id,
        inline_context_length: turn.inline_context_length,
        model_selection: turn.model_selection,
        runtime_policy: turn.runtime_policy,
        app_context: turn.app_context,
    }
}

/// `CodexProviderCapabilitiesV2`
fn codex_capabilities() -> Value {
    let all = |names: &str| -> Value {
        let supported = names
            .split_whitespace()
            .map(|name| (name.to_owned(), json!(true)));
        Value::Object(supported.collect())
    };
    let sessions = "supportsMultipleProviderThreadsPerSession supportsModelSwitchInSession
        supportsProviderSwitchingViaHandoff supportsRuntimeModeSwitchInSession";
    let threads = "canCreateEmptyThread canReadThreadSnapshot canRollbackThread canForkThread
        canForkFromTurn canForkWhileSourceRunning canForkFromSubagentThread exposesNativeThreadId";
    let turns = "exposesNativeTurnId emitsTurnStarted emitsTurnCompleted supportsInterrupt
        supportsNativeResume supportsActiveSteering activeSteeringDuringCompaction
        supportsSteeringByInterruptRestart supportsQueuedMessages";
    let approvals = "supportsCommandApproval supportsFileReadApproval supportsFileChangeApproval
        supportsApplyPatchApproval approvalsHaveNativeRequestIds approvalCallbacksAreLiveOnly
        approvalsCanOriginateFromSubagents";
    let context = "acceptsSystemContext acceptsDeveloperContext acceptsSyntheticUserContext
        canGenerateSummaries canConsumeHandoffSummaries supportsDeltaHandoff
        supportsFullThreadHandoff";
    json!({
        "sessions": spread(&all(sessions), json!({ "pendingRequestsSurviveRestart": false })),
        "threads": all(threads),
        "turns": spread(&all(turns), json!({ "terminalStatusQuality": "strong" })),
        "streaming": all("streamsAssistantText streamsReasoning streamsToolOutput streamsPlanText
            emitsMessageCompleted"),
        "tools": all("exposesToolItemIds emitsToolStarted emitsToolCompleted emitsToolOutput
            supportsMcpTools supportsDynamicToolCallbacks"),
        "approvals": all(approvals),
        "planning": all("emitsPlanUpdated emitsTodoList emitsProposedPlan
            supportsStructuredQuestions planDeltasHaveItemIds"),
        "subagents": all("supportsSubagents exposesSubagentThreadIds emitsSubagentLifecycle
            canWaitForSubagents canCloseSubagents canForkSubagentThread"),
        "context": spread(&all(context), json!({ "maxRecommendedHandoffChars": null })),
        "checkpointing": all("appCanCheckpointFilesystem supportsNestedCheckpointScopes
            providerCanRollbackConversation providerRollbackReturnsSnapshot
            providerCanReadConversationSnapshot"),
        "identity": {
            "nativeThreadIds": "strong",
            "nativeTurnIds": "strong",
            "nativeItemIds": "strong",
            "nativeRequestIds": "strong",
        },
        "runtimePolicy": { "enforcement": "native" },
    })
}

fn provider_session(world: &World) -> Value {
    let options = &world.options;
    let mut capabilities = codex_capabilities();
    if let Some(forks) = options.can_fork_while_source_running {
        capabilities["threads"]["canForkWhileSourceRunning"] = json!(forks);
    }
    if let Some(exposes) = options.exposes_native_turn_id {
        capabilities["turns"]["exposesNativeTurnId"] = json!(exposes);
    }
    if let Some(goals) = options.native_goals {
        capabilities["turns"]["supportsNativeGoals"] = json!(goals);
    }
    json!({
        "id": PROVIDER_SESSION,
        "driver": world.driver(),
        "providerInstanceId": NEW_INSTANCE,
        "status": "ready",
        "cwd": "/tmp/native-account-command",
        "model": null,
        "capabilities": capabilities,
        "createdAt": AT,
        "updatedAt": AT,
        "lastError": null,
    })
}

pub(super) struct FakeSession {
    world: Arc<World>,
    driver: String,
    provider_session: Value,
}

impl FakeSession {
    pub(super) fn open(world: &Arc<World>) -> Arc<dyn ProviderAdapterV2SessionRuntime> {
        Arc::new(Self {
            world: Arc::clone(world),
            driver: world.driver(),
            provider_session: provider_session(world),
        })
    }

    fn stream_error(&self, cause: Value) -> ProviderAdapterV2Error {
        ProviderAdapterV2Error::EventStream {
            driver: self.driver.clone(),
            provider_session_id: PROVIDER_SESSION.to_owned(),
            detached_thread_id: None,
            raised_by_t3: None,
            cause: Some(Box::new(cause)),
        }
    }

    /// The run's provider thread on the native thread `native_id`.
    fn thread_on(&self, native_id: &str) -> Value {
        let native_thread =
            json!({ "driver": self.driver, "nativeId": native_id, "strength": "strong" });
        spread(
            &self.world.provider_thread(),
            json!({ "nativeThreadRef": native_thread }),
        )
    }

    fn answer<T: Send + 'static>(&self, step: &'static str, answer: T) -> Adapted<T> {
        let world = Arc::clone(&self.world);
        let failed = self.stream_error(json!("the provider stopped answering"));
        Box::pin(async move {
            world.try_step(step, || failed).await?;
            Ok(answer)
        })
    }

    fn prompt(&self, input: ProviderAdapterV2TurnInput) -> Adapted<()> {
        let world = Arc::clone(&self.world);
        let failed = ProviderAdapterV2Error::TurnStart {
            driver: self.driver.clone(),
            thread_id: input.thread_id.clone(),
            provider_thread_id: PROVIDER_THREAD.to_owned(),
            run_id: input.run_id.clone(),
            cause: Some(Box::new(json!("the provider stopped answering"))),
            refused_before_prompt: None,
        };
        Box::pin(async move {
            world.state().turns.push(input);
            world.try_step("startTurn", || failed).await
        })
    }
}

impl ProviderAdapterV2SessionRuntime for FakeSession {
    fn instance_id(&self) -> &str {
        NEW_INSTANCE
    }

    fn driver(&self) -> &str {
        &self.driver
    }

    fn provider_session_id(&self) -> &str {
        PROVIDER_SESSION
    }

    fn provider_session(&self) -> Value {
        self.provider_session.clone()
    }

    fn events(&self) -> ProviderAdapterV2EventStream {
        let events = self.world.state().session_events.take();
        events.unwrap_or_else(|| Box::pin(stream::pending()))
    }

    fn ensure_thread(&self, _input: ProviderAdapterV2EnsureThreadInput) -> Adapted<Value> {
        let options = &self.world.options;
        if let Some(cause) = &options.ensure_thread_failure {
            if options.interrupt_run_before_open_failure {
                self.world.interrupt_run();
            }
            let error = self.stream_error(cause.clone());
            let answer: Adapted<Value> = self.answer("ensureThread", Value::Null);
            return Box::pin(async move {
                answer.await?;
                Err(error)
            });
        }
        let ensured = if options.side_chat.is_some() {
            self.thread_on("side-chat-native")
        } else if options.runs_turns {
            self.thread_on("fresh-native-thread")
        } else {
            self.world.provider_thread()
        };
        self.answer("ensureThread", ensured)
    }

    fn resume_thread(&self, _input: ProviderAdapterV2ResumeThreadInput) -> Adapted<Value> {
        let options = &self.world.options;
        if options.side_chat.is_some() {
            return self.answer("resumeThread", self.thread_on("side-chat-native"));
        }
        let gone = || self.stream_error(json!("native thread is gone"));
        let failure =
            (options.resume_failure.clone()).or_else(|| options.history.is_some().then(gone));
        let resumed = self.world.projection().provider_threads[0].clone();
        let resumed = self.answer("resumeThread", resumed);
        Box::pin(async move {
            let resumed = resumed.await?;
            failure.map_or(Ok(resumed), Err)
        })
    }

    fn start_turn(&self, input: ProviderAdapterV2TurnInput) -> Adapted<()> {
        self.prompt(input)
    }

    fn resume_turn(&self, input: ProviderAdapterV2ResumeTurnInput) -> Option<Adapted<()>> {
        (!self.world.options.native_resume_unsupported)
            .then(|| self.prompt(resume_turn_input(input)))
    }

    fn steer_turn(&self, _input: ProviderAdapterV2SteerInput) -> Adapted<()> {
        panic!("not mocked")
    }

    fn interrupt_turn(&self, input: ProviderAdapterV2InterruptInput) -> Adapted<()> {
        let world = Arc::clone(&self.world);
        let failed = ProviderAdapterV2Error::Interrupt {
            driver: self.driver.clone(),
            provider_thread_id: PROVIDER_THREAD.to_owned(),
            provider_turn_id: input.provider_turn_id.clone(),
            cause: None,
        };
        Box::pin(async move {
            assert_eq!(input.provider_turn_id, PREVIOUS_TURN);
            assert_eq!(input.provider_thread["id"], PROVIDER_THREAD);
            (world.try_step("interruptTurn", || failed.clone())).await?;
            let previous = world.options.previous_turn.as_ref().unwrap();
            if previous.interrupt_failure {
                return Err(failed);
            }
            world.state().provider_busy = false;
            if previous.interrupt_current_run {
                world.interrupt_run();
            }
            Ok(())
        })
    }

    fn respond_to_runtime_request(
        &self,
        _input: ProviderAdapterV2RuntimeRequestResponseInput,
    ) -> Adapted<()> {
        panic!("not mocked")
    }

    fn read_thread_snapshot(
        &self,
        _input: ProviderAdapterV2ReadThreadSnapshotInput,
    ) -> Adapted<ProviderAdapterV2ThreadSnapshot> {
        panic!("not mocked")
    }

    fn rollback_thread(
        &self,
        _input: ProviderAdapterV2RollbackThreadInput,
    ) -> Adapted<ProviderAdapterV2ThreadSnapshot> {
        panic!("not mocked")
    }

    fn fork_thread(&self, input: ProviderAdapterV2ForkThreadInput) -> Adapted<Value> {
        let world = Arc::clone(&self.world);
        let forked = self.thread_on("side-chat-native");
        let failed = ProviderAdapterV2Error::ForkThread {
            driver: self.driver.clone(),
            provider_thread_id: "side-chat-parent-provider-thread".to_owned(),
            cause: None,
        };
        Box::pin(async move {
            world.state().forks.push(input);
            world.try_step("forkThread", || failed).await?;
            Ok(forked)
        })
    }
}

impl ProviderSessionManagerV2Shape for World {
    fn open(
        &self,
        input: OpenProviderSessionInput,
    ) -> Managed<Arc<dyn ProviderAdapterV2SessionRuntime>> {
        let world = self.this();
        Box::pin(async move {
            let opened = (input.model_selection, input.runtime_policy);
            world.state().opens.push(opened);
            let failed = |cause| ProviderSessionManagerV2Error::Open {
                instance_id: NEW_INSTANCE.to_owned(),
                provider_session_id: PROVIDER_SESSION.to_owned(),
                cause: Some(cause),
            };
            let transient = || failed(RunExecutionCause(json!("transient session failure")));
            world.try_step("open", transient).await?;
            let options = &world.options;
            if options.interrupt_open {
                return Err(failed(interrupt_cause()));
            }
            if let Some(cause) = &options.open_failure {
                if options.interrupt_run_before_open_failure {
                    world.interrupt_run();
                }
                return Err(failed(RunExecutionCause(cause.clone())));
            }
            assert!(
                options.side_chat.is_some()
                    || options.runs_turns
                    || options.resume_failure.is_some()
                    || options.ensure_thread_failure.is_some()
                    || options.fail_reads_after_running
                    || options.previous_turn.is_some(),
                "A local command must not open a native session."
            );
            Ok(FakeSession::open(&world))
        })
    }

    fn get(
        &self,
        _provider_session_id: &str,
    ) -> Managed<Option<Arc<dyn ProviderAdapterV2SessionRuntime>>> {
        let world = self.this();
        Box::pin(async move {
            let failed = || ProviderSessionManagerV2Error::Lookup {
                provider_session_id: PROVIDER_SESSION.to_owned(),
                cause: None,
            };
            world.try_step("getSession", failed).await?;
            let previous = world.options.previous_turn.as_ref();
            let live = !previous.is_some_and(|previous| previous.no_live_session);
            Ok(live.then(|| FakeSession::open(&world)))
        })
    }

    fn is_live(&self, _provider_session_id: &str) -> bool {
        true
    }

    fn shutdown(&self) -> BoxFuture<'static, ()> {
        panic!("not mocked")
    }

    fn close(&self, _provider_session_id: &str) -> Managed<()> {
        panic!("not mocked")
    }

    fn close_instance(&self, _instance_id: &str) -> Managed<()> {
        panic!("not mocked")
    }

    fn release(&self, _input: ReleaseProviderSessionInput) -> Managed<()> {
        panic!("not mocked")
    }

    fn detach(&self, _input: DetachProviderSessionInput) -> Managed<()> {
        panic!("not mocked")
    }

    fn release_unless_busy(&self, _input: ReleaseUnlessBusyInput) -> Managed<bool> {
        panic!("not mocked")
    }

    fn other_working_threads(
        &self,
        _provider_session_id: &str,
        _thread_id: &str,
    ) -> BoxFuture<'static, Vec<String>> {
        panic!("not mocked")
    }

    fn forget_loaded_provider_thread(&self, _input: ForgetLoadedProviderThreadInput) {
        panic!("not mocked")
    }

    fn subscribe_prompt_suggestion(&self, _thread_id: &str) -> BoxStream<'static, Option<Value>> {
        panic!("not mocked")
    }
}
