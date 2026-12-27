//! `RunExecutionService.ts` lines 676–1125: the service, what it works with, the events that settle
//! a run, and the checkpoint baseline taken before a run.

use std::sync::{Arc, Mutex, PoisonError};

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use ortres_provider::adapter_event::TurnTerminal;
use ortres_provider::provider_adapter_input::ProviderAdapterV2AppContextEntry;
use ortres_provider::provider_core::server_id_allocator::derive;
use ortres_provider::provider_core::server_subagent_projection::PROVIDER_STOP_REASON_SIGNAL;
use ortres_provider::provider_failure::{
    ProviderFailureTurnItemInput, make_provider_failure_turn_item,
};
use ortres_shared::server_settings::ServerSettings;
use ortres_store::payload_scalars::format_iso_millis;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::task::JoinSet;

use super::interrupt_lost_tool_calls::{final_provider_thread_status, interrupt_lost_tool_calls};
use super::make_failed_terminal_event::RootRun;
use super::{
    CascadeTerminalizeInput, Load, OpenRunOwnedSubagentProjection, ProviderTerminalEvent,
    RunDomainEvent, RunExecutionCause, allocate_event_id, cascade_terminalize_run_owned_subagents,
    child_turns_continue, field, is_run_owned_subagent_terminal_status, prompt_dropped,
    terminal_reason, terminal_status, thread_disposition,
};
use crate::effect_outbox::{OrchestrationEffectRequestV2, PendingOrchestrationEffectV2};
use crate::event_sink::EventSinkWriteError;
use crate::event_sink::sql_context::SqlEventSink;
use crate::event_sink::write_effect::{
    ConditionalWriteResult, UnlessInterruptRequested, WriteIfRunCurrentInput,
    WriteIfUnchangedInput, WriteWithEffectsInput,
};
use crate::provider_commit_batch::{AfterFn, BoxError, CanBatchFn, ProcessFn, StreamPriority};
use crate::provider_event_ingestor::ProviderEventIngestorV2Shape;
use crate::provider_event_ingestor::normalize::{text, with};
use crate::run_finalization_service::RunFinalizationObserver;
use crate::run_interrupt_result::{
    InterruptResultTurnItemInput, OrchestrationV2ExecutionNode, OrchestrationV2ProviderThread,
    OrchestrationV2Run, make_interrupt_result_turn_item,
};
use crate::sql_client::{Clock, SqlClient};
use crate::thread_command_executor::ThreadCommandExecutor;
use crate::turn_item_position_store::{
    self, TurnItemPositionStoreError, TurnItemPositionStoreV2Shape,
};

type Written<'a, T> = BoxFuture<'a, Result<T, EventSinkWriteError>>;

/// The methods of `EventSinkV2` this service uses.
pub trait RunExecutionEventSink: Send + Sync {
    fn consume_provider_events(
        &self,
        source: BoxStream<'static, Result<Value, BoxError>>,
        process: ProcessFn,
        after: AfterFn,
        can_batch: CanBatchFn,
        priority: Option<StreamPriority>,
    ) -> BoxFuture<'_, Result<(), BoxError>>;
    fn write_with_effects(&self, input: WriteWithEffectsInput) -> Written<'_, Vec<Value>>;
    fn write_if_run_current(
        &self,
        input: WriteIfRunCurrentInput,
    ) -> Written<'_, ConditionalWriteResult>;
    fn write_if_turn_item_unchanged(
        &self,
        input: WriteIfUnchangedInput,
    ) -> Written<'_, ConditionalWriteResult>;
    fn write_if_subagent_unchanged(
        &self,
        input: WriteIfUnchangedInput,
    ) -> Written<'_, ConditionalWriteResult>;
}

