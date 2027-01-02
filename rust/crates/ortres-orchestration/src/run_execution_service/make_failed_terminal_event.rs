//! `RunExecutionService.ts` lines 1126–1610: `startRootRun` up to its event consumer, what the
//! consumer keeps track of, and how it settles the run and the work the run leaves behind.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::future::BoxFuture;
use ortres_provider::adapter_event::{
    FailedTurnStatus, OrchestrationV2ProviderFailure, OrchestrationV2ProviderFailureClass,
    SettledTurnStatus, ThreadDisposition, TurnTerminal, TurnTerminalFailed, TurnTerminalSettled,
};
use ortres_provider::provider_core::server_id_allocator::derive;
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2EventStream;
use ortres_provider::provider_failure_text::{ProviderFailureInput, make_provider_failure};
use ortres_shared::project_settings::resolve_project_settings;
use ortres_store::payload_scalars::format_iso_millis;
use serde_json::Value;
use tokio::sync::{OnceCell, mpsc};

use super::agent_turns_settled::{AssistantStreaming, IdleFlushWake, PreviewTurn};
use super::interrupt_lost_tool_calls::{ProviderEventRoutingInput, interrupt_lost_tool_calls};
use super::run_baseline_input::{
    FinalRunEventsInput, ServiceScope, WriteIfRunCurrent, capture_run_baseline,
};
use super::{
    CascadeTerminalizeInput, OpenRunOwnedSubagentProjection, ProviderEventRouteIdentity,
    ProviderEventRoutingState, ProviderTerminalEvent, Records, RunBaseline, RunBaselineInput,
    RunExecutionCause, RunExecutionIngestError, RunExecutionServiceV2, RunExecutionServiceV2Error,
    RunExecutionServiceV2StartRootRunInput, RunExecutionServices, RunExecutionStartError,
    allocate_event_id, cascade_terminalize_run_owned_subagents, child_turns_continue, field,
    is_background_capable_turn_item_type, is_open_execution_node_status,
    is_process_bound_tool_call_type, is_run_owned_subagent_terminal_status,
    is_settled_subagent_status, is_settled_turn_item_status, is_terminal_provider_turn_status,
    make_provider_event_routing_state, prompt_dropped, status, terminal_status, track,
};
use crate::event_sink::write_effect::WriteIfUnchangedInput;
use crate::provider_event_ingestor::normalize::text;

/// What `startRootRun` was given, for as long as anything works on the run.
pub(super) struct RootRun {
    pub services: Arc<RunExecutionServices>,
    pub scope: Arc<ServiceScope>,
    pub input: RunExecutionServiceV2StartRootRunInput,
    /// `routeIdentity`.
    pub identity: ProviderEventRouteIdentity,
    pub failed_provider_turn_id: String,
    refreshed_after_turn: OnceCell<()>,
}

impl RootRun {
    fn new(service: &RunExecutionServiceV2, input: RunExecutionServiceV2StartRootRunInput) -> Self {
        let attempt_id = field(&input.attempt, "id");
        let failed_provider_turn_id = match text(&input.attempt, "providerTurnId") {
            Some(id) => id.to_owned(),
            None => derive::provider_turn(
                field(&input.provider_thread, "driver"),
                &format!("failed:{attempt_id}"),
            ),
        };
        Self {
            services: Arc::clone(&service.services),
            scope: Arc::clone(&service.scope),
            identity: ProviderEventRouteIdentity {
                thread_id: field(&input.run, "threadId").to_owned(),
                run_id: field(&input.run, "id").to_owned(),
                attempt_id: attempt_id.to_owned(),
                provider_thread_id: field(&input.provider_thread, "id").to_owned(),
            },
            failed_provider_turn_id,
            input,
            refreshed_after_turn: OnceCell::new(),
        }
    }

    /// Startup failure and stream shutdown can report the same attempt; only the first refreshes.
    pub(super) async fn refresh_after_turn(&self) {
        let project_id = field(&self.input.app_thread, "projectId");
        let observer = &self.services.finalization_observer;
        self.refreshed_after_turn
            .get_or_init(|| observer.refresh_after_turn(project_id))
            .await;
    }

    pub(super) fn run_ordinal(&self) -> u64 {
        self.input.run["ordinal"].as_u64().unwrap_or_default()
    }