impl RunExecutionEventSink for SqlEventSink {
    fn consume_provider_events(
        &self,
        source: BoxStream<'static, Result<Value, BoxError>>,
        process: ProcessFn,
        after: AfterFn,
        can_batch: CanBatchFn,
        priority: Option<StreamPriority>,
    ) -> BoxFuture<'_, Result<(), BoxError>> {
        Box::pin(SqlEventSink::consume_provider_events(
            self, source, process, after, can_batch, priority,
        ))
    }

    fn write_with_effects(&self, input: WriteWithEffectsInput) -> Written<'_, Vec<Value>> {
        Box::pin(SqlEventSink::write_with_effects(self, input))
    }

    fn write_if_run_current(
        &self,
        input: WriteIfRunCurrentInput,
    ) -> Written<'_, ConditionalWriteResult> {
        Box::pin(SqlEventSink::write_if_run_current(self, input))
    }

    fn write_if_turn_item_unchanged(
        &self,
        input: WriteIfUnchangedInput,
    ) -> Written<'_, ConditionalWriteResult> {
        Box::pin(SqlEventSink::write_if_turn_item_unchanged(self, input))
    }

    fn write_if_subagent_unchanged(
        &self,
        input: WriteIfUnchangedInput,
    ) -> Written<'_, ConditionalWriteResult> {
        Box::pin(SqlEventSink::write_if_subagent_unchanged(self, input))
    }
}

/// The input of `CheckpointService.captureBaseline`.
#[derive(Debug, Clone, PartialEq)]
pub struct CaptureBaselineInput {
    pub scope: Value,
    pub ordinal_within_scope: i64,
    /// Whose tracked repositories get a baseline too.
    pub thread: Value,
}

/// `CheckpointServiceV2`.
pub trait RunExecutionCheckpoints: Send + Sync {
    fn capture_baseline(&self, input: CaptureBaselineInput) -> BoxFuture<'_, Result<(), BoxError>>;
}

/// `ServerSettingsService`.
pub trait RunExecutionServerSettings: Send + Sync {
    fn get_settings(&self) -> BoxFuture<'_, Result<ServerSettings, BoxError>>;
}

/// `McpAppModelContext.forProvider`.
pub trait RunExecutionMcpAppModelContext: Send + Sync {
    fn for_provider<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Vec<ProviderAdapterV2AppContextEntry>>;
}

/// `AgentProfileService.agentProfileModelContext`.
pub trait RunExecutionAgentProfiles: Send + Sync {
    fn agent_profile_model_context<'a>(
        &'a self,
        profile_id: Option<&'a str>,
    ) -> BoxFuture<'a, Vec<ProviderAdapterV2AppContextEntry>>;
}

/// `PreviewAgentActivity`.
pub trait RunExecutionPreviewAgentActivity: Send + Sync {
    /// Marks the thread active until the returned function is called.
    fn begin(&self, thread_id: &str) -> Box<dyn FnOnce() + Send>;
}

/// `McpSessionRegistry.touchActiveMcpThread`.
pub trait RunExecutionMcpSessions: Send + Sync {
    fn touch_active_mcp_thread(&self, thread_id: &str) -> BoxFuture<'static, ()>;
}

/// `TurnItemPositionStoreV2`.
pub trait RunExecutionTurnItemPositions: Send + Sync {
    fn allocate<'a>(
        &'a self,
        thread_id: &'a str,
        turn_item_id: &'a str,
        run_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<i64, TurnItemPositionStoreError>>;
}

/// The store writes to the bare connection. Outside a batch that could be inside the transaction of
/// another task, whose rollback would take the position back.
impl RunExecutionTurnItemPositions for SqlClient {
    fn allocate<'a>(
        &'a self,
        thread_id: &'a str,
        turn_item_id: &'a str,
        run_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<i64, TurnItemPositionStoreError>> {
        Box::pin(async move {
            let positions = turn_item_position_store::layer(self.connection());
            let allocate = async {
                Ok(positions.allocate(thread_id, turn_item_id, run_id, None, None, false))
            };
            let allocated: rusqlite::Result<_> = self.with_transaction(allocate).await;
            allocated.unwrap_or_else(|error| {
                Err(TurnItemPositionStoreError {
                    thread_id: thread_id.to_owned(),
                    turn_item_id: turn_item_id.to_owned(),
                    cause: Some(error.to_string()),
                })
            })
        })
    }
}