    /// The failure T3 itself reports for the run.
    pub(super) fn make_failed_terminal_event(
        &self,
        failure: OrchestrationV2ProviderFailure,
        failure_item_ordinal: u64,
        prompt_dropped: bool,
    ) -> ProviderTerminalEvent {
        TurnTerminal::Failed(TurnTerminalFailed {
            driver: field(&self.input.provider_thread, "driver").to_owned(),
            provider_thread_id: self.identity.provider_thread_id.clone(),
            provider_turn_id: self.failed_provider_turn_id.clone(),
            run_ordinal: self.run_ordinal(),
            failure_item_ordinal,
            failure_item_id: None,
            status: FailedTurnStatus::Failed,
            failure,
            retry: None,
            retry_started_at: None,
            thread_disposition: ThreadDisposition::Reusable,
            prompt_dropped: prompt_dropped.then_some(true),
            child_turns_continue: None,
            retained_runtime_request_ids: None,
        })
    }

    pub(super) fn start_error(&self, cause: RunExecutionCause) -> RunExecutionStartError {
        RunExecutionStartError {
            command_id: self.input.command_id.clone(),
            run_id: self.identity.run_id.clone(),
            cause: Some(cause),
        }
    }

    pub(super) fn ingest_error(&self, cause: RunExecutionCause) -> RunExecutionIngestError {
        RunExecutionIngestError {
            run_id: self.identity.run_id.clone(),
            cause: Some(cause),
        }
    }