/// What `layer` reads from its environment.
#[derive(Clone)]
pub struct RunExecutionServices {
    pub checkpoint_service: Arc<dyn RunExecutionCheckpoints>,
    pub event_sink: Arc<dyn RunExecutionEventSink>,
    pub provider_event_ingestor: Arc<dyn ProviderEventIngestorV2Shape>,
    pub server_settings: Arc<dyn RunExecutionServerSettings>,
    pub mcp_app_model_context: Arc<dyn RunExecutionMcpAppModelContext>,
    pub agent_profiles: Arc<dyn RunExecutionAgentProfiles>,
    pub preview_agent_activity: Arc<dyn RunExecutionPreviewAgentActivity>,
    pub mcp_sessions: Arc<dyn RunExecutionMcpSessions>,
    pub turn_item_positions: Arc<dyn RunExecutionTurnItemPositions>,
    pub finalization_observer: Arc<dyn RunFinalizationObserver>,
    pub thread_commands: Arc<ThreadCommandExecutor>,
    pub now: Clock,
}

/// The service's `Scope`: work that outlives the run consumer that began it, but not the service.
pub(super) struct ServiceScope(Mutex<Option<JoinSet<()>>>);

impl ServiceScope {
    /// `Effect.forkIn(scope)`. The receiver fails when the service ends the work; a dropped one
    /// leaves it running.
    pub(super) fn fork_in(
        &self,
        work: impl Future<Output = ()> + Send + 'static,
    ) -> oneshot::Receiver<()> {
        let (done, joined) = oneshot::channel();
        let mut scope = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(fibers) = scope.as_mut() {
            while fibers.try_join_next().is_some() {}
            fibers.spawn(async move {
                work.await;
                // The consumer may have been interrupted while it waited.
                let _ = done.send(());
            });
        }
        joined
    }

    fn close(&self) {
        let fibers = (self.0.lock().unwrap_or_else(PoisonError::into_inner)).take();
        drop(fibers);
    }
}

/// `RunExecutionServiceV2`. Dropping it ends the recovery writes and late interrupts still running;
/// the runs' event consumers end with their provider sessions.
pub struct RunExecutionServiceV2 {
    pub(super) services: Arc<RunExecutionServices>,
    pub(super) scope: Arc<ServiceScope>,
}

impl Drop for RunExecutionServiceV2 {
    fn drop(&mut self) {
        self.scope.close();
    }
}

pub fn layer(services: RunExecutionServices) -> RunExecutionServiceV2 {
    RunExecutionServiceV2 {
        services: Arc::new(services),
        scope: Arc::new(ServiceScope(Mutex::new(Some(JoinSet::new())))),
    }
}

/// What a baseline capture needs of a run.
#[derive(Debug, Clone, PartialEq)]
pub struct RunBaselineInput {
    pub app_thread: Value,
    pub run: Value,
    pub checkpoint_scope: Value,
}

/// `captureRunBaseline`.
pub(super) async fn capture_run_baseline(
    services: Arc<RunExecutionServices>,
    input: RunBaselineInput,
) {
    // Side chats share the parent's worktree; a snapshot would capture the parent's edits.
    if input.app_thread["lineage"]["sideChat"] == json!(true) {
        return;
    }
    let ordinal = input.run["ordinal"].as_i64().unwrap_or_default();
    let captured = (services.checkpoint_service)
        .capture_baseline(CaptureBaselineInput {
            scope: input.checkpoint_scope,
            ordinal_within_scope: (ordinal - 1).max(0),
            thread: input.app_thread,
        })
        .await;
    if let Err(error) = captured {
        tracing::warn!(
            run_id = field(&input.run, "id"),
            %error,
            "orchestration V2 checkpoint baseline capture failed; starting provider without a baseline"
        );
    }
}

/// A baseline capture `fork_baseline` started. Dropping it ends the capture.
pub struct RunBaseline(JoinSet<()>);

impl RunBaseline {
    pub(crate) fn fork(capture: impl Future<Output = ()> + Send + 'static) -> Self {
        let mut captures = JoinSet::new();
        captures.spawn(capture);
        Self(captures)
    }

    /// `Fiber.join`.
    pub(super) async fn join(mut self) {
        self.0.join_next().await;
    }
}

impl RunExecutionServiceV2 {
    /// Starts the run's baseline capture on its own task so it overlaps provider session startup.
    /// Pass the result to `start_root_run`, which awaits it before prompting the provider.
    pub fn fork_baseline(&self, input: RunBaselineInput) -> RunBaseline {
        RunBaseline::fork(capture_run_baseline(Arc::clone(&self.services), input))
    }
}

/// The attempt a settling write must still find current.
#[derive(Clone, Copy)]
pub(super) struct WriteIfRunCurrent<'a> {
    pub active_attempt_id: &'a str,
    pub expected_status: &'static str,
    pub unless_interrupt_requested: bool,
}

/// The input of `writeFinalRunEvents`, apart from what [`RootRun`] holds.
pub(super) struct FinalRunEventsInput<'a> {
    pub provider_thread: &'a Value,
    pub should_finalize_run:
        Option<&'a Load<Result<bool, ortres_store::control_reads::ProjectionStoreV2Error>>>,
    pub has_unpaired_run_interrupt_request: Option<&'a Load<bool>>,
    pub load_run_interrupt_reason: Option<&'a Load<Option<String>>>,
    pub open_run_owned_subagents: Option<&'a OpenRunOwnedSubagentProjection>,
    pub open_run_owned_subagents_terminal: Option<&'a ProviderTerminalEvent>,
    /// Root turn snapshot written with the run when T3 ends the run itself.
    pub abandoned_provider_turn: Option<&'a Value>,
    /// Stored root tool calls still open when the provider runtime was lost; nothing else ends
    /// them.
    pub lost_tool_calls: &'a [Value],
    pub restored_handoffs: &'a [Value],
    pub terminal: &'a ProviderTerminalEvent,
    pub completed_at: Option<&'a str>,
    pub failure_item_persisted: bool,
    pub write_if_run_current: Option<WriteIfRunCurrent<'a>>,
}

impl<'a> FinalRunEventsInput<'a> {
    pub(super) fn new(provider_thread: &'a Value, terminal: &'a ProviderTerminalEvent) -> Self {
        Self {
            provider_thread,
            should_finalize_run: None,
            has_unpaired_run_interrupt_request: None,
            load_run_interrupt_reason: None,
            open_run_owned_subagents: None,
            open_run_owned_subagents_terminal: None,
            abandoned_provider_turn: None,
            lost_tool_calls: &[],
            restored_handoffs: &[],
            terminal,
            completed_at: None,
            failure_item_persisted: false,
            write_if_run_current: None,
        }
    }
}

async fn load_optional<T: Default>(load: Option<&Load<T>>) -> T {
    match load {
        Some(load) => load().await,
        None => T::default(),
    }
}

impl RootRun {
    /// An event about the run's root node, at `completed_at`.
    fn root_event(&self, event_type: &str, completed_at: &str, payload: Value) -> Value {
        let run = &self.input.run;
        RunDomainEvent {
            event_type,
            thread_id: field(run, "threadId"),
            run_id: text(run, "id"),
            node_id: text(&self.input.root_node, "id"),
            driver: None,
            provider_instance_id: &run["providerInstanceId"],
            occurred_at: completed_at,
            payload,
        }
        .with_id(allocate_event_id(run))
    }

    fn interrupt_result_item(
        &self,
        provider_thread: &Value,
        reason: Option<&str>,
        completed_at: &str,
    ) -> Value {
        let run = &self.input.run;
        let root_node = &self.input.root_node;
        make_interrupt_result_turn_item(&InterruptResultTurnItemInput {
            run: &OrchestrationV2Run {
                id: field(run, "id").to_owned(),
                thread_id: field(run, "threadId").to_owned(),
                ordinal: run["ordinal"].as_i64().unwrap_or_default(),
            },
            root_node: &OrchestrationV2ExecutionNode {
                id: field(root_node, "id").to_owned(),
                provider_turn_id: text(root_node, "providerTurnId").map(str::to_owned),
            },
            provider_thread: &OrchestrationV2ProviderThread {
                id: field(provider_thread, "id").to_owned(),
            },
            reason,
            completed_at,
        })
    }

    async fn write_restored_handoffs(&self, events: Vec<Value>) -> Result<(), RunExecutionCause> {
        if !events.is_empty() {
            let input = WriteWithEffectsInput {
                events,
                ..WriteWithEffectsInput::default()
            };
            self.services.event_sink.write_with_effects(input).await?;
            self.refresh_after_turn().await;
        }
        Ok(())
    }