    /// `responseStreamingMode`, once the baseline is taken and the run may still start.
    async fn response_streaming_mode(
        &self,
        baseline: Option<RunBaseline>,
    ) -> Result<Option<String>, RunExecutionCause> {
        let settings = self.services.server_settings.get_settings().await?;
        let project_id = text(&self.input.app_thread, "projectId");
        let resolved = resolve_project_settings(&settings, project_id, None, None);
        let mode = (resolved.settings.get("responseStreamingMode"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        match baseline {
            Some(baseline) => baseline.join().await,
            None => {
                let input = RunBaselineInput {
                    app_thread: self.input.app_thread.clone(),
                    run: self.input.run.clone(),
                    checkpoint_scope: self.input.checkpoint_scope.clone(),
                };
                capture_run_baseline(Arc::clone(&self.services), input).await;
            }
        }
        if let Some(should_start) = &self.input.should_start_provider_turn
            && !should_start().await?
        {
            return Ok(None);
        }
        Ok(Some(mode))
    }

    /// `None` when the run is no longer to start, or failed while it was prepared.
    async fn prepare(
        &self,
        baseline: Option<RunBaseline>,
    ) -> Result<Option<String>, RunExecutionStartError> {
        let cause = match self.response_streaming_mode(baseline).await {
            Ok(mode) => return Ok(mode),
            Err(cause) => cause,
        };
        tracing::error!(
            run_id = self.identity.run_id,
            %cause,
            "orchestration V2 run preparation failed"
        );
        let failure = make_provider_failure(&ProviderFailureInput {
            cause: Some(&cause.0),
            message: Some("Run preparation failed."),
            class: Some(OrchestrationV2ProviderFailureClass::Unknown),
            ..ProviderFailureInput::default()
        });
        let ordinal = self.input.provider_turn_ordinal * 100 + 1;
        let terminal = self.make_failed_terminal_event(failure, ordinal, false);
        self.write_final_run_events(FinalRunEventsInput {
            write_if_run_current: Some(WriteIfRunCurrent {
                active_attempt_id: &self.input.attempt_id,
                expected_status: "running",
                unless_interrupt_requested: false,
            }),
            ..FinalRunEventsInput::new(&self.input.provider_thread, &terminal)
        })
        .await
        .map_err(|cause| self.start_error(cause))?;
        Ok(None)
    }
}

type Close = Box<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

/// `eventSubscription.close`, which also runs when its owner is dropped before closing it.
pub(super) struct EventSubscription(Option<Close>);

impl EventSubscription {
    pub(super) async fn close(mut self) {
        if let Some(close) = self.0.take() {
            close().await;
        }
    }
}

impl Drop for EventSubscription {
    fn drop(&mut self) {
        if let Some(close) = self.0.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(close());
        }
    }
}

/// What the consumer of a run's provider events knows so far.
pub(super) struct RootRunState {
    /// Set once the root turn's terminal event arrived.
    pub terminal_event: Option<ProviderTerminalEvent>,
    pub latest_turn_item_ordinal: u64,
    pub latest_provider_thread: Value,
    pub latest_root_provider_turn: Option<Value>,
    pub event_routing: ProviderEventRoutingState,
    pub root_run_finalized: bool,
    pub provider_thread_owner_lost: bool,
    pub pending_background_provider_turns: HashSet<String>,
    pub active_child_provider_turns: HashSet<String>,
    /// The thread of each child subagent still at work.
    pub active_child_subagents: HashMap<String, String>,
    pub active_background_turn_items: HashSet<String>,
    pub open_run_owned_subagents: OpenRunOwnedSubagentProjection,
    /// Open tool calls on the root thread, to end from their stored rows if the runtime is lost.
    pub open_root_tool_calls: HashSet<String>,
    /// The last stored root snapshot still reports background work, by flag or task roster.
    pub root_snapshot_pending_work: bool,
    /// Owned child threads whose last snapshot reported pending work, such as a queued native
    /// continuation. Unlike the root's, these must hold the stream past owner loss.
    pub child_snapshot_pending_work: HashSet<String>,
    pub root_turn_ownership_checked: bool,
    pub assistant_streaming: AssistantStreaming,
    /// Set when ingestion ends or finalization settles the run's open items, which a later
    /// streaming snapshot must not reopen.
    pub idle_flush_closed: bool,
    pub idle_flush_wake: Option<IdleFlushWake>,
    /// Held text writes nothing, so its item would take a position only when finally written,
    /// behind every item that began after it.
    pub reserved_held_turn_item_ids: HashSet<String>,
}

/// A run whose provider events are being consumed.
pub(super) struct RootRunIngestion {
    pub root: Arc<RootRun>,
    pub inherited_background_turn_items_by_id: HashMap<String, String>,
    /// Ends once the root turn and the children it drives settle. Background commands such as a dev
    /// server keep the consumer alive afterwards and must not pin preview focus.
    pub preview_turn: PreviewTurn,
    pub idle_flush_ticks: mpsc::Sender<i64>,
    state: Mutex<RootRunState>,
}

/// The stored rows of work the run still tracks as open.
#[derive(Default)]
struct TrackedWork {
    subagents: Records,
    nodes: Records,
    turn_items: Records,
}

impl RunExecutionServiceV2 {
    /// Returns once the provider accepted the turn, or the run settled without it. The consumer of
    /// the provider's events goes on after that, also when this future is dropped.
    pub async fn start_root_run(
        &self,
        mut input: RunExecutionServiceV2StartRootRunInput,
    ) -> Result<(), RunExecutionServiceV2Error> {
        let baseline = input.baseline.take();
        let root = Arc::new(RootRun::new(self, input));
        root.start_root_run(baseline)
            .await
            .map_err(RunExecutionServiceV2Error::Start)
    }
}

impl RootRun {
    async fn start_root_run(
        self: Arc<Self>,
        baseline: Option<RunBaseline>,
    ) -> Result<(), RunExecutionStartError> {
        let Some(response_streaming_mode) = self.prepare(baseline).await? else {
            return Ok(());
        };
        let (events, subscription) = self.subscribe_events().await?;
        let inherited = match &self.input.load_inherited_background_turn_items {
            None => Vec::new(),
            Some(load) => match load().await {
                Ok(items) => items,
                Err(error) => {
                    subscription.close().await;
                    return Err(self.start_error(error.into()));
                }
            },
        };
        let event_routing = make_provider_event_routing_state(ProviderEventRoutingInput {
            identity: &self.identity,
            inherited_background_turn_items: &inherited,
            provider_turn_id: text(&self.input.attempt, "providerTurnId"),
            related_thread_ids: &self.input.related_thread_ids,
            related_provider_thread_ids: &self.input.related_provider_thread_ids,
        });
        let inherited_background_turn_items_by_id: HashMap<_, _> = (inherited.into_iter())
            .map(|item| (item.id, item.run_id))
            .collect();
        let state = RootRunState {
            terminal_event: None,
            latest_turn_item_ordinal: self.input.provider_turn_ordinal * 100,
            latest_provider_thread: self.input.provider_thread.clone(),
            latest_root_provider_turn: None,
            event_routing,
            root_run_finalized: false,
            provider_thread_owner_lost: false,
            pending_background_provider_turns: HashSet::new(),
            active_child_provider_turns: HashSet::new(),
            active_child_subagents: HashMap::new(),
            active_background_turn_items: (inherited_background_turn_items_by_id.keys())
                .cloned()
                .collect(),
            open_run_owned_subagents: OpenRunOwnedSubagentProjection::default(),
            open_root_tool_calls: HashSet::new(),
            root_snapshot_pending_work: false,
            child_snapshot_pending_work: HashSet::new(),
            root_turn_ownership_checked: false,
            assistant_streaming: AssistantStreaming::new(response_streaming_mode),
            idle_flush_closed: false,
            idle_flush_wake: None,
            reserved_held_turn_item_ids: HashSet::new(),
        };
        // One waiting tick is enough: a flush delivers everything that is due.
        let (idle_flush_ticks, ticks) = mpsc::channel(1);
        let preview = (self.services.preview_agent_activity).begin(&self.identity.thread_id);
        let ingestion = Arc::new(RootRunIngestion {
            root: self,
            inherited_background_turn_items_by_id,
            preview_turn: PreviewTurn::new(preview),
            idle_flush_ticks,
            state: Mutex::new(state),
        });
        let provider_event_fiber =
            Arc::clone(&ingestion).fork_provider_events(events, ticks, subscription);
        ingestion.start_turn(provider_event_fiber).await
    }

    async fn subscribe_events(
        &self,
    ) -> Result<(ProviderAdapterV2EventStream, EventSubscription), RunExecutionStartError> {
        let session = &self.input.session;
        match session.subscribe_events() {
            None => Ok((session.events(), EventSubscription(None))),
            Some(subscribed) => {
                let subscription =
                    (subscribed.await).map_err(|error| self.start_error(error.into()))?;
                let close = EventSubscription(Some(subscription.close));
                Ok((subscription.events, close))
            }
        }
    }

    pub(super) async fn workspace_handed_off(&self) -> bool {
        match (
            &self.input.should_finalize_run,
            &self.input.has_workspace_moved,
        ) {
            (Some(_), Some(has_workspace_moved)) => has_workspace_moved().await,
            _ => false,
        }
    }

    pub(super) async fn load_dropped_inline_handoffs(&self) -> Vec<Value> {
        match &self.input.load_dropped_inline_handoffs {
            Some(load) => load().await,
            None => Vec::new(),
        }
    }
}

impl RootRunIngestion {
    pub(super) fn state(&self) -> MutexGuard<'_, RootRunState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[allow(clippy::too_many_arguments)]
    async fn write_root_terminal(
        &self,
        provider_thread: &Value,
        open_subagents: &OpenRunOwnedSubagentProjection,
        terminal: &ProviderTerminalEvent,
        settled: &ProviderTerminalEvent,
        abandoned_provider_turn: Option<&Value>,
        handed_off: bool,
        completed_at: &str,
    ) -> Result<bool, RunExecutionCause> {
        let input = &self.root.input;
        let restored_handoffs = if prompt_dropped(settled) {
            self.root.load_dropped_inline_handoffs().await
        } else {
            Vec::new()
        };
        // Stop may commit between the ownership read and this terminal write. Gate the events and
        // checkpoint together.
        let write_if_run_current =
            (input.should_finalize_run.as_ref()).map(|_| WriteIfRunCurrent {
                active_attempt_id: &self.root.identity.attempt_id,
                expected_status: "running",
                unless_interrupt_requested: handed_off,
            });
        self.root
            .write_final_run_events(FinalRunEventsInput {
                should_finalize_run: input.should_finalize_run.as_ref(),
                has_unpaired_run_interrupt_request: input
                    .has_unpaired_run_interrupt_request
                    .as_ref(),
                load_run_interrupt_reason: input.load_run_interrupt_reason.as_ref(),
                open_run_owned_subagents: Some(open_subagents),
                open_run_owned_subagents_terminal: Some(terminal),
                abandoned_provider_turn,
                restored_handoffs: &restored_handoffs,
                failure_item_persisted: terminal_status(settled) == "failed",
                completed_at: Some(completed_at),
                write_if_run_current,
                ..FinalRunEventsInput::new(provider_thread, settled)
            })
            .await
    }