    /// Settles the run and all it leaves open in one write; false when the run is not this
    /// attempt's to settle.
    pub(super) async fn write_final_run_events(
        &self,
        input: FinalRunEventsInput<'_>,
    ) -> Result<bool, RunExecutionCause> {
        let run = &self.input.run;
        let run_id = field(run, "id");
        let thread_id = field(run, "threadId");
        let terminal = input.terminal;
        let terminal_status = terminal_status(terminal);
        let completed_at = match input.completed_at {
            Some(at) => at.to_owned(),
            None => format_iso_millis((self.services.now)()),
        };
        let completed_at = completed_at.as_str();
        let allocate = || allocate_event_id(run);
        let ended = |record: &Value, status: &str| {
            with(
                record.clone(),
                [
                    ("status", json!(status)),
                    ("completedAt", json!(completed_at)),
                ],
            )
        };
        let restored_handoff_events: Vec<Value> = (input.restored_handoffs.iter())
            .filter(|_| prompt_dropped(terminal))
            .map(|handoff| {
                RunDomainEvent {
                    event_type: "context-handoff.updated",
                    thread_id,
                    run_id: Some(run_id),
                    node_id: None,
                    driver: None,
                    provider_instance_id: &run["providerInstanceId"],
                    occurred_at: completed_at,
                    payload: with(handoff.clone(), [("updatedAt", json!(completed_at))]),
                }
                .with_id(allocate())
            })
            .collect();
        let should_finalize_run = match input.should_finalize_run {
            Some(should_finalize_run) => should_finalize_run().await?,
            None => true,
        };
        if !should_finalize_run {
            let mut early_events = Vec::new();
            if terminal_status == "interrupted"
                && load_optional(input.has_unpaired_run_interrupt_request).await
            {
                let reason = load_optional(input.load_run_interrupt_reason).await;
                let item = self.interrupt_result_item(
                    input.provider_thread,
                    reason.as_deref(),
                    completed_at,
                );
                early_events.push(self.root_event("turn-item.updated", completed_at, item));
            }
            early_events.extend(restored_handoff_events);
            self.write_restored_handoffs(early_events).await?;
            return Ok(false);
        }
        let reason = if terminal_status == "interrupted" {
            (load_optional(input.load_run_interrupt_reason).await)
                .or_else(|| terminal_reason(terminal).map(str::to_owned))
        } else {
            None
        };

        let mut events = Vec::new();
        let subagent_terminal = input.open_run_owned_subagents_terminal.unwrap_or(terminal);
        let subagent_status = super::terminal_status(subagent_terminal);
        if let Some(open) = input.open_run_owned_subagents
            && is_run_owned_subagent_terminal_status(subagent_status)
            && !child_turns_continue(subagent_terminal)
        {
            events.extend(cascade_terminalize_run_owned_subagents(
                CascadeTerminalizeInput {
                    run,
                    open,
                    status: subagent_status,
                    completed_at,
                    allocate_event_id: &allocate,
                },
            ));
        }
        events.extend(interrupt_lost_tool_calls(
            run,
            input.lost_tool_calls,
            completed_at,
            &allocate,
        ));
        if let Some(turn) = input.abandoned_provider_turn {
            events.push(self.root_event("provider-turn.updated", completed_at, turn.clone()));
        }
        let finalized_attempt = ended(&self.input.attempt, terminal_status);
        events.push(self.root_event("run-attempt.updated", completed_at, finalized_attempt));
        if terminal_status == "interrupted" {
            let item =
                self.interrupt_result_item(input.provider_thread, reason.as_deref(), completed_at);
            events.push(self.root_event("turn-item.updated", completed_at, item));
        }
        // Codex reports a hook that stops the turn as completed; keep its reason visible.
        if terminal_status == "completed"
            && let Some(message) = terminal_reason(terminal)
        {
            let item = json!({
                "id": derive::run_signal_turn_item(run_id, PROVIDER_STOP_REASON_SIGNAL),
                "threadId": thread_id,
                "runId": run_id,
                "nodeId": self.input.root_node["id"],
                "providerThreadId": input.provider_thread["id"],
                "providerTurnId": self.input.root_node["providerTurnId"],
                "nativeItemRef": null,
                "parentItemId": null,
                "ordinal": run["ordinal"].as_i64().unwrap_or_default() * 100 + 98,
                "status": "completed",
                "title": "Stopped by the provider",
                "startedAt": completed_at,
                "completedAt": completed_at,
                "updatedAt": completed_at,
                "type": "system_notice",
                "level": "warning",
                "message": message,
            });
            events.push(self.root_event("turn-item.updated", completed_at, item));
        }
        if let TurnTerminal::Failed(failed) = terminal
            && !input.failure_item_persisted
        {
            let item = make_provider_failure_turn_item(&ProviderFailureTurnItemInput {
                id: failed.failure_item_id.as_deref(),
                driver: &failed.driver,
                thread_id,
                run_id: Some(run_id),
                node_id: text(&self.input.root_node, "id"),
                provider_thread_id: &failed.provider_thread_id,
                provider_turn_id: &failed.provider_turn_id,
                item_ordinal: failed.failure_item_ordinal,
                failure: &failed.failure,
                retry: None,
                retry_started_at: None,
                occurred_at: completed_at,
            });
            events.push(self.root_event("turn-item.updated", completed_at, item));
        }
        // The run settles now; turn-end checkpoint capture follows on this thread's effect lane.
        let mut finalized_run = ended(run, terminal_status);
        // Omit delegatedCompletion; the startup snapshot must not overwrite newer acknowledgements,
        // successors, or Stop barriers.
        if let Some(run) = finalized_run.as_object_mut() {
            run.shift_remove("delegatedCompletion");
        }
        events.push(self.root_event("run.updated", completed_at, finalized_run));
        let finalized_root_node = with(
            ended(&self.input.root_node, terminal_status),
            [(
                "checkpointScopeId",
                self.input.checkpoint_scope["id"].clone(),
            )],
        );
        events.push(self.root_event("node.updated", completed_at, finalized_root_node));
        let provider_thread_status = final_provider_thread_status(thread_disposition(terminal));
        let finalized_provider_thread = with(
            input.provider_thread.clone(),
            [
                ("status", json!(provider_thread_status)),
                ("updatedAt", json!(completed_at)),
            ],
        );
        events.push(
            RunDomainEvent {
                event_type: "provider-thread.updated",
                thread_id,
                run_id: None,
                node_id: None,
                driver: None,
                provider_instance_id: &run["providerInstanceId"],
                occurred_at: completed_at,
                payload: finalized_provider_thread,
            }
            .with_id(allocate()),
        );
        events.extend(restored_handoff_events.iter().cloned());

        // Stopped runs capture rollback points for the next message; enqueue before later starts on
        // this effect lane.
        let effects = if terminal_status == "failed" {
            Vec::new()
        } else {
            vec![PendingOrchestrationEffectV2 {
                id: format!("effect:checkpoint.capture:{run_id}"),
                command_id: format!("command:effect:checkpoint.capture:{run_id}"),
                thread_id: thread_id.to_owned(),
                request: OrchestrationEffectRequestV2::CheckpointCapture {
                    run_id: run_id.to_owned(),
                    scope_id: field(&self.input.checkpoint_scope, "id").to_owned(),
                },
                available_at: None,
            }]
        };
        if let Some(guard) = input.write_if_run_current {
            let unless_interrupt_requested =
                (guard.unless_interrupt_requested).then(|| UnlessInterruptRequested {
                    request_id: derive::run_signal_turn_item(run_id, "interrupt-request"),
                    result_id: derive::run_signal_turn_item(run_id, "interrupt-result"),
                });
            let result = (self.services.event_sink)
                .write_if_run_current(WriteIfRunCurrentInput {
                    thread_id: thread_id.to_owned(),
                    run_id: run_id.to_owned(),
                    active_attempt_id: guard.active_attempt_id.to_owned(),
                    expected_status: guard.expected_status.to_owned(),
                    unless_interrupt_requested,
                    events,
                    effects,
                    ..WriteIfRunCurrentInput::default()
                })
                .await?;
            if !result.committed {
                self.write_restored_handoffs(restored_handoff_events)
                    .await?;
                return Ok(false);
            }
        } else {
            let input = WriteWithEffectsInput {
                events,
                effects,
                ..WriteWithEffectsInput::default()
            };
            self.services.event_sink.write_with_effects(input).await?;
        }
        self.refresh_after_turn().await;
        Ok(true)
    }
}