    /// Settles the run as the provider's `terminal` says, once.
    pub(super) async fn finalize_root_run(
        &self,
        terminal: &ProviderTerminalEvent,
        abandoned_provider_turn: Option<&Value>,
    ) -> Result<(), RunExecutionIngestError> {
        let (provider_thread, open_subagents) = {
            let state = self.state();
            if state.root_run_finalized {
                return Ok(());
            }
            (
                state.latest_provider_thread.clone(),
                state.open_run_owned_subagents.clone(),
            )
        };
        let completed_at = format_iso_millis((self.root.services.now)());
        let settle = || async {
            // A workspace handoff detaches the session and stops the turn that asked for it: the
            // run completes, while its native subagents still settle as interrupted. The completed
            // write refuses in the same transaction as a stored Stop request, so a racing Stop
            // stays authoritative.
            let completed = match terminal {
                TurnTerminal::Settled(settled)
                    if settled.status == SettledTurnStatus::Interrupted
                        && self.root.workspace_handed_off().await =>
                {
                    let handed_off = TurnTerminal::Settled(TurnTerminalSettled {
                        status: SettledTurnStatus::Completed,
                        ..settled.clone()
                    });
                    self.write_root_terminal(
                        &provider_thread,
                        &open_subagents,
                        terminal,
                        &handed_off,
                        abandoned_provider_turn,
                        true,
                        &completed_at,
                    )
                    .await?
                }
                _ => false,
            };
            if !completed {
                self.write_root_terminal(
                    &provider_thread,
                    &open_subagents,
                    terminal,
                    terminal,
                    abandoned_provider_turn,
                    false,
                    &completed_at,
                )
                .await?;
            }
            Ok::<(), RunExecutionCause>(())
        };
        self.retry_storage_unavailable(
            "orchestration V2 root run finalization write failed",
            settle,
        )
        .await
        .map_err(|cause| self.root.ingest_error(cause))?;
        let mut state = self.state();
        if is_run_owned_subagent_terminal_status(terminal_status(terminal))
            && !child_turns_continue(terminal)
        {
            state.open_run_owned_subagents = OpenRunOwnedSubagentProjection::default();
            state.idle_flush_closed = true;
        }
        state.root_run_finalized = true;
        Ok(())
    }

    /// The stored rows of the work this run still tracks as open on the given threads.
    async fn load_tracked_work(
        &self,
        thread_ids: Vec<String>,
    ) -> Result<TrackedWork, RunExecutionCause> {
        let mut tracked = TrackedWork::default();
        let Some(load_unsettled_work) = &self.root.input.load_unsettled_work else {
            return Ok(tracked);
        };
        let (open, open_root_tool_calls) = {
            let state = self.state();
            (
                state.open_run_owned_subagents.clone(),
                state.open_root_tool_calls.clone(),
            )
        };
        let is_tracked_item = |id: &str| {
            open_root_tool_calls.contains(id)
                || open.child_turn_items.contains_key(id)
                || (open.turn_items.values()).any(|item| text(item, "id") == Some(id))
        };
        let mut seen = HashSet::new();
        for thread_id in thread_ids {
            if !seen.insert(thread_id.clone()) {
                continue;
            }
            let node_ids = (open.nodes.values().chain(open.subagents.values()))
                .filter(|record| field(record, "threadId") == thread_id)
                .map(|record| field(record, "id").to_owned())
                .collect();
            let stored = load_unsettled_work(thread_id, node_ids).await?;
            for subagent in stored.subagents {
                let id = field(&subagent, "id").to_owned();
                if open.subagents.contains_key(&id)
                    && !is_settled_subagent_status(status(&subagent))
                {
                    tracked.subagents.insert(id, subagent);
                }
            }
            for node in stored.nodes {
                let id = field(&node, "id").to_owned();
                if open.nodes.contains_key(&id) && is_open_execution_node_status(status(&node)) {
                    tracked.nodes.insert(id, node);
                }
            }
            for item in stored.turn_items {
                let id = field(&item, "id").to_owned();
                if is_tracked_item(&id) && !is_settled_turn_item_status(status(&item)) {
                    tracked.turn_items.insert(id, item);
                }
            }
        }
        Ok(tracked)
    }

    pub(super) async fn load_lost_root_tool_calls(&self) -> Result<Vec<Value>, RunExecutionCause> {
        let threads = vec![self.root.identity.thread_id.clone()];
        let tracked = self.load_tracked_work(threads).await?;
        let state = self.state();
        Ok((tracked.turn_items.into_iter())
            .filter(|(id, _)| state.open_root_tool_calls.contains(id))
            .map(|(_, item)| item)
            .collect())
    }

    /// Subagents and tool calls that outlived the root run die with the provider runtime. Stop can
    /// settle them meanwhile, so each write holds only while its stored row is unchanged.
    pub(super) async fn end_work_lost_after_root_run(&self, completed_at: &str) {
        if let Err(cause) = self.end_lost_work(completed_at).await {
            tracing::warn!(
                run_id = self.root.identity.run_id,
                %cause,
                "orchestration V2 failed to end work lost with the provider runtime"
            );
        }
    }

    async fn end_lost_work(&self, completed_at: &str) -> Result<(), RunExecutionCause> {
        let run = &self.root.input.run;
        let event_sink = &self.root.services.event_sink;
        let allocate = || allocate_event_id(run);
        let open = self.state().open_run_owned_subagents.clone();
        let records = (open.subagents.values())
            .chain(open.nodes.values())
            .chain(open.child_turn_items.values());
        let thread_ids = std::iter::once(self.root.identity.thread_id.clone())
            .chain(records.map(|record| field(record, "threadId").to_owned()))
            .collect();
        let stored = self.load_tracked_work(thread_ids).await?;
        for (id, subagent) in &stored.subagents {
            let child_thread_id = text(subagent, "childThreadId");
            let on_child_thread = |record: &Value| {
                text(record, "threadId").is_some_and(|id| Some(id) == child_thread_id)
            };
            let subagent_item = (open.turn_items.get(id))
                .and_then(|item| stored.turn_items.get(field(item, "id")))
                .filter(|item| field(item, "type") == "subagent");
            let lost = OpenRunOwnedSubagentProjection {
                subagents: Records::from_iter([(id.clone(), subagent.clone())]),
                turn_items: (subagent_item.into_iter())
                    .map(|item| (id.clone(), item.clone()))
                    .collect(),
                child_turn_items: (stored.turn_items.iter())
                    .filter(|(id, item)| {
                        open.child_turn_items.contains_key(*id) && on_child_thread(item)
                    })
                    .map(|(id, item)| (id.clone(), item.clone()))
                    .collect(),
                nodes: (stored.nodes.iter())
                    .filter(|(node_id, node)| *node_id == id || on_child_thread(node))
                    .map(|(id, node)| (id.clone(), node.clone()))
                    .collect(),
                linked_child_thread_ids: child_thread_id.map(str::to_owned).into_iter().collect(),
            };
            let events = cascade_terminalize_run_owned_subagents(CascadeTerminalizeInput {
                run,
                open: &lost,
                status: "failed",
                completed_at,
                allocate_event_id: &allocate,
            });
            event_sink
                .write_if_subagent_unchanged(WriteIfUnchangedInput {
                    expected: subagent.clone(),
                    events,
                })
                .await?;
        }
        let open_root_tool_calls = self.state().open_root_tool_calls.clone();
        for (_, tool_call) in
            (stored.turn_items.into_iter()).filter(|(id, _)| open_root_tool_calls.contains(id))
        {
            let events = interrupt_lost_tool_calls(
                run,
                std::slice::from_ref(&tool_call),
                completed_at,
                &allocate,
            );
            event_sink
                .write_if_turn_item_unchanged(WriteIfUnchangedInput {
                    expected: tool_call,
                    events,
                })
                .await?;
        }
        let mut state = self.state();
        state.open_run_owned_subagents = OpenRunOwnedSubagentProjection::default();
        state.open_root_tool_calls.clear();
        Ok(())
    }

    /// `deliverable` is false for a snapshot whose text is held back.
    pub(super) fn track_child_lifecycle(&self, event: &Value, deliverable: bool) {
        let identity = &self.root.identity;
        let state = &mut *self.state();
        let is_owned_child_thread = |thread_id: &str| {
            thread_id != identity.thread_id
                && state.event_routing.owned_thread_ids.contains(thread_id)
        };
        match field(event, "type") {
            "provider_turn.updated" => {
                let turn = &event["providerTurn"];
                let id = field(turn, "id");
                let is_root = text(turn, "runAttemptId") == Some(identity.attempt_id.as_str())
                    || state.event_routing.root_provider_turn_id.as_deref() == Some(id);
                if !is_root {
                    let settled = is_terminal_provider_turn_status(status(turn));
                    set_active(&mut state.active_child_provider_turns, id, !settled);
                }
            }
            "subagent.updated" => {
                let subagent = &event["subagent"];
                let id = field(subagent, "id");
                let thread_id = field(subagent, "threadId");
                let run_id = text(subagent, "runId");
                let settled = is_settled_subagent_status(status(subagent));
                let belongs_to_root_run = run_id == Some(identity.run_id.as_str());
                let belongs_to_owned_child_thread = is_owned_child_thread(thread_id);
                if belongs_to_root_run || belongs_to_owned_child_thread {
                    if settled {
                        state.active_child_subagents.remove(id);
                    } else {
                        (state.active_child_subagents).insert(id.to_owned(), thread_id.to_owned());
                    }
                }
                // Preserve childThreadId linkage for the root-run lifetime even after the subagent
                // row terminalizes, so open child-thread nodes can still be proven linked on a
                // later root interrupt. A provider records nested native subagents on the child
                // thread, runless; they die with this run too.
                if belongs_to_root_run
                    || (belongs_to_owned_child_thread
                        && run_id.is_none()
                        && text(subagent, "origin") == Some("provider_native"))
                {
                    let open = &mut state.open_run_owned_subagents;
                    open.link_child_thread(text(subagent, "childThreadId"));
                    track(&mut open.subagents, id, subagent, settled);
                }
            }
            "node.updated" => {
                let node = &event["node"];
                let run_id = text(node, "runId");
                let belongs_to_root_run = run_id == Some(identity.run_id.as_str());
                if (field(node, "kind") == "subagent" && belongs_to_root_run)
                    || (is_owned_child_thread(field(node, "threadId"))
                        && (run_id.is_none() || belongs_to_root_run))
                {
                    let settled = !is_open_execution_node_status(status(node));
                    let open = &mut state.open_run_owned_subagents;
                    track(&mut open.nodes, field(node, "id"), node, settled);
                }
            }
            "turn_item.updated" => {
                let item = &event["turnItem"];
                let id = field(item, "id");
                let item_type = field(item, "type");
                let thread_id = field(item, "threadId");
                let run_id = text(item, "runId");
                let settled = is_settled_turn_item_status(status(item));
                let belongs_to_root_run = run_id == Some(identity.run_id.as_str());
                let belongs_to_owned_child_thread = is_owned_child_thread(thread_id);
                let inherited_run_id = self.inherited_background_turn_items_by_id.get(id);
                let belongs_to_inherited_background_item = thread_id == identity.thread_id
                    && run_id.is_some()
                    && inherited_run_id.map(String::as_str) == run_id;
                if is_background_capable_turn_item_type(item_type)
                    && (belongs_to_root_run
                        || belongs_to_owned_child_thread
                        || belongs_to_inherited_background_item)
                {
                    set_active(&mut state.active_background_turn_items, id, !settled);
                    if thread_id == identity.thread_id && is_process_bound_tool_call_type(item_type)
                    {
                        set_active(&mut state.open_root_tool_calls, id, !settled);
                    }
                }
                let open = &mut state.open_run_owned_subagents;
                if belongs_to_owned_child_thread
                    && (run_id.is_none() || belongs_to_root_run)
                    && deliverable
                {
                    track(&mut open.child_turn_items, id, item, settled);
                }
                if belongs_to_root_run && item_type == "subagent" {
                    open.link_child_thread(text(item, "childThreadId"));
                    let subagent_id = field(item, "subagentId");
                    track(&mut open.turn_items, subagent_id, item, settled);
                }
            }
            _ => {}
        }
    }
}

fn set_active(active: &mut HashSet<String>, id: &str, is_active: bool) {
    if !is_active {
        active.remove(id);
    } else if !active.contains(id) {
        active.insert(id.to_owned());
    }
}
